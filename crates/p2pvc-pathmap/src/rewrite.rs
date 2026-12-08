//! Canonicalization (commit) and expansion (checkout) of path references in text.
//!
//! Canonical form of a path inside a root: `{TOKEN}/rel/path` — or `{TOKEN|flags}/rel/path` when the original was
//! not written with plain `/` separators. The flags carry everything needed to restore the original style, so the
//! canonical text is self-describing and no side table is stored:
//!
//! | flag | meaning                                                     |
//! |------|-------------------------------------------------------------|
//! | `b`  | single backslash separators (`D:\a\b`)                       |
//! | `j`  | JSON-escaped backslashes (`D:\\a\\b`)                        |
//! | `u`  | `file:///` URL, percent-encoded segments                     |
//! | `l`  | lower-case drive letter (`d:/a`)                             |
//! | `e`  | the path is exactly the root, without a trailing separator   |
//! | `m`  | verbatim remainder: everything after the root is copied as written (mixed separators) |
//! | `c`  | the root was written in another case; the original root text follows the flags        |
//!
//! The relative part is copied verbatim (segments only; separators become `/`). A path is rewritten only when
//! rendering it back with the same roots reproduces the original bytes exactly; otherwise it is skipped and
//! reported. Text that already looks like a token (`{ASSETS}/x`) is escaped by one extra `{` and unescaped on
//! expansion, so `expand(canonicalize(text)) == text` for any text.
//!
//! Mixed separators (`D:\root\mariadb/lib/plugin`): only the style of the root prefix matters. When the
//! remainder after the root is irregular, flag `m` is set and the remainder is stored verbatim right after the
//! `}/` marker (the marker `/` is not a separator there), e.g. `{ROOT|bm}/\mariadb/lib/plugin`. Remainders with
//! `.` or `..` segments are never rewritten or expanded.
//!
//! Case below the drive letter (`d:\RedM-Server\x` for the root `D:\redm-server`): Windows paths are
//! case-insensitive, so the root matches ASCII-case-insensitively at a directory boundary. When the root text
//! as written differs from the device's root, flag `c` is set and the original root text is stored inline,
//! percent-encoded: `{ROOT|c:d:%5CRedM-Server}/x`. On expansion the recorded text is used only when it equals
//! the local root ignoring case (the same device, or a device with the same root), which keeps the round trip
//! byte-exact; any other device gets its own root exactly as configured.
//!
//! Expansion is defensive because canonical text may come from a peer: a token is expanded only when its
//! remainder is regular and canonicalizing the expanded path rebuilds exactly the same token (so
//! `{ASSETS}/../../Users/x` stays literal), and the output size and token count per file are capped.

use crate::detect::{detect, percent_decode, percent_encode, quote_before, scan_segments, Escaping, PathKind, PathSpan, Quote, SepMode, Separator};
use crate::mapper::MAX_MAPPED_SIZE;
use crate::roots::{RootMap, RootPath, RootPrefix};
use regex::Regex;
use std::sync::OnceLock;

fn token_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(\{+)([A-Z][A-Z0-9_]{0,31})(?:\|([a-z]+)(?::([A-Za-z0-9%._~!$&+=:@()-]+))?)?\}/").expect("valid regex"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SepKind {
    Slash,
    Back,
    Json,
    Url,
}

/// Output of [`expand_str`] is abandoned (text kept canonical) beyond these limits.
const MAX_EXPANDED_SIZE: usize = 2 * MAX_MAPPED_SIZE;
const MAX_TOKENS: usize = 100_000;

#[derive(Clone)]
struct Flags {
    sep: SepKind,
    lower: bool,
    exact: bool,
    verbatim: bool,
    /// The root text as originally written (flag `c`).
    orig_root: Option<String>,
}

fn parse_flags(s: Option<&str>, payload: Option<&str>) -> Option<Flags> {
    let mut f = Flags { sep: SepKind::Slash, lower: false, exact: false, verbatim: false, orig_root: None };
    let (mut sep_set, mut l, mut e, mut m, mut c) = (false, false, false, false, false);
    for ch in s.unwrap_or("").chars() {
        match ch {
            'b' | 'j' | 'u' if !sep_set => {
                sep_set = true;
                f.sep = match ch {
                    'b' => SepKind::Back,
                    'j' => SepKind::Json,
                    _ => SepKind::Url,
                };
            }
            'l' if !l => {
                l = true;
                f.lower = true;
            }
            'e' if !e => {
                e = true;
                f.exact = true;
            }
            'm' if !m => {
                m = true;
                f.verbatim = true;
            }
            'c' if !c => c = true,
            _ => return None,
        }
    }
    if c != payload.is_some() || (f.verbatim && f.exact) {
        return None;
    }
    if let Some(p) = payload {
        f.orig_root = Some(percent_decode(p)?);
    }
    Some(f)
}

fn flag_string(f: &Flags) -> String {
    let mut s = String::new();
    match f.sep {
        SepKind::Slash => {}
        SepKind::Back => s.push('b'),
        SepKind::Json => s.push('j'),
        SepKind::Url => s.push('u'),
    }
    if f.lower {
        s.push('l');
    }
    if f.exact {
        s.push('e');
    }
    if f.verbatim {
        s.push('m');
    }
    if f.orig_root.is_some() {
        s.push('c');
    }
    s
}

/// `{TOKEN}/` or `{TOKEN|flags[:root]}/`.
fn header(token: &str, f: &Flags) -> String {
    let fs = flag_string(f);
    match (&f.orig_root, fs.is_empty()) {
        (_, true) => format!("{{{token}}}/"),
        (None, false) => format!("{{{token}|{fs}}}/"),
        (Some(o), false) => format!("{{{token}|{fs}:{}}}/", percent_encode(o)),
    }
}

/// The local text for `rel` below `root`, in the style described by `f`. A recorded original root text (flag `c`)
/// replaces the configured root only when it equals it ignoring ASCII case.
fn render(root: &RootPath, f: &Flags, rel: &[String], trailing: bool) -> String {
    let out = render_plain(root, f, rel, trailing);
    match &f.orig_root {
        Some(o) if root.prefix != RootPrefix::Posix => {
            let rl = render_plain(root, f, &[], false).len();
            match (out.get(..rl), out.get(rl..)) {
                (Some(head), Some(tail)) if o.len() == rl && head.eq_ignore_ascii_case(o) => format!("{o}{tail}"),
                _ => out,
            }
        }
        _ => out,
    }
}

fn render_plain(root: &RootPath, f: &Flags, rel: &[String], trailing: bool) -> String {
    let posix = root.prefix == RootPrefix::Posix;
    let sep = if posix {
        "/"
    } else {
        match f.sep {
            SepKind::Slash | SepKind::Url => "/",
            SepKind::Back => "\\",
            SepKind::Json => "\\\\",
        }
    };
    let enc = |s: &str| if f.sep == SepKind::Url { percent_encode(s) } else { s.to_string() };
    let mut out = match &root.prefix {
        RootPrefix::Drive(c) => {
            let c = if f.lower { c.to_ascii_lowercase() } else { *c };
            if f.sep == SepKind::Url {
                format!("file:///{c}:")
            } else {
                format!("{c}:")
            }
        }
        RootPrefix::Unc(h) => match f.sep {
            SepKind::Slash => format!("//{h}"),
            SepKind::Back => format!("\\\\{h}"),
            SepKind::Json => format!("\\\\\\\\{h}"),
            SepKind::Url => format!("file://{h}"),
        },
        RootPrefix::Posix => {
            if f.sep == SepKind::Url {
                "file://".to_string()
            } else {
                String::new()
            }
        }
    };
    for s in &root.segments {
        out.push_str(sep);
        out.push_str(&enc(s));
    }
    for s in rel {
        out.push_str(sep);
        out.push_str(s);
    }
    if trailing {
        out.push_str(sep);
    }
    if out.is_empty() {
        out.push('/');
    }
    out
}

fn flags_of(span: &PathSpan, rel_empty: bool) -> Flags {
    let sep = match (span.style.escaping, span.style.separator) {
        (Escaping::JsonDoubleBackslash, _) => SepKind::Json,
        (Escaping::UrlEncoded, _) => SepKind::Url,
        (Escaping::None, Separator::Backslash) => SepKind::Back,
        (Escaping::None, Separator::Slash) => SepKind::Slash,
    };
    let lower = matches!(span.kind, PathKind::Drive(c) if c.is_ascii_lowercase());
    Flags { sep, lower, exact: rel_empty && !span.trailing_sep, verbatim: false, orig_root: None }
}

/// A path that was replaced by a token.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rewrite {
    pub token: String,
    pub original: String,
    pub canonical: String,
}

/// A path inside a root that could not be rewritten safely.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Skipped {
    pub original: String,
    pub reason: &'static str,
}

#[derive(Clone, Debug, Default)]
pub struct Canonicalized {
    pub text: String,
    pub rewrites: Vec<Rewrite>,
    pub skipped: Vec<Skipped>,
}

#[derive(Clone, Debug, Default)]
pub struct Expanded {
    pub text: String,
    pub expanded: usize,
    /// Tokens that were left as they are (no local path on this device).
    pub unresolved: Vec<String>,
}

fn parse_caps(caps: &regex::Captures<'_>) -> Option<Flags> {
    parse_flags(caps.get(3).map(|m| m.as_str()), caps.get(4).map(|m| m.as_str()))
}

/// Whether `expand_str` would act on this token match (and so literal occurrences must be escaped).
fn would_expand(caps: &regex::Captures<'_>, roots: &RootMap) -> bool {
    caps[1].len() >= 2 || (roots.get(&caps[2]).is_some() && parse_caps(caps).is_some())
}

/// A detected path in canonical form: style flags plus the text after the `}/` marker.
struct Canon {
    flags: Flags,
    body: String,
}

fn has_dot_segment(s: &str) -> bool {
    s.split(['\\', '/']).any(|p| p == "." || p == "..")
}

/// If `original` equals `full` except for ASCII case inside the root text, returns the root text as written.
fn root_case_variant(root: &RootPath, f: &Flags, full: &str, original: &str) -> Option<String> {
    let rl = render_plain(root, f, &[], false).len();
    let (head, tail) = (original.get(..rl)?, original.get(rl..)?);
    (full.len() == original.len() && full.get(rl..) == Some(tail) && full.get(..rl)?.eq_ignore_ascii_case(head)).then(|| head.to_string())
}

/// Remainder-verbatim form for a plain path with mixed or duplicated separators below the root: only the style
/// of the root prefix has to be regular.
fn verbatim_span(sp: &PathSpan, root: &RootPath, original: &str) -> Result<Canon, &'static str> {
    const BAD: &str = "irregular separators";
    if sp.style.escaping != Escaping::None {
        return Err(BAD);
    }
    let prefix_len = match &sp.kind {
        PathKind::Drive(_) => 2,
        PathKind::Unc(h) => 2 + h.len(),
    };
    let b = original.as_bytes();
    let is_sep = |c: u8| c == b'\\' || c == b'/';
    let (mut pos, mut style) = (prefix_len, None);
    for seg in &root.segments {
        let c = *b.get(pos).filter(|c| is_sep(**c)).ok_or(BAD)?;
        if *style.get_or_insert(c) != c || b.get(pos + 1).is_some_and(|c| is_sep(*c)) {
            return Err(BAD);
        }
        let end = b[pos + 1..].iter().position(|c| is_sep(*c)).map_or(b.len(), |i| pos + 1 + i);
        if !original[pos + 1..end].eq_ignore_ascii_case(seg) {
            return Err(BAD);
        }
        pos = end;
    }
    let remainder = &original[pos..];
    if remainder.is_empty() || !is_sep(remainder.as_bytes()[0]) || has_dot_segment(remainder) {
        return Err(BAD);
    }
    let style = style.unwrap_or(remainder.as_bytes()[0]);
    let lower = matches!(sp.kind, PathKind::Drive(c) if c.is_ascii_lowercase());
    let mut flags = Flags { sep: if style == b'\\' { SepKind::Back } else { SepKind::Slash }, lower, exact: false, verbatim: true, orig_root: None };
    let rendered = render_plain(root, &flags, &[], false);
    let root_text = &original[..pos];
    if !rendered.eq_ignore_ascii_case(root_text) {
        return Err(BAD);
    }
    if rendered != root_text {
        flags.orig_root = Some(root_text.to_string());
    }
    Ok(Canon { flags, body: remainder.to_string() })
}

/// The canonical form of one detected path inside `root`, or why it cannot be rewritten.
fn rewrite_span(sp: &PathSpan, root: &RootPath, original: &str) -> Result<Canon, &'static str> {
    if !sp.regular {
        return verbatim_span(sp, root, original);
    }
    let rel = &sp.raw_segments[root.segments.len()..];
    let mut flags = flags_of(sp, rel.is_empty());
    let full = render(root, &flags, rel, sp.trailing_sep);
    if full != original {
        flags.orig_root = Some(root_case_variant(root, &flags, &full, original).ok_or("not reversible (differs from the root in more than case)")?);
    }
    let mut body = rel.join("/");
    if sp.trailing_sep && !rel.is_empty() {
        body.push('/');
    }
    Ok(Canon { flags, body })
}

/// Replaces absolute paths inside mapped roots by tokens.
pub fn canonicalize_str(text: &str, roots: &RootMap) -> Canonicalized {
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    let mut out = Canonicalized::default();
    let mut ranges = Vec::new();
    for sp in detect(text) {
        let Some((token, root)) = roots.find(&sp.kind, &sp.segments) else { continue };
        let original = sp.text(text);
        let canon = match rewrite_span(&sp, root, original) {
            Ok(c) => c,
            Err(reason) => {
                out.skipped.push(Skipped { original: original.into(), reason });
                continue;
            }
        };
        let canonical = format!("{}{}", header(token, &canon.flags), canon.body);
        ranges.push((sp.start, sp.end));
        out.rewrites.push(Rewrite { token: token.into(), original: original.into(), canonical: canonical.clone() });
        edits.push((sp.start, sp.end, canonical));
    }
    if out.rewrites.is_empty() && !token_re().is_match(text) {
        out.text = text.to_string();
        return out;
    }
    // Literal token-looking text outside the rewritten paths gets one extra brace.
    for caps in token_re().captures_iter(text) {
        let m = caps.get(0).expect("whole match");
        let inside = ranges.iter().any(|&(s, e)| m.start() < e && m.end() > s);
        if !inside && would_expand(&caps, roots) {
            edits.push((m.start(), m.start(), "{".into()));
        }
    }
    edits.sort_by_key(|e| e.0);
    let mut result = String::with_capacity(text.len() + 16 * edits.len());
    let mut last = 0;
    for (s, e, rep) in &edits {
        result.push_str(&text[last..*s]);
        result.push_str(rep);
        last = *e;
    }
    result.push_str(&text[last..]);
    if expand_str(&result, roots).text != text {
        // Never store something that does not restore byte for byte.
        out.skipped = out.rewrites.drain(..).map(|r| Skipped { original: r.original, reason: "round-trip verification failed" }).collect();
        out.text = text.to_string();
        return out;
    }
    out.text = result;
    out
}

/// Whether canonicalizing the expanded path `rendered` rebuilds exactly the token (flags without the recorded
/// root text, and the body). Peers must not be able to smuggle other paths through a token.
fn rebuilds_token(rendered: &str, quote: Quote, token: &str, flags: &Flags, body: &str, roots: &RootMap) -> bool {
    let q = match quote {
        Quote::Double => "\"",
        Quote::Single => "'",
        Quote::Backtick => "`",
        Quote::None => "",
    };
    let probe = format!("{q}{rendered}");
    let spans = detect(&probe);
    let Some(sp) = spans.first().filter(|s| s.start == q.len() && s.end == probe.len()) else { return false };
    let Some((found, root)) = roots.find(&sp.kind, &sp.segments) else { return false };
    let Ok(canon) = rewrite_span(sp, root, sp.text(&probe)) else { return false };
    let (mut a, mut b) = (canon.flags, flags.clone());
    a.orig_root = None;
    b.orig_root = None;
    found == token && flag_string(&a) == flag_string(&b) && canon.body == body
}

/// Replaces tokens by this device's paths, in the style recorded in the token.
pub fn expand_str(text: &str, roots: &RootMap) -> Expanded {
    expand_limited(text, roots, MAX_EXPANDED_SIZE, MAX_TOKENS)
}

/// [`expand_str`] with injectable limits: beyond them the text is returned unchanged.
fn expand_limited(text: &str, roots: &RootMap, max_output: usize, max_tokens: usize) -> Expanded {
    let mut out = Expanded::default();
    let mut result = String::with_capacity(text.len() + 64);
    let (mut last, mut pos, mut seen) = (0, 0, 0usize);
    while let Some(caps) = token_re().captures_at(text, pos) {
        let m = caps.get(0).expect("whole match");
        seen += 1;
        if seen > max_tokens || result.len() > max_output {
            return Expanded { text: text.to_string(), ..Expanded::default() };
        }
        if caps[1].len() >= 2 {
            result.push_str(&text[last..m.start()]);
            result.push_str(&text[m.start() + 1..m.end()]);
            last = m.end();
            pos = m.end();
            continue;
        }
        let (root, flags) = match (roots.get(&caps[2]), parse_caps(&caps)) {
            (Some(r), Some(f)) => (r, f),
            _ => {
                out.unresolved.push(caps[2].to_string());
                pos = m.end();
                continue;
            }
        };
        let quote = quote_before(text, m.start());
        let (end, rendered, body) = if flags.verbatim {
            let sc = scan_segments(text, m.end(), quote, SepMode::Fwd { backslash_is_sep: true }, false);
            let raw = &text[m.end()..sc.end];
            if has_dot_segment(raw) {
                pos = m.end();
                continue;
            }
            (sc.end, format!("{}{raw}", render(root, &flags, &[], false)), raw)
        } else {
            let sc = scan_segments(text, m.end(), quote, SepMode::Fwd { backslash_is_sep: false }, false);
            if !sc.regular {
                pos = m.end();
                continue;
            }
            let trailing = if sc.segments.is_empty() { !flags.exact } else { sc.trailing_sep };
            (sc.end, render(root, &flags, &sc.segments, trailing), &text[m.end()..sc.end])
        };
        if root.prefix != RootPrefix::Posix && !rebuilds_token(&rendered, quote, &caps[2], &flags, body, roots) {
            pos = m.end();
            continue;
        }
        result.push_str(&text[last..m.start()]);
        result.push_str(&rendered);
        last = end.max(m.end());
        pos = last;
        out.expanded += 1;
    }
    result.push_str(&text[last..]);
    if result.len() > max_output {
        return Expanded { text: text.to_string(), ..Expanded::default() };
    }
    out.text = result;
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expansion_limits_keep_text_unchanged() {
        let r = RootMap::from_parts(r"D:\proj", &[]).unwrap();
        let text = "{PROJECT}/a {PROJECT}/b {PROJECT}/c";
        assert_eq!(expand_limited(text, &r, usize::MAX, 10).expanded, 3);
        let e = expand_limited(text, &r, usize::MAX, 2);
        assert_eq!((e.text.as_str(), e.expanded), (text, 0));
        let e = expand_limited(text, &r, 20, 10);
        assert_eq!((e.text.as_str(), e.expanded), (text, 0));
    }
}
