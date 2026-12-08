//! Relative paths inside a repository or bundle: `/`-separated safe segments, never absolute, never `..`.
//! Unicode NFC normalization is not applied (no extra crate).

use crate::windows_names::is_windows_device_name;

pub const MAX_DEPTH: usize = 64;
/// Name of the repository metadata folder; it is never a valid segment of a synced path.
pub const METADATA_DIR: &str = ".p2pvc";
const MAX_SEGMENT: usize = 255;
const MAX_REL_CHARS: usize = 4000;

/// Whether a segment names the metadata folder, ignoring case and trailing dots and spaces (`.P2PVC. `).
fn is_metadata_dir(segment: &str) -> bool {
    segment.trim_end_matches(|c: char| c == '.' || c == ' ').eq_ignore_ascii_case(METADATA_DIR)
}

/// Whether a segment looks like a Windows 8.3 short name (`~` followed by a digit, e.g. `PROGRA~2.TXT`).
fn is_short_name(segment: &str) -> bool {
    segment.as_bytes().windows(2).any(|w| w[0] == b'~' && w[1].is_ascii_digit())
}

fn is_rejected_segment(segment: &str) -> bool {
    is_metadata_dir(segment) || is_short_name(segment)
}

/// One path segment made safe for every file system, or `None` when nothing usable is left.
pub fn sanitize_segment(raw: &str) -> Option<String> {
    let s: String = raw.chars().filter(|&c| !(c < '\u{20}' || ('\u{7f}'..='\u{9f}').contains(&c))).map(|c| if "<>:\"|?*".contains(c) { '_' } else { c }).collect();
    let s = s.trim_end_matches('.').trim_end().trim().to_string();
    if s.is_empty() || s == "." || s == ".." {
        return None;
    }
    let mut s = if is_windows_device_name(&s) { format!("_{s}") } else { s };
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
        if part == "." || part == ".." || is_rejected_segment(part) {
            return None;
        }
        let segment = sanitize_segment(part)?;
        if is_rejected_segment(&segment) {
            return None;
        }
        segments.push(segment);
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

    #[test]
    fn metadata_dir_rejected_in_any_case_and_padding() {
        assert_eq!(METADATA_DIR, ".p2pvc");
        for bad in [".p2pvc", ".P2PVC", ".p2pvc. ", ".p2pvc ", ".P2pVc..", "docs/.P2PVC/x", "a/.p2pvc. /b", "./.p2pvc/x"] {
            assert!(sanitize_rel_path(bad).is_none(), "{bad:?}");
        }
        assert!(sanitize_rel_path(".p2pvc.bak/x").is_some());
        assert!(sanitize_rel_path("docs/p2pvc/x").is_some());
    }

    #[test]
    fn short_names_rejected() {
        for bad in ["P2PVC~1/x", "PROGRA~2.TXT", "a/b~12", "dir~0/file"] {
            assert!(sanitize_rel_path(bad).is_none(), "{bad:?}");
        }
        assert_eq!(sanitize_rel_path("notes~draft.txt").unwrap().0, "notes~draft.txt");
    }

    #[test]
    fn device_names_sanitized_with_shared_check() {
        assert_eq!(sanitize_rel_path("COM¹.txt").unwrap().0, "_COM¹.txt");
        assert_eq!(sanitize_rel_path("docs/LPT³.log").unwrap().0, "docs/_LPT³.log");
        assert_eq!(sanitize_rel_path("conin$").unwrap().0, "_conin$");
        assert_eq!(sanitize_rel_path("console.txt").unwrap().0, "console.txt");
    }
}
