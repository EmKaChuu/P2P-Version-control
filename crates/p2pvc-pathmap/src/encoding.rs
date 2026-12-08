//! Text decoding for path rewriting. Every decode/encode pair is lossless.

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Encoding {
    Utf8,
    /// UTF-16 with a byte-order mark.
    Utf16Le,
    Utf16Be,
    /// Legacy 8-bit text (invalid UTF-8, no control bytes): one byte per char; only ASCII paths are matched.
    Latin1,
}

fn from_utf16(data: &[u8], big_endian: bool) -> Option<String> {
    let body = &data[2..];
    if body.len() % 2 != 0 {
        return None;
    }
    let units: Vec<u16> = body.chunks_exact(2).map(|c| if big_endian { u16::from_be_bytes([c[0], c[1]]) } else { u16::from_le_bytes([c[0], c[1]]) }).collect();
    String::from_utf16(&units).ok()
}

/// `None` for binary data.
pub(crate) fn decode(data: &[u8]) -> Option<(Encoding, String)> {
    if data.starts_with(&[0xFF, 0xFE]) {
        return from_utf16(data, false).map(|s| (Encoding::Utf16Le, s));
    }
    if data.starts_with(&[0xFE, 0xFF]) {
        return from_utf16(data, true).map(|s| (Encoding::Utf16Be, s));
    }
    if data.contains(&0) {
        return None;
    }
    if let Ok(s) = String::from_utf8(data.to_vec()) {
        return Some((Encoding::Utf8, s));
    }
    let texty = data.iter().all(|&b| (b >= 0x20 && b != 0x7f) || matches!(b, b'\t' | b'\n' | b'\r' | 0x0c));
    texty.then(|| (Encoding::Latin1, data.iter().map(|&b| b as char).collect()))
}

/// `None` when the text cannot be represented in the encoding (a non-Latin-1 character in a Latin-1 file).
pub(crate) fn encode(enc: Encoding, s: &str) -> Option<Vec<u8>> {
    match enc {
        Encoding::Utf8 => Some(s.as_bytes().to_vec()),
        Encoding::Utf16Le => Some(std::iter::once(0xFEFF_u16).chain(s.encode_utf16()).flat_map(u16::to_le_bytes).collect()),
        Encoding::Utf16Be => Some(std::iter::once(0xFEFF_u16).chain(s.encode_utf16()).flat_map(u16::to_be_bytes).collect()),
        Encoding::Latin1 => s.chars().map(|c| u8::try_from(c as u32).ok()).collect(),
    }
}
