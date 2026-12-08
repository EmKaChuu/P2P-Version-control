//! Finds absolute path references in text: `X:\dir`, `X:/dir`, JSON-escaped `X:\\dir`, `file:///X:/dir`
//! (percent-encoded) and UNC `\\host\share` (also JSON-escaped). Each hit records the style it was written in.
//!
//! A drive path must not be glued to a preceding letter or digit, otherwise `https://` would yield `s:/`.
//! The regex only finds candidate starts (it has no look-behind); the boundary check and the scan to the end
//! of the path are done by hand.

use regex::Regex;
use std::sync::OnceLock;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Separator {
    Backslash,
    Slash,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Escaping {
    None,
    /// Every backslash doubled, as inside a JSON string.
    JsonDoubleBackslash,
    /// `file:///` URL with percent-encoded segments.
    UrlEncoded,
}

/// The quote character directly in front of the path, if any (a quoted path may contain spaces).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Quote {
    None,
    Double,
    Single,
    Backtick,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PathStyle {
    pub separator: Separator,
    pub escaping: Escaping,
    pub quote: Quote,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PathKind {
    /// Drive letter as written.
    Drive(char),
    /// Host name as written; the share is the first segment.
    Unc(String),
}

/// A detected absolute path: `start..end` is the byte range in the scanned text.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathSpan {
    pub start: usize,
    pub end: usize,
    pub kind: PathKind,
    /// Segments verbatim between separators (still percent-encoded for URLs).
    pub raw_segments: Vec<String>,
    /// Decoded segments, used to match roots.
    pub segments: Vec<String>,
    /// The path ends with a separator (a bare `D:\` counts).
    pub trailing_sep: bool,
    pub style: PathStyle,
    /// False for mixed or duplicated separators, `.`/`..` segments or undecodable URLs: such paths are reported
    /// but never rewritten.
    pub regular: bool,
}

impl PathSpan {
    pub fn text<'a>(&self, s: &'a str) -> &'a str {
        &s[self.start..self.end]
    }

    /// `D:\a\b` or `\\host\share\x`, whatever the original style.
    pub fn native_string(&self) -> String {
        let (head, sep) = match &self.kind {
            PathKind::Drive(c) => (format!("{c}:"), "\\"),
            PathKind::Unc(h) => (format!("\\\\{h}"), "\\"),
        };
        let mut out = head;
        for s in &self.segments {
            out.push_str(sep);
            out.push_str(s);
        }
        if self.segments.is_empty() || self.trailing_sep {
            out.push_str(sep);
        }
        out
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SepMode {
    /// One backslash separates; `/` makes the path irregular.
    Back,
    /// Two backslashes separate (JSON); a lone backslash (an escape such as `\"`) ends the path.
    Json,
    /// `/` separates; a backslash is an irregular separator or, in canonical text, an end marker.
    Fwd { backslash_is_sep: bool },
}

pub(crate) struct Scanned {
    pub segments: Vec<String>,
    pub trailing_sep: bool,
    pub end: usize,
    pub regular: bool,
}

fn is_terminator(b: u8, quote: Quote) -> bool {
    if b < 0x20 || b == 0x7f {
        return true;
    }
    match quote {
        Quote::None => matches!(b, b' ' | b'"' | b'\'' | b'`' | b'<' | b'>' | b'|' | b';' | b',' | b')' | b']' | b'}' | b'*' | b'?'),
        Quote::Double => matches!(b, b'"' | b'<' | b'>' | b'|' | b'*' | b'?'),
        Quote::Single => matches!(b, b'\'' | b'<' | b'>' | b'|' | b'*' | b'?'),
        Quote::Backtick => matches!(b, b'`' | b'<' | b'>' | b'|' | b'*' | b'?'),
    }
}

pub(crate) fn quote_before(text: &str, pos: usize) -> Quote {
    match text[..pos].chars().next_back() {
        Some('"') => Quote::Double,
        Some('\'') => Quote::Single,
        Some('`') => Quote::Backtick,
        _ => Quote::None,
    }
}

/// Scans path segments from `start` until a terminator. `after_sep` tells that a separator was already consumed
/// right before `start` (so a path that ends there counts as having a trailing separator).
/// The same function ends spans in original text and in canonical text, which keeps both directions consistent.
pub(crate) fn scan_segments(text: &str, start: usize, quote: Quote, mode: SepMode, after_sep: bool) -> Scanned {
    let b = text.as_bytes();
    let n = b.len();
    let (mut i, mut seg_start) = (start, start);
    let (mut segs, mut regular, mut had_sep): (Vec<String>, bool, bool) = (Vec::new(), true, after_sep);
    while i < n && !is_terminator(b[i], quote) {
        let c = b[i];
        let sep_len = if c == b'/' {
            if !matches!(mode, SepMode::Fwd { .. }) {
                regular = false;
            }
            1
        } else if c == b'\\' {
            let run = b[i..].iter().take_while(|&&x| x == b'\\').count();
            match mode {
                SepMode::Back => {
                    regular &= run == 1;
                    run
                }
                SepMode::Json => {
                    if run == 1 {
                        break;
                    }
                    regular &= run == 2;
                    run
                }
                SepMode::Fwd { backslash_is_sep: true } => {
                    regular = false;
                    run
                }
                SepMode::Fwd { backslash_is_sep: false } => break,
            }
        } else {
            i += 1;
            continue;
        };
        let seg = &text[seg_start..i];
        if seg.is_empty() || seg == "." || seg == ".." {
            regular = false;
        }
        if !seg.is_empty() {
            segs.push(seg.to_string());
        }
        i += sep_len;
        seg_start = i;
        had_sep = true;
    }
    let mut end = i;
    let tail = &text[seg_start..end];
    let mut trailing_sep = false;
    if tail.is_empty() {
        trailing_sep = had_sep;
    } else {
        let mut t = tail;
        if quote == Quote::None {
            // Sentence punctuation after an unquoted path ("see D:\x.") is not part of it.
            let trimmed = t.trim_end_matches(['.', ':']);
            if trimmed.is_empty() {
                regular = false;
            } else {
                end -= t.len() - trimmed.len();
                t = trimmed;
            }
        }
        if t == "." || t == ".." {
            regular = false;
        }
        segs.push(t.to_string());
    }
    Scanned { segments: segs, trailing_sep, end, regular }
}

pub(crate) fn percent_decode(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'%' {
            let hex = s.get(i + 1..i + 3)?;
            out.push(u8::from_str_radix(hex, 16).ok()?);
            i += 3;
        } else {
            out.push(b[i]);
            i += 1;
        }
    }
    String::from_utf8(out).ok()
}

pub(crate) fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for &b in s.as_bytes() {
        if b.is_ascii_alphanumeric() || b"-._~!$&+=:@()".contains(&b) {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

fn start_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(?i:file:///[A-Za-z]:/)|[A-Za-z]:(?:\\\\|[\\/])|(?:\\\\){1,2}[A-Za-z0-9_.$-]").expect("valid regex"))
}

fn is_host_char(b: u8) -> bool {
    b.is_ascii_alphanumeric() || matches!(b, b'_' | b'.' | b'$' | b'-')
}

/// All absolute path references in `text`, in order.
pub fn detect(text: &str) -> Vec<PathSpan> {
    let re = start_re();
    let mut out = Vec::new();
    let mut pos = 0;
    while let Some(m) = re.find_at(text, pos) {
        match parse_at(text, m.start(), m.end()) {
            Some(span) => {
                pos = span.end.max(m.end());
                out.push(span);
            }
            None => pos = m.start() + 1,
        }
    }
    out
}

fn parse_at(text: &str, s: usize, mend: usize) -> Option<PathSpan> {
    let b = text.as_bytes();
    let prev = text[..s].chars().next_back();
    let quote = quote_before(text, s);
    let m = &text[s..mend];
    let (kind, mode, escaping, scan_from) = if b[s] == b'\\' {
        // UNC: 2 backslashes plain, 4 when JSON-escaped.
        if prev.is_some_and(|c| c.is_ascii_alphanumeric() || c == '\\') {
            return None;
        }
        let lead = m.len() - 1;
        let mut he = s + lead;
        while he < b.len() && is_host_char(b[he]) {
            he += 1;
        }
        let (mode, esc, sep_len) = if lead == 4 { (SepMode::Json, Escaping::JsonDoubleBackslash, 2) } else { (SepMode::Back, Escaping::None, 1) };
        let sep = &b[he.min(b.len())..(he + sep_len).min(b.len())];
        if he == s + lead || sep.len() != sep_len || sep.iter().any(|&c| c != b'\\') || b.get(he + sep_len) == Some(&b'\\') {
            return None;
        }
        (PathKind::Unc(text[s + lead..he].to_string()), mode, esc, he + sep_len)
    } else {
        if prev.is_some_and(|c| c.is_ascii_alphanumeric()) {
            return None;
        }
        if m.len() == 11 {
            (PathKind::Drive(b[s + 8] as char), SepMode::Fwd { backslash_is_sep: true }, Escaping::UrlEncoded, mend)
        } else {
            let (mode, esc) = match &m[2..] {
                "\\\\" => (SepMode::Json, Escaping::JsonDoubleBackslash),
                "\\" => (SepMode::Back, Escaping::None),
                _ => (SepMode::Fwd { backslash_is_sep: true }, Escaping::None),
            };
            (PathKind::Drive(b[s] as char), mode, esc, mend)
        }
    };
    let sc = scan_segments(text, scan_from, quote, mode, true);
    let mut regular = sc.regular;
    let segments: Vec<String> = if escaping == Escaping::UrlEncoded {
        sc.segments
            .iter()
            .map(|seg| {
                percent_decode(seg).unwrap_or_else(|| {
                    regular = false;
                    seg.clone()
                })
            })
            .collect()
    } else {
        sc.segments.clone()
    };
    if matches!(kind, PathKind::Unc(_)) && segments.is_empty() {
        return None;
    }
    let separator = if matches!(mode, SepMode::Fwd { .. }) { Separator::Slash } else { Separator::Backslash };
    Some(PathSpan { start: s, end: sc.end, kind, raw_segments: sc.segments, segments, trailing_sep: sc.trailing_sep, style: PathStyle { separator, escaping, quote }, regular })
}
