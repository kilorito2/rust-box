//! A server for the tests, only on 127.0.0.1.

use std::convert::Infallible;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use bytes::Bytes;
use data_encoding::HEXLOWER;
use http_body_util::Full;
use hyper::body::Incoming;
use hyper::server::conn::http1;
use hyper::service::service_fn;
use hyper::{Request, Response, StatusCode};
use hyper_util::rt::TokioIo;
use rcgen::{Certificate, CertificateParams, KeyPair, PublicKeyData};
use rustbox_api::Fingerprint;
use rustls::pki_types::PrivateKeyDer;
use rustls::server::{ClientHello, ResolvesServerCert, ServerConfig};
use rustls::sign::CertifiedKey;
use sha2::{Digest, Sha256};
use tokio::io::{AsyncRead, AsyncWrite};
use tokio::net::{TcpListener, TcpStream};
use tokio::task::JoinHandle;
use tokio_rustls::TlsAcceptor;

use crate::crypto;

pub struct Identity {
    pub cert: Certificate,
    pub key: KeyPair,
}

pub fn identity() -> Identity {
    let key = KeyPair::generate().unwrap();
    Identity { cert: CertificateParams::default().self_signed(&key).unwrap(), key }
}

impl Identity {
    /// Computed apart from the code under test.
    pub fn fingerprint(&self) -> Fingerprint {
        Sha256::digest(self.key.subject_public_key_info()).into()
    }

    pub fn hex(&self) -> String {
        HEXLOWER.encode(&self.fingerprint())
    }

    pub fn acceptor(&self) -> TlsAcceptor {
        let provider = crypto();
        let key = provider.key_provider.load_private_key(PrivateKeyDer::try_from(self.key.serialize_der()).unwrap()).unwrap();
        // It doesn't check that the key matches: a test needs one that doesn't.
        let resolver = Resolver(Arc::new(CertifiedKey::new(vec![self.cert.der().clone()], key)));
        let config = ServerConfig::builder_with_provider(provider).with_protocol_versions(&[&rustls::version::TLS13]).unwrap();
        TlsAcceptor::from(Arc::new(config.with_no_client_auth().with_cert_resolver(Arc::new(resolver))))
    }
}

#[derive(Debug)]
struct Resolver(Arc<CertifiedKey>);

impl ResolvesServerCert for Resolver {
    fn resolve(&self, _: ClientHello<'_>) -> Option<Arc<CertifiedKey>> {
        Some(self.0.clone())
    }
}

pub fn text(status: StatusCode, body: impl Into<Bytes>) -> Response<Full<Bytes>> {
    let mut res = Response::new(Full::new(body.into()));
    *res.status_mut() = status;
    res
}

/// An address where nobody listens.
pub fn closed_port() -> String {
    std::net::TcpListener::bind("127.0.0.1:0").unwrap().local_addr().unwrap().to_string()
}

/// Counts what it receives. It stops when it's dropped.
pub struct TestServer {
    pub host: String,
    pub connections: Arc<AtomicUsize>,
    pub requests: Arc<AtomicUsize>,
    task: JoinHandle<()>,
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

impl TestServer {
    pub fn port(&self) -> u16 {
        self.host.rsplit_once(':').unwrap().1.parse().unwrap()
    }

    pub async fn start<H, F>(id: &Identity, handle: H) -> TestServer
    where
        H: Fn(Request<Incoming>) -> F + Clone + Send + Sync + 'static,
        F: Future<Output = Response<Full<Bytes>>> + Send + 'static,
    {
        TestServer::run(Some(id.acceptor()), handle).await
    }

    pub async fn start_plain<H, F>(handle: H) -> TestServer
    where
        H: Fn(Request<Incoming>) -> F + Clone + Send + Sync + 'static,
        F: Future<Output = Response<Full<Bytes>>> + Send + 'static,
    {
        TestServer::run(None, handle).await
    }

    async fn run<H, F>(tls: Option<TlsAcceptor>, handle: H) -> TestServer
    where
        H: Fn(Request<Incoming>) -> F + Clone + Send + Sync + 'static,
        F: Future<Output = Response<Full<Bytes>>> + Send + 'static,
    {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let host = listener.local_addr().unwrap().to_string();
        let (connections, requests) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
        let (count, asked) = (connections.clone(), requests.clone());
        let task = tokio::spawn(async move {
            while let Ok((tcp, _)) = listener.accept().await {
                count.fetch_add(1, Ordering::SeqCst);
                tokio::spawn(open(tcp, tls.clone(), handle.clone(), asked.clone()));
            }
        });
        TestServer { host, connections, requests, task }
    }
}

async fn open<H, F>(tcp: TcpStream, tls: Option<TlsAcceptor>, handle: H, asked: Arc<AtomicUsize>)
where
    H: Fn(Request<Incoming>) -> F,
    F: Future<Output = Response<Full<Bytes>>>,
{
    match tls {
        None => serve(tcp, handle, asked).await,
        Some(tls) => {
            if let Ok(tcp) = tls.accept(tcp).await {
                serve(tcp, handle, asked).await;
            }
        }
    }
}

async fn serve<S, H, F>(stream: S, handle: H, asked: Arc<AtomicUsize>)
where
    S: AsyncRead + AsyncWrite + Unpin,
    H: Fn(Request<Incoming>) -> F,
    F: Future<Output = Response<Full<Bytes>>>,
{
    let service = service_fn(|req| {
        asked.fetch_add(1, Ordering::SeqCst);
        let res = handle(req);
        async move { Ok::<_, Infallible>(res.await) }
    });
    let _ = http1::Builder::new().serve_connection(TokioIo::new(stream), service).await;
}
