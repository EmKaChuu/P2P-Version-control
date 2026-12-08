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

/// Whether the metadata describes a symlink, or on Windows any reparse point (junction, mount point, ...).
fn is_link(md: &fs::Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
        if md.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return true;
        }
    }
    md.file_type().is_symlink()
}

/// Refuses paths whose existing ancestor folders below `root` (or the file itself) are links: writing or deleting
/// through a symlink/junction could leave the working tree. Missing components are fine (they will be created as
/// real folders). `root` itself may be a link.
pub(crate) fn ensure_no_links(root: &Path, rel: &str) -> Result<()> {
    let mut cur = root.to_path_buf();
    for part in rel.split('/') {
        cur.push(part);
        match fs::symlink_metadata(&cur) {
            Ok(md) if is_link(&md) => return Err(Error::msg(format!("refusing to follow a link inside the working tree: {rel}"))),
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e.into()),
        }
    }
    Ok(())
}

/// The chunk list must add up to the declared size (blob metadata may come from an untrusted peer).
fn check_blob(blob: &Blob) -> Result<()> {
    let total: u64 = blob.chunks.iter().map(|c| u64::from(c.len)).sum();
    if total != blob.size {
        return Err(Error::Format(format!("blob size {} does not match its chunks ({total})", blob.size)));
    }
    Ok(())
}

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
    pub(crate) fn restore_file(&self, mapper: &PathMapper, rel: &str, meta: &FileMeta) -> Result<()> {
        let blob: Blob = self.get_obj(&meta.blob)?;
        check_blob(&blob)?;
        ensure_no_links(&self.root, rel)?;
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
            let mut buffered = blob.size <= MAX_MAPPED_SIZE as u64;
            let mut buf = Vec::new();
            for chunk in &blob.chunks {
                let data = self.store.get(&chunk.id)?;
                if data.len() as u64 != u64::from(chunk.len) {
                    return Err(Error::Format(format!("chunk length mismatch in {rel}")));
                }
                hasher.update(&data);
                if buffered && buf.len() + data.len() > MAX_MAPPED_SIZE {
                    // Never buffer more than the mapping limit: fall back to plain streaming.
                    file.write_all(&buf)?;
                    buf = Vec::new();
                    buffered = false;
                }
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
            crate::locks::make_writable(&dest); // Windows cannot replace a read-only file
            fs::rename(&tmp, &dest)?;
            Ok(())
        })();
        if written.is_err() {
            let _ = fs::remove_file(&tmp);
        }
        written
    }

    /// Removes a file and then its parent folders while they are empty. Never goes through (or removes) a link.
    pub(crate) fn remove_tracked(&self, rel: &str) -> Result<()> {
        ensure_no_links(&self.root, rel)?;
        let path = self.root.join(rel);
        crate::locks::make_writable(&path);
        if fs::remove_file(&path).is_ok() {
            let mut dir = path.parent();
            while let Some(d) = dir.filter(|d| *d != self.root) {
                if fs::symlink_metadata(d).map_or(true, |md| is_link(&md)) || fs::remove_dir(d).is_err() {
                    break;
                }
                dir = d.parent();
            }
        }
        Ok(())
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
        if self.merge_in_progress() && !force {
            return Err(Error::msg("a merge is in progress: commit it, or p2pvc merge --abort (force discards it)"));
        }
        self.materialize(&commit, force, false)?;
        self.clear_merge_state();
        self.write_head(&match branch {
            Some(name) => Head::Branch(name),
            None => Head::Detached(commit),
        })
    }

    /// Writes the files of `commit` into the working tree (HEAD is not moved). Normally refuses uncommitted changes
    /// unless `force`. With `adopt`, local files that HEAD does not track are left alone and only a tracked or
    /// untracked file whose content differs from the commit's counts as a conflict (an existing project folder
    /// joining a repository); `force` overwrites those.
    pub(crate) fn materialize(&self, commit: &ChunkId, force: bool, adopt: bool) -> Result<()> {
        let wanted = self.commit_files(commit)?;
        self.materialize_files(&wanted, force, adopt)
    }

    /// [`materialize`](Self::materialize) for an explicit file set (a merge result that is not a commit yet).
    pub(crate) fn materialize_files(&self, wanted: &crate::scan::Files, force: bool, adopt: bool) -> Result<()> {
        let mapper = self.mapper()?;
        let scan = self.scan()?;
        let current = self.head_files()?;
        let policy = self.lock_policy()?;
        if adopt {
            if !force {
                let conflicts: Vec<&String> = wanted
                    .iter()
                    .filter(|(p, m)| scan.files.get(*p).is_some_and(|f| f.blob != m.blob && current.get(*p).map(|c| c.blob) != Some(f.blob)))
                    .map(|(p, _)| p)
                    .collect();
                if !conflicts.is_empty() {
                    let shown: Vec<&str> = conflicts.iter().take(10).map(|p| p.as_str()).collect();
                    return Err(Error::msg(format!(
                        "{} local file(s) differ from the repository (use force to overwrite): {}{}",
                        conflicts.len(),
                        shown.join(", "),
                        if conflicts.len() > shown.len() { ", ..." } else { "" }
                    )));
                }
            }
        } else if !force && !diff(&current, &scan.files).is_clean() {
            return Err(Error::msg("uncommitted changes; commit them or use force"));
        }
        let mut index = scan.index;
        for path in current.keys().filter(|p| !wanted.contains_key(*p)) {
            self.remove_tracked(path)?;
            index.remove(path);
        }
        // The root declarations come with the commit: write them first and reload the mapper, so that a device
        // that preset its local roots (a fresh clone) expands the tokens of every other file.
        let mut mapper = mapper;
        if let Some(meta) = wanted.get(p2pvc_pathmap::DECL_FILE) {
            if scan.files.get(p2pvc_pathmap::DECL_FILE).map(|f| f.blob) != Some(meta.blob) {
                self.restore_file(&mapper, p2pvc_pathmap::DECL_FILE, meta)?;
                policy.apply(self, p2pvc_pathmap::DECL_FILE, &meta.blob);
                index.remove(p2pvc_pathmap::DECL_FILE);
                mapper = self.mapper()?;
            }
        }
        for (path, meta) in wanted {
            if path == p2pvc_pathmap::DECL_FILE || scan.files.get(path).is_some_and(|f| f.blob == meta.blob) {
                continue;
            }
            self.restore_file(&mapper, path, meta)?;
            policy.apply(self, path, &meta.blob);
            index.remove(path); // freshly written: its mtime is "racy", so rescan next time
        }
        index::save(&self.meta, &index)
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

#[cfg(test)]
mod tests {
    use super::*;
    use p2pvc_chunkstore::{ChunkId, ChunkRef};

    #[test]
    fn plain_paths_pass_the_link_check() {
        let dir = tempfile::tempdir().unwrap();
        fs::create_dir_all(dir.path().join("a").join("b")).unwrap();
        fs::write(dir.path().join("a").join("b").join("f.txt"), "x").unwrap();
        assert!(ensure_no_links(dir.path(), "a/b/f.txt").is_ok());
        assert!(ensure_no_links(dir.path(), "a/new/deeper/f.txt").is_ok());
        assert!(ensure_no_links(dir.path(), "missing.txt").is_ok());
    }

    #[test]
    fn linked_ancestor_is_rejected_when_links_can_be_created() {
        let dir = tempfile::tempdir().unwrap();
        let outside = tempfile::tempdir().unwrap();
        let link = dir.path().join("lnk");
        #[cfg(windows)]
        let made = std::os::windows::fs::symlink_dir(outside.path(), &link).or_else(|_| {
            // a junction needs no privilege
            let ok = std::process::Command::new("cmd").arg("/C").arg("mklink").arg("/J").arg(&link).arg(outside.path()).output().is_ok_and(|o| o.status.success());
            if ok { Ok(()) } else { Err(std::io::Error::other("mklink failed")) }
        });
        #[cfg(unix)]
        let made = std::os::unix::fs::symlink(outside.path(), &link);
        if made.is_err() {
            return; // no privilege to create links here
        }
        assert!(ensure_no_links(dir.path(), "lnk/f.txt").is_err());
        assert!(ensure_no_links(dir.path(), "lnk").is_err());
    }

    #[test]
    fn blob_size_must_match_chunks() {
        let id = ChunkId::of(b"c");
        let ok = Blob { chunks: vec![ChunkRef { id, len: 3 }, ChunkRef { id, len: 4 }], size: 7, hash: id };
        assert!(check_blob(&ok).is_ok());
        assert!(check_blob(&Blob { size: 6, ..ok.clone() }).is_err());
        assert!(check_blob(&Blob { size: u64::MAX, ..ok }).is_err());
    }
}
