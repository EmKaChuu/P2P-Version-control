//! File-level entry point used by the version control layer: bytes in, bytes out.

use crate::binary::{scan_strings, HandlerRegistry};
use crate::encoding::{decode, encode};
use crate::report::{refs_in_str, PathRef};
use crate::rewrite::{canonicalize_str, expand_str};
use crate::roots::RootMap;
use crate::Result;
use std::fs;
use std::io::Read;
use std::path::Path;

/// Files above this size are stored and restored byte for byte (no path rewriting).
pub const MAX_MAPPED_SIZE: usize = 16 * 1024 * 1024;

#[derive(Clone)]
pub struct PathMapper {
    roots: RootMap,
    registry: HandlerRegistry,
}

impl PathMapper {
    pub fn new(roots: RootMap) -> Self {
        PathMapper { roots, registry: HandlerRegistry::new() }
    }

    /// Mapper for the repository folder `repo` with its roots files.
    pub fn load(repo: &Path) -> Result<Self> {
        Ok(Self::new(RootMap::load(repo)?))
    }

    pub fn with_registry(mut self, registry: HandlerRegistry) -> Self {
        self.registry = registry;
        self
    }

    pub fn roots(&self) -> &RootMap {
        &self.roots
    }

    /// Changes whenever the roots or the handler set change (canonical content may differ).
    pub fn fingerprint(&self) -> [u8; 32] {
        let mut h = blake3::Hasher::new();
        h.update(&self.roots.fingerprint());
        for name in self.registry.names() {
            h.update(name.as_bytes()).update(&[0]);
        }
        *h.finalize().as_bytes()
    }

    /// Canonical content for a file, or `None` when it stays as it is. Text files (UTF-8, UTF-16 with BOM, 8-bit)
    /// are rewritten; binaries only by a registered handler.
    pub fn canonicalize_bytes(&self, name: &str, data: &[u8]) -> Option<Vec<u8>> {
        if data.len() > MAX_MAPPED_SIZE {
            return None;
        }
        match decode(data) {
            Some((enc, text)) => {
                let out = canonicalize_str(&text, &self.roots);
                if out.text == text {
                    None
                } else {
                    encode(enc, &out.text)
                }
            }
            None => self.registry.find(name, data).and_then(|h| h.canonicalize(data, &self.roots).ok().flatten()),
        }
    }

    /// The inverse of [`canonicalize_bytes`](Self::canonicalize_bytes) with this device's roots.
    pub fn expand_bytes(&self, name: &str, data: &[u8]) -> Option<Vec<u8>> {
        if data.len() > MAX_MAPPED_SIZE {
            return None;
        }
        match decode(data) {
            Some((enc, text)) => {
                let out = expand_str(&text, &self.roots);
                if out.text == text {
                    None
                } else {
                    encode(enc, &out.text)
                }
            }
            None => self.registry.find(name, data).and_then(|h| h.expand(data, &self.roots).ok().flatten()),
        }
    }

    /// Like [`canonicalize_bytes`](Self::canonicalize_bytes) for a file on disk; peeks at the start first so that
    /// large binaries are not read into memory.
    pub fn canonicalize_file(&self, path: &Path) -> std::io::Result<Option<Vec<u8>>> {
        let len = fs::metadata(path)?.len();
        if len == 0 || len > MAX_MAPPED_SIZE as u64 {
            return Ok(None);
        }
        let mut head = [0u8; 4096];
        let n = fs::File::open(path)?.read(&mut head)?;
        let head = &head[..n];
        let bom16 = head.starts_with(&[0xFF, 0xFE]) || head.starts_with(&[0xFE, 0xFF]);
        if head.contains(&0) && !bom16 && self.registry.is_empty() {
            return Ok(None);
        }
        let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        Ok(self.canonicalize_bytes(&name, &fs::read(path)?))
    }

    /// Absolute paths in a file: `(is_binary, references)`. Text is decoded; binaries are scanned for ASCII and
    /// UTF-16LE strings. Nothing is modified.
    pub fn scan_bytes(&self, _name: &str, data: &[u8]) -> (bool, Vec<PathRef>) {
        match decode(data) {
            Some((_, text)) => (false, refs_in_str(&text, &self.roots, 0, 1, None)),
            None => (true, scan_strings(data, &self.roots)),
        }
    }
}
