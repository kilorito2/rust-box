/// The client's internal folder; it is never synced.
pub const META_DIR: &str = ".rustbox";

const MAX_PATH_BYTES: usize = 4096;
/// NTFS limit, in UTF-16 units.
const MAX_SEGMENT_UNITS: usize = 255;

/// Every path rejection.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
#[error("invalid path {path:?}: {why}")]
pub struct BadPath {
    pub path: String,
    pub why: &'static str,
}

/// Only accepts relative paths using "/" that can be created on Windows without
/// leaving the synced folder. Both ends use it: neither one trusts the other.
pub fn validate_path(p: &str) -> Result<(), BadPath> {
    let bad = |why| Err(BadPath { path: p.to_owned(), why });
    if p.is_empty() || p.len() > MAX_PATH_BYTES {
        return bad("length not allowed");
    }
    for (i, seg) in p.split('/').enumerate() {
        if matches!(seg, "" | "." | "..") {
            return bad("empty or relative segment");
        }
        if seg.ends_with(['.', ' ']) {
            return bad("ends with a dot or a space");
        }
        if seg.contains(|c: char| c < ' ' || r#"<>:"\|?*"#.contains(c)) {
            return bad("character not allowed");
        }
        if seg.encode_utf16().count() > MAX_SEGMENT_UNITS {
            return bad("name too long");
        }
        if reserved(seg) {
            return bad("name reserved by Windows");
        }
        if i == 0 && key(seg) == META_DIR {
            return bad("internal folder");
        }
    }
    Ok(())
}

/// Windows reserves these names even with an extension.
fn reserved(seg: &str) -> bool {
    let stem = seg.split('.').next().unwrap_or(seg).trim_end_matches(' ').to_ascii_lowercase();
    if matches!(stem.as_str(), "con" | "prn" | "aux" | "nul" | "conin$" | "conout$") {
        return true;
    }
    let digit = stem.strip_prefix("com").or_else(|| stem.strip_prefix("lpt"));
    let mut rest = digit.unwrap_or("").chars();
    matches!((rest.next(), rest.next()), (Some('0'..='9' | '¹' | '²' | '³'), None))
}

/// Identifies a path ignoring case, like Windows does: letter by letter, without the
/// exceptions of `str::to_lowercase` (a final "Σ" is still the same letter).
pub fn key(p: &str) -> String {
    p.chars().map(|c| c.to_lowercase().next().unwrap_or(c)).collect()
}

/// Limits device names to characters that are safe in a file name: up to 40, starting
/// with a letter or a number and not ending in a dot or a space.
pub fn valid_client_name(s: &str) -> bool {
    let chars: Vec<char> = s.chars().collect();
    let (Some(first), Some(last)) = (chars.first(), chars.last()) else { return false };
    chars.len() <= 40
        && first.is_alphanumeric()
        && (last.is_alphanumeric() || matches!(last, '_' | '-'))
        && chars.iter().all(|c| c.is_alphanumeric() || matches!(c, ' ' | '.' | '_' | '-'))
}

/// Tells whether `s` is a SHA-256 in lowercase hexadecimal.
pub fn valid_sha256(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'))
}

/// Phones allow names that Windows doesn't, and none of them should be a reason to lose
/// a photo.
pub fn tidy(name: &str) -> String {
    let name = name.rsplit(['/', '\\']).next().unwrap_or_default();
    let clean: String = name.chars().map(|c| if c.is_control() || "<>:\"|?*".contains(c) { '_' } else { c }).collect();
    let clean = clean.trim().trim_end_matches(['.', ' ']);
    if validate_path(clean).is_ok() {
        return clean.to_owned();
    }
    let other = format!("file_{clean}");
    if !clean.is_empty() && validate_path(&other).is_ok() { other } else { "file".into() }
}

/// `photo.jpg` → `photo (2).jpg`.
pub fn numbered(path: &str, n: usize) -> String {
    let start = path.rfind('/').map_or(0, |i| i + 1);
    match path[start..].rfind('.').filter(|dot| *dot > 0) {
        Some(dot) => format!("{} ({n}){}", &path[..start + dot], &path[start + dot..]),
        None => format!("{path} ({n})"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths() {
        let long = "ñ".repeat(255);
        for p in ["a.txt", "docs/año 2026/final report.pdf", ".env", "..a", "console.txt", "x/.rustbox", "com", "com10", "a/lpt0x", &long] {
            assert_eq!(validate_path(p), Ok(()), "should have accepted {p:?}");
        }
        let (longer, deep) = ("ñ".repeat(256), "a/".repeat(3000) + "a");
        let bad = [
            "",
            "/a",
            "a/",
            "a//b",
            "..",
            "../a",
            "a/../../b",
            "./a",
            r"a\b",
            r"..\a",
            "C:/x",
            "c:x",
            "a.txt:hidden",
            "nul",
            "NUL.txt",
            "a/com1.log",
            "nul .txt",
            "COM¹",
            "conin$",
            "a.",
            "a ",
            "a/b./c",
            "x\0y",
            "a\nb",
            ".rustbox/x",
            ".RUSTBOX/state.db",
            "a?b",
            r"\\srv\c",
            &longer,
            &deep,
        ];
        for p in bad {
            assert!(validate_path(p).is_err(), "should have rejected {p:?}");
        }
    }

    #[test]
    fn keys() {
        assert_eq!(key("Año/ÑANDÚ.TXT"), "año/ñandú.txt");
        assert_eq!(key("ΟΔΟΣ"), key("οδοσ"));
        assert_eq!(key("İ"), "i");
    }

    #[test]
    fn client_names() {
        for s in ["pc1", "a", "Home-PC_2", "José laptop"] {
            assert!(valid_client_name(s), "should have accepted {s:?}");
        }
        for s in ["", "../x", "a/b", " a", "a.", "a ", &"a".repeat(41)] {
            assert!(!valid_client_name(s), "should have rejected {s:?}");
        }
    }

    #[test]
    fn names_from_a_phone() {
        for (name, want) in [
            ("IMG_1.HEIC", "IMG_1.HEIC"),
            ("a: b?.jpg", "a_ b_.jpg"),
            ("../../x.txt", "x.txt"),
            ("C:\\y\\x.txt", "x.txt"),
            ("", "file"),
            ("..", "file"),
            ("CON", "file_CON"),
            ("dots. ", "dots"),
            ("a\0b", "a_b"),
        ] {
            assert_eq!(tidy(name), want, "{name:?}");
        }
    }

    #[test]
    fn free_names() {
        for (path, want) in [("a.b/photo.jpg", "a.b/photo (2).jpg"), ("a.b/photo", "a.b/photo (2)"), (".hidden", ".hidden (2)"), ("x.tar.gz", "x.tar (2).gz")] {
            assert_eq!(numbered(path, 2), want);
        }
    }
}
