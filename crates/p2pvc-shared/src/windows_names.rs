//! Windows reserved device names, shared by every path check in this crate.

/// `true` when `segment` names a Windows device (CON, NUL, COM1, LPT³, ...).
///
/// Trailing dots and spaces are ignored, the stem before the first `.` is used, and the comparison is
/// ASCII case-insensitive. `COM` and `LPT` also match when followed by 1-9 or a superscript ¹ ² ³.
pub fn is_windows_device_name(segment: &str) -> bool {
    let trimmed = segment.trim_end_matches(|c: char| c == '.' || c == ' ');
    let stem = trimmed.split('.').next().unwrap_or("").trim_end_matches(' ').to_ascii_lowercase();
    if matches!(stem.as_str(), "con" | "prn" | "aux" | "nul" | "conin$" | "conout$" | "clock$") {
        return true;
    }
    ["com", "lpt"].iter().any(|prefix| {
        stem.strip_prefix(prefix).is_some_and(|n| matches!(n, "1" | "2" | "3" | "4" | "5" | "6" | "7" | "8" | "9" | "¹" | "²" | "³"))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_names_are_detected() {
        for name in ["CON", "con.txt", "Nul ", "PRN.", "aux.tar.gz", "conin$", "CONOUT$.txt", "clock$", "com1", "COM9.log", "LPT¹", "com²", "lpt³.txt", "COM4 "] {
            assert!(is_windows_device_name(name), "{name:?}");
        }
    }

    #[test]
    fn ordinary_names_are_not_devices() {
        for name in ["console", "com0", "com10", "lpt", "com", "conx", "co n", "CON1", "nul_file", "readme.con"] {
            assert!(!is_windows_device_name(name), "{name:?}");
        }
    }
}
