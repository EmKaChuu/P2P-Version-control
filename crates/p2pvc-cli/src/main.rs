//! `p2pvc` command line (stage 1: subcommands are stubs).

const COMMANDS: &[&str] = &["init", "status", "commit", "log", "checkout", "roots"];

fn usage() {
    println!("p2pvc {}\n\nUsage: p2pvc <command>\n\nCommands: {}\n\nOptions: -V, --version  -h, --help", env!("CARGO_PKG_VERSION"), COMMANDS.join(", "));
}

fn run(args: &[String]) -> i32 {
    match args.first().map(String::as_str) {
        None | Some("-h") | Some("--help") => usage(),
        Some("-V") | Some("--version") => println!("p2pvc {}", env!("CARGO_PKG_VERSION")),
        Some(cmd) if COMMANDS.contains(&cmd) => println!("not implemented yet"),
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
    std::process::exit(run(&args));
}

#[cfg(test)]
mod tests {
    use super::run;

    #[test]
    fn exit_codes() {
        assert_eq!(run(&["init".into()]), 0);
        assert_eq!(run(&["--version".into()]), 0);
        assert_eq!(run(&["bogus".into()]), 2);
    }
}