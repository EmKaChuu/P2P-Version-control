use p2pvc_vcs::Repo;
use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};

fn write(root: &Path, rel: &str, data: &[u8]) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, data).unwrap();
}

/// Moves mtimes into the past so the scan cache trusts them (recent mtimes are "racy").
fn age(root: &Path, rels: &[&str]) {
    let old = SystemTime::now() - Duration::from_secs(3600);
    for rel in rels {
        fs::OpenOptions::new().write(true).open(root.join(rel)).unwrap().set_modified(old).unwrap();
    }
}

fn random_bytes(len: usize, mut seed: u64) -> Vec<u8> {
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

fn snapshot(root: &Path) -> Vec<(String, Vec<u8>)> {
    fn walk(dir: &Path, root: &Path, out: &mut Vec<(String, Vec<u8>)>) {
        for e in fs::read_dir(dir).unwrap() {
            let p = e.unwrap().path();
            if p.file_name().unwrap() == ".p2pvc" {
                continue;
            }
            if p.is_dir() {
                walk(&p, root, out);
            } else {
                out.push((p.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/"), fs::read(&p).unwrap()));
            }
        }
    }
    let mut out = Vec::new();
    walk(root, root, &mut out);
    out.sort();
    out
}

#[test]
fn commit_checkout_roundtrip_with_nested_dirs_and_binary() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repo = Repo::init(root).unwrap();
    write(root, "readme.txt", b"hello\n");
    write(root, "src/a/b/deep.rs", b"fn main() {}\n");
    write(root, "src/lib.rs", b"// lib\n");
    let blob = random_bytes(3 * 1024 * 1024 + 17, 5);
    write(root, "assets/bin/model.dat", &blob);
    write(root, "empty.bin", b"");
    let first = snapshot(root);
    let c1 = repo.commit("first", "tester").unwrap();
    assert!(repo.status().unwrap().is_clean());

    // second commit on a new branch with changes
    repo.create_branch("work").unwrap();
    repo.switch_branch("work", false).unwrap();
    write(root, "readme.txt", b"changed\n");
    fs::remove_file(root.join("src/a/b/deep.rs")).unwrap();
    write(root, "new/file.txt", b"new");
    let c2 = repo.commit("second", "tester").unwrap();
    let second = snapshot(root);
    assert_ne!(first, second);
    assert_eq!(repo.log().unwrap().iter().map(|(id, _)| *id).collect::<Vec<_>>().len(), 2);
    assert_eq!(repo.read_commit(&c2).unwrap().parents, vec![c1]);

    // back to main: the first snapshot is restored exactly (deleted dirs pruned, new files gone)
    repo.switch_branch("main", false).unwrap();
    assert_eq!(snapshot(root), first);
    assert!(!root.join("new").exists());
    assert!(repo.status().unwrap().is_clean());

    // detached checkout of a commit id, then back to the branch
    repo.checkout(&c2.to_hex(), false).unwrap();
    assert_eq!(snapshot(root), second);
    repo.checkout("work", false).unwrap();
    assert_eq!(snapshot(root), second);
    let names: Vec<_> = repo.branches().unwrap();
    assert_eq!(names, vec![("main".to_string(), false), ("work".to_string(), true)]);
}

#[test]
fn status_detects_add_modify_delete() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repo = Repo::init(root).unwrap();
    write(root, "keep.txt", b"keep");
    write(root, "edit.txt", b"v1");
    write(root, "sub/gone.txt", b"bye");
    assert_eq!(repo.status().unwrap().added.len(), 3);
    repo.commit("c", "t").unwrap();

    write(root, "edit.txt", b"v2 longer");
    fs::remove_file(root.join("sub/gone.txt")).unwrap();
    write(root, "sub/fresh.txt", b"fresh");
    let st = repo.status().unwrap();
    assert_eq!(st.modified, vec!["edit.txt"]);
    assert_eq!(st.deleted, vec!["sub/gone.txt"]);
    assert_eq!(st.added, vec!["sub/fresh.txt"]);
}

#[test]
fn checkout_refuses_dirty_tree_unless_forced() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repo = Repo::init(root).unwrap();
    write(root, "f.txt", b"one");
    repo.commit("c1", "t").unwrap();
    repo.create_branch("other").unwrap();
    write(root, "f.txt", b"two");
    assert!(repo.switch_branch("other", false).is_err());
    assert_eq!(fs::read(root.join("f.txt")).unwrap(), b"two");
    repo.switch_branch("other", true).unwrap();
    assert_eq!(fs::read(root.join("f.txt")).unwrap(), b"one");
    assert!(repo.commit("nothing", "t").is_err());
    assert!(repo.switch_branch("missing", false).is_err());
    assert!(repo.create_branch("other").is_err());
    assert!(repo.create_branch("../evil").is_err());
}

#[test]
fn index_cache_skips_rehash() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repo = Repo::init(root).unwrap();
    write(root, "a.txt", b"aaa");
    write(root, "b/c.txt", b"ccc");
    age(root, &["a.txt", "b/c.txt"]);
    let (_, s1) = repo.status_with_stats().unwrap();
    assert_eq!((s1.hashed, s1.cached), (2, 0));
    let (_, s2) = repo.status_with_stats().unwrap();
    assert_eq!((s2.hashed, s2.cached), (0, 2));

    // a changed size is detected even with an identical mtime
    write(root, "a.txt", b"aaaa");
    age(root, &["a.txt"]);
    let (st, s3) = repo.status_with_stats().unwrap();
    assert_eq!((s3.hashed, s3.cached), (1, 1));
    assert_eq!(st.added.len(), 2);
}

#[test]
fn ignore_rules() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repo = Repo::init(root).unwrap();
    write(root, ".p2pvcignore", b"*.tmp\nbuild/\n");
    write(root, "a.txt", b"a");
    write(root, "x.tmp", b"t");
    write(root, "build/out.bin", b"o");
    write(root, "sub/y.tmp", b"t");
    write(root, "sub/keep.txt", b"k");
    // .p2pvc itself is never tracked
    let st = repo.status().unwrap();
    assert_eq!(st.added, vec![".p2pvcignore", "a.txt", "sub/keep.txt"]);
    repo.commit("c", "t").unwrap();
    assert!(repo.status().unwrap().is_clean());
}

#[test]
fn discover_finds_parent_repo() {
    let dir = tempfile::tempdir().unwrap();
    Repo::init(dir.path()).unwrap();
    fs::create_dir_all(dir.path().join("a/b")).unwrap();
    assert_eq!(Repo::discover(dir.path().join("a/b")).unwrap().root(), dir.path());
    assert!(Repo::init(dir.path()).is_err());
}

/// Creates a directory link (symlink, or a symlink to a folder on Windows); `false` when not permitted.
fn make_dir_link(target: &Path, link: &Path) -> bool {
    #[cfg(windows)]
    let r = std::os::windows::fs::symlink_dir(target, link).or_else(|_| {
        // a junction needs no privilege
        let ok = std::process::Command::new("cmd").arg("/C").arg("mklink").arg("/J").arg(link).arg(target).output().is_ok_and(|o| o.status.success());
        if ok { Ok(()) } else { Err(std::io::Error::other("mklink failed")) }
    });
    #[cfg(unix)]
    let r = std::os::unix::fs::symlink(target, link);
    r.is_ok()
}

#[test]
fn checkout_never_writes_or_deletes_through_linked_folders() {
    let dir = tempfile::tempdir().unwrap();
    let outside = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repo = Repo::init(root).unwrap();
    write(root, "keep.txt", b"k");
    let c0 = repo.commit("base", "t").unwrap();
    write(root, "d/a.txt", b"one");
    let c1 = repo.commit("one", "t").unwrap();
    write(root, "d/a.txt", b"two");
    repo.commit("two", "t").unwrap();
    // replace the folder by a link to a folder outside of the working tree
    fs::remove_dir_all(root.join("d")).unwrap();
    fs::write(outside.path().join("a.txt"), b"precious").unwrap();
    if !make_dir_link(outside.path(), &root.join("d")) {
        eprintln!("SKIPPED: cannot create links");
        return; // no privilege to create links on this machine
    }
    // writing: restoring d/a.txt must be refused and leave the outside file alone
    assert!(repo.checkout(&c1.to_hex(), true).is_err());
    assert_eq!(fs::read(outside.path().join("a.txt")).unwrap(), b"precious");
    // deleting: a commit without d/a.txt must not delete the file behind the link
    assert!(repo.checkout(&c0.to_hex(), true).is_err());
    assert_eq!(fs::read(outside.path().join("a.txt")).unwrap(), b"precious");
}
