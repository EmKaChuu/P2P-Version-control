//! Paths inside binary files. By default binaries are never rewritten: the generic handler only *reports* the
//! strings it finds (ASCII and UTF-16LE). A format-aware [`BinaryHandler`] (it knows lengths and offsets) can be
//! registered to rewrite a format safely; no format handler ships yet.

use crate::report::{refs_in_str, PathRef};
use crate::roots::RootMap;
use crate::Result;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StringEncoding {
    Ascii,
    Utf16Le,
}

/// Per-format rewriting of binary files. Both directions return `Ok(None)` when nothing changes or when the
/// rewrite cannot be done safely; they must never produce a corrupt file.
pub trait BinaryHandler: Send + Sync {
    /// Stable name; part of the mapping fingerprint, so a changed handler set invalidates scan caches.
    fn name(&self) -> &'static str;
    /// Whether the handler understands this file (by name and the first bytes).
    fn matches(&self, file_name: &str, head: &[u8]) -> bool;
    /// Device paths -> canonical form.
    fn canonicalize(&self, data: &[u8], roots: &RootMap) -> Result<Option<Vec<u8>>>;
    /// Canonical form -> this device's paths.
    fn expand(&self, data: &[u8], roots: &RootMap) -> Result<Option<Vec<u8>>>;
}

/// Registered format handlers. Empty by default (generic report-only behaviour for every binary).
#[derive(Clone, Default)]
pub struct HandlerRegistry {
    handlers: Vec<Arc<dyn BinaryHandler>>,
}

impl HandlerRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn register(&mut self, handler: Arc<dyn BinaryHandler>) {
        self.handlers.push(handler);
    }

    pub fn is_empty(&self) -> bool {
        self.handlers.is_empty()
    }

    pub fn names(&self) -> impl Iterator<Item = &'static str> + '_ {
        self.handlers.iter().map(|h| h.name())
    }

    /// The first handler that understands the file.
    pub fn find(&self, file_name: &str, head: &[u8]) -> Option<&Arc<dyn BinaryHandler>> {
        self.handlers.iter().find(|h| h.matches(file_name, head))
    }
}

const MIN_RUN: usize = 4;

fn is_print(b: u8) -> bool {
    (0x20..0x7f).contains(&b) || b == b'\t'
}

/// Absolute paths in the ASCII and UTF-16LE strings of `data` (report only).
pub fn scan_strings(data: &[u8], roots: &RootMap) -> Vec<PathRef> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < data.len() {
        if is_print(data[i]) {
            let start = i;
            while i < data.len() && is_print(data[i]) {
                i += 1;
            }
            if i - start >= MIN_RUN {
                if let Ok(text) = std::str::from_utf8(&data[start..i]) {
                    out.extend(refs_in_str(text, roots, start, 1, Some(StringEncoding::Ascii)));
                }
            }
        } else {
            i += 1;
        }
    }
    let mut i = 0;
    while i + 1 < data.len() {
        if is_print(data[i]) && data[i + 1] == 0 {
            let start = i;
            let mut text = String::new();
            while i + 1 < data.len() && is_print(data[i]) && data[i + 1] == 0 {
                text.push(data[i] as char);
                i += 2;
            }
            if text.len() >= MIN_RUN {
                out.extend(refs_in_str(&text, roots, start, 2, Some(StringEncoding::Utf16Le)));
            }
        } else {
            i += 1;
        }
    }
    out
}
