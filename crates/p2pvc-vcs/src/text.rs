const SAMPLE: usize = 8192;

/// Heuristic text detection on the first 8 KiB: no NUL byte and valid UTF-8
/// (a multi-byte character cut off at the end of the sample is tolerated).
pub fn is_text(data: &[u8]) -> bool {
    let sample = &data[..data.len().min(SAMPLE)];
    if sample.contains(&0) {
        return false;
    }
    match std::str::from_utf8(sample) {
        Ok(_) => true,
        Err(e) => e.error_len().is_none() && data.len() > SAMPLE,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_text_and_binary() {
        assert!(is_text(b""));
        assert!(is_text("zażółć gęślą jaźń".as_bytes()));
        assert!(!is_text(b"abc\0def"));
        assert!(!is_text(&[0xff, 0xfe, 0xfd]));
        // a character split by the 8 KiB cut is still text
        let mut long = vec![b'a'; SAMPLE - 1];
        long.extend("ł".as_bytes());
        long.extend(vec![b'b'; 100]);
        assert!(is_text(&long));
        // but a truncated character at the true end of a short buffer is not
        assert!(!is_text(&"ł".as_bytes()[..1]));
    }
}
