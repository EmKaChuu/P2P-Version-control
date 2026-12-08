//! Windows MAX_PATH workaround: paths of 260 characters or more get the `\\?\` prefix (UNC paths become
//! `\\?\UNC\...`). Already-prefixed and short paths are returned unchanged.

/// Prefix applied to long Windows paths.
const LONG_PREFIX: &str = "\\\\?\\";
const MAX_PATH_LIMIT: usize = 260;

/// `windows` selects Windows semantics so the logic is testable on any platform.
pub fn to_win_long_path_for(path: &str, windows: bool) -> String {
    if path.is_empty() || !windows || path.starts_with(LONG_PREFIX) || path.encode_utf16().count() < MAX_PATH_LIMIT {
        return path.to_string();
    }
    match path.strip_prefix("\\\\") {
        Some(unc) => format!("{LONG_PREFIX}UNC\\{unc}"),
        None => format!("{LONG_PREFIX}{path}"),
    }
}

/// Long-path form for the current platform (a no-op outside Windows).
pub fn to_win_long_path(path: &str) -> String {
    to_win_long_path_for(path, cfg!(windows))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn short_paths_unchanged() {
        assert_eq!(to_win_long_path_for("C:\\a\\b", true), "C:\\a\\b");
        assert_eq!(to_win_long_path_for("", true), "");
    }

    #[test]
    fn long_paths_prefixed() {
        let p = format!("C:\\{}", "a".repeat(260));
        assert_eq!(to_win_long_path_for(&p, true), format!("\\\\?\\{p}"));
        let unc = format!("\\\\srv\\{}", "a".repeat(260));
        assert_eq!(to_win_long_path_for(&unc, true), format!("\\\\?\\UNC\\srv\\{}", "a".repeat(260)));
        let done = format!("\\\\?\\C:\\{}", "a".repeat(300));
        assert_eq!(to_win_long_path_for(&done, true), done);
    }

    #[test]
    fn non_windows_untouched() {
        let p = "/".to_string() + &"a".repeat(300);
        assert_eq!(to_win_long_path_for(&p, false), p);
    }
}