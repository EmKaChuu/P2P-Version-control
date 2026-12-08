//! File locks (decision 3: binaries are locked, text is merged).
//!
//! A lock record `{path, owner, time, sig}` says that `owner` (a public key in hex) edits `path`. The records are
//! kept in `.p2pvc/locks.json`; the network layer signs, verifies and broadcasts them (this crate never checks
//! signatures, so callers must only insert records they verified). Two records for one path conflict: the earliest
//! `time` wins, ties are broken by the smaller owner id.
//!
//! Which files are lockable comes from `.p2pvcattributes` (`lockable` / `-lockable`); without a rule, every file that
//! is detected as binary is lockable. On checkout, lockable files not locked by this device's identity become
//! read-only (the Windows read-only attribute; owner write bit elsewhere), and a commit refuses changes to
//! lockable files the author does not hold, and to any file locked by somebody else.

use crate::attributes::Attributes;
use crate::repo::{write_atomic, Repo};
use crate::scan::Files;
use crate::text::is_text;
use crate::{Error, Result};
use p2pvc_chunkstore::ChunkId;
use p2pvc_shared::rel_path::sanitize_rel_path;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

const LOCKS_FILE: &str = "locks.json";
const ATTRIBUTES_FILE: &str = ".p2pvcattributes";
const MAX_FILE: u64 = 16 * 1024 * 1024;
/// Most records kept in the table.
pub const MAX_LOCKS: usize = 100_000;
const SAMPLE: usize = 8192;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockRecord {
    /// `/`-separated path relative to the repository root.
    pub path: String,
    /// Hex public key of the lock holder.
    pub owner: String,
    /// Seconds since the Unix epoch when the lock was taken.
    pub time: u64,
    /// Hex signature by `owner` (checked by the network layer).
    pub sig: String,
}

impl LockRecord {
    /// Whether `self` wins a conflict against `other` (earliest time, then smallest owner id).
    pub fn beats(&self, other: &LockRecord) -> bool {
        (self.time, &self.owner) < (other.time, &other.owner)
    }
}

/// Makes the file read-only (`true`) or writable (`false`).
pub(crate) fn set_read_only(path: &Path, read_only: bool) -> std::io::Result<()> {
    let md = fs::metadata(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = md.permissions().mode();
        let new = if read_only { mode & !0o222 } else { mode | 0o200 };
        if new != mode {
            fs::set_permissions(path, fs::Permissions::from_mode(new))?;
        }
    }
    #[cfg(not(unix))]
    {
        let mut perm = md.permissions();
        if perm.readonly() != read_only {
            perm.set_readonly(read_only);
            fs::set_permissions(path, perm)?;
        }
    }
    Ok(())
}

/// Clears the read-only flag of an existing regular file (Windows refuses to replace or delete read-only files).
pub(crate) fn make_writable(path: &Path) {
    if fs::symlink_metadata(path).is_ok_and(|m| m.is_file() && m.permissions().readonly()) {
        let _ = set_read_only(path, false);
    }
}

/// A snapshot of attributes, locks and identity used for a whole checkout or commit.
pub(crate) struct LockPolicy {
    attrs: Attributes,
    locks: BTreeMap<String, LockRecord>,
    me: Option<String>,
}

impl LockPolicy {
    fn lockable(&self, repo: &Repo, rel: &str, blob: &ChunkId) -> bool {
        if let Some(explicit) = self.attrs.lockable_setting(rel) {
            return explicit;
        }
        match self.attrs.lookup(rel).text {
            Some(is_text_file) => !is_text_file,
            None => !is_text(&repo.blob_sample(blob)),
        }
    }

    fn held_by_me(&self, rel: &str) -> bool {
        match (self.locks.get(rel), &self.me) {
            (Some(l), Some(me)) => l.owner == *me,
            _ => false,
        }
    }

    /// Sets the read-only flag of a freshly written or re-evaluated file.
    pub(crate) fn apply(&self, repo: &Repo, rel: &str, blob: &ChunkId) {
        let path = repo.root.join(rel);
        if crate::checkout::ensure_no_links(&repo.root, rel).is_err() {
            return;
        }
        let want_read_only = !self.held_by_me(rel) && self.lockable(repo, rel, blob);
        let _ = set_read_only(&path, want_read_only);
    }

    /// Refuses a commit that changes `old` into `new` when the author may not touch some of the files.
    pub(crate) fn check_commit(&self, repo: &Repo, old: &Files, new: &Files, author: &str) -> Result<()> {
        let mut problems = Vec::new();
        let paths: std::collections::BTreeSet<&String> = old.keys().chain(new.keys()).collect();
        for path in paths {
            let (o, n) = (old.get(path), new.get(path));
            if o.map(|m| m.blob) == n.map(|m| m.blob) {
                continue;
            }
            match self.locks.get(path.as_str()) {
                Some(l) if l.owner != author => problems.push(format!("{path} is locked by {}", short(&l.owner))),
                Some(_) => {}
                None => {
                    if let Some(o) = o {
                        if self.lockable(repo, path, &o.blob) {
                            problems.push(format!("{path} is lockable and not locked by you (p2pvc lock {path})"));
                        }
                    }
                }
            }
        }
        if problems.is_empty() {
            return Ok(());
        }
        let shown: Vec<&str> = problems.iter().take(10).map(String::as_str).collect();
        Err(Error::msg(format!("commit refused: {}{}", shown.join("; "), if problems.len() > shown.len() { "; ..." } else { "" })))
    }
}

fn short(id: &str) -> String {
    id.chars().take(12).collect()
}

impl Repo {
    /// Declares who this process acts as (the device's public id): it decides which lockable files are writable.
    pub fn set_identity(&self, id: &str) {
        *self.me.lock().unwrap() = Some(id.to_ascii_lowercase());
    }

    pub fn identity(&self) -> Option<String> {
        self.me.lock().unwrap().clone()
    }

    fn locks_path(&self) -> std::path::PathBuf {
        self.meta.join(LOCKS_FILE)
    }

    fn read_locks(&self) -> Result<BTreeMap<String, LockRecord>> {
        match fs::metadata(self.locks_path()) {
            Ok(md) if md.len() > MAX_FILE => return Err(Error::Format("locks.json is too large".into())),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(BTreeMap::new()),
            Err(e) => return Err(e.into()),
        }
        let list: Vec<LockRecord> = serde_json::from_str(&fs::read_to_string(self.locks_path())?).map_err(|e| Error::Format(format!("locks.json: {e}")))?;
        Ok(list.into_iter().filter(|l| valid_path(&l.path)).map(|l| (l.path.clone(), l)).collect())
    }

    fn write_locks(&self, table: &BTreeMap<String, LockRecord>) -> Result<()> {
        let list: Vec<&LockRecord> = table.values().collect();
        let text = serde_json::to_string_pretty(&list).map_err(|e| Error::Format(e.to_string()))?;
        Ok(write_atomic(&self.locks_path(), text.as_bytes())?)
    }

    /// All known locks, sorted by path.
    pub fn locks(&self) -> Result<Vec<LockRecord>> {
        Ok(self.read_locks()?.into_values().collect())
    }

    pub fn lock_for(&self, path: &str) -> Result<Option<LockRecord>> {
        Ok(self.read_locks()?.remove(path))
    }

    /// Stores a (verified) lock record unless a better one exists for the path. `true` when `rec` is now the lock of
    /// its path.
    pub fn put_lock(&self, rec: &LockRecord) -> Result<bool> {
        if !valid_path(&rec.path) {
            return Err(Error::msg(format!("invalid lock path: {}", rec.path)));
        }
        let mut table = self.read_locks()?;
        match table.get(&rec.path) {
            Some(old) if old == rec => return Ok(true),
            Some(old) if old.beats(rec) => return Ok(false),
            None if table.len() >= MAX_LOCKS => return Err(Error::msg("too many locks")),
            _ => {}
        }
        table.insert(rec.path.clone(), rec.clone());
        self.write_locks(&table)?;
        self.refresh_path(&rec.path);
        Ok(true)
    }

    /// Removes the lock of `path` (only when held by `owner`, if given). `true` when a lock was removed.
    pub fn remove_lock(&self, path: &str, owner: Option<&str>) -> Result<bool> {
        let mut table = self.read_locks()?;
        match table.get(path) {
            Some(l) if owner.is_none_or(|o| l.owner == o) => {}
            _ => return Ok(false),
        }
        table.remove(path);
        self.write_locks(&table)?;
        self.refresh_path(path);
        Ok(true)
    }

    pub(crate) fn lock_policy(&self) -> Result<LockPolicy> {
        let text = match fs::metadata(self.root.join(ATTRIBUTES_FILE)) {
            Ok(md) if md.len() <= 1024 * 1024 => fs::read_to_string(self.root.join(ATTRIBUTES_FILE)).unwrap_or_default(),
            _ => String::new(),
        };
        Ok(LockPolicy { attrs: Attributes::parse(&text), locks: self.read_locks()?, me: self.identity() })
    }

    /// The first bytes of a file's content as stored (canonical form) in its blob.
    pub(crate) fn blob_sample(&self, blob: &ChunkId) -> Vec<u8> {
        let Ok(b) = self.read_blob(blob) else { return Vec::new() };
        match b.chunks.first().map(|c| self.store.get(&c.id)) {
            Some(Ok(data)) => data[..data.len().min(SAMPLE)].to_vec(),
            _ => Vec::new(),
        }
    }

    /// Whether `.p2pvcattributes` (or, without a rule, the content of the blob) makes the file lockable.
    pub fn is_lockable(&self, rel: &str, blob: &ChunkId) -> Result<bool> {
        Ok(self.lock_policy()?.lockable(self, rel, blob))
    }

    /// Re-evaluates the read-only flag of one tracked file after its lock changed.
    fn refresh_path(&self, rel: &str) {
        let Ok(files) = self.head_files() else { return };
        if let (Some(meta), Ok(policy)) = (files.get(rel), self.lock_policy()) {
            policy.apply(self, rel, &meta.blob);
        }
    }

    /// Re-evaluates the read-only flag of every tracked file (after `set_identity`, a lock list update, ...).
    pub fn refresh_permissions(&self) -> Result<()> {
        let files = self.head_files()?;
        let policy = self.lock_policy()?;
        for (rel, meta) in &files {
            policy.apply(self, rel, &meta.blob);
        }
        Ok(())
    }

    /// Whether `rel` currently exists as a read-only file in the working tree.
    pub fn is_read_only(&self, rel: &str) -> bool {
        fs::metadata(self.root.join(rel)).is_ok_and(|m| m.permissions().readonly())
    }
}

fn valid_path(p: &str) -> bool {
    sanitize_rel_path(p).is_some_and(|(n, _)| n == p)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(path: &str, owner: &str, time: u64) -> LockRecord {
        LockRecord { path: path.into(), owner: owner.into(), time, sig: String::new() }
    }

    #[test]
    fn earliest_wins_ties_by_owner() {
        assert!(rec("a", "b", 1).beats(&rec("a", "a", 2)));
        assert!(rec("a", "a", 5).beats(&rec("a", "b", 5)));
        assert!(!rec("a", "b", 5).beats(&rec("a", "a", 5)));
    }

    #[test]
    fn table_resolves_conflicts_and_persists() {
        let dir = tempfile::tempdir().unwrap();
        let repo = Repo::init(dir.path()).unwrap();
        assert!(repo.put_lock(&rec("x/a.bin", "bb", 10)).unwrap());
        assert!(!repo.put_lock(&rec("x/a.bin", "aa", 11)).unwrap(), "a later lock loses");
        assert!(repo.put_lock(&rec("x/a.bin", "cc", 9)).unwrap(), "an earlier lock wins");
        assert_eq!(repo.lock_for("x/a.bin").unwrap().unwrap().owner, "cc");
        assert!(repo.put_lock(&rec("../evil", "aa", 1)).is_err());
        assert!(!repo.remove_lock("x/a.bin", Some("bb")).unwrap(), "only the holder releases");
        assert_eq!(repo.locks().unwrap().len(), 1);
        assert!(repo.remove_lock("x/a.bin", Some("cc")).unwrap());
        assert!(repo.locks().unwrap().is_empty());
    }
}
