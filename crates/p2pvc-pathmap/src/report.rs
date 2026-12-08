//! Read-only reports: which path references a folder contains and how they relate to the mapped roots.

use crate::binary::StringEncoding;
use crate::detect::{detect, PathKind};
use crate::mapper::{PathMapper, MAX_MAPPED_SIZE};
use crate::roots::RootMap;
use crate::Result;
use ignore::WalkBuilder;
use std::path::Path;

/// One absolute path found in a file.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathRef {
    /// The path as written in the file.
    pub text: String,
    pub kind: PathKind,
    /// Decoded segments (UNC: share first).
    pub segments: Vec<String>,
    pub trailing_sep: bool,
    /// The deepest mapped root containing the path; `None` for foreign paths.
    pub token: Option<String>,
    /// False when the path would never be rewritten (mixed separators, ...).
    pub regular: bool,
    /// Byte offset in the file (binary files) or in the decoded text.
    pub offset: usize,
    /// Bytes the path occupies in the file (binary files; equals the text length otherwise).
    pub byte_len: usize,
    /// Set for strings found in a binary file.
    pub binary: Option<StringEncoding>,
    /// `D:\a\b` form, whatever the original style (for existence checks).
    pub native: String,
}

impl PathRef {
    pub fn in_root(&self) -> bool {
        self.token.is_some()
    }
}

/// `offset_scale` is 1 for ASCII/text and 2 for UTF-16 strings (one char = two bytes).
pub(crate) fn refs_in_str(text: &str, roots: &RootMap, base: usize, offset_scale: usize, binary: Option<StringEncoding>) -> Vec<PathRef> {
    detect(text)
        .into_iter()
        .map(|sp| PathRef {
            token: roots.find(&sp.kind, &sp.segments).map(|(t, _)| t.to_string()),
            native: sp.native_string(),
            text: sp.text(text).to_string(),
            offset: base + sp.start * offset_scale,
            byte_len: (sp.end - sp.start) * offset_scale,
            kind: sp.kind,
            segments: sp.segments,
            trailing_sep: sp.trailing_sep,
            regular: sp.regular,
            binary,
        })
        .collect()
}

#[derive(Clone, Debug)]
pub struct FileReport {
    pub rel: String,
    pub binary: bool,
    pub refs: Vec<PathRef>,
}

#[derive(Clone, Debug, Default)]
pub struct FolderReport {
    pub files: Vec<FileReport>,
    /// Files above the size limit that were not read.
    pub skipped_large: usize,
}

impl FolderReport {
    pub fn all_refs(&self) -> impl Iterator<Item = (&str, &PathRef)> {
        self.files.iter().flat_map(|f| f.refs.iter().map(move |r| (f.rel.as_str(), r)))
    }
}

/// Scans every file under `dir` (honouring `.p2pvcignore`, skipping `.p2pvc`) for absolute paths. Nothing is modified.
pub fn scan_folder(dir: &Path, mapper: &PathMapper) -> Result<FolderReport> {
    let mut builder = WalkBuilder::new(dir);
    builder
        .hidden(false)
        .ignore(false)
        .git_ignore(false)
        .git_global(false)
        .git_exclude(false)
        .parents(false)
        .require_git(false)
        .add_custom_ignore_filename(".p2pvcignore")
        .sort_by_file_name(|a, b| a.cmp(b))
        .filter_entry(|e| !(e.depth() == 1 && e.file_name() == ".p2pvc"));
    let mut report = FolderReport::default();
    for entry in builder.build() {
        let entry = entry.map_err(|e| std::io::Error::other(e.to_string()))?;
        if entry.depth() == 0 || !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        if entry.metadata().map_err(|e| std::io::Error::other(e.to_string()))?.len() > MAX_MAPPED_SIZE as u64 {
            report.skipped_large += 1;
            continue;
        }
        let data = std::fs::read(entry.path())?;
        let rel = entry.path().strip_prefix(dir).unwrap_or(entry.path()).to_string_lossy().replace('\\', "/");
        let name = entry.file_name().to_string_lossy();
        let (binary, refs) = mapper.scan_bytes(&name, &data);
        if !refs.is_empty() {
            report.files.push(FileReport { rel, binary, refs });
        }
    }
    Ok(report)
}
