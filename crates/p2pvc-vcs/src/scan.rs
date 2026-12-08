//! Working-tree scan: walks the folder (honouring `.p2pvcignore`), hashes changed files in
//! parallel and reuses cached blob ids for files whose size and mtime did not change.

use crate::index::{self, Index, IndexEntry};
use crate::objects::{encode, Blob};
use crate::repo::Repo;
use crate::{Error, Result};
use ignore::WalkBuilder;
use p2pvc_chunkstore::ChunkId;
use p2pvc_pathmap::PathMapper;
use p2pvc_shared::rel_path::sanitize_rel_path;
use rayon::prelude::*;
use std::collections::BTreeMap;
use std::path::PathBuf;

/// Reserved index key (never a valid path) holding the fingerprint of the roots the cache was built with.
const ROOTS_KEY: &str = "\0roots";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FileMeta {
    pub blob: ChunkId,
    pub exec: bool,
}

/// Tracked files keyed by `/`-separated relative path.
pub type Files = BTreeMap<String, FileMeta>;

/// How many files were hashed versus served from the cache in a scan.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ScanStats {
    pub hashed: usize,
    pub cached: usize,
}

pub struct Scan {
    pub files: Files,
    pub index: Index,
    pub stats: ScanStats,
}

struct Candidate {
    rel: String,
    abs: PathBuf,
    size: u64,
    mtime: Option<(i64, u32)>,
    exec: bool,
}

#[cfg(unix)]
fn is_exec(md: &std::fs::Metadata) -> bool {
    use std::os::unix::fs::PermissionsExt;
    md.permissions().mode() & 0o111 != 0
}

#[cfg(not(unix))]
fn is_exec(_: &std::fs::Metadata) -> bool {
    false
}

impl Repo {
    fn walk(&self) -> Result<Vec<Candidate>> {
        let mut builder = WalkBuilder::new(&self.root);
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
        let mut out = Vec::new();
        for entry in builder.build() {
            let entry = entry.map_err(|e| Error::msg(e.to_string()))?;
            if entry.depth() == 0 || !entry.file_type().is_some_and(|t| t.is_file()) {
                continue; // directories are implied by files; symlinks are skipped
            }
            let rel_path = entry.path().strip_prefix(&self.root).map_err(|e| Error::msg(e.to_string()))?;
            let parts: Option<Vec<&str>> = rel_path.components().map(|c| c.as_os_str().to_str()).collect();
            let rel = parts.ok_or_else(|| Error::msg(format!("file name is not valid UTF-8: {}", rel_path.display())))?.join("/");
            if sanitize_rel_path(&rel).map(|p| p.0).as_deref() != Some(rel.as_str()) {
                return Err(Error::msg(format!("unsupported file name: {rel}")));
            }
            let md = entry.metadata().map_err(|e| Error::msg(e.to_string()))?;
            let mtime = md.modified().ok().and_then(index::mtime_parts);
            out.push(Candidate { rel, abs: entry.into_path(), size: md.len(), mtime, exec: is_exec(&md) });
        }
        Ok(out)
    }

    /// Chunks a file into the store and returns the id of its stored blob object. Files with absolute paths inside
    /// a mapped root are stored in canonical form (`{TOKEN}/...`), so the blob does not depend on the device.
    fn hash_file(&self, mapper: &PathMapper, path: &std::path::Path) -> Result<ChunkId> {
        let (chunks, hash) = match mapper.canonicalize_file(path)? {
            Some(canonical) => self.store.chunk_reader(&canonical[..])?,
            None => self.store.chunk_file_hashed(path)?,
        };
        let size = chunks.iter().map(|c| u64::from(c.len)).sum();
        Ok(self.store.put(&encode(&Blob { chunks, size, hash })?)?)
    }

    /// Scans the working tree. Hashed files are stored as objects; the returned index is the
    /// updated cache (the caller decides whether to save it).
    pub(crate) fn scan(&self) -> Result<Scan> {
        let mapper = self.mapper()?;
        // Cached blobs are canonical forms, which depend on the roots: a remapped device rescans everything.
        let fingerprint = ChunkId(mapper.fingerprint());
        let mut old = index::load(&self.meta);
        if old.remove(ROOTS_KEY).map(|e| e.blob) != Some(fingerprint) {
            old.clear();
        }
        let hashed: Vec<(Candidate, ChunkId, bool)> = self
            .walk()?
            .into_par_iter()
            .map(|c| {
                let hit = old.get(&c.rel).filter(|e| e.size == c.size && c.mtime == Some((e.mtime_secs, e.mtime_nanos)));
                match hit {
                    Some(e) => Ok((c, e.blob, false)),
                    None => self.hash_file(&mapper, &c.abs).map(|b| (c, b, true)),
                }
            })
            .collect::<Result<_>>()?;
        let (mut files, mut index, mut stats) = (Files::new(), Index::new(), ScanStats::default());
        for (c, blob, was_hashed) in hashed {
            if was_hashed { stats.hashed += 1 } else { stats.cached += 1 }
            if let Some((secs, nanos)) = c.mtime.filter(|m| !index::is_racy(m.0)) {
                index.insert(c.rel.clone(), IndexEntry { size: c.size, mtime_secs: secs, mtime_nanos: nanos, blob });
            }
            files.insert(c.rel, FileMeta { blob, exec: c.exec });
        }
        index.insert(ROOTS_KEY.into(), IndexEntry { size: 0, mtime_secs: 0, mtime_nanos: 0, blob: fingerprint });
        Ok(Scan { files, index, stats })
    }
}
