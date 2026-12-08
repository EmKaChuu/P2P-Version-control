//! Relative paths inside a repository or bundle: `/`-separated safe segments, never absolute, never `..`.
//! Unicode NFC normalization is not applied (no extra crate).

pub const MAX_DEPTH: usize = 64;
const MAX_SEGMENT: usize = 255;
const MAX_REL_CHARS: usize = 4000;

fn is_reserved(s: &str) -> bool {
    let stem = s.split('.').next().unwrap_or("").to_ascii_lowercase();
    let numbered = |p: &str| stem.strip_prefix(p).is_some_and(|n| n.len() == 1 && matches!(n.as_bytes()[0], b'1'..=b'9'));
    matches!(stem.as_str(), "con" | "prn" | "aux" | "nul") || numbered("com") || numbered("lpt")
}

/// One path segment made safe for every file system, or `None` when nothing usable is left.
pub fn sanitize_segment(raw: &str) -> Option<String> {
    let s: String = raw.chars().filter(|&c| !(c < '\u{20}' || ('\u{7f}'..='\u{9f}').contains(&c))).map(|c| if "<>:\"|?*".contains(c) { '_' } else { c }).collect();
    let s = s.trim_end_matches('.').trim_end().trim().to_string();
    if s.is_empty() || s == "." || s == ".." {
        return None;
    }
    let mut s = if is_reserved(&s) { format!("_{s}") } else { s };
    let len = s.chars().count();
    if len > MAX_SEGMENT {
        let keep: String = s.chars().take(MAX_SEGMENT - 10).collect();
        let hex = format!("{len:x}");
        s = format!("{keep}_{}", &hex[hex.len().saturating_sub(8)..]);
    }
    Some(s)
}

/// A relative path made safe: the joined path and its segments, or `None` when it is unusable.
pub fn sanitize_rel_path(raw: &str) -> Option<(String, Vec<String>)> {
    if raw.trim().is_empty() {
        return None;
    }
    let mut p = raw.replace('\\', "/");
    while let Some(rest) = p.strip_prefix("./") {
        p = rest.trim_start_matches('/').to_string();
    }
    let b = p.as_bytes();
    if p.starts_with('/') || (b.len() >= 2 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b.len() == 2 || b[2] == b'/')) || p.contains('\0') {
        return None;
    }
    let parts: Vec<&str> = p.split('/').filter(|x| !x.is_empty()).collect();
    if parts.is_empty() || parts.len() > MAX_DEPTH {
        return None;
    }
    let mut segments = Vec::with_capacity(parts.len());
    for part in parts {
        if part == "." || part == ".." {
            return None;
        }
        segments.push(sanitize_segment(part)?);
    }
    let rel = segments.join("/");
    (rel.chars().count() <= MAX_REL_CHARS).then_some((rel, segments))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn relative_paths() {
        assert_eq!(sanitize_rel_path("./a\\b/c.txt").unwrap().0, "a/b/c.txt");
        assert_eq!(sanitize_rel_path("con/x?.txt.").unwrap().0, "_con/x_.txt");
        for bad in ["", "/etc/passwd", "C:/x", "C:", "a/../b", "..", "a/\u{0}"] {
            assert!(sanitize_rel_path(bad).is_none(), "{bad:?}");
        }
    }

    #[test]
    fn long_segment_truncated() {
        let s = sanitize_segment(&"x".repeat(400)).unwrap();
        assert_eq!(s.chars().count(), 255 - 10 + 1 + 3);
    }
}