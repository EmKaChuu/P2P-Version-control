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
//!
//! The relative part is copied verbatim (segments only; separators become `/`). A path is rewritten only when
//! rendering it back with the same roots reproduces the original bytes exactly; otherwise it is skipped and
//! reported (case differences below the drive letter, mixed separators, ...). Text that already looks like a
//! token (`{ASSETS}/x`) is escaped by one extra `{` and unescaped on expansion, so
//! `expand(canonicalize(text)) == text` for any text.

use crate::detect::{detect, percent_encode, quote_before, scan_segments, Escaping, PathKind, PathSpan, SepMode, Separator};
use crate::roots::{RootMap, RootPath, RootPrefix};
use regex::Regex;
use std::sync::OnceLock;

fn token_re() -> &'static Regex {
    static RE: OnceLock<Regex> = OnceLock::new();
    RE.get_or_init(|| Regex::new(r"(\{+)([A-Z][A-Z0-9_]{0,31})(?:\|([a-z]+))?\}/").expect("valid regex"))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SepKind {
    Slash,
    Back,
    Json,
    Url,
}

#[derive(Clone, Copy)]
struct Flags {
    sep: SepKind,
    lower: bool,
    exact: bool,
}

fn parse_flags(s: Option<&str>) -> Option<Flags> {
    let mut f = Flags { sep: SepKind::Slash, lower: false, exact: false };
    let (mut sep_set, mut l, mut e) = (false, false, false);
    for c in s.unwrap_or("").chars() {
        match c {
            'b' | 'j' | 'u' if !sep_set => {
                sep_set = true;
                f.sep = match c {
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
            _ => return None,
        }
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
    s
}

/// The local text for `rel` below `root`, in the style described by `f`.
fn render(root: &RootPath, f: &Flags, rel: &[String], trailing: bool) -> String {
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
    Flags { sep, lower, exact: rel_empty && !span.trailing_sep }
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

/// Whether `expand_str` would act on this token match (and so literal occurrences must be escaped).
fn would_expand(caps: &regex::Captures<'_>, roots: &RootMap) -> bool {
    caps[1].len() >= 2 || (roots.get(&caps[2]).is_some() && parse_flags(caps.get(3).map(|m| m.as_str())).is_some())
}

/// Replaces absolute paths inside mapped roots by tokens.
pub fn canonicalize_str(text: &str, roots: &RootMap) -> Canonicalized {
    let mut edits: Vec<(usize, usize, String)> = Vec::new();
    let mut out = Canonicalized::default();
    let mut ranges = Vec::new();
    for sp in detect(text) {
        let Some((token, root)) = roots.find(&sp.kind, &sp.segments) else { continue };
        let original = sp.text(text);
        if !sp.regular {
            out.skipped.push(Skipped { original: original.into(), reason: "irregular separators" });
            continue;
        }
        let rel = &sp.raw_segments[root.segments.len()..];
        let flags = flags_of(&sp, rel.is_empty());
        if render(root, &flags, rel, sp.trailing_sep) != original {
            out.skipped.push(Skipped { original: original.into(), reason: "not reversible (differs from the root in case or encoding)" });
            continue;
        }
        let fs = flag_string(&flags);
        let mut canonical = if fs.is_empty() { format!("{{{token}}}/") } else { format!("{{{token}|{fs}}}/") };
        canonical.push_str(&rel.join("/"));
        if sp.trailing_sep && !rel.is_empty() {
            canonical.push('/');
        }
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

/// Replaces tokens by this device's paths, in the style recorded in the token.
pub fn expand_str(text: &str, roots: &RootMap) -> Expanded {
    let mut out = Expanded::default();
    let mut result = String::with_capacity(text.len() + 64);
    let (mut last, mut pos) = (0, 0);
    while let Some(caps) = token_re().captures_at(text, pos) {
        let m = caps.get(0).expect("whole match");
        if caps[1].len() >= 2 {
            result.push_str(&text[last..m.start()]);
            result.push_str(&text[m.start() + 1..m.end()]);
            last = m.end();
            pos = m.end();
            continue;
        }
        let (root, flags) = match (roots.get(&caps[2]), parse_flags(caps.get(3).map(|x| x.as_str()))) {
            (Some(r), Some(f)) => (r, f),
            _ => {
                out.unresolved.push(caps[2].to_string());
                pos = m.end();
                continue;
            }
        };
        let quote = quote_before(text, m.start());
        let sc = scan_segments(text, m.end(), quote, SepMode::Fwd { backslash_is_sep: false }, false);
        let trailing = if sc.segments.is_empty() { !flags.exact } else { sc.trailing_sep };
        result.push_str(&text[last..m.start()]);
        result.push_str(&render(root, &flags, &sc.segments, trailing));
        last = sc.end.max(m.end());
        pos = last;
        out.expanded += 1;
    }
    result.push_str(&text[last..]);
    out.text = result;
    out
}
