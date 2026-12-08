//! Path mapping through commit, status and checkout, including a "second device" with other roots.

use p2pvc_pathmap::set_local_root;
use p2pvc_vcs::Repo;
use std::fs;
use std::path::Path;
use std::time::{Duration, SystemTime};

fn write(root: &Path, rel: &str, data: &[u8]) {
    let p = root.join(rel);
    fs::create_dir_all(p.parent().unwrap()).unwrap();
    fs::write(p, data).unwrap();
}

fn copy_dir(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for e in fs::read_dir(from).unwrap() {
        let e = e.unwrap();
        let dest = to.join(e.file_name());
        if e.path().is_dir() {
            copy_dir(&e.path(), &dest);
        } else {
            fs::copy(e.path(), dest).unwrap();
        }
    }
}

fn fwd(p: &Path) -> String {
    p.to_string_lossy().replace('\\', "/")
}

fn age(root: &Path, rels: &[&str]) {
    let old = SystemTime::now() - Duration::from_secs(3600);
    for rel in rels {
        fs::OpenOptions::new().write(true).open(root.join(rel)).unwrap().set_modified(old).unwrap();
    }
}

#[test]
fn paths_are_remapped_between_devices() {
    let (dir_a, dir_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b) = (dir_a.path(), dir_b.path());

    // Device A: LIB = D:\proj, the repository lives in a temp folder.
    let repo_a = Repo::init(a).unwrap();
    set_local_root(a, "LIB", r"D:\proj").unwrap();
    let ini = format!("datadir=D:/proj/data\nself={}/x.txt\nbuild=C:/buildbot/work\n", fwd(a));
    let json = r#"{"lib":"D:\\proj\\models\\a.fbx","docs":"https://example.com/x"}"#;
    let mut bin = b"\0\0D:\\proj\\bin\\tool.dll\0C:\\buildbot\\out.pdb\0".to_vec();
    bin.extend_from_slice(&[0xff; 64]);
    write(a, "cfg.ini", ini.as_bytes());
    write(a, "sub/conf.json", json.as_bytes());
    write(a, "tool.bin", &bin);
    write(a, "plain.txt", b"nothing to map\n");
    repo_a.commit("first", "tester").unwrap();
    assert!(repo_a.status().unwrap().is_clean());
    // device A keeps its own paths on disk
    assert_eq!(fs::read(a.join("cfg.ini")).unwrap(), ini.as_bytes());

    // Device B gets the objects (stand-in for the network) and other roots.
    let repo_b = Repo::init(b).unwrap();
    copy_dir(&a.join(".p2pvc").join("objects"), &b.join(".p2pvc").join("objects"));
    fs::copy(a.join(".p2pvc/refs/heads/main"), b.join(".p2pvc/refs/heads/main")).unwrap();
    set_local_root(b, "LIB", r"E:\work\proj").unwrap();
    repo_b.checkout("main", true).unwrap();

    let ini_b = fs::read_to_string(b.join("cfg.ini")).unwrap();
    assert_eq!(ini_b, format!("datadir=E:/work/proj/data\nself={}/x.txt\nbuild=C:/buildbot/work\n", fwd(b)));
    let json_b = fs::read_to_string(b.join("sub/conf.json")).unwrap();
    assert_eq!(json_b, r#"{"lib":"E:\\work\\proj\\models\\a.fbx","docs":"https://example.com/x"}"#);
    assert_eq!(fs::read(b.join("tool.bin")).unwrap(), bin, "binaries are restored byte for byte");
    assert_eq!(fs::read(b.join("plain.txt")).unwrap(), b"nothing to map\n");

    // the rewritten paths are not user changes on B ...
    assert!(repo_b.status().unwrap().is_clean());
    // ... and a real edit on B commits and comes back to A with A's paths
    let edited = ini_b.replace("build=C:/buildbot/work", "build=C:/buildbot/other");
    write(b, "cfg.ini", edited.as_bytes());
    assert_eq!(repo_b.status().unwrap().modified, vec!["cfg.ini"]);
    let second = repo_b.commit("second", "tester").unwrap();
    copy_dir(&b.join(".p2pvc").join("objects"), &a.join(".p2pvc").join("objects"));
    fs::write(a.join(".p2pvc/refs/heads/main"), format!("{}\n", second.to_hex())).unwrap();
    repo_a.checkout("main", true).unwrap();
    assert_eq!(fs::read_to_string(a.join("cfg.ini")).unwrap(), format!("datadir=D:/proj/data\nself={}/x.txt\nbuild=C:/buildbot/other\n", fwd(a)));
    assert!(repo_a.status().unwrap().is_clean());
}

#[test]
fn remapping_invalidates_the_scan_cache() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let repo = Repo::init(root).unwrap();
    set_local_root(root, "LIB", r"D:\proj").unwrap();
    write(root, "a.txt", b"x=D:/proj/a\n");
    write(root, "b.txt", b"plain");
    age(root, &["a.txt", "b.txt", ".p2pvcroots.toml"]);
    assert_eq!(repo.status_with_stats().unwrap().1.hashed, 3);
    let (_, stats) = repo.status_with_stats().unwrap();
    assert_eq!((stats.hashed, stats.cached), (0, 3));
    set_local_root(root, "LIB", r"E:\elsewhere").unwrap();
    let (st, stats) = repo.status_with_stats().unwrap();
    assert_eq!((stats.hashed, stats.cached), (3, 0));
    assert_eq!(st.added.len(), 3); // a.txt, b.txt and the versioned .p2pvcroots.toml
}

#[test]
fn unmapped_token_survives_checkout_and_status() {
    let (dir_a, dir_b) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (a, b) = (dir_a.path(), dir_b.path());
    let repo_a = Repo::init(a).unwrap();
    set_local_root(a, "LIB", r"D:\proj").unwrap();
    write(a, "x.cfg", b"p=D:/proj/a.txt\n");
    repo_a.commit("c", "t").unwrap();

    // device B receives the LIB declaration but has not mapped it yet
    let repo_b = Repo::init(b).unwrap();
    copy_dir(&a.join(".p2pvc").join("objects"), &b.join(".p2pvc").join("objects"));
    fs::copy(a.join(".p2pvc/refs/heads/main"), b.join(".p2pvc/refs/heads/main")).unwrap();
    // the declaration travels with the repository (.p2pvcroots.toml), nothing to declare on B
    repo_b.checkout("main", true).unwrap();
    assert_eq!(p2pvc_pathmap::RootMap::load(b).unwrap().unmapped(), vec!["LIB"]);
    assert_eq!(fs::read_to_string(b.join("x.cfg")).unwrap(), "p={LIB}/a.txt\n");
    assert!(repo_b.status().unwrap().is_clean());
}
