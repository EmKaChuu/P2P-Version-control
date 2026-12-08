//! Repository operations used by the network layer: raw object access, "complete history" markers, remote-tracking
//! refs (`.p2pvc/refs/remotes/<peer>/<branch>`) and moving a local branch to a fetched commit.

use crate::objects::{decode, Blob, Tree};
use crate::refs::{valid_branch_name, Head};
use crate::repo::{write_atomic, Repo};
use crate::{Error, Result};
use p2pvc_chunkstore::{ChunkId, ChunkStore};
use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

/// What [`Repo::advance_branch`] did.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Advance {
    /// The branch already contains the commit.
    UpToDate,
    /// The branch did not exist and now points at the commit.
    Created,
    /// The branch moved forward (and the working tree was updated if the branch is checked out).
    FastForward,
    /// Local and remote history both have commits the other lacks; nothing was changed.
    Diverged { local: ChunkId },
}

/// A remote name is a hex peer id prefix: safe as a single path component.
fn valid_peer(peer: &str) -> bool {
    !peer.is_empty() && peer.len() <= 64 && peer.bytes().all(|b| b.is_ascii_hexdigit())
}

impl Repo {
    pub fn meta_dir(&self) -> &Path {
        &self.meta
    }

    pub fn store(&self) -> &ChunkStore {
        &self.store
    }

    pub fn has_object(&self, id: &ChunkId) -> bool {
        self.store.has(id)
    }

    /// An object's decoded bytes, verified against its id.
    pub fn read_object(&self, id: &ChunkId) -> Result<Vec<u8>> {
        Ok(self.store.get(id)?)
    }

    /// Stores raw object bytes (commit, tree, blob or chunk) and returns their id.
    pub fn put_object(&self, bytes: &[u8]) -> Result<ChunkId> {
        Ok(self.store.put(bytes)?)
    }

    pub fn read_tree(&self, id: &ChunkId) -> Result<Tree> {
        self.get_obj(id)
    }

    pub fn read_blob(&self, id: &ChunkId) -> Result<Blob> {
        self.get_obj(id)
    }

    /// Decodes serialized object bytes (as received from a peer) without touching the store.
    pub fn decode_tree(bytes: &[u8]) -> Result<Tree> {
        decode(bytes)
    }

    pub fn decode_blob(bytes: &[u8]) -> Result<Blob> {
        decode(bytes)
    }

    pub fn decode_commit(bytes: &[u8]) -> Result<crate::Commit> {
        decode(bytes)
    }

    /// Points HEAD at branch `name`, which may not exist yet (a fresh repository about to receive that branch).
    pub fn set_head_branch(&self, name: &str) -> Result<()> {
        if !valid_branch_name(name) {
            return Err(Error::msg(format!("invalid branch name: {name}")));
        }
        self.write_head(&Head::Branch(name.to_string()))
    }

    /// The content of one file (`/`-separated path) as stored in `commit`, without touching the working tree.
    /// `None` when the path does not exist or is a folder; files over `max` bytes are an error.
    pub fn read_file_at(&self, commit: &ChunkId, rel: &str, max: u64) -> Result<Option<Vec<u8>>> {
        let parts: Vec<&str> = rel.split('/').collect();
        let mut tree = self.read_commit(commit)?.tree;
        for (i, part) in parts.iter().enumerate() {
            let t = self.read_tree(&tree)?;
            let Some(e) = t.entries.iter().find(|e| e.name == *part) else { return Ok(None) };
            let last = i + 1 == parts.len();
            match (e.kind, last) {
                (crate::Kind::Dir, false) => tree = e.id,
                (crate::Kind::File, true) => {
                    let blob = self.read_blob(&e.id)?;
                    if blob.size > max {
                        return Err(Error::msg(format!("{rel} is larger than {max} bytes")));
                    }
                    let mut out = Vec::with_capacity(blob.size as usize);
                    for c in &blob.chunks {
                        out.extend(self.store.get(&c.id)?);
                    }
                    if ChunkId::of(&out) != blob.hash {
                        return Err(Error::Format(format!("content hash mismatch for {rel}")));
                    }
                    return Ok(Some(out));
                }
                _ => return Ok(None),
            }
        }
        Ok(None)
    }

    fn complete_marker(&self, id: &ChunkId) -> PathBuf {
        self.meta.join("complete").join(id.to_hex())
    }

    /// Whether the whole closure of this commit (trees, blobs, chunks) is known to be in the store.
    pub fn is_complete(&self, commit: &ChunkId) -> bool {
        self.complete_marker(commit).is_file()
    }

    pub fn mark_complete(&self, commit: &ChunkId) -> Result<()> {
        let path = self.complete_marker(commit);
        fs::create_dir_all(path.parent().expect("marker has a parent"))?;
        Ok(write_atomic(&path, b"")?)
    }

    /// Whether the commit passed the author/role checks of the network layer (kept apart from "complete": a commit can
    /// be downloaded without being accepted).
    pub fn is_verified(&self, commit: &ChunkId) -> bool {
        self.meta.join("verified").join(commit.to_hex()).is_file()
    }

    pub fn mark_verified(&self, commit: &ChunkId) -> Result<()> {
        let path = self.meta.join("verified").join(commit.to_hex());
        fs::create_dir_all(path.parent().expect("marker has a parent"))?;
        Ok(write_atomic(&path, b"")?)
    }

    /// The pinned genesis of this repository: its root commit and the founder (author of that commit). Local
    /// configuration (`.p2pvc/genesis`, never versioned or synced); `None` until it is pinned.
    pub fn genesis(&self) -> Result<Option<(ChunkId, String)>> {
        let text = match fs::read_to_string(self.meta.join("genesis")) {
            Ok(t) => t,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e.into()),
        };
        let (mut genesis, mut founder) = (None, None);
        for line in text.lines() {
            match line.split_once('=').map(|(k, v)| (k.trim(), v.trim().trim_matches('"'))) {
                Some(("genesis", v)) => genesis = ChunkId::from_hex(v),
                Some(("founder", v)) => founder = Some(v.to_ascii_lowercase()),
                _ => {}
            }
        }
        match (genesis, founder) {
            (Some(g), Some(f)) => Ok(Some((g, f))),
            _ => Err(Error::Format("genesis file is damaged".into())),
        }
    }

    /// Pins the genesis. Pinning the same commit again is a no-op; a different one is refused.
    pub fn pin_genesis(&self, commit: &ChunkId, founder: &str) -> Result<()> {
        if let Some((old, _)) = self.genesis()? {
            return if old == *commit { Ok(()) } else { Err(Error::msg("this repository already has a different genesis commit")) };
        }
        let text = format!("genesis = \"{}\"\nfounder = \"{}\"\n", commit.to_hex(), founder.to_ascii_lowercase());
        Ok(write_atomic(&self.meta.join("genesis"), text.as_bytes())?)
    }

    fn remote_dir(&self, peer: &str) -> Result<PathBuf> {
        if !valid_peer(peer) {
            return Err(Error::msg(format!("invalid remote name: {peer}")));
        }
        Ok(self.meta.join("refs").join("remotes").join(peer))
    }

    /// Records a fetched branch tip as `refs/remotes/<peer>/<branch>`.
    pub fn set_remote_ref(&self, peer: &str, branch: &str, id: &ChunkId) -> Result<()> {
        if !valid_branch_name(branch) {
            return Err(Error::msg(format!("invalid branch name: {branch}")));
        }
        let path = self.remote_dir(peer)?.join(branch);
        fs::create_dir_all(path.parent().expect("ref path has a parent"))?;
        Ok(write_atomic(&path, format!("{id}\n").as_bytes())?)
    }

    pub fn remote_ref(&self, peer: &str, branch: &str) -> Result<Option<ChunkId>> {
        if !valid_branch_name(branch) {
            return Ok(None);
        }
        match fs::read_to_string(self.remote_dir(peer)?.join(branch)) {
            Ok(s) => Ok(ChunkId::from_hex(s.trim())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    }

    /// Remote-tracking refs of one peer, sorted by branch name.
    pub fn remote_refs(&self, peer: &str) -> Result<Vec<(String, ChunkId)>> {
        fn walk(dir: &Path, prefix: &str, out: &mut Vec<(String, ChunkId)>) {
            let Ok(rd) = fs::read_dir(dir) else { return };
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().into_owned();
                if name.starts_with('.') {
                    continue;
                }
                let full = if prefix.is_empty() { name } else { format!("{prefix}/{name}") };
                if e.file_type().is_ok_and(|t| t.is_dir()) {
                    walk(&e.path(), &full, out);
                } else if let Some(id) = fs::read_to_string(e.path()).ok().and_then(|s| ChunkId::from_hex(s.trim())) {
                    out.push((full, id));
                }
            }
        }
        let mut out = Vec::new();
        walk(&self.remote_dir(peer)?, "", &mut out);
        out.sort();
        Ok(out)
    }

    /// Local branches with their tips, sorted by name.
    pub fn branch_tips(&self) -> Result<Vec<(String, ChunkId)>> {
        let mut out = Vec::new();
        for (name, _) in self.branches()? {
            if let Some(tip) = self.branch_tip(&name)? {
                out.push((name, tip));
            }
        }
        Ok(out)
    }

    /// Whether `ancestor` is `descendant` or reachable from it through parent links.
    pub fn is_ancestor(&self, ancestor: &ChunkId, descendant: &ChunkId) -> Result<bool> {
        let mut seen = HashSet::new();
        let mut pending = vec![*descendant];
        while let Some(id) = pending.pop() {
            if id == *ancestor {
                return Ok(true);
            }
            if !seen.insert(id) {
                continue;
            }
            pending.extend(self.read_commit(&id)?.parents);
        }
        Ok(false)
    }

    /// Moves local branch `name` to the already fetched commit `tip` when that is a fast-forward (or the branch is
    /// new). If the branch is checked out, the working tree is updated too; uncommitted changes are refused unless
    /// `force`. Diverged histories are reported and left alone.
    pub fn advance_branch(&self, name: &str, tip: &ChunkId, force: bool) -> Result<Advance> {
        if !valid_branch_name(name) {
            return Err(Error::msg(format!("invalid branch name: {name}")));
        }
        self.read_commit(tip)?;
        let checked_out = matches!(self.head()?, Head::Branch(ref h) if h == name);
        match self.branch_tip(name)? {
            None => {
                if checked_out {
                    self.materialize(tip, force, true)?;
                }
                self.set_branch(name, tip)?;
                Ok(Advance::Created)
            }
            Some(local) if local == *tip => Ok(Advance::UpToDate),
            Some(local) if self.is_ancestor(tip, &local)? => Ok(Advance::UpToDate),
            Some(local) if self.is_ancestor(&local, tip)? => {
                if checked_out {
                    self.materialize(tip, force, false)?;
                }
                self.set_branch(name, tip)?;
                Ok(Advance::FastForward)
            }
            Some(local) => Ok(Advance::Diverged { local }),
        }
    }
}
