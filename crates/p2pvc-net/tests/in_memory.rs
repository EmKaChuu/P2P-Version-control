//! Handshake and sync over the in-process transport (no network): the same session code as on the real swarm.

mod common;

use common::*;
use p2pvc_chunkstore::ChunkId;
use p2pvc_net::friends::Friends;
use p2pvc_net::identity::{short_id, Identity};
use p2pvc_net::mem::{connect, mux_pair, Side};
use p2pvc_net::policy::{repo_topic, RepoPolicy};
use p2pvc_net::proto::{ref_payload, SignedRef};
use p2pvc_net::session::{establish, verify_refs, Admit, ConnInfo, Provider, RemotePeer, RepoCtx, StaticHub};
use p2pvc_net::sync::{commit_signed, fetch, update_branches};
use p2pvc_vcs::{Advance, Repo};
use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

const WAIT: Duration = Duration::from_secs(5);
const REPO_ID: [u8; 32] = [9; 32];

fn allow_all() -> Arc<dyn Admit> {
    Arc::new(|_: &str| -> Result<(), String> { Ok(()) })
}

fn side(identity: &Arc<Identity>, admit: Arc<dyn Admit>, provider: Option<Arc<dyn Provider>>, key: u8, joined: Arc<AtomicUsize>) -> Side {
    let ctx = Arc::new(RepoCtx {
        topic: repo_topic(&REPO_ID),
        repo_id: REPO_ID,
        admit,
        provider,
        on_peer: Box::new(move |_| {
            joined.fetch_add(1, Ordering::SeqCst);
        }),
    });
    Side { identity: identity.clone(), hub: Arc::new(StaticHub(vec![ctx])), transport_key: [key; 32], topics: vec![repo_topic(&REPO_ID)] }
}

fn plain_side(identity: &Arc<Identity>, admit: Arc<dyn Admit>, provider: Option<Arc<dyn Provider>>, key: u8) -> Side {
    side(identity, admit, provider, key, Arc::new(AtomicUsize::new(0)))
}

/// `(peer A as seen by B, peer B as seen by A)` after B connected to A.
async fn link(b: &Side, a: &Side) -> (Arc<RemotePeer>, Arc<RemotePeer>) {
    let (b_view, a_view) = connect(b, a, WAIT).await;
    (b_view.expect("initiator handshake"), a_view.expect("acceptor handshake"))
}

fn blob_chunks(repo: &Repo, commit: &ChunkId, path: &str) -> Vec<ChunkId> {
    let mut tree = repo.read_commit(commit).unwrap().tree;
    let parts: Vec<&str> = path.split('/').collect();
    for (i, part) in parts.iter().enumerate() {
        let e = repo.read_tree(&tree).unwrap().entries.into_iter().find(|e| e.name == *part).unwrap();
        if i + 1 == parts.len() {
            return repo.read_blob(&e.id).unwrap().chunks.iter().map(|c| c.id).collect();
        }
        tree = e.id;
    }
    unreachable!()
}

#[tokio::test]
async fn handshake_admits_a_member_who_is_a_friend() {
    let (ia, ib) = (identity(1), identity(2));
    let (da, ha, hb) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (_repo, _, _) = project(da.path(), &ia, &[&ib]);
    Friends::open(ha.path()).add(&ib.id(), "B").unwrap();
    Friends::open(hb.path()).add(&ia.id(), "A").unwrap();
    let policy_a = RepoPolicy { root: Some(da.path().to_path_buf()), home: ha.path().to_path_buf(), own_id: ia.id(), pinned: vec![] };
    let policy_b = RepoPolicy { root: None, home: hb.path().to_path_buf(), own_id: ib.id(), pinned: vec![] };
    let joined = Arc::new(AtomicUsize::new(0));
    let a = side(&ia, Arc::new(policy_a), None, 1, joined.clone());
    let b = plain_side(&ib, Arc::new(policy_b), None, 2);
    let (a_seen_by_b, b_seen_by_a) = link(&b, &a).await;
    assert_eq!(a_seen_by_b.id, ia.id());
    assert_eq!(b_seen_by_a.id, ib.id());
    assert_eq!(joined.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn handshake_rejects_a_non_member_and_a_non_friend() {
    let (ia, ib, ic) = (identity(1), identity(2), identity(3));
    let (da, ha, hc) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (_repo, _, _) = project(da.path(), &ia, &[&ib]);
    // C is A's friend but no member; B (a member) is not A's friend yet.
    Friends::open(ha.path()).add(&ic.id(), "C").unwrap();
    Friends::open(hc.path()).add(&ia.id(), "A").unwrap();
    let policy_a = RepoPolicy { root: Some(da.path().to_path_buf()), home: ha.path().to_path_buf(), own_id: ia.id(), pinned: vec![] };
    let joined = Arc::new(AtomicUsize::new(0));
    let a = side(&ia, Arc::new(policy_a), None, 1, joined.clone());
    let c = plain_side(&ic, allow_all(), None, 3);
    let (c_view, a_view) = connect(&c, &a, Duration::from_millis(800)).await;
    let why = a_view.err().expect("acceptor refuses a non-member").to_string();
    assert!(why.contains("not a member"), "{why}");
    assert!(c_view.is_err(), "the refused side gets no connection");

    let b = plain_side(&ib, allow_all(), None, 2);
    let (b_view, a_view) = connect(&b, &a, Duration::from_millis(800)).await;
    assert!(a_view.err().expect("a member that is no friend is refused").to_string().contains("not a friend"));
    assert!(b_view.is_err());
    assert_eq!(joined.load(Ordering::SeqCst), 0, "no refused peer reaches the repository");

    // once B is a friend, the same connection works
    Friends::open(ha.path()).add(&ib.id(), "B").unwrap();
    let (b_view, a_view) = connect(&b, &a, WAIT).await;
    assert!(b_view.is_ok() && a_view.is_ok());
}

#[tokio::test]
async fn hello_is_bound_to_the_transport_keys() {
    // A man in the middle relays a hello between two connections: the acceptor sees other transport keys.
    let (ia, ib) = (identity(1), identity(2));
    let a = plain_side(&ia, allow_all(), None, 1);
    let b = plain_side(&ib, allow_all(), None, 2);
    let (ma, mb) = mux_pair();
    let info_b = ConnInfo { local_key: [2; 32], remote_key: [1; 32], is_initiator: true, topic_hints: b.topics.clone() };
    let info_a = ConnInfo { local_key: [1; 32], remote_key: [77; 32], is_initiator: false, topic_hints: vec![] }; // not B's key
    let timeout = Duration::from_millis(800);
    let (rb, ra) = tokio::join!(establish(mb, info_b, b.identity.clone(), b.hub.clone(), timeout), establish(ma, info_a, a.identity.clone(), a.hub.clone(), timeout));
    assert!(ra.err().unwrap().to_string().contains("invalid identity signature"));
    assert!(rb.is_err());
}

#[tokio::test]
async fn unknown_repository_is_refused() {
    let (ia, ib) = (identity(1), identity(2));
    let a = plain_side(&ia, allow_all(), None, 1);
    let mut b = plain_side(&ib, allow_all(), None, 2);
    // B asks for a repository A does not have: B's hub knows it, A's does not.
    let other = [5u8; 32];
    let ctx = Arc::new(RepoCtx { topic: repo_topic(&other), repo_id: other, admit: allow_all(), provider: None, on_peer: Box::new(|_| {}) });
    b.hub = Arc::new(StaticHub(vec![ctx]));
    b.topics = vec![repo_topic(&other)];
    let (rb, ra) = connect(&b, &a, Duration::from_millis(800)).await;
    assert!(ra.err().unwrap().to_string().contains("unknown repository"));
    assert!(rb.is_err());
}

#[tokio::test(flavor = "multi_thread")]
async fn fetch_transfers_a_project_and_rewrites_paths_for_this_device() {
    let (ia, ib) = (identity(1), identity(2));
    let (da, db) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (repo_a, commit, _) = project(da.path(), &ia, &[&ib]);
    let a = plain_side(&ia, allow_all(), Some(provider(&repo_a)), 1);
    let b = plain_side(&ib, allow_all(), None, 2);
    let (peer_a, _) = link(&b, &a).await;

    // Device B maps the LIB root elsewhere before the first checkout.
    let repo_b = Arc::new(Repo::init(db.path()).unwrap());
    p2pvc_pathmap::preset_local_root(db.path(), "LIB", r"E:\work\proj").unwrap();
    let report = fetch(&repo_b, &[peer_a]).await.unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.remote.len(), 1);
    assert_eq!((report.remote[0].branch.as_str(), report.remote[0].tip), ("main", commit));
    assert_eq!(repo_b.remote_ref(&short_id(&ia.id()), "main").unwrap(), Some(commit));
    assert!(repo_b.is_complete(&commit));
    assert!(report.stats.chunks >= 3 && report.stats.commits == 1);

    let updates = update_branches(&repo_b, &report, false);
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].outcome, Ok(Advance::Created));
    assert_eq!(files(db.path()), files(da.path()));
    assert!(files(db.path()).contains(&"src/deep/er/main.rs".to_string()));
    assert_eq!(fs::read(db.path().join("assets/model.bin")).unwrap(), random_bytes(6 * 1024 * 1024, 42), "binary is byte-identical");
    assert_eq!(fs::read_to_string(db.path().join("cfg.ini")).unwrap(), "datadir=E:/work/proj/data\nbuild=C:/buildbot/work\n", "paths follow this device's roots");
    assert_eq!(fs::read_to_string(da.path().join("cfg.ini")).unwrap(), "datadir=D:/proj/data\nbuild=C:/buildbot/work\n", "the origin keeps its own paths");
    assert!(repo_b.status().unwrap().is_clean(), "rewritten paths are not user changes");
    assert_eq!(repo_b.head_commit().unwrap(), Some(commit));
}

#[tokio::test(flavor = "multi_thread")]
async fn incremental_fetch_transfers_only_new_objects_and_divergence_is_reported() {
    let (ia, ib) = (identity(1), identity(2));
    let (da, db) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (repo_a, first, info) = project(da.path(), &ia, &[&ib]);
    let a = plain_side(&ia, allow_all(), Some(provider(&repo_a)), 1);
    let b = plain_side(&ib, allow_all(), None, 2);
    let (peer_a, _) = link(&b, &a).await;
    let repo_b = Arc::new(Repo::init(db.path()).unwrap());
    let report = fetch(&repo_b, &[peer_a.clone()]).await.unwrap();
    update_branches(&repo_b, &report, false);

    // The binary is lockable: A has to lock it before changing it.
    p2pvc_net::locks::lock_path(&repo_a, &ia, &info.repo_id_bytes(), "assets/model.bin").unwrap();
    // A appends to the big binary and adds a small file.
    let old_chunks = blob_chunks(&repo_a, &first, "assets/model.bin");
    let mut model = random_bytes(6 * 1024 * 1024, 42);
    model.extend_from_slice(b"an appended tail");
    write(da.path(), "assets/model.bin", &model);
    write(da.path(), "notes.txt", b"new notes\n");
    let second = commit_signed(&repo_a, &ia, "second").unwrap();
    let new_chunks = blob_chunks(&repo_a, &second, "assets/model.bin");
    let really_new = new_chunks.iter().filter(|c| !old_chunks.contains(c)).count();
    assert!(really_new >= 1 && really_new < new_chunks.len(), "content-defined chunking keeps most chunks ({really_new} of {})", new_chunks.len());

    let report = fetch(&repo_b, &[peer_a.clone()]).await.unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    // commit, 2 trees (root, assets), 2 blobs (model.bin, notes.txt); chunks: the new ones of the binary + notes.txt
    assert_eq!((report.stats.commits, report.stats.trees, report.stats.blobs), (1, 2, 2));
    assert_eq!(report.stats.chunks, really_new + 1);
    let updates = update_branches(&repo_b, &report, false);
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].outcome, Ok(Advance::FastForward));
    assert_eq!(fs::read(db.path().join("assets/model.bin")).unwrap(), model);
    assert_eq!(fs::read_to_string(db.path().join("notes.txt")).unwrap(), "new notes\n");
    assert!(repo_b.status().unwrap().is_clean());

    // fetching again transfers nothing
    let again = fetch(&repo_b, &[peer_a.clone()]).await.unwrap();
    assert_eq!(again.stats, Default::default());
    assert!(update_branches(&repo_b, &again, false).is_empty());

    // both sides commit: histories diverge, nothing is merged
    write(db.path(), "b-only.txt", b"b\n");
    let b_tip = commit_signed(&repo_b, &ib, "b").unwrap();
    write(da.path(), "a-only.txt", b"a\n");
    let a_tip = commit_signed(&repo_a, &ia, "a").unwrap();
    let report = fetch(&repo_b, &[peer_a]).await.unwrap();
    let updates = update_branches(&repo_b, &report, false);
    assert_eq!(updates.len(), 1);
    assert_eq!(updates[0].outcome, Ok(Advance::Diverged { local: b_tip }));
    assert_eq!(repo_b.branch_tip("main").unwrap(), Some(b_tip), "the local branch is untouched");
    assert_eq!(repo_b.remote_ref(&short_id(&ia.id()), "main").unwrap(), Some(a_tip));
    assert!(!db.path().join("a-only.txt").exists());
}

/// Serves the repository but corrupts every sizeable object.
struct Tamper(Arc<dyn Provider>);

impl Provider for Tamper {
    fn refs(&self) -> Vec<(String, ChunkId)> {
        self.0.refs()
    }
    fn has(&self, id: &ChunkId) -> bool {
        self.0.has(id)
    }
    fn get(&self, id: &ChunkId) -> Option<Vec<u8>> {
        self.0.get(id).map(|mut d| {
            if d.len() > 100_000 {
                d[0] ^= 0xff;
            }
            d
        })
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn tampered_objects_are_rejected_and_an_honest_peer_still_serves() {
    let (ia, ib, im) = (identity(1), identity(2), identity(3));
    let (da, db1, db2) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (repo_a, commit, _) = project(da.path(), &ia, &[&ib]);
    let chunks = blob_chunks(&repo_a, &commit, "assets/model.bin");
    let evil = plain_side(&im, allow_all(), Some(Arc::new(Tamper(provider(&repo_a)))), 3);
    let honest = plain_side(&ia, allow_all(), Some(provider(&repo_a)), 1);
    let b = plain_side(&ib, allow_all(), None, 2);

    // only the corrupting peer: the fetch fails and stores nothing that does not match its id
    let (peer_m, _) = link(&b, &evil).await;
    let repo_b = Arc::new(Repo::init(db1.path()).unwrap());
    let report = fetch(&repo_b, &[peer_m.clone()]).await.unwrap();
    assert!(report.remote.is_empty());
    assert!(report.errors.iter().any(|e| e.contains("corrupt")), "{:?}", report.errors);
    assert!(chunks.iter().all(|c| !repo_b.has_object(c)), "a corrupted chunk must not be stored");
    assert!(!repo_b.is_complete(&commit));

    // with an honest peer as well, the download completes and the bad peer is dropped
    let (peer_a, _) = link(&b, &honest).await;
    let (peer_m, _) = link(&b, &evil).await;
    let repo_b2 = Arc::new(Repo::init(db2.path()).unwrap());
    let report = fetch(&repo_b2, &[peer_m, peer_a]).await.unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.stats.chunks, chunks.len() + 6); // the binary plus 6 small files
    assert!(chunks.iter().all(|c| repo_b2.store().get(c).is_ok()));
    update_branches(&repo_b2, &report, false);
    assert_eq!(fs::read(db2.path().join("assets/model.bin")).unwrap(), random_bytes(6 * 1024 * 1024, 42));
}

fn fetch_one(commit_maker: impl FnOnce(&Repo, &Path)) -> (Vec<String>, usize) {
    let rt = tokio::runtime::Builder::new_multi_thread().enable_all().build().unwrap();
    rt.block_on(async {
        let (ia, ib) = (identity(1), identity(2));
        let (da, db) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
        let repo_a = Repo::init(da.path()).unwrap();
        p2pvc_net::repoinfo::RepoInfo::create(&ia.id()).unwrap().save(da.path()).unwrap(); // the member list, as commit_signed makes it
        write(da.path(), "f.txt", b"content\n");
        commit_maker(&repo_a, da.path());
        let repo_a = Arc::new(repo_a);
        let a = plain_side(&ia, allow_all(), Some(provider(&repo_a)), 1);
        let b = plain_side(&ib, allow_all(), None, 2);
        let (peer_a, _) = link(&b, &a).await;
        let repo_b = Arc::new(Repo::init(db.path()).unwrap());
        let report = fetch(&repo_b, &[peer_a]).await.unwrap();
        (report.errors, report.remote.len())
    })
}

#[test]
fn unsigned_commits_from_the_network_are_rejected() {
    let (errors, accepted) = fetch_one(|repo, _| {
        repo.commit("unsigned", &identity(1).id()).unwrap();
    });
    assert_eq!(accepted, 0);
    assert!(errors.iter().any(|e| e.contains("not signed")), "{errors:?}");
}

#[test]
fn commits_with_an_invalid_signature_are_rejected() {
    // signed by a different key than the author
    let (errors, accepted) = fetch_one(|repo, _| {
        let author = identity(1);
        let forger = identity(9);
        repo.commit_with("forged", &author.id(), Some(&|p: &[u8]| forger.sign(p))).unwrap();
    });
    assert_eq!(accepted, 0);
    assert!(errors.iter().any(|e| e.contains("invalid signature")), "{errors:?}");

    // a signature over other content
    let (errors, accepted) = fetch_one(|repo, _| {
        let author = identity(1);
        repo.commit_with("garbled", &author.id(), Some(&|_: &[u8]| author.sign(b"something else"))).unwrap();
    });
    assert_eq!(accepted, 0);
    assert!(errors.iter().any(|e| e.contains("invalid signature")), "{errors:?}");

    // an author that is not a key at all
    let (errors, accepted) = fetch_one(|repo, _| {
        let author = identity(1);
        repo.commit_with("nobody", "some name", Some(&|p: &[u8]| author.sign(p))).unwrap();
    });
    assert_eq!(accepted, 0);
    assert!(errors.iter().any(|e| e.contains("not a public key")), "{errors:?}");

    // and a properly signed one passes
    let (errors, accepted) = fetch_one(|repo, _| {
        let author = identity(1);
        repo.commit_with("fine", &author.id(), Some(&|p: &[u8]| author.sign(p))).unwrap();
    });
    assert_eq!((accepted, errors.len()), (1, 0));
}

#[test]
fn ref_signatures_are_checked() {
    let (peer, other) = (Identity::from_seed([1; 32]), Identity::from_seed([2; 32]));
    let tip = ChunkId::of(b"tip");
    let good = SignedRef { branch: "main".into(), commit: tip, signer: peer.id(), sig: peer.sign(&ref_payload(&REPO_ID, "main", &tip)) };
    assert_eq!(verify_refs(&peer.id(), &REPO_ID, &[good.clone()]).unwrap(), vec![("main".to_string(), tip)]);
    // moved to another commit, branch or repository
    let moved = SignedRef { commit: ChunkId::of(b"other"), ..good.clone() };
    assert!(verify_refs(&peer.id(), &REPO_ID, &[moved]).is_err());
    let renamed = SignedRef { branch: "dev".into(), ..good.clone() };
    assert!(verify_refs(&peer.id(), &REPO_ID, &[renamed]).is_err());
    assert!(verify_refs(&peer.id(), &[8; 32], &[good.clone()]).is_err());
    // signed by somebody else than the connected peer
    let foreign = SignedRef { signer: other.id(), sig: other.sign(&ref_payload(&REPO_ID, "main", &tip)), ..good.clone() };
    assert!(verify_refs(&peer.id(), &REPO_ID, &[foreign]).is_err());
    // unsafe branch names
    let evil = SignedRef { branch: "../x".into(), sig: peer.sign(&ref_payload(&REPO_ID, "../x", &tip)), ..good };
    assert!(verify_refs(&peer.id(), &REPO_ID, &[evil]).is_err());
}
