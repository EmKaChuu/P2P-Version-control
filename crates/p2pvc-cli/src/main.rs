//! `p2pvc` command line (hand-written argument parsing).

use p2pvc_vcs::{ChunkId, Repo};
use std::path::Path;

const COMMANDS: &[&str] = &["init", "status", "commit", "log", "checkout", "branch", "roots"];

fn usage() {
    println!(
        "p2pvc {}\n\nUsage: p2pvc <command>\n\nCommands:\n  init\n  status\n  commit -m <message>\n  log\n  checkout [-f] <branch|commit>\n  branch [list | create <name> | switch [-f] <name>]\n  roots\n\nOptions: -V, --version  -h, --help",
        env!("CARGO_PKG_VERSION")
    );
}

fn author() -> String {
    ["P2PVC_AUTHOR", "USERNAME", "USER"].iter().find_map(|k| std::env::var(k).ok().filter(|v| !v.is_empty())).unwrap_or_else(|| "unknown".into())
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

fn short(id: &ChunkId) -> String {
    id.to_hex()[..12].to_string()
}

fn command(dir: &Path, cmd: &str, rest: &[String]) -> p2pvc_vcs::Result<()> {
    if cmd == "init" {
        Repo::init(dir)?;
        println!("Initialized empty repository in {}", dir.join(".p2pvc").display());
        return Ok(());
    }
    let repo = Repo::discover(dir)?;
    match (cmd, rest) {
        ("status", []) => {
            let st = repo.status()?;
            if st.is_clean() {
                println!("clean");
            }
            for (tag, list) in [("A", &st.added), ("M", &st.modified), ("D", &st.deleted)] {
                list.iter().for_each(|p| println!("{tag} {p}"));
            }
        }
        ("commit", [flag, message]) if flag == "-m" => println!("[{}] {message}", short(&repo.commit(message, &author())?)),
        ("log", []) => {
            for (id, c) in repo.log()? {
                println!("commit {id}\nAuthor: {}\nDate:   {} UTC\n\n    {}\n", c.author, format_time(c.time), c.message);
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
        _ => return Err(p2pvc_vcs::Error::msg(format!("bad arguments for '{cmd}' (see --help)"))),
    }
    Ok(())
}

fn run_in(dir: &Path, args: &[String]) -> i32 {
    match args.first().map(String::as_str) {
        None | Some("-h") | Some("--help") => usage(),
        Some("-V") | Some("--version") => println!("p2pvc {}", env!("CARGO_PKG_VERSION")),
        Some("roots") => println!("not implemented yet"),
        Some(cmd) if COMMANDS.contains(&cmd) => {
            if let Err(e) = command(dir, cmd, &args[1..]) {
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

    fn run(dir: &Path, args: &[&str]) -> i32 {
        run_in(dir, &args.iter().map(|s| s.to_string()).collect::<Vec<_>>())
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
    fn time_format() {
        assert_eq!(format_time(0), "1970-01-01 00:00:00");
        assert_eq!(format_time(1_700_000_000), "2023-11-14 22:13:20");
    }
}
