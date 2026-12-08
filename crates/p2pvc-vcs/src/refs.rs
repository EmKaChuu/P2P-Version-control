//! Branch refs and HEAD.

use crate::repo::{write_atomic, Repo};
use crate::{Error, Result};
use p2pvc_chunkstore::ChunkId;
use p2pvc_shared::rel_path::sanitize_rel_path;
use std::fs;
use std::path::{Path, PathBuf};

const SYMBOLIC_PREFIX: &str = "ref: refs/heads/";

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Head {
    /// HEAD follows a branch (which may not exist yet in a fresh repository).
    Branch(String),
    /// HEAD points straight at a commit.
    Detached(ChunkId),
}

/// Branch names are safe relative paths without a leading dot (dot files are our temp files).
pub fn valid_branch_name(name: &str) -> bool {
    sanitize_rel_path(name).is_some_and(|(n, segs)| n == name && !segs.iter().any(|s| s.starts_with('.')))
}

fn read_id(path: &Path) -> Result<Option<ChunkId>> {
    match fs::read_to_string(path) {
        Ok(s) => ChunkId::from_hex(s.trim()).map(Some).ok_or_else(|| Error::Format(format!("bad ref: {}", path.display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn collect_branches(dir: &Path, prefix: &str, out: &mut Vec<String>) -> Result<()> {
    let Ok(rd) = fs::read_dir(dir) else { return Ok(()) };
    for entry in rd {
        let entry = entry?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let full = if prefix.is_empty() { name } else { format!("{prefix}/{name}") };
        if entry.file_type()?.is_dir() {
            collect_branches(&entry.path(), &full, out)?;
        } else {
            out.push(full);
        }
    }
    Ok(())
}

impl Repo {
    fn branch_path(&self, name: &str) -> PathBuf {
        self.meta.join("refs").join("heads").join(name)
    }

    pub fn head(&self) -> Result<Head> {
        let text = fs::read_to_string(self.meta.join("HEAD"))?;
        let text = text.trim();
        if let Some(name) = text.strip_prefix(SYMBOLIC_PREFIX).filter(|n| valid_branch_name(n)) {
            return Ok(Head::Branch(name.to_string()));
        }
        ChunkId::from_hex(text).map(Head::Detached).ok_or_else(|| Error::Format("bad HEAD".into()))
    }

    pub(crate) fn write_head(&self, head: &Head) -> Result<()> {
        let text = match head {
            Head::Branch(n) => format!("{SYMBOLIC_PREFIX}{n}\n"),
            Head::Detached(id) => format!("{id}\n"),
        };
        Ok(write_atomic(&self.meta.join("HEAD"), text.as_bytes())?)
    }

    /// Commit that HEAD resolves to; `None` on a branch without commits.
    pub fn head_commit(&self) -> Result<Option<ChunkId>> {
        match self.head()? {
            Head::Branch(name) => self.branch_tip(&name),
            Head::Detached(id) => Ok(Some(id)),
        }
    }

    pub fn branch_tip(&self, name: &str) -> Result<Option<ChunkId>> {
        if !valid_branch_name(name) {
            return Ok(None);
        }
        read_id(&self.branch_path(name))
    }

    pub(crate) fn set_branch(&self, name: &str, id: &ChunkId) -> Result<()> {
        if !valid_branch_name(name) {
            return Err(Error::msg(format!("invalid branch name: {name}")));
        }
        let path = self.branch_path(name);
        fs::create_dir_all(path.parent().expect("branch path has a parent"))?;
        Ok(write_atomic(&path, format!("{id}\n").as_bytes())?)
    }

    /// Branch names (sorted) with a flag marking the current one.
    pub fn branches(&self) -> Result<Vec<(String, bool)>> {
        let mut names = Vec::new();
        collect_branches(&self.meta.join("refs").join("heads"), "", &mut names)?;
        names.sort();
        let current = match self.head()? {
            Head::Branch(n) => Some(n),
            Head::Detached(_) => None,
        };
        Ok(names.into_iter().map(|n| (current.as_deref() == Some(n.as_str()), n)).map(|(c, n)| (n, c)).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::valid_branch_name;

    #[test]
    fn branch_names() {
        for ok in ["main", "feature/x", "v1.2"] {
            assert!(valid_branch_name(ok), "{ok}");
        }
        for bad in ["", ".hidden", "a/../b", "/abs", "a\\b", "c:x", "a/.b"] {
            assert!(!valid_branch_name(bad), "{bad}");
        }
    }
}
