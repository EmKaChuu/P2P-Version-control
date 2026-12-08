//! Paths that come back from the UI: the UI may only name files and folders the app itself handed out or knows,
//! never an arbitrary path.
//!
//! [`normalize_local_path`] accepts only a plain absolute path on a local disk: no UNC or device paths (`\\host`,
//! `\\?\`, `\\.\`), no device names (CON, NUL, COM1...), no NTFS streams, no `..`, no control characters.
//! [`PathRegistry`] holds the known files and folders (most recently used kept), compared case-insensitively on
//! Windows and on whole path segments.

use serde_json::{json, Value};

use crate::windows_names::is_windows_device_name;

const MAX_PATH_CHARS: usize = 32767;
const MAX_FILES: usize = 5000;
const MAX_DIRS: usize = 500;

/// A checked path and its comparison key (ASCII-only lowercase on Windows, so non-ASCII characters must match exactly).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LocalPath {
    pub path: String,
    pub key: String,
}

/// `normalizeLocalPath` for Windows (`windows`) or POSIX paths.
pub fn normalize_local_path(input: &str, windows: bool) -> Option<LocalPath> {
    if input.is_empty() || input.encode_utf16().count() > MAX_PATH_CHARS || input.chars().any(|c| (c as u32) < 0x20 || c == '\u{7f}') {
        return None;
    }
    if windows {
        let bytes = input.as_bytes();
        let drive = bytes.len() >= 3 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' && matches!(bytes[2], b'\\' | b'/');
        if input.starts_with("\\\\") || input.starts_with("//") || input.starts_with("\\/") || input.starts_with("/\\") || !drive {
            return None;
        }
        let rest = &input[2..];
        if rest.contains(':') || rest.chars().any(|c| "<>\"|?*".contains(c)) {
            return None;
        }
        let mut parts = Vec::new();
        for segment in rest.split(['\\', '/']).filter(|s| !s.is_empty()) {
            if segment == ".." || segment.ends_with('.') && segment != "." || segment.ends_with(' ') || is_windows_device_name(segment) {
                return None;
            }
            if segment != "." {
                parts.push(segment);
            }
        }
        let path = format!("{}:\\{}", input[..1].to_ascii_uppercase(), parts.join("\\"));
        let key = path.to_ascii_lowercase();
        Some(LocalPath { path, key })
    } else {
        if !input.starts_with('/') || input.starts_with("//") {
            return None;
        }
        let parts: Vec<&str> = input.split('/').filter(|s| !s.is_empty() && *s != ".").collect();
        if parts.contains(&"..") {
            return None;
        }
        let path = format!("/{}", parts.join("/"));
        Some(LocalPath { key: path.clone(), path })
    }
}

/// Whether `target` is `root` or lies under it (a whole segment, not a sibling sharing a prefix).
pub fn is_under_key(root: &str, target: &str, windows: bool) -> bool {
    if root.is_empty() || target.is_empty() {
        return false;
    }
    let sep = if windows { '\\' } else { '/' };
    target == root || target.strip_prefix(root).is_some_and(|rest| root.ends_with(sep) || rest.starts_with(sep))
}

/// The stored root path followed by the part of `target` below `root_key`.
/// Keys differ from paths only by ASCII lowercasing, so byte offsets into the target path are valid.
fn rebuild(stored_root: &str, root_key: &str, target: &LocalPath) -> String {
    format!("{stored_root}{}", &target.path[root_key.len()..])
}

#[derive(Debug, Default)]
pub struct PathRegistry {
    windows: bool,
    /// (key, path), oldest first.
    files: Vec<(String, String)>,
    dirs: Vec<(String, String)>,
}

impl PathRegistry {
    pub fn new(windows: bool) -> Self {
        Self { windows, ..Default::default() }
    }

    fn put(list: &mut Vec<(String, String)>, max: usize, path: LocalPath) -> bool {
        let had = list.iter().position(|(k, _)| *k == path.key).map(|i| list.remove(i)).is_some();
        list.push((path.key, path.path));
        if list.len() > max {
            list.drain(..list.len() - max);
        }
        !had
    }

    /// `true` when the entry is new (worth saving).
    pub fn add_file(&mut self, input: &str) -> bool {
        normalize_local_path(input, self.windows).is_some_and(|p| Self::put(&mut self.files, MAX_FILES, p))
    }

    pub fn add_dir(&mut self, input: &str) -> bool {
        normalize_local_path(input, self.windows).is_some_and(|p| Self::put(&mut self.dirs, MAX_DIRS, p))
    }

    /// The path when it is a known file, under a known folder or under one of `roots`.
    /// The returned path is rebuilt from the stored path (its casing), never from the caller's input.
    pub fn check(&self, input: &str, roots: &[String]) -> Option<String> {
        let n = normalize_local_path(input, self.windows)?;
        if let Some((_, stored)) = self.files.iter().find(|(k, _)| *k == n.key) {
            return Some(stored.clone());
        }
        if let Some((key, stored)) = self.dirs.iter().find(|(k, _)| is_under_key(k, &n.key, self.windows)) {
            return Some(rebuild(stored, key, &n));
        }
        roots
            .iter()
            .filter_map(|r| normalize_local_path(r, self.windows))
            .find(|r| is_under_key(&r.key, &n.key, self.windows))
            .map(|r| rebuild(&r.path, &r.key, &n))
    }

    pub fn to_json(&self) -> Value {
        let paths = |list: &[(String, String)]| list.iter().map(|(_, p)| p.clone()).collect::<Vec<_>>();
        json!({ "v": 1, "files": paths(&self.files), "dirs": paths(&self.dirs) })
    }

    pub fn load(&mut self, data: &Value) {
        if data["v"] != 1 {
            return;
        }
        for p in data["files"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            self.add_file(p);
        }
        for p in data["dirs"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            self.add_dir(p);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_paths() {
        assert_eq!(normalize_local_path("c:/Users/a//b\\", true).unwrap().path, "C:\\Users\\a\\b");
        assert_eq!(normalize_local_path("C:\\", true).unwrap().path, "C:\\");
        for bad in ["\\\\host\\share\\x", "\\\\?\\C:\\x", "//host/x", "C:x", "relative\\x", "C:\\a\\..\\b", "C:\\a:stream", "C:\\con.txt", "C:\\a\\COM1", "C:\\a.", "C:\\a ", "C:\\a?b", "C:\\a\u{1}"] {
            assert!(normalize_local_path(bad, true).is_none(), "{bad}");
        }
    }

    #[test]
    fn posix_paths() {
        assert_eq!(normalize_local_path("/home//u/./x/", false).unwrap().path, "/home/u/x");
        for bad in ["//x", "x", "/a/../b", ""] {
            assert!(normalize_local_path(bad, false).is_none(), "{bad}");
        }
    }

    #[test]
    fn registry() {
        let mut reg = PathRegistry::new(true);
        assert!(reg.add_file("C:\\Users\\a\\pic.png"));
        assert!(!reg.add_file("c:\\users\\A\\PIC.png"));
        reg.add_dir("D:\\Recv\\Folder");
        let roots = vec!["E:\\Downloads\\P2PVC".to_string()];
        assert!(reg.check("C:\\USERS\\a\\pic.png", &roots).is_some());
        assert!(reg.check("D:\\Recv\\Folder\\sub\\x.txt", &roots).is_some());
        assert!(reg.check("D:\\Recv\\Folder2\\x.txt", &roots).is_none());
        assert!(reg.check("E:\\Downloads\\P2PVC\\x.bin", &roots).is_some());
        assert!(reg.check("E:\\Downloads\\x.bin", &roots).is_none());
        assert!(reg.check("C:\\Users\\a\\other.png", &roots).is_none());
        let mut again = PathRegistry::new(true);
        again.load(&reg.to_json());
        assert!(again.check("C:\\Users\\a\\pic.png", &[]).is_some());
    }

    #[test]
    fn check_returns_stored_casing() {
        let mut reg = PathRegistry::new(true);
        reg.add_dir("C:\\kelvin");
        assert_eq!(reg.check("C:\\KELVIN\\a.txt", &[]).as_deref(), Some("C:\\kelvin\\a.txt"));
        assert_eq!(reg.check("c:\\Kelvin", &[]).as_deref(), Some("C:\\kelvin"));
        reg.add_file("D:\\Docs\\Report.PDF");
        assert_eq!(reg.check("d:\\docs\\report.pdf", &[]).as_deref(), Some("D:\\Docs\\Report.PDF"));
        let roots = vec!["E:\\Downloads\\P2PVC".to_string()];
        assert_eq!(reg.check("e:\\downloads\\p2pvc\\X.bin", &roots).as_deref(), Some("E:\\Downloads\\P2PVC\\X.bin"));
    }

    #[test]
    fn non_ascii_case_folding_does_not_match() {
        let mut reg = PathRegistry::new(true);
        reg.add_dir("C:\\kelvin");
        // U+212A KELVIN SIGN lowercases to ASCII 'k' under Unicode rules, but not under NTFS-style ASCII folding.
        assert!(reg.check("C:\\\u{212A}elvin\\x.bin", &[]).is_none());
        assert!(reg.check("C:\\\u{212A}elvin", &[]).is_none());
        assert!(reg.check("C:\\Kelvin\\x.bin", &[]).is_some());
    }

    #[test]
    fn device_names_use_shared_check() {
        assert!(normalize_local_path("C:\\a\\LPT³.log", true).is_none());
        assert!(normalize_local_path("C:\\a\\conin$", true).is_none());
        assert!(normalize_local_path("C:\\a\\console.txt", true).is_some());
    }
}
