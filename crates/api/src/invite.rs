use std::fmt;
use std::net::Ipv6Addr;
use std::str::FromStr;

use data_encoding::BASE32_NOPAD;
use sha2::{Digest, Sha256};
use subtle::ConstantTimeEq;

/// SHA-256 of a server's public key (its SubjectPublicKeyInfo).
pub type Fingerprint = [u8; 32];

const PREFIX: &str = "RUST1";
const FP_SIZE: usize = 20; // 160 bits of the SHA-256 of the public key
const SECRET_SIZE: usize = 10;
const CHECK_SIZE: usize = 3;
const MAX_HOSTS: usize = 8;

/// The code is incomplete or was copied wrong.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
#[error("that code isn't valid: copy all of it, exactly as shown on the other device")]
pub struct BadInvite;

/// What a new device needs to connect: where the server is, how to recognize it, and a
/// single-use secret.
#[derive(Clone, PartialEq, Eq)]
pub struct Invite {
    /// `host:port`
    pub hosts: Vec<String>,
    fingerprint: [u8; FP_SIZE],
    secret: [u8; SECRET_SIZE],
}

impl Invite {
    /// Creates an invitation with a random secret.
    pub fn new(fingerprint: &Fingerprint, hosts: &[String]) -> Self {
        Self {
            hosts: hosts.iter().take(MAX_HOSTS).cloned().collect(),
            fingerprint: fingerprint[..FP_SIZE].try_into().expect("the fingerprint is longer"),
            secret: rand::random(),
        }
    }

    /// Tells whether the server's public key is the one in the invitation.
    pub fn matches(&self, fingerprint: &Fingerprint) -> bool {
        self.fingerprint.ct_eq(&fingerprint[..FP_SIZE]).into()
    }

    /// The secret as it travels in `PairRequest`.
    pub fn secret_text(&self) -> String {
        BASE32_NOPAD.encode(&self.secret)
    }
}

/// The secret stays out of the logs.
impl fmt::Debug for Invite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Invite").field("hosts", &self.hosts).finish_non_exhaustive()
    }
}

/// The code that people copy from one device to the other.
impl fmt::Display for Invite {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut raw = [&self.fingerprint[..], &self.secret[..], self.hosts.join(",").as_bytes()].concat();
        let sum = Sha256::digest(&raw);
        raw.extend_from_slice(&sum[..CHECK_SIZE]);
        write!(f, "{PREFIX}{}", BASE32_NOPAD.encode(&raw))
    }
}

/// Tolerates spaces, line breaks and lowercase, because codes get sent over chat or
/// email.
impl FromStr for Invite {
    type Err = BadInvite;

    fn from_str(s: &str) -> Result<Self, BadInvite> {
        let s: String = s.split_whitespace().collect::<String>().to_uppercase();
        let body = s.strip_prefix(PREFIX).filter(|b| b.len() <= 2048).ok_or(BadInvite)?;
        let raw = BASE32_NOPAD.decode(body.as_bytes()).map_err(|_| BadInvite)?;
        if raw.len() < FP_SIZE + SECRET_SIZE + CHECK_SIZE {
            return Err(BadInvite);
        }
        let (raw, check) = raw.split_at(raw.len() - CHECK_SIZE);
        if Sha256::digest(raw)[..CHECK_SIZE] != *check {
            return Err(BadInvite);
        }
        let (fingerprint, rest) = raw.split_at(FP_SIZE);
        let (secret, hosts) = rest.split_at(SECRET_SIZE);
        let hosts: Vec<String> = std::str::from_utf8(hosts).map_err(|_| BadInvite)?.split(',').map(str::to_owned).collect();
        if hosts.len() > MAX_HOSTS || !hosts.iter().all(|h| valid_host(h)) {
            return Err(BadInvite);
        }
        Ok(Self { hosts, fingerprint: fingerprint.try_into().map_err(|_| BadInvite)?, secret: secret.try_into().map_err(|_| BadInvite)? })
    }
}

/// Accepts `name:port`, `ip:port` or `[ipv6]:port`.
pub fn valid_host(h: &str) -> bool {
    let Some((host, port)) = h.rsplit_once(':') else { return false };
    let port_ok = !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) && port.parse::<u16>().is_ok_and(|p| p > 0);
    let host_ok = match host.strip_prefix('[') {
        Some(v6) => v6.strip_suffix(']').and_then(|v6| v6.split('%').next()).is_some_and(|v6| v6.parse::<Ipv6Addr>().is_ok()) && !host.contains('%'),
        None => !host.is_empty() && !host.contains(|c: char| "/,@ \t%?#:[]".contains(c)),
    };
    h.len() <= 260 && port_ok && host_ok
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invites() {
        let fp: Fingerprint = Sha256::digest(b"key").into();
        let hosts = ["192.168.0.10:47600", "[fe80::1]:47600", "home.example.net:443"].map(str::to_owned);
        let invite = Invite::new(&fp, &hosts);
        let code = invite.to_string();
        for s in [code.clone(), format!("  {}\n", code.to_lowercase()), format!("{} \r\n{}", &code[..20], &code[20..])] {
            assert_eq!(s.parse(), Ok(invite.clone()), "{s:?}");
        }
        assert!(invite.matches(&fp) && !invite.matches(&Sha256::digest(b"another").into()));
        let typo = format!("{}{}{}", &code[..30], if &code[30..31] == "A" { "B" } else { "A" }, &code[31..]);
        for s in ["", "RUST1", &code[..code.len() - 1], &format!("X{code}"), &typo, "RUST1!!!!"] {
            assert_eq!(s.parse::<Invite>(), Err(BadInvite), "should have rejected {s:?}");
        }
        assert_ne!(Invite::new(&fp, &[]).secret, invite.secret, "the secret repeats");
        assert!(!format!("{invite:?}").contains(&invite.secret_text()));
    }

    #[test]
    fn hosts() {
        for h in ["a:1", "10.0.0.1:47600", "[fe80::1]:80"] {
            assert!(valid_host(h), "{h}");
        }
        for h in ["a", ":80", "a:0", "a:99999", "u@a:1", "a/b:1", "::1:80", "a:+1"] {
            assert!(!valid_host(h), "{h}");
        }
    }
}
