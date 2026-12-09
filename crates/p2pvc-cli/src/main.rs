//! `p2pvc` command line (hand-written argument parsing).

mod net_cmds;
mod vc_cmds;

use p2pvc_pathmap::{add_search_dir, scan_folder, set_local_root, suggest_roots, FileIndex, RootMap, Wanted};
use p2pvc_vcs::{ChunkId, Repo};
use std::path::{Path, PathBuf};

const COMMANDS: &[&str] = &["init", "status", "commit", "log", "checkout", "branch", "roots", "paths"];

fn usage() {
    println!(
        "p2pvc {}\n\nUsage: p2pvc <command>\n\nCommands:\n  init\n  status\n  commit -m <message>\n  log\n  checkout [-f] <branch|commit>\n  branch [list | create <name> | switch [-f] <name>]\n  roots [list | suggest | set <TOKEN> <path> | search [<path>]]\n  paths scan [--missing]\n{}\n{}\n\nOptions: -V, --version  -h, --help",
        env!("CARGO_PKG_VERSION"),
        net_cmds::USAGE,
        vc_cmds::USAGE
    );
}

/// Commits are signed with this device's key; the author is its public id.
fn signed_commit(repo: &Repo, message: &str) -> p2pvc_vcs::Result<ChunkId> {
    let to_vcs = |e: p2pvc_net::Error| p2pvc_vcs::Error::msg(e.to_string());
    let identity = p2pvc_net::identity::Identity::open_default().map_err(to_vcs)?;
    p2pvc_net::sync::commit_signed(repo, &identity, message).map_err(to_vcs)
}

/// `YYYY-MM-DD HH:MM:SS` (UTC) from Unix seconds.
fn format_time(secs: i64) -> String {
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    // civil-from-days (Howard Hinnant)
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}", rem / 3600, rem % 3600 / 60, rem % 60)
}

/// Makes untrusted text safe to print: control characters (C0, DEL, C1, including ESC) become visible escapes, so
/// a commit author, message or file name cannot drive the terminal.
fn escape_ctrl(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c < ' ' || ('\u{7f}'..='\u{9f}').contains(&c) => out.push_str(&format!("\\x{:02x}", c as u32)),
            c => out.push(c),
        }
    }
    out
}

fn short(id: &ChunkId) -> String {
    id.to_hex()[..12].to_string()
}

fn roots_cmd(repo: &Repo, rest: &[String]) -> p2pvc_vcs::Result<()> {
    let root = repo.root();
    match rest {
        [] => roots_cmd(repo, &["list".to_string()])?,
        [sub] if sub == "list" => {
            let map = RootMap::load(root)?;
            // Token names, descriptions and paths come from a versioned file, i.e. from peers: escape them.
            for w in map.warnings() {
                eprintln!("warning: {}", escape_ctrl(w));
            }
            for info in map.list() {
                let path = info.path.map_or_else(|| "(not mapped on this device)".to_string(), |p| escape_ctrl(&p.to_native_string()));
                println!("{:<16} {path}{}", escape_ctrl(&info.token), info.description.map(|d| format!("  # {}", escape_ctrl(&d))).unwrap_or_default());
            }
        }
        [sub] if sub == "suggest" => {
            let mapper = repo.mapper()?;
            let suggestions = suggest_roots(&scan_folder(root, &mapper)?, mapper.roots());
            if suggestions.is_empty() {
                println!("no absolute paths outside the known roots");
            }
            for s in &suggestions {
                println!("{:<16} {}  ({} reference(s) in {} file(s), e.g. {})", s.token, s.path, s.references, s.files, s.examples.first().map_or("", String::as_str));
            }
            if !suggestions.is_empty() {
                println!("apply with: p2pvc roots set <TOKEN> <path>");
            }
        }
        [sub, token, path] if sub == "set" => {
            set_local_root(root, token, path)?;
            println!("{token} = {path}");
        }
        [sub] if sub == "search" => RootMap::load(root)?.search_dirs().iter().for_each(|d| println!("{}", d.to_native_string())),
        [sub, path] if sub == "search" => add_search_dir(root, path)?,
        _ => return Err(p2pvc_vcs::Error::msg("bad arguments for 'roots' (see --help)")),
    }
    Ok(())
}

fn paths_cmd(repo: &Repo, rest: &[String]) -> p2pvc_vcs::Result<()> {
    let missing = match rest {
        [sub] if sub == "scan" => false,
        [sub, flag] if sub == "scan" && flag == "--missing" => true,
        _ => return Err(p2pvc_vcs::Error::msg("bad arguments for 'paths' (see --help)")),
    };
    let mapper = repo.mapper()?;
    let report = scan_folder(repo.root(), &mapper)?;
    let index = if missing {
        let dirs: Vec<PathBuf> = mapper.roots().search_dirs().iter().chain(mapper.roots().resolved().map(|(_, r)| r)).map(|r| r.to_path_buf()).filter(|p| p.is_dir()).collect();
        Some(FileIndex::build(&dirs)?)
    } else {
        None
    };
    let (mut inside, mut foreign, mut absent) = (0, 0, 0);
    for f in &report.files {
        println!("{}{}", escape_ctrl(&f.rel), if f.binary { "  (binary: reported only, never rewritten)" } else { "" });
        for r in &f.refs {
            let tag = match (&r.token, r.regular) {
                (Some(t), true) => format!("[{t}]"),
                (Some(t), false) => format!("[{t}, irregular: not rewritten]"),
                (None, _) => "[foreign]".to_string(),
            };
            println!("  {tag} {}", escape_ctrl(&r.text));
            if r.in_root() { inside += 1 } else { foreign += 1 }
            if let (Some(index), true) = (&index, r.in_root() && cfg!(windows) && !Path::new(&r.native).exists()) {
                absent += 1;
                println!("    MISSING: {}", r.native);
                for c in index.find(&Wanted::from_path(&r.native)).iter().take(3) {
                    println!("      candidate ({:?}{}): {}", c.confidence, if c.auto_fix_allowed() { ", safe to apply" } else { "" }, c.path.display());
                }
            }
        }
    }
    println!("{} path reference(s) in {} file(s): {inside} inside roots, {foreign} foreign{}", inside + foreign, report.files.len(), if missing { format!(", {absent} missing") } else { String::new() });
    if report.skipped_large > 0 {
        println!("{} file(s) above the size limit were not scanned", report.skipped_large);
    }
    let map = mapper.roots();
    for w in map.warnings() {
        eprintln!("warning: {}", escape_ctrl(w));
    }
    if !map.unmapped().is_empty() {
        println!("warning: not mapped on this device: {} (use: p2pvc roots set <TOKEN> <path>)", escape_ctrl(&map.unmapped().join(", ")));
    }
    Ok(())
}

fn command(dir: &Path, cmd: &str, rest: &[String]) -> p2pvc_vcs::Result<()> {
    if cmd == "init" {
        Repo::init(dir)?;
        println!("Initialized empty repository in {}", dir.join(".p2pvc").display());
        return Ok(());
    }
    let repo = Repo::discover(dir)?;
    if matches!(cmd, "checkout" | "branch") {
        // Checkouts make lockable files read-only unless this identity holds their lock.
        if let Ok(me) = p2pvc_net::identity::Identity::open_default() {
            repo.set_identity(&me.id());
        }
    }
    match (cmd, rest) {
        ("status", []) => {
            let st = repo.status()?;
            if repo.merge_in_progress() {
                println!("merge in progress: resolve the conflicts (p2pvc resolve), then commit; or p2pvc merge --abort");
                vc_cmds::print_conflicts(&repo)?;
            } else if st.is_clean() {
                println!("clean");
            }
            for (tag, list) in [("A", &st.added), ("M", &st.modified), ("D", &st.deleted)] {
                list.iter().for_each(|p| println!("{tag} {}", escape_ctrl(p)));
            }
        }
        ("commit", [flag, message]) if flag == "-m" => println!("[{}] {}", short(&signed_commit(&repo, message)?), escape_ctrl(message)),
        ("log", []) => {
            for (id, c) in repo.log()? {
                println!("commit {id}\nAuthor: {}\nDate:   {} UTC\n\n    {}\n", escape_ctrl(&c.author), format_time(c.time), escape_ctrl(&c.message));
            }
        }
        ("checkout", [target]) => repo.checkout(target, false)?,
        ("checkout", [flag, target]) if flag == "-f" => repo.checkout(target, true)?,
        ("branch", []) => {
            for (name, current) in repo.branches()? {
                println!("{} {name}", if current { '*' } else { ' ' });
            }
        }
        ("branch", [sub]) if sub == "list" => return command(dir, "branch", &[]),
        ("branch", [sub, name]) if sub == "create" => repo.create_branch(name)?,
        ("branch", [sub, name]) if sub == "switch" => repo.switch_branch(name, false)?,
        ("branch", [sub, flag, name]) if sub == "switch" && flag == "-f" => repo.switch_branch(name, true)?,
        ("roots", _) => roots_cmd(&repo, rest)?,
        ("paths", _) => paths_cmd(&repo, rest)?,
        _ => return Err(p2pvc_vcs::Error::msg(format!("bad arguments for '{cmd}' (see --help)"))),
    }
    Ok(())
}

fn run_in(dir: &Path, args: &[String]) -> i32 {
    match args.first().map(String::as_str) {
        None | Some("-h") | Some("--help") => usage(),
        Some("-V") | Some("--version") => println!("p2pvc {}", env!("CARGO_PKG_VERSION")),
        Some(cmd) if COMMANDS.contains(&cmd) => {
            if let Err(e) = command(dir, cmd, &args[1..]) {
                eprintln!("error: {e}");
                return 1;
            }
        }
        Some(cmd) if net_cmds::NET_COMMANDS.contains(&cmd) => {
            if let Err(e) = net_cmds::run(dir, cmd, &args[1..]) {
                eprintln!("error: {e}");
                return 1;
            }
        }
        Some(other) => {
            eprintln!("unknown command: {other}");
            usage();
            return 2;
        }
    }
    0
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let dir = std::env::current_dir().unwrap_or_else(|e| {
        eprintln!("error: {e}");
        std::process::exit(1);
    });
    std::process::exit(run_in(&dir, &args));
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::OnceLock;

    /// All tests share one temporary p2pvc home (identity key and friends), never the real one.
    fn setup() {
        static HOME: OnceLock<tempfile::TempDir> = OnceLock::new();
        let home = HOME.get_or_init(|| tempfile::tempdir().unwrap());
        std::env::set_var("P2PVC_HOME", home.path());
    }

    fn run(dir: &Path, args: &[&str]) -> i32 {
        setup();
        run_in(dir, &args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
    }

    #[test]
    fn identity_friends_members_and_invites() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        assert_eq!(run(p, &["id"]), 0);
        assert_eq!(run(p, &["id", "extra"]), 1);
        assert_eq!(run(p, &["friends", "code"]), 0);
        let mine = p2pvc_net::identity::Identity::open_default().unwrap();
        let own_code = p2pvc_net::invite::Invite { peer: mine.id_bytes(), repo: None, genesis: None }.encode();
        assert_eq!(run(p, &["friends", "add", &own_code]), 1, "cannot befriend yourself");
        let other = p2pvc_net::invite::Invite { peer: [5; 32], repo: None, genesis: None }.encode();
        let other_id = "05".repeat(32);
        assert_eq!(run(p, &["friends", "add", &other, "--name", "Ola"]), 0);
        assert_eq!(run(p, &["friends", "list"]), 0);
        assert_eq!(run(p, &["friends", "verify", &other_id[..10]]), 0);
        let typo = other.replace(&other[10..11], if &other[10..11] == "a" { "b" } else { "a" });
        assert_eq!(run(p, &["friends", "add", &typo]), 1, "a checksum failure is refused");
        assert_eq!(run(p, &["friends", "add", "garbage"]), 1);

        // members of a repository
        assert_eq!(run(p, &["members"]), 1); // not a repository
        assert_eq!(run(p, &["init"]), 0);
        assert_eq!(run(p, &["members", "add", &other_id, "--role", "read"]), 0);
        assert_eq!(run(p, &["members", "add", &other_id, "--role", "boss"]), 1);
        assert_eq!(run(p, &["members", "list"]), 0);
        assert_eq!(run(p, &["invite"]), 0);
        let info = p2pvc_net::repoinfo::RepoInfo::load(p).unwrap().unwrap();
        assert_eq!(info.role_of(&other_id), Some(p2pvc_net::repoinfo::Role::Read));
        assert_eq!(info.role_of(&mine.id()), Some(p2pvc_net::repoinfo::Role::Owner));
        assert_eq!(run(p, &["members", "remove", &mine.id()]), 1, "the last owner stays");
        assert_eq!(run(p, &["members", "remove", &other_id]), 0);
        assert_eq!(run(p, &["friends", "remove", &other_id[..10]]), 0);

        // commits are signed with this identity
        std::fs::write(p.join("a.txt"), "a").unwrap();
        assert_eq!(run(p, &["commit", "-m", "signed"]), 0);
        let repo = Repo::open(p).unwrap();
        let commit = repo.read_commit(&repo.head_commit().unwrap().unwrap()).unwrap();
        assert_eq!(commit.author, mine.id());
        assert!(p2pvc_net::identity::verify(&commit.author, &commit.signing_payload(), commit.sig.as_deref().unwrap()));
    }

    #[test]
    fn network_commands_validate_arguments_before_connecting() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        assert_eq!(run(p, &["clone"]), 1);
        assert_eq!(run(p, &["clone", "notacode", "out"]), 1);
        // a friend-only invite cannot be cloned
        let friend_code = p2pvc_net::invite::Invite { peer: [1; 32], repo: None, genesis: None }.encode();
        assert_eq!(run(p, &["clone", &friend_code, "out"]), 1);
        assert_eq!(run(p, &["fetch"]), 1); // not a repository
        assert_eq!(run(p, &["init"]), 0);
        assert_eq!(run(p, &["pull"]), 1); // no .p2pvcrepo.toml yet
        assert_eq!(run(p, &["serve", "--bogus"]), 1);
        assert!(!p.join("out").exists());
    }

    #[test]
    fn exit_codes() {
        let dir = tempfile::tempdir().unwrap();
        assert_eq!(run(dir.path(), &["--version"]), 0);
        assert_eq!(run(dir.path(), &["bogus"]), 2);
        assert_eq!(run(dir.path(), &["status"]), 1); // not a repository
    }

    #[test]
    fn workflow() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        assert_eq!(run(p, &["init"]), 0);
        assert_eq!(run(p, &["init"]), 1);
        assert_eq!(run(p, &["commit", "-m", "empty"]), 1);
        std::fs::write(p.join("a.txt"), "a").unwrap();
        assert_eq!(run(p, &["status"]), 0);
        assert_eq!(run(p, &["commit", "-m", "first"]), 0);
        assert_eq!(run(p, &["branch", "create", "dev"]), 0);
        assert_eq!(run(p, &["branch"]), 0);
        assert_eq!(run(p, &["checkout", "dev"]), 0);
        assert_eq!(run(p, &["log"]), 0);
        assert_eq!(run(p, &["checkout", "nope"]), 1);
    }

    #[test]
    fn roots_and_paths() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        assert_eq!(run(p, &["roots"]), 1); // not a repository
        assert_eq!(run(p, &["init"]), 0);
        std::fs::write(p.join("a.cfg"), "lib=E:/Biblioteka/models/a.fbx\nsys=C:/Windows/x.dll\n").unwrap();
        assert_eq!(run(p, &["roots", "list"]), 0);
        assert_eq!(run(p, &["roots", "suggest"]), 0);
        assert_eq!(run(p, &["roots", "set", "LIB", "E:\\Biblioteka"]), 0);
        assert!(p.join(".p2pvcroots.toml").is_file()); // the token is declared in the versioned file
        assert_eq!(run(p, &["roots", "set", "PROJECT", "E:\\x"]), 1);
        assert_eq!(run(p, &["roots", "set", "bad", "E:\\x"]), 1);
        assert_eq!(run(p, &["roots", "search", "E:\\Downloads"]), 0);
        assert_eq!(run(p, &["paths", "scan"]), 0);
        assert_eq!(run(p, &["paths", "scan", "--missing"]), 0);
        assert_eq!(run(p, &["paths"]), 1);
        assert_eq!(run(p, &["commit", "-m", "mapped"]), 0);
        assert_eq!(run(p, &["status"]), 0);
    }

    #[test]
    fn control_characters_are_escaped() {
        assert_eq!(escape_ctrl("plain \u{e9}\u{4e2d}"), "plain \u{e9}\u{4e2d}");
        assert_eq!(escape_ctrl("a\x1b[31mred\x07\x7f\u{85}\u{9b}b"), "a\\x1b[31mred\\x07\\x7f\\x85\\x9bb");
        assert_eq!(escape_ctrl("l1\nl2\r\t"), "l1\\nl2\\r\\t");
        assert!(!escape_ctrl("\x1b]0;title\x07").chars().any(char::is_control));
    }

    #[test]
    fn locks_merge_and_resolve_commands() {
        let dir = tempfile::tempdir().unwrap();
        let p = dir.path();
        let w = |name: &str, data: &[u8]| std::fs::write(p.join(name), data).unwrap();
        assert_eq!(run(p, &["lock", "model.bin", "--offline"]), 1); // not a repository
        assert_eq!(run(p, &["init"]), 0);
        w("doc.txt", b"a\nb\nc\nd\ne\n");
        w("model.bin", &[0, 1, 2, 0]);
        assert_eq!(run(p, &["commit", "-m", "base"]), 0);
        let repo = Repo::open(p).unwrap();

        // locks: take, repeat (idempotent), list, release; the file is read-only whenever it is not held
        assert_eq!(run(p, &["lock", "model.bin", "--offline"]), 0);
        assert_eq!(run(p, &["lock", "model.bin", "--offline"]), 0);
        assert_eq!(run(p, &["lock", "../outside.bin", "--offline"]), 1);
        assert_eq!(run(p, &["locks"]), 0);
        assert!(!repo.is_read_only("model.bin"));
        assert_eq!(run(p, &["unlock", "model.bin", "--offline"]), 0);
        assert!(repo.is_read_only("model.bin"));
        assert_eq!(run(p, &["unlock", "model.bin", "--offline"]), 1, "not locked any more");
        assert_eq!(run(p, &["lock", "model.bin", "--offline"]), 0);

        // a clean text merge
        assert_eq!(run(p, &["branch", "create", "side"]), 0);
        w("doc.txt", b"A\nb\nc\nd\ne\n");
        assert_eq!(run(p, &["commit", "-m", "ours"]), 0);
        assert_eq!(run(p, &["checkout", "side"]), 0);
        w("doc.txt", b"a\nb\nc\nd\nE\n");
        assert_eq!(run(p, &["commit", "-m", "theirs"]), 0);
        assert_eq!(run(p, &["checkout", "main"]), 0);
        assert_eq!(run(p, &["merge", "side", "-m", "join"]), 0);
        assert_eq!(std::fs::read(p.join("doc.txt")).unwrap(), b"A\nb\nc\nd\nE\n");
        assert_eq!(repo.read_commit(&repo.head_commit().unwrap().unwrap()).unwrap().parents.len(), 2);
        assert_eq!(run(p, &["merge", "side"]), 0, "already merged");
        assert_eq!(run(p, &["merge", "--abort"]), 1, "nothing to abort");

        // conflicting text and binary
        assert_eq!(run(p, &["branch", "create", "side2"]), 0);
        w("doc.txt", b"A\nb\nX\nd\nE\n");
        w("model.bin", &[9, 0, 9]);
        assert_eq!(run(p, &["commit", "-m", "main edits"]), 0);
        assert_eq!(run(p, &["checkout", "side2"]), 0);
        w("doc.txt", b"A\nb\nY\nd\nE\n");
        w("model.bin", &[7, 0, 7]);
        assert_eq!(run(p, &["commit", "-m", "side edits"]), 0);
        assert_eq!(run(p, &["checkout", "main"]), 0);
        assert_eq!(run(p, &["merge", "side2"]), 1, "conflicts stop the merge");
        assert_eq!(run(p, &["status"]), 0);
        assert_eq!(run(p, &["commit", "-m", "early"]), 1);
        assert_eq!(run(p, &["resolve", "model.bin"]), 1, "a binary needs a side");
        assert_eq!(run(p, &["resolve", "model.bin", "--ours", "--theirs"]), 1);
        assert_eq!(run(p, &["resolve", "model.bin", "--theirs"]), 0);
        assert_eq!(std::fs::read(p.join("model.bin")).unwrap(), [7, 0, 7]);
        assert_eq!(run(p, &["resolve", "doc.txt"]), 1, "markers are still in the file");
        w("doc.txt", b"A\nb\nXY\nd\nE\n");
        assert_eq!(run(p, &["resolve", "doc.txt"]), 0);
        assert_eq!(run(p, &["commit", "-m", "resolved"]), 0);
        assert_eq!(repo.read_commit(&repo.head_commit().unwrap().unwrap()).unwrap().parents.len(), 2);
        assert_eq!(run(p, &["resolve", "doc.txt", "--ours"]), 1, "no merge in progress");
    }

    #[test]
    fn time_format() {
        assert_eq!(format_time(0), "1970-01-01 00:00:00");
        assert_eq!(format_time(1_700_000_000), "2023-11-14 22:13:20");
    }
}
