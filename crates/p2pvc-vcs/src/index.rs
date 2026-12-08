//! Scan cache `.p2pvc/index`: lets an unchanged file (same size and mtime) skip rehashing.

use crate::objects::{decode, encode};
use crate::{Error, Result};
use p2pvc_chunkstore::ChunkId;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

/// An mtime this close to "now" is not trusted: the file could still change within the same
/// timestamp tick without us noticing.
const RACY_WINDOW_SECS: i64 = 2;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct IndexEntry {
    pub size: u64,
    pub mtime_secs: i64,
    pub mtime_nanos: u32,
    pub blob: ChunkId,
}

pub type Index = BTreeMap<String, IndexEntry>;

/// `(secs, nanos)` since the epoch, or `None` for times before it.
pub fn mtime_parts(t: SystemTime) -> Option<(i64, u32)> {
    t.duration_since(UNIX_EPOCH).ok().map(|d| (d.as_secs() as i64, d.subsec_nanos()))
}

pub fn is_racy(mtime_secs: i64) -> bool {
    let now = mtime_parts(SystemTime::now()).map_or(0, |p| p.0);
    now - mtime_secs < RACY_WINDOW_SECS
}

/// The cache is disposable: a missing or unreadable file yields an empty index.
pub fn load(meta_dir: &Path) -> Index {
    std::fs::read(meta_dir.join("index")).ok().and_then(|b| decode(&b).ok()).unwrap_or_default()
}

pub fn save(meta_dir: &Path, index: &Index) -> Result<()> {
    crate::repo::write_atomic(&meta_dir.join("index"), &encode(index)?).map_err(Error::from)
}
