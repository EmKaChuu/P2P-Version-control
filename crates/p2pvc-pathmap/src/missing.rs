//! Finds files that a rewritten path points to but that do not exist on this device: an index of user-chosen
//! folders (name + size, BLAKE3 on demand) proposes candidates. Only an exact content match may be applied
//! automatically; everything else is a suggestion.

use crate::Result;
use ignore::WalkBuilder;
use std::collections::HashMap;
use std::fs::File;
use std::io::Read;
use std::path::{Path, PathBuf};

/// Upper bound on indexed files (guards against pointing the finder at a whole disk).
pub const MAX_INDEXED: usize = 2_000_000;
/// At most this many same-size files are hashed when looking for a renamed copy.
const MAX_RENAME_HASHES: usize = 64;

/// What is known about the missing file.
#[derive(Clone, Debug, Default)]
pub struct Wanted {
    /// File name without folders.
    pub name: String,
    pub size: Option<u64>,
    /// BLAKE3 of the whole file when known (e.g. the file is tracked in the repository).
    pub hash: Option<[u8; 32]>,
}

impl Wanted {
    pub fn from_path(path: &str) -> Wanted {
        let name = path.rsplit(['\\', '/']).find(|s| !s.is_empty()).unwrap_or_default().to_string();
        Wanted { name, ..Default::default() }
    }
}

/// Best first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Confidence {
    /// Same BLAKE3 hash (the name may differ).
    ExactHash,
    NameAndSize,
    NameOnly,
    /// Same name but a known hash that differs: another version of the file.
    ContentDiffers,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Candidate {
    pub path: PathBuf,
    pub confidence: Confidence,
}

impl Candidate {
    /// Only a verified identical file may be used without asking.
    pub fn auto_fix_allowed(&self) -> bool {
        self.confidence == Confidence::ExactHash
    }
}

pub fn blake3_file(path: &Path) -> std::io::Result<[u8; 32]> {
    let mut f = File::open(path)?;
    let mut h = blake3::Hasher::new();
    let mut buf = vec![0u8; 1 << 16];
    loop {
        let n = f.read(&mut buf)?;
        if n == 0 {
            return Ok(*h.finalize().as_bytes());
        }
        h.update(&buf[..n]);
    }
}

struct Entry {
    path: PathBuf,
    size: u64,
}

pub struct FileIndex {
    files: Vec<Entry>,
    by_name: HashMap<String, Vec<usize>>,
    by_size: HashMap<u64, Vec<usize>>,
}

impl FileIndex {
    /// Indexes every file below `dirs` (unreadable entries are skipped).
    pub fn build(dirs: &[PathBuf]) -> Result<Self> {
        let mut idx = FileIndex { files: Vec::new(), by_name: HashMap::new(), by_size: HashMap::new() };
        'dirs: for dir in dirs {
            let mut b = WalkBuilder::new(dir);
            b.hidden(false).ignore(false).git_ignore(false).git_global(false).git_exclude(false).parents(false).require_git(false);
            for entry in b.build().flatten() {
                if !entry.file_type().is_some_and(|t| t.is_file()) {
                    continue;
                }
                let Ok(md) = entry.metadata() else { continue };
                if idx.files.len() >= MAX_INDEXED {
                    break 'dirs;
                }
                let i = idx.files.len();
                idx.by_name.entry(entry.file_name().to_string_lossy().to_lowercase()).or_default().push(i);
                idx.by_size.entry(md.len()).or_default().push(i);
                idx.files.push(Entry { path: entry.into_path(), size: md.len() });
            }
        }
        Ok(idx)
    }

    pub fn len(&self) -> usize {
        self.files.len()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
    }

    /// Candidates for `wanted`, best first.
    pub fn find(&self, wanted: &Wanted) -> Vec<Candidate> {
        let mut out: Vec<Candidate> = Vec::new();
        let mut exact: Vec<usize> = Vec::new();
        for &i in self.by_name.get(&wanted.name.to_lowercase()).into_iter().flatten() {
            let f = &self.files[i];
            let size_ok = wanted.size.is_none_or(|s| s == f.size);
            let confidence = match wanted.hash {
                Some(h) if size_ok && blake3_file(&f.path).ok() == Some(h) => {
                    exact.push(i);
                    Confidence::ExactHash
                }
                Some(_) => Confidence::ContentDiffers,
                None if wanted.size == Some(f.size) => Confidence::NameAndSize,
                None => Confidence::NameOnly,
            };
            out.push(Candidate { path: f.path.clone(), confidence });
        }
        if let (Some(h), Some(size)) = (wanted.hash, wanted.size) {
            // A renamed copy: same size and same content under another name.
            for &i in self.by_size.get(&size).into_iter().flatten().filter(|i| !exact.contains(i)).take(MAX_RENAME_HASHES) {
                let f = &self.files[i];
                if !out.iter().any(|c| c.path == f.path) && blake3_file(&f.path).ok() == Some(h) {
                    out.push(Candidate { path: f.path.clone(), confidence: Confidence::ExactHash });
                }
            }
        }
        out.sort_by(|a, b| a.confidence.cmp(&b.confidence).then_with(|| a.path.cmp(&b.path)));
        out
    }
}
