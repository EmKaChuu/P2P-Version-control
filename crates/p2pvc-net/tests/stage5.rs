//! Stage 5 over the in-process transport: roles on fetched history, relayed refs, locks on the sync channel and
//! automatic merging after a fetch.

mod common;

use common::*;
use p2pvc_chunkstore::ChunkId;
use p2pvc_net::identity::{short_id, Identity};
use p2pvc_net::locks::{lock_path, sign_lock, unlock_path};
use p2pvc_net::mem::{connect, Side};
use p2pvc_net::policy::repo_topic;
use p2pvc_net::proto::LockEvent;
use p2pvc_net::repoinfo::{Member, RepoInfo, Role};
use p2pvc_net::session::{Admit, Provider, RemotePeer, RepoCtx, StaticHub};
use p2pvc_net::sync::{commit_signed, fetch, merge_diverged, merge_signed, update_branches};
use p2pvc_vcs::{Advance, MergeOutcome, Repo, Side as Pick};
use std::fs;
use std::sync::Arc;
use std::time::Duration;

const WAIT: Duration = Duration::from_secs(5);
const REPO_ID: [u8; 32] = [9; 32];

fn side(identity: &Arc<Identity>, provider: Option<Arc<dyn Provider>>, key: u8) -> Side {
    let admit: Arc<dyn Admit> = Arc::new(|_: &str| -> Result<(), String> { Ok(()) });
    let ctx = Arc::new(RepoCtx { topic: repo_topic(&REPO_ID), repo_id: REPO_ID, admit, provider, on_peer: Box::new(|_| {}) });
    Side { identity: identity.clone(), hub: Arc::new(StaticHub(vec![ctx])), transport_key: [key; 32], topics: vec![repo_topic(&REPO_ID)] }
}

/// `(the acceptor as seen by the initiator, the initiator as seen by the acceptor)`.
async fn link(initiator: &Side, acceptor: &Side) -> (Arc<RemotePeer>, Arc<RemotePeer>) {
    let (initiator_view, acceptor_view) = connect(initiator, acceptor, WAIT).await;
    (initiator_view.expect("initiator handshake"), acceptor_view.expect("acceptor handshake"))
}

/// Raw signed commit that skips the local role check (what a hostile client would do).
fn forced_commit(repo: &Repo, id: &Identity, msg: &str) -> ChunkId {
    repo.commit_with(msg, &id.id(), Some(&|p: &[u8]| id.sign(p))).unwrap()
}

/// Owner A with a repository where B has `role`; B has fetched a copy. Returns (repo A, repo B, dirs).
async fn two_members(ia: &Arc<Identity>, ib: &Arc<Identity>, role: Role) -> (Arc<Repo>, Arc<Repo>, tempfile::TempDir, tempfile::TempDir) {
    let (da, db) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (repo_a, _, _) = project(da.path(), ia, &[]);
    let mut info = RepoInfo::load(da.path()).unwrap().unwrap();
    info.set_member(&ib.id(), role).unwrap();
    info.save(da.path()).unwrap();
    commit_signed(&repo_a, ia, "add B").unwrap();
    let a = side(ia, Some(provider(&repo_a)), 1);
    let b = side(ib, None, 2);
    let (peer_a, _) = link(&b, &a).await;
    let repo_b = Arc::new(Repo::init(db.path()).unwrap());
    let report = fetch(&repo_b, &[peer_a]).await.unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    update_branches(&repo_b, &report, false);
    (repo_a, repo_b, da, db)
}

/// A fetches from B's repository; returns what A's fetch reported.
async fn fetch_from(ia: &Arc<Identity>, repo_a: &Arc<Repo>, ib: &Arc<Identity>, repo_b: &Arc<Repo>) -> p2pvc_net::sync::FetchReport {
    let a = side(ia, None, 1);
    let b = side(ib, Some(provider(repo_b)), 2);
    let (peer_b, _) = link(&a, &b).await;
    fetch(repo_a, &[peer_b]).await.unwrap()
}

#[tokio::test(flavor = "multi_thread")]
async fn a_read_only_members_commit_is_rejected_on_fetch() {
    let (ia, ib) = (identity(1), identity(2));
    let (repo_a, repo_b, _da, db) = two_members(&ia, &ib, Role::Read).await;

    // Locally the read-only member gets a clear error.
    write(db.path(), "mine.txt", b"x\n");
    let err = commit_signed(&repo_b, &ib, "try").unwrap_err().to_string();
    assert!(err.contains("read-only"), "{err}");

    // A hostile client skips that check; the others reject the commit and name it and its author.
    let bad = forced_commit(&repo_b, &ib, "forced");
    let report = fetch_from(&ia, &repo_a, &ib, &repo_b).await;
    assert!(report.remote.is_empty(), "the branch must not be accepted: {:?}", report.remote);
    let msg = report.errors.join("\n");
    assert!(msg.contains(&short_id(&bad.to_hex())) && msg.contains(&short_id(&ib.id())) && msg.contains("read-only"), "{msg}");
    assert_ne!(repo_a.head_commit().unwrap(), Some(bad));
    assert!(repo_a.remote_ref(&short_id(&ib.id()), "main").unwrap().is_none());

    // A write member's commit passes (control).
    let (ia, iw) = (identity(1), identity(3));
    let (repo_a, repo_w, _da, dw) = two_members(&ia, &iw, Role::Write).await;
    write(dw.path(), "w.txt", b"w\n");
    let good = commit_signed(&repo_w, &iw, "from writer").unwrap();
    let report = fetch_from(&ia, &repo_a, &iw, &repo_w).await;
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.remote.len(), 1);
    assert_eq!(report.remote[0].tip, good);
}

#[tokio::test(flavor = "multi_thread")]
async fn only_owners_change_the_member_list() {
    let (ia, iw) = (identity(1), identity(3));
    let (repo_a, repo_w, _da, dw) = two_members(&ia, &iw, Role::Write).await;

    // Not even adding a reader is allowed for a writer.
    let mut other = RepoInfo::load(dw.path()).unwrap().unwrap();
    other.set_member(&identity(7).id(), Role::Read).unwrap();
    other.save(dw.path()).unwrap();
    let err = commit_signed(&repo_w, &iw, "add reader").unwrap_err().to_string();
    assert!(err.contains("only owners"), "{err}");

    // The writer promotes themselves: refused locally, and rejected when forced.
    let mut info = RepoInfo::load(dw.path()).unwrap().unwrap();
    info.set_member(&iw.id(), Role::Owner).unwrap();
    info.save(dw.path()).unwrap();
    let err = commit_signed(&repo_w, &iw, "promote").unwrap_err().to_string();
    assert!(err.contains("owner"), "{err}");
    let bad = forced_commit(&repo_w, &iw, "promote anyway");
    let report = fetch_from(&ia, &repo_a, &iw, &repo_w).await;
    assert!(report.remote.is_empty());
    let msg = report.errors.join("\n");
    assert!(msg.contains(&short_id(&bad.to_hex())) && msg.contains("only an owner may change"), "{msg}");

    // The owner may: B (here the writer) accepts the owner's membership change.
    let (da2, dw2) = (tempfile::tempdir().unwrap(), tempfile::tempdir().unwrap());
    let (repo_a2, _, _) = project(da2.path(), &ia, &[&iw]);
    let mut info = RepoInfo::load(da2.path()).unwrap().unwrap();
    info.set_member(&identity(7).id(), Role::Read).unwrap();
    info.save(da2.path()).unwrap();
    let changed = commit_signed(&repo_a2, &ia, "owner adds a reader").unwrap();
    let a = side(&ia, Some(provider(&repo_a2)), 1);
    let w = side(&iw, None, 2);
    let (peer_a, _) = link(&w, &a).await;
    let repo_w2 = Arc::new(Repo::init(dw2.path()).unwrap());
    let report = fetch(&repo_w2, &[peer_a]).await.unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.remote[0].tip, changed);
}

#[tokio::test(flavor = "multi_thread")]
async fn a_seed_that_did_not_write_a_commit_can_serve_it_but_not_forge_roles() {
    let (ia, ib, seed_id, ir) = (identity(1), identity(2), identity(5), identity(6));
    // A (owner) with writer B and reader R.
    let (repo_a, repo_b, _da, db) = two_members(&ia, &ib, Role::Write).await;
    let da = repo_a.root().to_path_buf();
    let mut info = RepoInfo::load(&da).unwrap().unwrap();
    info.set_member(&ir.id(), Role::Read).unwrap();
    info.save(&da).unwrap();
    commit_signed(&repo_a, &ia, "add R").unwrap();
    // B writes a commit; the seed fetches everything from A and B and serves it.
    let report = fetch_from(&ib, &repo_b, &ia, &repo_a).await;
    update_branches(&repo_b, &report, false);
    write(db.path(), "b.txt", b"b\n");
    let by_b = commit_signed(&repo_b, &ib, "by B").unwrap();

    let ds = tempfile::tempdir().unwrap();
    let repo_s = Arc::new(Repo::init(ds.path()).unwrap());
    let seed_view_of_b = {
        let s = side(&seed_id, None, 3);
        let b = side(&ib, Some(provider(&repo_b)), 2);
        link(&s, &b).await.0
    };
    let report = fetch(&repo_s, &[seed_view_of_b]).await.unwrap();
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    update_branches(&repo_s, &report, false);
    assert_eq!(repo_s.head_commit().unwrap(), Some(by_b));

    // A fetches the ref from the seed: signed by the seed, authored by B, valid by the commit's own signature + role.
    let report = fetch_from(&ia, &repo_a, &seed_id, &repo_s).await;
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.remote.len(), 1);
    assert_eq!(report.remote[0].peer, short_id(&seed_id.id()), "the announcement proves who advertised it");
    assert_eq!(report.remote[0].tip, by_b);
    assert_eq!(repo_a.read_commit(&by_b).unwrap().author, ib.id());

    // The reader R wrote a commit; relaying it through the seed does not make it valid.
    let dr = tempfile::tempdir().unwrap();
    let repo_r = Arc::new(Repo::init(dr.path()).unwrap());
    let report = fetch_from(&ir, &repo_r, &ia, &repo_a).await;
    update_branches(&repo_r, &report, false);
    write(dr.path(), "r.txt", b"r\n");
    forced_commit(&repo_r, &ir, "by the reader");
    let ds2 = tempfile::tempdir().unwrap();
    let repo_s2 = Arc::new(Repo::init(ds2.path()).unwrap());
    let report = fetch_from(&seed_id, &repo_s2, &ir, &repo_r).await;
    assert!(report.remote.is_empty(), "the reader's commit is refused wherever it is fetched");
    assert!(report.errors.join("\n").contains("read-only"));
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unrelated_history_merged_in_cannot_make_the_attacker_owner() {
    let (ia, ib) = (identity(1), identity(2));
    let (repo_a, repo_b, _da, _db) = two_members(&ia, &ib, Role::Write).await;
    // Both sides pinned the genesis (the root commit) when they first accepted the history.
    let root = repo_a.read_commit(&repo_a.head_commit().unwrap().unwrap()).unwrap().parents[0];
    assert_eq!(repo_a.genesis().unwrap().unwrap(), (root, ia.id()));
    assert_eq!(repo_b.genesis().unwrap().unwrap(), (root, ia.id()));

    // The attacker B builds an unrelated history: own root commit, same repo_id, B declared the owner.
    let de = tempfile::tempdir().unwrap();
    let evil_repo = Repo::init(de.path()).unwrap();
    let real = RepoInfo::load(repo_a.root()).unwrap().unwrap();
    RepoInfo { version: real.version, repo_id: real.repo_id.clone(), members: vec![Member { id: ib.id(), role: Role::Owner }] }.save(de.path()).unwrap();
    write(de.path(), "evil.txt", b"evil\n");
    let evil_tip = commit_signed(&evil_repo, &ib, "my own root").unwrap();
    let evil_repo = Arc::new(evil_repo);
    assert!(evil_repo.read_commit(&evil_tip).unwrap().parents.is_empty());

    // Fetching it is refused (the objects land in the store, the ref does not), and so is merging it locally.
    let report = fetch_from(&identity(8), &repo_b, &ib, &evil_repo).await;
    assert!(report.remote.is_empty(), "{:?}", report.remote);
    assert!(report.errors.join("\n").contains("genesis"), "{:?}", report.errors);
    let err = merge_signed(&repo_b, &ib, &evil_tip, "graft").unwrap_err().to_string();
    assert!(err.contains("genesis"), "{err}");

    // A hostile client merges it anyway, taking the evil member list, and publishes the merge commit.
    let sign = |p: &[u8]| ib.sign(p);
    repo_b.merge(&evil_tip, "graft", &ib.id(), Some(&sign)).unwrap();
    for c in repo_b.merge_conflicts().unwrap() {
        repo_b.resolve_conflict(&c.path, Some(Pick::Theirs)).unwrap();
    }
    let graft = forced_commit(&repo_b, &ib, "graft");
    assert_eq!(repo_b.read_commit(&graft).unwrap().parents.len(), 2);
    let report = fetch_from(&ia, &repo_a, &ib, &repo_b).await;
    assert!(report.remote.is_empty(), "the graft must not be accepted: {:?}", report.remote);
    let msg = report.errors.join("\n");
    assert!(msg.contains("genesis") && msg.contains("unrelated"), "{msg}");
    assert_ne!(repo_a.head_commit().unwrap(), Some(graft));
}

#[tokio::test(flavor = "multi_thread")]
async fn a_merge_of_two_validated_branches_keeps_an_owners_member_change() {
    let (ia, ib) = (identity(1), identity(2));
    let (repo_a, repo_b, da, db) = two_members(&ia, &ib, Role::Write).await;
    // The owner adds a reader on one branch while the writer works on another.
    let mut info = RepoInfo::load(da.path()).unwrap().unwrap();
    info.set_member(&identity(7).id(), Role::Read).unwrap();
    info.save(da.path()).unwrap();
    commit_signed(&repo_a, &ia, "owner adds a reader").unwrap();
    write(db.path(), "b.txt", b"b\n");
    commit_signed(&repo_b, &ib, "writer works").unwrap();

    let report = fetch_from(&ib, &repo_b, &ia, &repo_a).await;
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let updates = update_branches(&repo_b, &report, false);
    let merged = merge_diverged(&repo_b, &ib, &updates);
    let Ok(MergeOutcome::Merged { commit }) = merged[0].outcome.clone() else { panic!("{:?}", merged[0]) };
    assert_eq!(RepoInfo::load(db.path()).unwrap().unwrap().role_of(&identity(7).id()), Some(Role::Read));

    // The owner's side accepts the writer's merge commit that carries the owner's list.
    let report = fetch_from(&ia, &repo_a, &ib, &repo_b).await;
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.remote[0].tip, commit);
}

fn wait_for(what: &str, cond: impl Fn() -> bool) {
    let deadline = std::time::Instant::now() + WAIT;
    while !cond() {
        assert!(std::time::Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn locks_travel_over_the_sync_channel_and_conflicts_resolve_by_time() {
    let (ia, ib) = (identity(1), identity(2));
    let (repo_a, repo_b, _da, _db) = two_members(&ia, &ib, Role::Write).await;
    let path = "assets/model.bin";
    assert!(repo_b.is_read_only(path), "an unlocked binary is read-only after checkout");

    // A locks before B connects: B learns it from the lock list sent at connect time.
    let rec_a = lock_path(&repo_a, &ia, &REPO_ID, path).unwrap();
    repo_b.set_identity(&ib.id());
    let a = side(&ia, Some(provider(&repo_a)), 1);
    let b = side(&ib, Some(provider(&repo_b)), 2);
    let (peer_a_for_b, peer_b_for_a) = link(&b, &a).await;
    wait_for("the lock list", || repo_b.lock_for(path).unwrap().as_ref() == Some(&rec_a));
    assert!(lock_path(&repo_b, &ib, &REPO_ID, path).unwrap_err().to_string().contains("already locked"));

    // B backdates a record (earlier timestamp): first seen wins, so neither side gives A's lock up.
    let rec_b = sign_lock(&ib, &REPO_ID, path, rec_a.time - 10);
    assert!(!repo_b.put_lock(&rec_b).unwrap());
    peer_a_for_b.send_lock(&rec_b).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(repo_a.lock_for(path).unwrap().as_ref(), Some(&rec_a));
    peer_b_for_a.send_lock(&rec_a).unwrap();
    std::thread::sleep(Duration::from_millis(200));
    assert_eq!(repo_b.lock_for(path).unwrap().as_ref(), Some(&rec_a));
    assert!(!repo_a.is_read_only(path), "A still holds the lock: writable");
    assert!(repo_b.is_read_only(path), "B never got it");

    // Two competing records for a free path in one list: the smaller signature hash wins, in any order, and a
    // later list with the other one changes nothing.
    let tie_path = "assets/other.bin";
    let now = p2pvc_net::util::now_secs();
    let (r_a, r_b) = (sign_lock(&ia, &REPO_ID, tie_path, now), sign_lock(&ib, &REPO_ID, tie_path, now));
    let want = if blake3::hash(r_a.sig.as_bytes()).as_bytes() < blake3::hash(r_b.sig.as_bytes()).as_bytes() { r_a.clone() } else { r_b.clone() };
    let other = if want == r_a { r_b.clone() } else { r_a.clone() };
    for (repo, list, me) in [(&repo_a, vec![r_a.clone(), r_b.clone()], &ia), (&repo_b, vec![r_b.clone(), r_a.clone()], &ib)] {
        repo.set_identity(&identity(9).id()); // a list never carries my own locks back to me, so look as a third party
        assert!(p2pvc_net::locks::apply(repo, &REPO_ID, &LockEvent::List(list)).is_empty());
        assert_eq!(repo.lock_for(tie_path).unwrap().as_ref(), Some(&want));
        p2pvc_net::locks::apply(repo, &REPO_ID, &LockEvent::List(vec![other.clone()]));
        assert_eq!(repo.lock_for(tie_path).unwrap().as_ref(), Some(&want));
        repo.set_identity(&me.id());
    }

    // A record older than a week does not take a free path.
    let stale = sign_lock(&ia, &REPO_ID, "assets/stale.bin", now - 8 * 24 * 3600);
    assert!(!p2pvc_net::locks::apply(&repo_b, &REPO_ID, &LockEvent::Lock(stale)).is_empty());
    assert!(repo_b.lock_for("assets/stale.bin").unwrap().is_none());

    // Forged, foreign and non-member locks are ignored.
    let stranger = identity(9);
    let evil = sign_lock(&stranger, &REPO_ID, "x.bin", 1);
    let mut tampered = sign_lock(&ia, &REPO_ID, "y.bin", 1);
    tampered.path = "z.bin".into();
    for rec in [evil, tampered] {
        peer_a_for_b.send_lock(&rec).unwrap();
        assert!(!p2pvc_net::locks::apply(&repo_a, &REPO_ID, &LockEvent::Lock(rec.clone())).is_empty());
    }
    std::thread::sleep(Duration::from_millis(200));
    assert!(repo_a.lock_for("x.bin").unwrap().is_none() && repo_a.lock_for("z.bin").unwrap().is_none());

    // A writer cannot break an owner's lock.
    let err = unlock_path(&repo_b, &ib, &REPO_ID, path, true).unwrap_err().to_string();
    assert!(err.contains("only they or an owner"), "{err}");

    // A is an owner and may break B's lock (here on another path), but only with --force; the unlock travels on.
    let b_path = "assets/b-only.bin";
    let rec_b2 = lock_path(&repo_b, &ib, &REPO_ID, b_path).unwrap();
    peer_a_for_b.send_lock(&rec_b2).unwrap();
    wait_for("B's lock on A", || repo_a.lock_for(b_path).unwrap().as_ref() == Some(&rec_b2));
    let blocked = unlock_path(&repo_a, &ia, &REPO_ID, b_path, false).unwrap_err().to_string();
    assert!(blocked.contains("--force"), "{blocked}");
    let un = unlock_path(&repo_a, &ia, &REPO_ID, b_path, true).unwrap();
    assert_eq!(un.by, ia.id());
    peer_b_for_a.send_unlock(&un).unwrap();
    wait_for("the unlock", || repo_b.lock_for(b_path).unwrap().is_none());
    // the path is free again, so anybody (even with an older timestamp) may take it now
    assert!(repo_a.put_lock(&sign_lock(&ia, &REPO_ID, b_path, rec_b2.time)).unwrap());
}

fn lines(n: usize) -> Vec<u8> {
    (1..=n).map(|i| format!("line {i}\n")).collect::<String>().into_bytes()
}

#[tokio::test(flavor = "multi_thread")]
async fn pull_merges_diverged_work_automatically_and_stops_at_conflicts() {
    let (ia, ib) = (identity(1), identity(2));
    let (repo_a, repo_b, da, db) = two_members(&ia, &ib, Role::Write).await;
    write(da.path(), "doc.txt", &lines(8));
    commit_signed(&repo_a, &ia, "doc").unwrap();
    let report = fetch_from(&ib, &repo_b, &ia, &repo_a).await;
    update_branches(&repo_b, &report, false);

    // Different lines of the same text file: merged without a conflict.
    let a_text = String::from_utf8(lines(8)).unwrap().replace("line 1\n", "A1\n");
    fs::write(da.path().join("doc.txt"), &a_text).unwrap();
    let a_tip = commit_signed(&repo_a, &ia, "A edits the top").unwrap();
    let b_text = String::from_utf8(lines(8)).unwrap().replace("line 8\n", "B8\n");
    fs::write(db.path().join("doc.txt"), &b_text).unwrap();
    write(db.path(), "b-new.txt", b"new\n");
    let b_tip = commit_signed(&repo_b, &ib, "B edits the bottom").unwrap();

    let report = fetch_from(&ib, &repo_b, &ia, &repo_a).await;
    let updates = update_branches(&repo_b, &report, false);
    assert_eq!(updates[0].outcome, Ok(Advance::Diverged { local: b_tip }));
    let merged = merge_diverged(&repo_b, &ib, &updates);
    assert_eq!(merged.len(), 1);
    let Ok(MergeOutcome::Merged { commit }) = merged[0].outcome.clone() else { panic!("{:?}", merged[0]) };
    assert_eq!(repo_b.read_commit(&commit).unwrap().parents, vec![b_tip, a_tip]);
    assert_eq!(fs::read_to_string(db.path().join("doc.txt")).unwrap(), a_text.replace("line 8\n", "B8\n"));
    assert!(repo_b.status().unwrap().is_clean());

    // A fetches the merge commit (signed by B, a writer) and simply fast-forwards.
    let report = fetch_from(&ia, &repo_a, &ib, &repo_b).await;
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    let updates = update_branches(&repo_a, &report, false);
    assert_eq!(updates[0].outcome, Ok(Advance::FastForward));
    assert_eq!(repo_a.head_commit().unwrap(), Some(commit));

    // Now both change the same line and the same binary: the text conflicts with markers, the binary waits for a pick.
    let model = "assets/model.bin";
    lock_path(&repo_a, &ia, &REPO_ID, model).unwrap();
    write(da.path(), model, &[1, 0, 1, 0]);
    fs::write(da.path().join("doc.txt"), String::from_utf8(fs::read(da.path().join("doc.txt")).unwrap()).unwrap().replace("line 4\n", "A4\n")).unwrap();
    commit_signed(&repo_a, &ia, "A").unwrap();
    lock_path(&repo_b, &ib, &REPO_ID, model).unwrap(); // B did not hear about A's lock in this test
    write(db.path(), model, &[2, 0, 2, 0]);
    fs::write(db.path().join("doc.txt"), String::from_utf8(fs::read(db.path().join("doc.txt")).unwrap()).unwrap().replace("line 4\n", "B4\n")).unwrap();
    let b2 = commit_signed(&repo_b, &ib, "B").unwrap();
    let report = fetch_from(&ib, &repo_b, &ia, &repo_a).await;
    let updates = update_branches(&repo_b, &report, false);
    let merged = merge_diverged(&repo_b, &ib, &updates);
    let Ok(MergeOutcome::Conflicts { paths }) = merged[0].outcome.clone() else { panic!("{:?}", merged[0]) };
    assert_eq!(paths, vec!["assets/model.bin", "doc.txt"]);
    let doc = fs::read_to_string(db.path().join("doc.txt")).unwrap();
    assert!(doc.contains("<<<<<<< ours\nB4\n=======\nA4\n>>>>>>> theirs\n"), "{doc}");
    assert_eq!(fs::read(db.path().join(model)).unwrap(), [2, 0, 2, 0], "the binary keeps our version until a pick");
    assert!(commit_signed(&repo_b, &ib, "too early").is_err());

    repo_b.resolve_conflict(model, Some(Pick::Theirs)).unwrap();
    assert_eq!(fs::read(db.path().join(model)).unwrap(), [1, 0, 1, 0]);
    repo_b.resolve_conflict("doc.txt", Some(Pick::Ours)).unwrap();
    assert!(fs::read_to_string(db.path().join("doc.txt")).unwrap().contains("B4"));
    let done = commit_signed(&repo_b, &ib, "merge resolved").unwrap();
    assert_eq!(repo_b.read_commit(&done).unwrap().parents.len(), 2);
    assert_eq!(repo_b.read_commit(&done).unwrap().parents[0], b2);
    assert!(repo_b.status().unwrap().is_clean());

    // merge_signed on a branch that is already contained does nothing.
    assert_eq!(merge_signed(&repo_b, &ib, &b2, "again").unwrap(), MergeOutcome::UpToDate);
}

/// An attacker's unrelated history: own root commit, same repo id, the attacker as the only owner.
fn evil_history(real: &Repo, ib: &Identity) -> (Arc<Repo>, tempfile::TempDir, ChunkId) {
    let de = tempfile::tempdir().unwrap();
    let evil_repo = Repo::init(de.path()).unwrap();
    let info = RepoInfo::load(real.root()).unwrap().unwrap();
    RepoInfo { version: info.version, repo_id: info.repo_id.clone(), members: vec![Member { id: ib.id(), role: Role::Owner }] }.save(de.path()).unwrap();
    write(de.path(), "evil.txt", b"evil\n");
    let tip = commit_signed(&evil_repo, ib, "my own root").unwrap();
    (Arc::new(evil_repo), de, tip)
}

#[tokio::test(flavor = "multi_thread")]
async fn a_genesis_pinned_from_an_invite_rejects_any_other_root_before_fetching() {
    let (ia, ib) = (identity(1), identity(2));
    let (repo_a, _, _da, _db) = two_members(&ia, &ib, Role::Write).await;
    let root = repo_a.read_commit(&repo_a.head_commit().unwrap().unwrap()).unwrap().parents[0];
    let (evil, _de, evil_tip) = evil_history(&repo_a, &ib);

    // A fresh clone target that pinned the genesis from the invite code, then meets the attacker first.
    let dc = tempfile::tempdir().unwrap();
    let repo_c = Arc::new(Repo::init(dc.path()).unwrap());
    repo_c.pin_expected_genesis(&root).unwrap();
    let report = fetch_from(&identity(8), &repo_c, &ib, &evil).await;
    assert!(report.remote.is_empty(), "{:?}", report.remote);
    assert!(report.errors.join("\n").contains("genesis"), "{:?}", report.errors);
    assert_eq!(repo_c.genesis().unwrap().unwrap().0, root);
    assert!(!repo_c.is_verified(&evil_tip));

    // The real history is accepted afterwards and the founder is learned from the root commit.
    let report = fetch_from(&identity(8), &repo_c, &ia, &repo_a).await;
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert_eq!(report.remote.len(), 1);
    assert_eq!(repo_c.genesis().unwrap().unwrap(), (root, ia.id()));
}

#[tokio::test(flavor = "multi_thread")]
async fn without_a_genesis_in_the_invite_peers_with_different_roots_refuse_to_pin() {
    let (ia, ib) = (identity(1), identity(2));
    let (repo_a, _, _da, _db) = two_members(&ia, &ib, Role::Write).await;
    let (evil, _de, _) = evil_history(&repo_a, &ib);

    let dc = tempfile::tempdir().unwrap();
    let repo_c = Arc::new(Repo::init(dc.path()).unwrap());
    let c = side(&identity(8), None, 7);
    let honest = link(&c, &side(&ia, Some(provider(&repo_a)), 1)).await.0;
    let hostile = link(&c, &side(&ib, Some(provider(&evil)), 2)).await.0;
    let report = fetch(&repo_c, &[honest, hostile]).await.unwrap();
    assert!(report.remote.is_empty(), "no history may be accepted: {:?}", report.remote);
    assert!(report.errors.join("\n").contains("different root"), "{:?}", report.errors);
    assert!(repo_c.genesis().unwrap().is_none(), "nothing may be pinned");

    // One agreeing peer is fine (trust on first use, as before).
    let report = fetch_from(&identity(8), &repo_c, &ia, &repo_a).await;
    assert!(report.errors.is_empty(), "{:?}", report.errors);
    assert!(repo_c.genesis().unwrap().is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn the_verified_set_is_bound_to_the_pinned_genesis() {
    let (ia, ib) = (identity(1), identity(2));
    let (repo_a, repo_b, _da, _db) = two_members(&ia, &ib, Role::Write).await;
    let head = repo_a.head_commit().unwrap().unwrap();
    assert!(repo_b.is_verified(&head));

    // Someone swaps the genesis pin: marks made for the old genesis no longer count and are dropped.
    let (g, f) = repo_b.genesis().unwrap().unwrap();
    fs::write(repo_b.meta_dir().join("genesis"), format!("genesis = \"{}\"\nfounder = \"{f}\"\n", ChunkId([0xee; 32]).to_hex())).unwrap();
    assert!(!repo_b.is_verified(&head));
    assert!(!repo_b.meta_dir().join("verified").join(head.to_hex()).exists());
    fs::write(repo_b.meta_dir().join("genesis"), format!("genesis = \"{}\"\nfounder = \"{f}\"\n", g.to_hex())).unwrap();
    assert!(!repo_b.is_verified(&head), "the old marks do not come back");

    // A legacy set (marks without a header) is not trusted either.
    let dl = tempfile::tempdir().unwrap();
    let legacy = Repo::init(dl.path()).unwrap();
    fs::create_dir_all(legacy.meta_dir().join("verified")).unwrap();
    fs::write(legacy.meta_dir().join("verified").join(head.to_hex()), b"").unwrap();
    legacy.pin_genesis(&g, &f).unwrap(); // the first pin clears pre-existing marks
    assert!(!legacy.is_verified(&head));
    legacy.mark_verified(&head).unwrap();
    assert!(legacy.is_verified(&head));

    // Marks without any pinned genesis are not recorded.
    let dn = tempfile::tempdir().unwrap();
    let unpinned = Repo::init(dn.path()).unwrap();
    unpinned.mark_verified(&head).unwrap();
    assert!(!unpinned.is_verified(&head));
}
