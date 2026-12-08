use crate::objects::{decode, encode, Commit, Kind, Tree, TreeEntry};
use crate::refs::Head;
use crate::scan::{FileMeta, Files};
use crate::{index, Error, Result};
use p2pvc_chunkstore::{ChunkId, ChunkStore};
use p2pvc_shared::rel_path::{sanitize_rel_path, MAX_DEPTH};
use serde::{de::DeserializeOwned, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

pub const META_DIR: &str = ".p2pvc";

/// Upper bound on the number of entries (files and folders) read from one tree; trees are untrusted once they
/// come from the network, and a tree may repeat the same subtree many times.
pub const MAX_TREE_ENTRIES: usize = 5_000_000;

static TMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Writes a small metadata file via a dot-prefixed temp file and a rename.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let tmp = path.with_file_name(format!(".tmp-{}-{}", std::process::id(), TMP_COUNTER.fetch_add(1, Ordering::Relaxed)));
    fs::write(&tmp, bytes)?;
    fs::rename(&tmp, path).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })
}

/// Changes of the working tree relative to HEAD.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Status {
    pub added: Vec<String>,
    pub modified: Vec<String>,
    pub deleted: Vec<String>,
}

impl Status {
    pub fn is_clean(&self) -> bool {
        self.added.is_empty() && self.modified.is_empty() && self.deleted.is_empty()
    }
}

/// Compares tracked files (`old`) with the working tree (`new`); file modes are ignored.
pub(crate) fn diff(old: &Files, new: &Files) -> Status {
    let mut st = Status::default();
    for (path, meta) in new {
        match old.get(path) {
            None => st.added.push(path.clone()),
            Some(o) if o.blob != meta.blob => st.modified.push(path.clone()),
            Some(_) => {}
        }
    }
    st.deleted = old.keys().filter(|p| !new.contains_key(*p)).cloned().collect();
    st
}

pub struct Repo {
    pub(crate) root: PathBuf,
    pub(crate) meta: PathBuf,
    pub(crate) store: ChunkStore,
    /// The identity this process acts as (see `set_identity`); decides which lockable files are writable.
    pub(crate) me: std::sync::Mutex<Option<String>>,
}

impl Repo {
    /// Creates `.p2pvc` in `root` with an empty `main` branch.
    pub fn init(root: impl AsRef<Path>) -> Result<Repo> {
        let root = root.as_ref().to_path_buf();
        let meta = root.join(META_DIR);
        if meta.exists() {
            return Err(Error::msg(format!("already a repository: {}", root.display())));
        }
        fs::create_dir_all(meta.join("refs").join("heads"))?;
        let repo = Repo::open(&root)?;
        repo.write_head(&Head::Branch("main".into()))?;
        Ok(repo)
    }

    /// Opens the repository whose root is exactly `root`.
    pub fn open(root: impl AsRef<Path>) -> Result<Repo> {
        let root = root.as_ref().to_path_buf();
        let meta = root.join(META_DIR);
        if !meta.join("HEAD").is_file() && !meta.join("refs").is_dir() {
            return Err(Error::msg(format!("not a repository: {}", root.display())));
        }
        let store = ChunkStore::open(&meta)?;
        Ok(Repo { root, meta, store, me: std::sync::Mutex::new(None) })
    }

    /// Opens the repository containing `start`, searching parent folders.
    pub fn discover(start: impl AsRef<Path>) -> Result<Repo> {
        let start = start.as_ref();
        start
            .ancestors()
            .find(|d| d.join(META_DIR).is_dir())
            .map(Repo::open)
            .unwrap_or_else(|| Err(Error::msg(format!("not a repository (or any parent): {}", start.display()))))
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Path mapper with the roots of this repository and device (`.p2pvcroots.toml`, `.p2pvc/local/roots.toml`).
    /// Commits store canonical file content; checkout expands it back to this device's paths.
    pub fn mapper(&self) -> Result<p2pvc_pathmap::PathMapper> {
        Ok(p2pvc_pathmap::PathMapper::load(&self.root)?)
    }

    pub(crate) fn put_obj<T: Serialize>(&self, value: &T) -> Result<ChunkId> {
        Ok(self.store.put(&encode(value)?)?)
    }

    pub(crate) fn get_obj<T: DeserializeOwned>(&self, id: &ChunkId) -> Result<T> {
        decode(&self.store.get(id)?)
    }

    pub fn read_commit(&self, id: &ChunkId) -> Result<Commit> {
        self.get_obj(id)
    }

    /// Flattens a tree into `path -> file`, validating every name read back from storage.
    fn flatten_tree(&self, id: &ChunkId, prefix: &str, depth: usize, out: &mut Files, budget: &mut usize) -> Result<()> {
        if depth > MAX_DEPTH {
            return Err(Error::Format("tree too deep".into()));
        }
        let tree: Tree = self.get_obj(id)?;
        for e in tree.entries {
            *budget = budget.checked_sub(1).ok_or_else(|| Error::Format("tree has too many entries".into()))?;
            let name = match sanitize_rel_path(&e.name) {
                Some((n, segs)) if segs.len() == 1 && n == e.name => n,
                _ => return Err(Error::Format(format!("unsafe path in tree: {:?}", e.name))),
            };
            let path = if prefix.is_empty() { name } else { format!("{prefix}/{name}") };
            match e.kind {
                Kind::File => {
                    out.insert(path, FileMeta { blob: e.id, exec: e.exec });
                }
                Kind::Dir => self.flatten_tree(&e.id, &path, depth + 1, out, budget)?,
            }
        }
        Ok(())
    }

    pub(crate) fn commit_files(&self, commit: &ChunkId) -> Result<Files> {
        self.commit_files_limited(commit, MAX_TREE_ENTRIES)
    }

    /// [`commit_files`](Self::commit_files) with an injectable entry limit.
    pub(crate) fn commit_files_limited(&self, commit: &ChunkId, max_entries: usize) -> Result<Files> {
        let mut out = Files::new();
        self.flatten_tree(&self.read_commit(commit)?.tree, "", 0, &mut out, &mut max_entries.clone())?;
        Ok(out)
    }

    pub(crate) fn head_files(&self) -> Result<Files> {
        self.head_commit()?.map_or_else(|| Ok(Files::new()), |c| self.commit_files(&c))
    }

    /// Builds and stores the tree objects for `files`; returns the root tree id.
    pub(crate) fn write_tree(&self, files: &Files) -> Result<ChunkId> {
        #[derive(Default)]
        struct Node {
            files: BTreeMap<String, FileMeta>,
            dirs: BTreeMap<String, Node>,
        }
        let mut root = Node::default();
        for (path, meta) in files {
            let mut node = &mut root;
            let mut parts = path.split('/').peekable();
            while let Some(part) = parts.next() {
                if parts.peek().is_some() {
                    node = node.dirs.entry(part.to_string()).or_default();
                } else {
                    node.files.insert(part.to_string(), *meta);
                }
            }
        }
        fn store(repo: &Repo, node: &Node) -> Result<ChunkId> {
            let mut entries = Vec::new();
            for (name, m) in &node.files {
                entries.push(TreeEntry { name: name.clone(), kind: Kind::File, exec: m.exec, id: m.blob });
            }
            for (name, sub) in &node.dirs {
                entries.push(TreeEntry { name: name.clone(), kind: Kind::Dir, exec: false, id: store(repo, sub)? });
            }
            entries.sort_by(|a, b| a.name.cmp(&b.name));
            repo.put_obj(&Tree { entries })
        }
        store(self, &root)
    }

    /// Working-tree changes relative to HEAD. Updates the scan cache as a side effect.
    pub fn status(&self) -> Result<Status> {
        let scan = self.scan()?;
        index::save(&self.meta, &scan.index)?;
        Ok(diff(&self.head_files()?, &scan.files))
    }

    /// Like [`status`](Self::status), also reporting how many files had to be hashed.
    pub fn status_with_stats(&self) -> Result<(Status, crate::ScanStats)> {
        let scan = self.scan()?;
        index::save(&self.meta, &scan.index)?;
        Ok((diff(&self.head_files()?, &scan.files), scan.stats))
    }

    /// Snapshots the whole working tree as a new commit on the current branch (or detached HEAD).
    pub fn commit(&self, message: &str, author: &str) -> Result<ChunkId> {
        self.commit_with(message, author, None)
    }

    /// Like [`commit`](Self::commit); when `signer` is given, the commit carries `signer(payload)` (hex) as its
    /// signature, where `author` is expected to be the signer's public key in hex.
    pub fn commit_with(&self, message: &str, author: &str, signer: Option<&dyn Fn(&[u8]) -> String>) -> Result<ChunkId> {
        let scan = self.scan()?;
        let parent = self.head_commit()?;
        let merge = self.merge_state()?;
        let mut parents: Vec<ChunkId> = parent.into_iter().collect();
        if let Some(m) = &merge {
            let open: Vec<&str> = m.conflicts.iter().filter(|c| !c.resolved).map(|c| c.path.as_str()).collect();
            if !open.is_empty() {
                return Err(Error::msg(format!("unresolved merge conflicts: {} (p2pvc resolve <path> --ours|--theirs)", open.join(", "))));
            }
            if parent != Some(m.ours) {
                return Err(Error::msg("HEAD moved during the merge; use merge --abort"));
            }
            parents.push(m.theirs);
        } else if let Some(old) = parent.map(|p| self.commit_files(&p)).transpose()? {
            // Lockable files can only be changed by the holder of their lock.
            self.lock_policy()?.check_commit(self, &old, &scan.files, &author.to_ascii_lowercase())?;
        }
        let tree = self.write_tree(&scan.files)?;
        let unchanged = match parent {
            Some(p) => merge.is_none() && self.read_commit(&p)?.tree == tree,
            None => scan.files.is_empty(),
        };
        if unchanged {
            return Err(Error::msg("nothing to commit"));
        }
        let id = self.make_commit(tree, parents, message, author, signer)?;
        self.clear_merge_state();
        index::save(&self.meta, &scan.index)?;
        Ok(id)
    }

    /// Stores a commit with the given parents and moves the current branch (or detached HEAD) to it.
    pub(crate) fn make_commit(&self, tree: ChunkId, parents: Vec<ChunkId>, message: &str, author: &str, signer: Option<&dyn Fn(&[u8]) -> String>) -> Result<ChunkId> {
        let time = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64);
        let mut commit = Commit { tree, parents, author: author.into(), time, message: message.into(), sig: None };
        if let Some(sign) = signer {
            commit.sig = Some(sign(&commit.signing_payload()));
        }
        let id = self.put_obj(&commit)?;
        self.move_head(&id)?;
        Ok(id)
    }

    /// History reachable from HEAD, newest first.
    pub fn log(&self) -> Result<Vec<(ChunkId, Commit)>> {
        let mut out: Vec<(ChunkId, Commit)> = Vec::new();
        let mut seen = std::collections::HashSet::new();
        let mut pending: Vec<ChunkId> = self.head_commit()?.into_iter().collect();
        while let Some(id) = pending.pop() {
            if !seen.insert(id) {
                continue;
            }
            let c = self.read_commit(&id)?;
            pending.extend(&c.parents);
            out.push((id, c));
        }
        out.sort_by(|a, b| b.1.time.cmp(&a.1.time));
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tree_entry_limit_is_enforced() {
        let dir = tempfile::tempdir().unwrap();
        let repo = Repo::init(dir.path()).unwrap();
        for i in 0..5 {
            fs::write(dir.path().join(format!("f{i}.txt")), format!("{i}")).unwrap();
        }
        fs::create_dir(dir.path().join("d")).unwrap();
        fs::write(dir.path().join("d").join("x.txt"), "x").unwrap();
        let id = repo.commit("m", "t").unwrap();
        assert_eq!(repo.commit_files_limited(&id, 7).unwrap().len(), 6); // 5 files + folder + 1 nested file
        assert!(repo.commit_files_limited(&id, 6).is_err());
        assert_eq!(repo.commit_files(&id).unwrap().len(), 6);
    }
}
