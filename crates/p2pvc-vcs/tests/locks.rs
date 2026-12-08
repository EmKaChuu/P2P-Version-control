use p2pvc_vcs::{LockRecord, Repo};
use std::fs;
use std::path::Path;

const ME: &str = "aa";
const OTHER: &str = "bb";

fn write(root: &Path, rel: &str, data: &[u8]) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, data).unwrap();
}

fn lock(path: &str, owner: &str, time: u64) -> LockRecord {
    LockRecord { path: path.into(), owner: owner.into(), time, sig: String::new() }
}

fn project() -> (tempfile::TempDir, Repo) {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repo::init(dir.path()).unwrap();
    repo.set_identity(ME);
    write(dir.path(), "art/model.bin", &[0, 1, 2, 3, 4]);
    write(dir.path(), "notes.txt", b"text\n");
    repo.commit("first", ME).unwrap();
    repo.refresh_permissions().unwrap();
    (dir, repo)
}

#[test]
fn binaries_are_read_only_until_locked_and_text_is_free() {
    let (dir, repo) = project();
    assert!(repo.is_read_only("art/model.bin"), "a binary nobody locked is read-only");
    assert!(!repo.is_read_only("notes.txt"), "text is merged, not locked");
    assert!(fs::write(dir.path().join("art/model.bin"), [9, 9]).is_err(), "the read-only attribute really blocks writes");

    // my lock makes it writable and lets me commit
    assert!(repo.put_lock(&lock("art/model.bin", ME, 100)).unwrap());
    assert!(!repo.is_read_only("art/model.bin"));
    fs::write(dir.path().join("art/model.bin"), [9, 9, 0]).unwrap();
    repo.commit("edit", ME).unwrap();

    // releasing it makes the file read-only again
    assert!(repo.remove_lock("art/model.bin", Some(ME)).unwrap());
    assert!(repo.is_read_only("art/model.bin"));
}

#[test]
fn commit_refuses_lockable_files_without_my_lock() {
    let (dir, repo) = project();
    // edit while holding the lock, then lose it before committing
    repo.put_lock(&lock("art/model.bin", ME, 100)).unwrap();
    fs::write(dir.path().join("art/model.bin"), [7, 7, 0]).unwrap();
    repo.remove_lock("art/model.bin", None).unwrap();
    let err = repo.commit("sneaky", ME).unwrap_err().to_string();
    assert!(err.contains("art/model.bin") && err.contains("lock"), "{err}");

    // somebody else's lock (first seen) wins and blocks me
    assert!(repo.put_lock(&lock("art/model.bin", OTHER, 50)).unwrap());
    assert!(!repo.put_lock(&lock("art/model.bin", ME, 10)).unwrap(), "even a backdated lock loses");
    let err = repo.commit("blocked", ME).unwrap_err().to_string();
    assert!(err.contains("locked by"), "{err}");
    // the lock holder may commit the file
    repo.commit("owner commits", OTHER).unwrap();
}

#[test]
fn attributes_choose_what_is_lockable() {
    let dir = tempfile::tempdir().unwrap();
    let repo = Repo::init(dir.path()).unwrap();
    repo.set_identity(ME);
    write(dir.path(), ".p2pvcattributes", b"*.bin -lockable\n*.txt lockable\nraw/** binary\n");
    write(dir.path(), "free.bin", &[0, 1, 0]);
    write(dir.path(), "locked.txt", b"words\n");
    write(dir.path(), "raw/data.dat", b"looks like text but is marked binary\n");
    write(dir.path(), "plain.txt2", b"nothing special\n");
    repo.commit("c", ME).unwrap();
    repo.refresh_permissions().unwrap();
    assert!(!repo.is_read_only("free.bin"));
    assert!(repo.is_read_only("locked.txt"));
    assert!(repo.is_read_only("raw/data.dat"));
    assert!(!repo.is_read_only("plain.txt2"));
}

#[test]
fn checkout_replaces_and_removes_read_only_files() {
    let (dir, repo) = project();
    repo.create_branch("other").unwrap();
    repo.set_identity(ME);
    repo.put_lock(&lock("art/model.bin", ME, 1)).unwrap();
    fs::write(dir.path().join("art/model.bin"), [5, 5, 0]).unwrap();
    write(dir.path(), "art/second.bin", &[1, 0, 1]);
    repo.put_lock(&lock("art/second.bin", ME, 1)).unwrap();
    repo.commit("second", ME).unwrap();
    repo.remove_lock("art/model.bin", None).unwrap();
    repo.remove_lock("art/second.bin", None).unwrap();
    assert!(repo.is_read_only("art/model.bin") && repo.is_read_only("art/second.bin"));
    // going back replaces the read-only binary and deletes the read-only one
    repo.switch_branch("other", false).unwrap();
    assert_eq!(fs::read(dir.path().join("art/model.bin")).unwrap(), [0, 1, 2, 3, 4]);
    assert!(!dir.path().join("art/second.bin").exists());
    assert!(repo.is_read_only("art/model.bin"));
    repo.switch_branch("main", false).unwrap();
    assert_eq!(fs::read(dir.path().join("art/model.bin")).unwrap(), [5, 5, 0]);
}
