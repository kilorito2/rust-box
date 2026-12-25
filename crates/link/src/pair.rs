use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use anyhow::{anyhow, bail};
use data_encoding::HEXLOWER;
use http_body_util::{BodyExt, Limited};
use hyper::{Request, StatusCode};
use rustbox_api::{ErrorBody, Invite, PairRequest, PairResponse, code, route, valid_client_name};
use rustbox_vault::{Key, Vault};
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
    /// The key of the files, if they are encrypted end to end. It has to be saved apart,
    /// better protected.
    #[serde(skip)]
    pub vault: Option<Key>,
}

/// The files of the server are encrypted end to end and this device doesn't have their
/// key.
#[derive(Clone, Copy, Debug, thiserror::Error)]
#[error(
    "the files on that server are encrypted and their key is needed. Create the code on one of your devices that is already linked, \
     or type the recovery key"
)]
pub struct NeedsKey;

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

/// Trades in a link code. If the files are encrypted end to end, their key is the one in
/// the code or `key`; the first device to be linked makes it up. The message of the error
/// is for people; its causes, for the log.
pub async fn pair(code: &str, name: &str, key: Option<Key>) -> anyhow::Result<Paired> {
    let invite: Arc<Invite> = Arc::new(code.parse()?);
    let known = invite.vault.map(Key::from_bytes).or(key);
    let expects_vault = known.is_some();
    let key = known.unwrap_or_else(Key::random);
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
    let ask = serde_json::to_vec(&PairRequest { secret: invite.secret_text(), name: name.to_owned(), vault: Vault::new(key.clone()).check() })?;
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
            Ok(e) if e.error.code == code::NEEDS_KEY => return Err(NeedsKey.into()),
            Ok(e) if !e.error.message.is_empty() => bail!(e.error.message),
            _ => bail!("unexpected response from the server ({})", status.as_u16()),
        }
    }
    let fingerprint = *seen.lock().unwrap_or_else(PoisonError::into_inner);
    match (serde_json::from_slice::<PairResponse>(&data), fingerprint) {
        (Ok(r), _) if expects_vault && !r.sealed => bail!("that server doesn't encrypt the files end to end, so the key isn't for it"),
        (Ok(r), Some(fp)) if !r.token.is_empty() && valid_client_name(&r.name) => {
            Ok(Paired { name: r.name, token: r.token, hosts: client.hosts(), fingerprint: HEXLOWER.encode(&fp), vault: r.sealed.then_some(key) })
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
        let p = pair(&code(&id, &[impostor.host.clone(), server.host.clone()]), "Laptop", None).await.unwrap();
        let hosts = vec![server.host.clone(), impostor.host.clone()];
        assert_eq!(p, Paired { name: "Laptop 2".into(), token: "key".into(), hosts, fingerprint: id.hex(), vault: None });
        assert_eq!(impostor.requests.load(Ordering::SeqCst), 0, "the impostor got the secret");
    }

    #[tokio::test]
    async fn end_to_end() {
        let id = identity();
        let key = Key::random();
        let known = Vault::new(key.clone()).check();
        let server = TestServer::start(&id, move |req| {
            let known = known.clone();
            async move {
                let ask: PairRequest = serde_json::from_slice(&req.into_body().collect().await.unwrap().to_bytes()).unwrap();
                if ask.vault == known || ask.name == "first" {
                    return text(StatusCode::OK, r#"{"name":"pc","token":"t","isSealed":true}"#);
                }
                text(StatusCode::FORBIDDEN, r#"{"error":{"code":"NEEDS_KEY","message":"x"}}"#)
            }
        })
        .await;
        let hosts = [server.host.clone()];
        let plain = code(&id, &hosts);
        let with_key = Invite::new(&id.fingerprint(), &hosts).with_vault(*key.bytes()).to_string();
        assert!(pair(&plain, "first", None).await.unwrap().vault.is_some_and(|k| k != key));
        assert!(pair(&plain, "pc", None).await.unwrap_err().is::<NeedsKey>());
        assert_eq!(pair(&plain, "pc", Some(key.clone())).await.unwrap().vault, Some(key.clone()));
        let p = pair(&with_key, "pc", None).await.unwrap();
        assert!(!serde_json::to_string(&p).unwrap().contains("vault"));
        assert_eq!(p.vault, Some(key.clone()));

        // A server that doesn't encrypt doesn't get what was meant to be encrypted.
        let server = TestServer::start(&id, |_| async { text(StatusCode::OK, r#"{"name":"pc","token":"t"}"#) }).await;
        assert_eq!(pair(&code(&id, std::slice::from_ref(&server.host)), "pc", None).await.unwrap().vault, None);
        assert!(pair(&code(&id, std::slice::from_ref(&server.host)), "pc", Some(key)).await.is_err());
    }

    #[tokio::test]
    async fn explains_what_went_wrong() {
        let id = identity();
        let message = async |code: &str| pair(code, "Laptop", None).await.unwrap_err().to_string();
        assert_eq!(message("RUST1").await, rustbox_api::BadInvite.to_string());
        assert!(message(&code(&id, &[closed_port()])).await.starts_with("couldn't reach the other device. Check that it's on, with Rust Box open"));
        let impostor = TestServer::start(&identity(), |_| async { text(StatusCode::OK, "") }).await;
        let e = pair(&code(&id, &[closed_port(), impostor.host.clone()]), "Laptop", None).await.unwrap_err();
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
        assert_eq!(p, Paired { name: "pc".into(), token: "t".into(), hosts: vec![], fingerprint: "ab".into(), vault: None });
        assert_eq!(serde_json::from_str::<Paired>("{}").unwrap(), Paired::default());
        assert_eq!(serde_json::to_string(&p).unwrap(), r#"{"name":"pc","token":"t","hosts":[],"fingerprint":"ab"}"#);
    }
}
