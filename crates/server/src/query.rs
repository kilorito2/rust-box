use std::borrow::Cow;
use std::str;

use rustbox_api::validate_path;

use crate::fail::{Fail, invalid};

/// The parameters of an address. Malformed ones are left out, as if they were missing:
/// guessing what they meant could write to another path.
pub struct Query(Vec<(Vec<u8>, Vec<u8>)>);

impl Query {
    pub fn parse(query: &str) -> Self {
        let pairs = query.split('&').filter(|p| !p.is_empty() && !p.contains(';'));
        Self(pairs.map(|p| p.split_once('=').unwrap_or((p, ""))).filter_map(|(k, v)| Some((unescape(k)?, unescape(v)?))).collect())
    }

    fn raw(&self, name: &str) -> &[u8] {
        self.0.iter().find(|(k, _)| k == name.as_bytes()).map_or(&[], |(_, v)| v)
    }

    /// A parameter, or "" if it's missing.
    pub fn get(&self, name: &str) -> Cow<'_, str> {
        String::from_utf8_lossy(self.raw(name))
    }

    /// The parameter `path`, already checked.
    pub fn path(&self) -> Result<String, Fail> {
        let path = str::from_utf8(self.raw("path")).map_err(|_| invalid(format!("invalid path {:?}: not UTF-8", self.get("path"))))?;
        validate_path(path).map_err(|e| invalid(e.to_string()))?;
        Ok(path.to_owned())
    }

    /// The parameter `folder`, already checked; "" is the root.
    pub fn folder(&self) -> Result<&str, Fail> {
        let folder = str::from_utf8(self.raw("folder")).ok();
        folder.filter(|f| f.is_empty() || validate_path(f).is_ok()).ok_or_else(|| invalid("invalid folder"))
    }

    /// A number that can't be negative; 0 if it's missing.
    pub fn number(&self, name: &str) -> Result<i64, Fail> {
        let text = self.get(name);
        if text.is_empty() {
            return Ok(0);
        }
        text.parse().ok().filter(|n| *n >= 0).ok_or_else(|| invalid(format!("{name} must be a non-negative integer")))
    }
}

fn unescape(s: &str) -> Option<Vec<u8>> {
    let mut out = Vec::with_capacity(s.len());
    let mut bytes = s.bytes();
    while let Some(b) = bytes.next() {
        out.push(match b {
            b'+' => b' ',
            b'%' => (hex(bytes.next()?)? << 4) | hex(bytes.next()?)?,
            _ => b,
        });
    }
    Some(out)
}

fn hex(digit: u8) -> Option<u8> {
    char::from(digit).to_digit(16).and_then(|d| u8::try_from(d).ok())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parameters() {
        let q = Query::parse("&path=a%C3%B1o/b+c%2B%26.txt&n=7&n=8&bad=%zz&cut=%4&x;y=1&empty&since=-1");
        assert_eq!(q.path().ok().as_deref(), Some("año/b c+&.txt"));
        assert_eq!((q.number("n").ok(), q.number("nothing").ok(), q.number("since").ok()), (Some(7), Some(0), None));
        for name in ["bad", "cut", "x;y", "y", "empty", "nothing"] {
            assert_eq!(q.get(name), "", "{name}");
        }
        assert!(Query::parse("path=a%FFb").path().is_err() && Query::parse("folder=a%FFb").folder().is_err());
        assert!(Query::parse("").path().is_err() && Query::parse("").folder().is_ok());
    }
}
