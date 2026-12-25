use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use anyhow::{anyhow, bail};
use data_encoding::HEXLOWER;
use http_body_util::{BodyExt, Limited};
use hyper::{Request, StatusCode};
use rustbox_api::{ErrorBody, Invite, PairRequest, PairResponse, route, valid_client_name};
use serde::{Deserialize, Deserializer, Serialize};
use tokio::time::{Instant, timeout_at};

use crate::{BASE_URL, Client, Error, body};

/// Limit for the whole exchange.
const PAIR_TIMEOUT: Duration = Duration::from_secs(40);
const MAX_RESPONSE: usize = 1 << 16;

/// What has to be saved to connect again.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Paired {
    pub name: String,
    pub token: String,
    #[serde(deserialize_with = "null_is_empty")]
    pub hosts: Vec<String>,
    pub fingerprint: String,
}

/// Go saved an empty list as `null`.
fn null_is_empty<'de, D: Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    Ok(Option::deserialize(d)?.unwrap_or_default())
}

/// Explains what to check when the other device can't be reached. The technical detail
/// is the cause, for the log.
fn unreachable(cause: Error) -> anyhow::Error {
    let message = match cause {
        Error::WrongServer => "a different device answered at that address. Create a new code and try again",
        Error::Unreachable(_) => {
            "couldn't reach the other device. Check that it's on, with Rust Box open and on the same network. \
             If all of that is fine, its firewall may be blocking it: open Rust Box there and go to Devices"
        }
    };
    anyhow::Error::new(cause).context(message)
}

/// Trades in a link code. The message of the error is for people; its causes, for the
/// log.
pub async fn pair(code: &str, name: &str) -> anyhow::Result<Paired> {
    let invite: Arc<Invite> = Arc::new(code.parse()?);
    let seen = Arc::new(Mutex::new(None));
    let (expected, full) = (invite.clone(), seen.clone());
    let client = Client::first(
        &invite.hosts,
        Box::new(move |got| {
            let ok = expected.matches(got);
            if ok {
                *full.lock().unwrap_or_else(PoisonError::into_inner) = Some(*got);
            }
            ok
        }),
    )?;
    let ask = serde_json::to_vec(&PairRequest { secret: invite.secret_text(), name: name.to_owned() })?;
    let req = Request::post(format!("{BASE_URL}{}", route::PAIR)).body(body(ask))?;

    let deadline = Instant::now() + PAIR_TIMEOUT;
    let res = timeout_at(deadline, client.request(req)).await.unwrap_or_else(|_| Err(Error::Unreachable(anyhow!("it didn't respond in time"))));
    let res = res.map_err(unreachable)?;
    let status = res.status();
    // If it doesn't fit or doesn't arrive in full, it won't be understood either.
    let data = match timeout_at(deadline, Limited::new(res.into_body(), MAX_RESPONSE).collect()).await {
        Ok(Ok(data)) => data.to_bytes(),
        _ => Default::default(),
    };
    if status != StatusCode::OK {
        match serde_json::from_slice::<ErrorBody>(&data) {
            Ok(e) if !e.error.message.is_empty() => bail!(e.error.message),
            _ => bail!("unexpected response from the server ({})", status.as_u16()),
        }
    }
    let fingerprint = *seen.lock().unwrap_or_else(PoisonError::into_inner);
    match (serde_json::from_slice::<PairResponse>(&data), fingerprint) {
        (Ok(r), Some(fp)) if !r.token.is_empty() && valid_client_name(&r.name) => {
            Ok(Paired { name: r.name, token: r.token, hosts: client.hosts(), fingerprint: HEXLOWER.encode(&fp) })
        }
        _ => bail!("unexpected response from the server"),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::Ordering;

    use super::*;
    use crate::testserver::{Identity, TestServer, closed_port, identity, text};

    fn code(id: &Identity, hosts: &[String]) -> String {
        Invite::new(&id.fingerprint(), hosts).to_string()
    }

    #[tokio::test]
    async fn trades_in_a_code() {
        let id = identity();
        let server = TestServer::start(&id, |req| async move {
            assert_eq!((req.method().as_str(), req.uri().path()), ("POST", route::PAIR));
            let ask: PairRequest = serde_json::from_slice(&req.into_body().collect().await.unwrap().to_bytes()).unwrap();
            assert_eq!(ask.secret.len(), 16);
            text(StatusCode::OK, format!(r#"{{"name":"{} 2","token":"key"}}"#, ask.name))
        })
        .await;
        let impostor = TestServer::start(&identity(), |_| async { text(StatusCode::OK, "") }).await;
        let p = pair(&code(&id, &[impostor.host.clone(), server.host.clone()]), "Laptop").await.unwrap();
        let hosts = vec![server.host.clone(), impostor.host.clone()];
        assert_eq!(p, Paired { name: "Laptop 2".into(), token: "key".into(), hosts, fingerprint: id.hex() });
        assert_eq!(impostor.requests.load(Ordering::SeqCst), 0, "the impostor got the secret");
    }

    #[tokio::test]
    async fn explains_what_went_wrong() {
        let id = identity();
        let message = async |code: &str| pair(code, "Laptop").await.unwrap_err().to_string();
        assert_eq!(message("RUST1").await, rustbox_api::BadInvite.to_string());
        assert!(message(&code(&id, &[closed_port()])).await.starts_with("couldn't reach the other device. Check that it's on, with Rust Box open"));
        let impostor = TestServer::start(&identity(), |_| async { text(StatusCode::OK, "") }).await;
        let e = pair(&code(&id, &[closed_port(), impostor.host.clone()]), "Laptop").await.unwrap_err();
        assert_eq!(e.to_string(), "a different device answered at that address. Create a new code and try again");
        assert!(matches!(e.downcast_ref(), Some(Error::WrongServer)));

        let huge = format!(r#"{{"name":"a","token":"{}"}}"#, "x".repeat(MAX_RESPONSE));
        let odd = "unexpected response from the server";
        let odd_500 = format!("{odd} (500)");
        for (status, answer, expected) in [
            (403, r#"{"error":{"code":"BAD_INVITE","message":"that code expired"}}"#, "that code expired"),
            (500, "<html>", odd_500.as_str()),
            (500, r#"{"error":{"code":"X","message":""}}"#, &odd_500),
            (200, "", odd),
            (200, r#"{"name":"a","token":""}"#, odd),
            (200, r#"{"name":"../a","token":"x"}"#, odd),
            (200, &huge, odd),
        ] {
            let body = answer.to_owned();
            let server = TestServer::start(&id, move |_| {
                let body = body.clone();
                async move { text(StatusCode::from_u16(status).unwrap(), body) }
            })
            .await;
            assert_eq!(message(&code(&id, std::slice::from_ref(&server.host))).await, expected);
        }
    }

    #[test]
    fn reads_what_go_saved() {
        let p: Paired = serde_json::from_str(r#"{"name":"pc","token":"t","hosts":null,"fingerprint":"ab"}"#).unwrap();
        assert_eq!(p, Paired { name: "pc".into(), token: "t".into(), hosts: vec![], fingerprint: "ab".into() });
        assert_eq!(serde_json::from_str::<Paired>("{}").unwrap(), Paired::default());
        assert_eq!(serde_json::to_string(&p).unwrap(), r#"{"name":"pc","token":"t","hosts":[],"fingerprint":"ab"}"#);
    }
}
