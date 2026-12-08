//! Checkout and branch operations: restoring a commit into the working tree.

use crate::objects::Blob;
use crate::refs::{valid_branch_name, Head};
use crate::repo::{diff, Repo};
use crate::scan::FileMeta;
use crate::{index, Error, Result};
use p2pvc_chunkstore::ChunkId;
use p2pvc_pathmap::{PathMapper, MAX_MAPPED_SIZE};
use std::fs;
use std::io::Write;
use std::path::Path;
use std::sync::atomic::{AtomicU64, Ordering};

static RESTORE_COUNTER: AtomicU64 = AtomicU64::new(0);

#[cfg(unix)]
fn set_exec(path: &Path, exec: bool) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    let mode = fs::metadata(path)?.permissions().mode();
    fs::set_permissions(path, fs::Permissions::from_mode(if exec { mode | 0o111 } else { mode & !0o111 }))
}

#[cfg(not(unix))]
fn set_exec(_: &Path, _: bool) -> std::io::Result<()> {
    Ok(())
}

impl Repo {
    /// Writes one file from its blob via a temp file, verifying the whole-file hash.
    fn restore_file(&self, mapper: &PathMapper, rel: &str, meta: &FileMeta) -> Result<()> {
        let blob: Blob = self.get_obj(&meta.blob)?;
        let dest = self.root.join(rel);
        if dest.is_dir() {
            return Err(Error::msg(format!("cannot overwrite directory with file: {rel}")));
        }
        if let Some(parent) = dest.parent() {
            fs::create_dir_all(parent)?;
        }
        let tmp = self.meta.join(format!(".restore-{}-{}", std::process::id(), RESTORE_COUNTER.fetch_add(1, Ordering::Relaxed)));
        let written = (|| -> Result<()> {
            let mut file = fs::File::create(&tmp)?;
            let mut hasher = blake3::Hasher::new();
            // Files small enough for path rewriting are assembled in memory first; larger ones are streamed.
            let buffered = blob.size <= MAX_MAPPED_SIZE as u64;
            let mut buf = Vec::new();
            for chunk in &blob.chunks {
                let data = self.store.get(&chunk.id)?;
                hasher.update(&data);
                if buffered {
                    buf.extend_from_slice(&data);
                } else {
                    file.write_all(&data)?;
                }
            }
            if hasher.finalize().as_bytes() != &blob.hash.0 {
                return Err(Error::Format(format!("content hash mismatch for {rel}")));
            }
            if buffered {
                let name = rel.rsplit('/').next().unwrap_or(rel);
                file.write_all(mapper.expand_bytes(name, &buf).as_deref().unwrap_or(&buf))?;
            }
            drop(file);
            set_exec(&tmp, meta.exec)?;
            fs::rename(&tmp, &dest)?;
            Ok(())
        })();
        if written.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        written
    }

    /// Removes a file and then its parent folders while they are empty.
    fn remove_tracked(&self, rel: &str) {
        let path = self.root.join(rel);
        if fs::remove_file(&path).is_ok() {
            let mut dir = path.parent();
            while let Some(d) = dir.filter(|d| *d != self.root) {
                if fs::remove_dir(d).is_err() {
                    break;
                }
                dir = d.parent();
            }
        }
    }

    /// A branch name or a full hex commit id -> (branch, commit).
    fn resolve(&self, target: &str) -> Result<(Option<String>, ChunkId)> {
        if let Some(tip) = self.branch_tip(target)? {
            return Ok((Some(target.to_string()), tip));
        }
        let id = ChunkId::from_hex(target).ok_or_else(|| Error::msg(format!("unknown branch or commit: {target}")))?;
        self.read_commit(&id).map_err(|_| Error::msg(format!("unknown commit: {target}")))?;
        Ok((None, id))
    }

    /// Restores `target` (branch name or full commit id) into the working tree and moves HEAD.
    /// Refuses when there are uncommitted changes unless `force` (which discards them).
    pub fn checkout(&self, target: &str, force: bool) -> Result<()> {
        let (branch, commit) = self.resolve(target)?;
        let mapper = self.mapper()?;
        let scan = self.scan()?;
        let current = self.head_files()?;
        if !force && !diff(&current, &scan.files).is_clean() {
            return Err(Error::msg("uncommitted changes; commit them or use force"));
        }
        let wanted = self.commit_files(&commit)?;
        let mut index = scan.index;
        for path in current.keys().filter(|p| !wanted.contains_key(*p)) {
            self.remove_tracked(path);
            index.remove(path);
        }
        for (path, meta) in &wanted {
            if scan.files.get(path).is_some_and(|f| f.blob == meta.blob) {
                continue;
            }
            self.restore_file(&mapper, path, meta)?;
            index.remove(path); // freshly written: its mtime is "racy", so rescan next time
        }
        index::save(&self.meta, &index)?;
        self.write_head(&match branch {
            Some(name) => Head::Branch(name),
            None => Head::Detached(commit),
        })
    }

    /// Creates a branch at the current commit (does not switch to it).
    pub fn create_branch(&self, name: &str) -> Result<()> {
        if !valid_branch_name(name) {
            return Err(Error::msg(format!("invalid branch name: {name}")));
        }
        if self.branch_tip(name)?.is_some() {
            return Err(Error::msg(format!("branch already exists: {name}")));
        }
        let tip = self.head_commit()?.ok_or_else(|| Error::msg("no commits yet"))?;
        self.set_branch(name, &tip)
    }

    /// Switches to an existing branch (a checkout that only accepts branch names).
    pub fn switch_branch(&self, name: &str, force: bool) -> Result<()> {
        if self.branch_tip(name)?.is_none() {
            return Err(Error::msg(format!("no such branch: {name}")));
        }
        self.checkout(name, force)
    }
}
