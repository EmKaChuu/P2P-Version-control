//! Three-way merge of two commits (decision 2: binaries are never merged, the user picks a version; decision 3: text
//! files are merged line by line).
//!
//! The merge works on the stored (canonical) content, so rewritten absolute paths never cause conflicts. A merge that
//! cannot finish by itself leaves `.p2pvc/MERGE_STATE`: conflicted text files carry conflict markers in the working
//! tree, conflicted binary files keep our version until `resolve_conflict` picks one. The next commit then has both
//! tips as parents.

use crate::attributes::Attributes;
use crate::merge3::{has_markers, merge3};
use crate::objects::{decode, encode, Blob};
use crate::refs::Head;
use crate::repo::{diff, write_atomic, Repo};
use crate::scan::{FileMeta, Files};
use crate::text::is_text;
use crate::{Error, Result};
use p2pvc_chunkstore::ChunkId;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashSet};
use std::fs;

const STATE_FILE: &str = "MERGE_STATE";
/// Larger files are never text-merged.
const MAX_TEXT_MERGE: u64 = 32 * 1024 * 1024;

/// One path the merge could not decide.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeConflict {
    pub path: String,
    /// A text conflict (the working file carries markers) rather than a binary or delete/modify conflict.
    pub text: bool,
    /// Our blob and exec bit; `None` when we deleted the file.
    pub ours: Option<(ChunkId, bool)>,
    pub theirs: Option<(ChunkId, bool)>,
    pub resolved: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub(crate) struct MergeState {
    pub ours: ChunkId,
    pub theirs: ChunkId,
    pub conflicts: Vec<MergeConflict>,
}

/// Which version `resolve_conflict` keeps.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    Ours,
    Theirs,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MergeOutcome {
    /// Their history is already part of ours.
    UpToDate,
    /// Ours was an ancestor: the branch simply moved.
    FastForward,
    /// A merge commit with two parents was created.
    Merged { commit: ChunkId },
    /// The merge stopped; these paths need `resolve_conflict`, then a commit.
    Conflicts { paths: Vec<String> },
}

impl Repo {
    fn state_path(&self) -> std::path::PathBuf {
        self.meta.join(STATE_FILE)
    }

    pub(crate) fn merge_state(&self) -> Result<Option<MergeState>> {
        match fs::read(self.state_path()) {
            Ok(b) => decode(&b).map(Some),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    fn save_state(&self, st: &MergeState) -> Result<()> {
        Ok(write_atomic(&self.state_path(), &encode(st)?)?)
    }

    pub(crate) fn clear_merge_state(&self) {
        let _ = fs::remove_file(self.state_path());
    }

    pub fn merge_in_progress(&self) -> bool {
        self.state_path().is_file()
    }

    /// The conflicts of the merge in progress (empty when there is none).
    pub fn merge_conflicts(&self) -> Result<Vec<MergeConflict>> {
        Ok(self.merge_state()?.map(|s| s.conflicts).unwrap_or_default())
    }

    /// The commit being merged in, when a merge is in progress.
    pub fn merge_head(&self) -> Result<Option<ChunkId>> {
        Ok(self.merge_state()?.map(|s| s.theirs))
    }

    /// Branch name, full commit id, or `<peer>/<branch>` of a remote-tracking ref (peer may be a prefix of at least
    /// 4 characters of the short id).
    pub fn resolve_target(&self, target: &str) -> Result<ChunkId> {
        if let Some(tip) = self.branch_tip(target)? {
            return Ok(tip);
        }
        if let Some(id) = ChunkId::from_hex(target) {
            self.read_commit(&id).map_err(|_| Error::msg(format!("unknown commit: {target}")))?;
            return Ok(id);
        }
        if let Some((peer, branch)) = target.split_once('/') {
            if peer.len() >= 4 {
                let mut found = Vec::new();
                if let Ok(rd) = fs::read_dir(self.meta.join("refs").join("remotes")) {
                    for e in rd.flatten() {
                        let name = e.file_name().to_string_lossy().into_owned();
                        if name.starts_with(&peer.to_ascii_lowercase()) {
                            if let Some(id) = self.remote_ref(&name, branch)? {
                                found.push(id);
                            }
                        }
                    }
                }
                found.dedup();
                match found.as_slice() {
                    [one] => return Ok(*one),
                    [] => {}
                    _ => return Err(Error::msg(format!("{target} matches several remote branches"))),
                }
            }
        }
        Err(Error::msg(format!("unknown branch, commit or remote ref: {target}")))
    }

    /// The best common ancestor of two commits (`None` for unrelated histories). With several candidates (criss-cross
    /// history) the most recent one is used.
    pub fn merge_base(&self, a: &ChunkId, b: &ChunkId) -> Result<Option<ChunkId>> {
        let mut of_a = HashSet::new();
        let mut pending = vec![*a];
        while let Some(id) = pending.pop() {
            if of_a.insert(id) {
                pending.extend(self.read_commit(&id)?.parents);
            }
        }
        let mut candidates = Vec::new();
        let mut seen = HashSet::new();
        let mut pending = vec![*b];
        while let Some(id) = pending.pop() {
            if !seen.insert(id) {
                continue;
            }
            if of_a.contains(&id) {
                candidates.push(id);
            } else {
                pending.extend(self.read_commit(&id)?.parents);
            }
        }
        let mut best: Vec<ChunkId> = Vec::new();
        for c in &candidates {
            let mut redundant = false;
            for d in &candidates {
                if d != c && self.is_ancestor(c, d)? {
                    redundant = true;
                    break;
                }
            }
            if !redundant {
                best.push(*c);
            }
        }
        let mut ranked = Vec::new();
        for id in best {
            ranked.push((self.read_commit(&id)?.time, id));
        }
        ranked.sort();
        Ok(ranked.last().map(|(_, id)| *id))
    }

    fn blob_bytes(&self, blob: &ChunkId) -> Result<Vec<u8>> {
        let b: Blob = self.read_blob(blob)?;
        if b.size > MAX_TEXT_MERGE {
            return Err(Error::msg("file too large to merge as text"));
        }
        let mut out = Vec::with_capacity(b.size as usize);
        for c in &b.chunks {
            out.extend(self.store.get(&c.id)?);
        }
        if ChunkId::of(&out) != b.hash {
            return Err(Error::Format("content hash mismatch while merging".into()));
        }
        Ok(out)
    }

    fn put_bytes_as_blob(&self, bytes: &[u8]) -> Result<ChunkId> {
        let (chunks, hash) = self.store.chunk_reader(bytes)?;
        let size = chunks.iter().map(|c| u64::from(c.len)).sum();
        self.put_obj(&Blob { chunks, size, hash })
    }

    pub(crate) fn attributes(&self) -> Attributes {
        match fs::metadata(self.root.join(".p2pvcattributes")) {
            Ok(md) if md.len() <= 1024 * 1024 => Attributes::parse(&fs::read_to_string(self.root.join(".p2pvcattributes")).unwrap_or_default()),
            _ => Attributes::parse(""),
        }
    }

    /// Text-merges one path; `Ok(None)` when the file is not mergeable as text.
    fn merge_text(&self, attrs: &Attributes, path: &str, b: Option<&FileMeta>, o: &FileMeta, t: &FileMeta) -> Result<Option<(Vec<u8>, usize)>> {
        let forced = attrs.lookup(path).text;
        if forced == Some(false) {
            return Ok(None);
        }
        let big = |m: &FileMeta| self.read_blob(&m.blob).map_or(true, |bl| bl.size > MAX_TEXT_MERGE);
        if big(o) || big(t) || b.is_some_and(big) {
            return Ok(None);
        }
        let (base, ours, theirs) = (match b { Some(m) => self.blob_bytes(&m.blob)?, None => Vec::new() }, self.blob_bytes(&o.blob)?, self.blob_bytes(&t.blob)?);
        let texty = |d: &[u8]| !d.contains(&0) && (forced == Some(true) || is_text(d));
        if !(texty(&base) && texty(&ours) && texty(&theirs)) {
            return Ok(None);
        }
        let merged = merge3(&base, &ours, &theirs, "ours", "theirs");
        Ok(Some((merged.text, merged.conflicts)))
    }

    /// Merges commit `theirs` into the current branch. A fast-forward moves the branch; otherwise the result is a
    /// merge commit (signed with `signer` when given) or, when files conflict, a merge in progress (see
    /// [`merge_conflicts`](Self::merge_conflicts)). Requires a clean working tree and no merge in progress.
    pub fn merge(&self, theirs: &ChunkId, message: &str, author: &str, signer: Option<&dyn Fn(&[u8]) -> String>) -> Result<MergeOutcome> {
        if self.merge_in_progress() {
            return Err(Error::msg("a merge is already in progress (resolve and commit, or merge --abort)"));
        }
        let ours = self.head_commit()?.ok_or_else(|| Error::msg("no commits yet: nothing to merge into"))?;
        self.read_commit(theirs)?;
        let scan = self.scan()?;
        let current = self.head_files()?;
        if !diff(&current, &scan.files).is_clean() {
            return Err(Error::msg("uncommitted changes; commit them before merging"));
        }
        if ours == *theirs || self.is_ancestor(theirs, &ours)? {
            return Ok(MergeOutcome::UpToDate);
        }
        if self.is_ancestor(&ours, theirs)? {
            self.materialize(theirs, false, false)?;
            self.move_head(theirs)?;
            return Ok(MergeOutcome::FastForward);
        }
        let base = self.merge_base(&ours, theirs)?;
        let base_files = base.map_or_else(|| Ok(Files::new()), |b| self.commit_files(&b))?;
        let their_files = self.commit_files(theirs)?;
        let attrs = self.attributes();

        let mut merged = Files::new();
        let mut working = Files::new();
        let mut conflicts: Vec<MergeConflict> = Vec::new();
        let paths: BTreeSet<&String> = base_files.keys().chain(current.keys()).chain(their_files.keys()).collect();
        for path in paths {
            let (b, o, t) = (base_files.get(path), current.get(path), their_files.get(path));
            let same = |x: Option<&FileMeta>, y: Option<&FileMeta>| x.map(|m| m.blob) == y.map(|m| m.blob);
            let chosen = if same(o, t) || same(b, t) {
                Some(o)
            } else if same(b, o) {
                Some(t)
            } else {
                None
            };
            if let Some(side) = chosen {
                if let Some(m) = side {
                    merged.insert(path.clone(), *m);
                    working.insert(path.clone(), *m);
                }
                continue;
            }
            let of = |m: Option<&FileMeta>| m.map(|m| (m.blob, m.exec));
            let mut text_conflict = None;
            if let (Some(om), Some(tm)) = (o, t) {
                if let Some((bytes, n)) = self.merge_text(&attrs, path, b, om, tm)? {
                    let blob = self.put_bytes_as_blob(&bytes)?;
                    let meta = FileMeta { blob, exec: om.exec };
                    working.insert(path.clone(), meta);
                    if n == 0 {
                        merged.insert(path.clone(), meta);
                    } else {
                        text_conflict = Some(());
                    }
                    if n == 0 {
                        continue;
                    }
                }
            }
            if text_conflict.is_none() {
                if let Some(om) = o {
                    working.insert(path.clone(), *om); // binary or delete/modify: keep ours until resolved
                }
            }
            conflicts.push(MergeConflict { path: path.clone(), text: text_conflict.is_some(), ours: of(o), theirs: of(t), resolved: false });
        }

        self.materialize_files(&working, false, false)?;
        if conflicts.is_empty() {
            let tree = self.write_tree(&merged)?;
            let id = self.make_commit(tree, vec![ours, *theirs], message, author, signer)?;
            return Ok(MergeOutcome::Merged { commit: id });
        }
        let paths = conflicts.iter().map(|c| c.path.clone()).collect();
        self.save_state(&MergeState { ours, theirs: *theirs, conflicts })?;
        Ok(MergeOutcome::Conflicts { paths })
    }

    /// Settles one conflict of the merge in progress: keep our or their version, or (`None`, text conflicts only) accept
    /// the file as edited by hand once it has no conflict markers left.
    pub fn resolve_conflict(&self, path: &str, side: Option<Side>) -> Result<()> {
        let mut st = self.merge_state()?.ok_or_else(|| Error::msg("no merge in progress"))?;
        let Some(c) = st.conflicts.iter_mut().find(|c| c.path == path) else {
            return Err(Error::msg(format!("{path} is not in conflict")));
        };
        match side {
            Some(side) => {
                let pick = if side == Side::Ours { c.ours } else { c.theirs };
                match pick {
                    Some((blob, exec)) => {
                        let mapper = self.mapper()?;
                        self.restore_file(&mapper, path, &FileMeta { blob, exec })?;
                        self.lock_policy()?.apply(self, path, &blob);
                    }
                    None => self.remove_tracked(path)?,
                }
            }
            None => {
                if !c.text {
                    return Err(Error::msg(format!("{path} is a binary or delete/modify conflict: choose --ours or --theirs")));
                }
                crate::checkout::ensure_no_links(&self.root, path)?;
                let data = fs::read(self.root.join(path)).map_err(|_| Error::msg(format!("{path} does not exist; choose --ours or --theirs")))?;
                if has_markers(&data) {
                    return Err(Error::msg(format!("{path} still has conflict markers")));
                }
            }
        }
        c.resolved = true;
        self.save_state(&st)
    }

    /// Abandons the merge in progress and restores the working tree to HEAD.
    pub fn merge_abort(&self) -> Result<()> {
        let st = self.merge_state()?.ok_or_else(|| Error::msg("no merge in progress"))?;
        self.materialize(&st.ours, true, false)?;
        self.clear_merge_state();
        Ok(())
    }

    /// Moves the current branch (or detached HEAD) to `id`.
    pub(crate) fn move_head(&self, id: &ChunkId) -> Result<()> {
        match self.head()? {
            Head::Branch(name) => self.set_branch(&name, id),
            Head::Detached(_) => self.write_head(&Head::Detached(*id)),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    fn write(root: &Path, rel: &str, data: &[u8]) {
        let p = root.join(rel);
        fs::create_dir_all(p.parent().unwrap()).unwrap();
        fs::write(p, data).unwrap();
    }

    fn setup() -> (tempfile::TempDir, Repo, ChunkId) {
        let dir = tempfile::tempdir().unwrap();
        let repo = Repo::init(dir.path()).unwrap();
        write(dir.path(), ".p2pvcattributes", b"*.bin -lockable\n"); // these tests are about merging, not locking
        write(dir.path(), "doc.txt", b"one\ntwo\nthree\nfour\nfive\n");
        write(dir.path(), "img.bin", &[0, 1, 2, 3, 0, 255]);
        let base = repo.commit("base", "t").unwrap();
        (dir, repo, base)
    }

    #[test]
    fn clean_text_merge_creates_a_two_parent_commit() {
        let (dir, repo, base) = setup();
        repo.create_branch("side").unwrap();
        write(dir.path(), "doc.txt", b"ONE\ntwo\nthree\nfour\nfive\n");
        let ours = repo.commit("ours", "t").unwrap();
        repo.switch_branch("side", false).unwrap();
        write(dir.path(), "doc.txt", b"one\ntwo\nthree\nfour\nFIVE\n");
        write(dir.path(), "new.txt", b"n");
        let theirs = repo.commit("theirs", "t").unwrap();
        repo.switch_branch("main", false).unwrap();
        assert_eq!(repo.merge_base(&ours, &theirs).unwrap(), Some(base));
        let out = repo.merge(&theirs, "merge", "t", None).unwrap();
        let MergeOutcome::Merged { commit } = out else { panic!("{out:?}") };
        assert_eq!(repo.read_commit(&commit).unwrap().parents, vec![ours, theirs]);
        assert_eq!(fs::read(dir.path().join("doc.txt")).unwrap(), b"ONE\ntwo\nthree\nfour\nFIVE\n");
        assert!(dir.path().join("new.txt").is_file());
        assert!(repo.status().unwrap().is_clean());
        assert_eq!(repo.head_commit().unwrap(), Some(commit));
        assert_eq!(repo.merge(&theirs, "again", "t", None).unwrap(), MergeOutcome::UpToDate);
    }

    #[test]
    fn conflicts_stay_in_progress_until_resolved() {
        let (dir, repo, _) = setup();
        repo.create_branch("side").unwrap();
        write(dir.path(), "doc.txt", b"one\nours\nthree\nfour\nfive\n");
        write(dir.path(), "img.bin", &[9, 9, 0, 9]);
        let ours = repo.commit("ours", "t").unwrap();
        repo.switch_branch("side", false).unwrap();
        write(dir.path(), "doc.txt", b"one\ntheirs\nthree\nfour\nfive\n");
        write(dir.path(), "img.bin", &[7, 7, 0, 7]);
        let theirs = repo.commit("theirs", "t").unwrap();
        repo.switch_branch("main", false).unwrap();

        let MergeOutcome::Conflicts { paths } = repo.merge(&theirs, "m", "t", None).unwrap() else { panic!() };
        assert_eq!(paths, vec!["doc.txt", "img.bin"]);
        let doc = fs::read_to_string(dir.path().join("doc.txt")).unwrap();
        assert!(doc.contains("<<<<<<< ours\nours\n=======\ntheirs\n>>>>>>> theirs\n"), "{doc}");
        assert_eq!(fs::read(dir.path().join("img.bin")).unwrap(), [9, 9, 0, 9], "binary keeps our version");
        assert!(repo.commit("early", "t").is_err(), "unresolved conflicts block the commit");
        assert!(repo.resolve_conflict("doc.txt", None).is_err(), "markers are still there");
        assert!(repo.resolve_conflict("img.bin", None).is_err(), "binary needs a side");
        assert!(repo.merge(&theirs, "m", "t", None).is_err());

        repo.resolve_conflict("img.bin", Some(Side::Theirs)).unwrap();
        assert_eq!(fs::read(dir.path().join("img.bin")).unwrap(), [7, 7, 0, 7]);
        write(dir.path(), "doc.txt", b"one\nboth\nthree\nfour\nfive\n");
        repo.resolve_conflict("doc.txt", None).unwrap();
        let commit = repo.commit("merged", "t").unwrap();
        assert_eq!(repo.read_commit(&commit).unwrap().parents, vec![ours, theirs]);
        assert!(!repo.merge_in_progress());
        assert!(repo.status().unwrap().is_clean());
    }

    #[test]
    fn abort_restores_head() {
        let (dir, repo, _) = setup();
        repo.create_branch("side").unwrap();
        write(dir.path(), "doc.txt", b"one\nours\nthree\nfour\nfive\n");
        repo.commit("ours", "t").unwrap();
        repo.switch_branch("side", false).unwrap();
        write(dir.path(), "doc.txt", b"one\ntheirs\nthree\nfour\nfive\n");
        let theirs = repo.commit("theirs", "t").unwrap();
        repo.switch_branch("main", false).unwrap();
        assert!(matches!(repo.merge(&theirs, "m", "t", None).unwrap(), MergeOutcome::Conflicts { .. }));
        repo.merge_abort().unwrap();
        assert!(!repo.merge_in_progress());
        assert!(repo.status().unwrap().is_clean());
        assert_eq!(fs::read(dir.path().join("doc.txt")).unwrap(), b"one\nours\nthree\nfour\nfive\n");
    }
}
