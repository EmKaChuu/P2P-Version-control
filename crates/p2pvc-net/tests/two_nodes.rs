//! Two (three) nodes on a private DHT on 127.0.0.1: clone, path rewriting, conflicts and an incremental pull over
//! the real swarm (peeroxide: DHT lookup, Noise stream, protomux). No public network is used.

mod common;

use common::*;
use p2pvc_net::friends::Friends;
use p2pvc_net::node::{local_dht, local_swarm_config, Node};
use p2pvc_net::policy::RepoPolicy;
use p2pvc_net::sync::{clone_repo, commit_signed, pull, CloneOptions};
use p2pvc_vcs::{Advance, Repo};
use std::fs;
use std::sync::Arc;
use std::time::Duration;

/// A bootstrap node and two more DHT nodes on 127.0.0.1; keep the runtime and nodes alive for the test.
async fn testnet() -> (libudx::UdxRuntime, Vec<peeroxide_dht::hyperdht::HyperDhtHandle>, Vec<String>) {
    let rt = libudx::UdxRuntime::new().unwrap();
    let (_, bootstrap_node, _) = peeroxide_dht::hyperdht::spawn(&rt, local_dht(vec![])).await.unwrap();
    let bootstrap = vec![format!("127.0.0.1:{}", bootstrap_node.local_port().await.unwrap())];
    let mut nodes = vec![bootstrap_node];
    for _ in 0..2 {
        let (_, node, _) = peeroxide_dht::hyperdht::spawn(&rt, local_dht(bootstrap.clone())).await.unwrap();
        node.bootstrapped().await.unwrap();
        nodes.push(node);
    }
    (rt, nodes, bootstrap)
}

fn opts(folder: &std::path::Path, repo_id: [u8; 32], inviter: &str, timeout: u64) -> CloneOptions {
    CloneOptions {
        folder: folder.to_path_buf(),
        repo_id,
        pinned: vec![inviter.to_string()],
        genesis: None,
        force: false,
        roots: vec![("LIB".into(), r"E:\work\proj".into())],
        timeout: Duration::from_secs(timeout),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn clone_conflicts_and_incremental_pull_over_a_local_testnet() {
    let (_rt, _dht, bootstrap) = testnet().await;
    let (ia, ib, ic) = (identity(0xa1), identity(0xb2), identity(0xc3));
    let (da, ha, hb, hc, work) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (repo_a, first, info) = project(da.path(), &ia, &[&ib]);
    let repo_id = info.repo_id_bytes();
    // A trusts B and C as friends, but only B is a member. B trusts A.
    Friends::open(ha.path()).add(&ib.id(), "B").unwrap();
    Friends::open(ha.path()).add(&ic.id(), "C").unwrap();
    Friends::open(hb.path()).add(&ia.id(), "A").unwrap();
    Friends::open(hc.path()).add(&ia.id(), "A").unwrap();

    let node_a = Node::start(ia.clone(), local_swarm_config(bootstrap.clone())).await.unwrap();
    let policy_a = RepoPolicy { root: Some(da.path().to_path_buf()), home: ha.path().to_path_buf(), own_id: ia.id(), pinned: vec![] };
    let _handle_a = node_a.join(repo_id, Arc::new(policy_a), Some(provider(&repo_a))).await.unwrap();

    // B clones into a new folder with its own LIB root.
    let node_b = Node::start(ib.clone(), local_swarm_config(bootstrap.clone())).await.unwrap();
    let folder_b = work.path().join("b-project");
    let report = clone_repo(&node_b, hb.path(), opts(&folder_b, repo_id, &ia.id(), 40)).await.expect("clone");
    assert_eq!((report.branch.as_str(), report.tip), ("main", first));
    assert_eq!(files(&folder_b), files(da.path()));
    assert_eq!(fs::read(folder_b.join("assets/model.bin")).unwrap(), random_bytes(6 * 1024 * 1024, 42));
    assert_eq!(fs::read_to_string(folder_b.join("cfg.ini")).unwrap(), "datadir=E:/work/proj/data\nbuild=C:/buildbot/work\n");
    assert_eq!(fs::read_to_string(da.path().join("cfg.ini")).unwrap(), "datadir=D:/proj/data\nbuild=C:/buildbot/work\n");
    let repo_b = Arc::new(Repo::open(&folder_b).unwrap());
    assert!(repo_b.status().unwrap().is_clean());
    assert_eq!(repo_b.head_commit().unwrap(), Some(first));

    // A non-empty folder that differs from the repository is refused, and left exactly as it was.
    let folder_c = work.path().join("existing");
    write(&folder_c, "readme.txt", b"my own readme\n");
    write(&folder_c, "keep.txt", b"unrelated\n");
    let err = clone_repo(&node_b, hb.path(), opts(&folder_c, repo_id, &ia.id(), 40)).await.expect_err("conflict");
    assert!(err.to_string().contains("differ"), "{err}");
    assert_eq!(fs::read_to_string(folder_c.join("readme.txt")).unwrap(), "my own readme\n");
    assert!(!folder_c.join(".p2pvc").exists(), "a refused clone leaves no repository behind");
    // identical files are fine; --force overwrites the differing one and keeps unrelated files
    let mut forced = opts(&folder_c, repo_id, &ia.id(), 40);
    forced.force = true;
    clone_repo(&node_b, hb.path(), forced).await.expect("forced clone");
    assert_eq!(fs::read_to_string(folder_c.join("readme.txt")).unwrap(), "hello\n");
    assert_eq!(fs::read_to_string(folder_c.join("keep.txt")).unwrap(), "unrelated\n");

    // An invite that carries a different genesis pins it first: the peer's real history is rejected, nothing is left.
    let mut wrong = opts(&work.path().join("wrong-genesis"), repo_id, &ia.id(), 40);
    wrong.genesis = Some([0xee; 32]);
    let err = clone_repo(&node_b, hb.path(), wrong).await.expect_err("wrong genesis");
    assert!(err.to_string().contains("genesis"), "{err}");
    assert!(!work.path().join("wrong-genesis").exists());
    // The right genesis (the repository's root commit) clones normally.
    let root = repo_a.read_commit(&first).unwrap().parents.first().copied().unwrap_or(first);
    let mut right = opts(&work.path().join("right-genesis"), repo_id, &ia.id(), 40);
    right.genesis = Some(root.0);
    clone_repo(&node_b, hb.path(), right).await.expect("clone with the right genesis");

    // C is A's friend but not a member: A never admits it.
    let node_c = Node::start(ic.clone(), local_swarm_config(bootstrap.clone())).await.unwrap();
    let err = clone_repo(&node_c, hc.path(), opts(&work.path().join("c-project"), repo_id, &ia.id(), 6)).await.expect_err("non-member");
    assert!(err.to_string().contains("no trusted peer"), "{err}");
    assert!(!work.path().join("c-project").exists());
    node_c.shutdown().await;

    // A commits again; B pulls only the difference.
    write(da.path(), "notes.txt", b"new notes\n");
    let second = commit_signed(&repo_a, &ia, "second").unwrap();
    let policy_b = RepoPolicy { root: Some(folder_b.clone()), home: hb.path().to_path_buf(), own_id: ib.id(), pinned: vec![] };
    let handle_b = node_b.join(repo_id, Arc::new(policy_b), None).await.unwrap();
    let (report, updates) = pull(&repo_b, &handle_b.peers, Duration::from_secs(40), false).await.expect("pull");
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!((report.stats.commits, report.stats.blobs, report.stats.chunks), (1, 1, 1));
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].outcome, Ok(Advance::FastForward));
    assert_eq!(repo_b.head_commit().unwrap(), Some(second));
    assert_eq!(fs::read_to_string(folder_b.join("notes.txt")).unwrap(), "new notes\n");
    assert!(repo_b.status().unwrap().is_clean());

    node_b.shutdown().await;
    node_a.shutdown().await;
}
