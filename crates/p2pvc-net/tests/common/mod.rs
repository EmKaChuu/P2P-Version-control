#![allow(dead_code)]

use p2pvc_chunkstore::ChunkId;
use p2pvc_net::identity::Identity;
use p2pvc_net::policy::RepoProvider;
use p2pvc_net::repoinfo::{RepoInfo, Role};
use p2pvc_net::session::Provider;
use p2pvc_net::sync::commit_signed;
use p2pvc_vcs::Repo;
use std::fs;
use std::path::Path;
use std::sync::Arc;

pub fn write(root: &Path, rel: &str, data: &[u8]) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, data).unwrap();
}

/// Deterministic pseudo-random bytes (xorshift).
pub fn random_bytes(len: usize, mut seed: u64) -> Vec<u8> {
    let mut out = Vec::with_capacity(len + 8);
    while out.len() < len {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        out.extend_from_slice(&seed.to_le_bytes());
    }
    out.truncate(len);
    out
}

pub fn identity(seed: u8) -> Arc<Identity> {
    Arc::new(Identity::from_seed([seed; 32]))
}

/// A repository with nested text files, a binary and a path-bearing config, owned by `owner`; `members` are added
/// (with write access) before the first commit. Returns the repository and its commit.
pub fn project(dir: &Path, owner: &Identity, members: &[&Identity]) -> (Arc<Repo>, ChunkId, RepoInfo) {
    let repo = Repo::init(dir).unwrap();
    let mut info = RepoInfo::ensure(dir, &owner.id()).unwrap();
    for m in members {
        info.set_member(&m.id(), Role::Write).unwrap();
    }
    info.save(dir).unwrap();
    p2pvc_pathmap::set_local_root(dir, "LIB", r"D:\proj").unwrap();
    write(dir, "readme.txt", b"hello\n");
    write(dir, "src/deep/er/main.rs", b"fn main() {}\n");
    write(dir, "src/lib.rs", b"// lib\n");
    write(dir, "cfg.ini", b"datadir=D:/proj/data\nbuild=C:/buildbot/work\n");
    write(dir, "assets/model.bin", &random_bytes(6 * 1024 * 1024, 42));
    let id = commit_signed(&repo, owner, "first").unwrap();
    (Arc::new(repo), id, info)
}

pub fn provider(repo: &Arc<Repo>) -> Arc<dyn Provider> {
    Arc::new(RepoProvider { repo: repo.clone() })
}

/// Sorted relative paths of all files below `root`, ignoring the `.p2pvc` folder.
pub fn files(root: &Path) -> Vec<String> {
    fn walk(dir: &Path, prefix: &str, out: &mut Vec<String>) {
        for e in fs::read_dir(dir).unwrap() {
            let e = e.unwrap();
            let name = e.file_name().to_string_lossy().into_owned();
            if prefix.is_empty() && name == ".p2pvc" {
                continue;
            }
            let rel = if prefix.is_empty() { name } else { format!("{prefix}/{name}") };
            if e.path().is_dir() {
                walk(&e.path(), &rel, out);
            } else {
                out.push(rel);
            }
        }
    }
    let mut out = Vec::new();
    walk(root, "", &mut out);
    out.sort();
    out
}
