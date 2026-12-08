//! Windows Explorer integration, step 1 (see docs/EXPLORER_INTEGRATION.md): a classic registry context-menu entry
//! under HKCU for folders ("P2P VC: status/commit"). It starts this app with `--open <folder>`.
//! Written with `reg.exe` so no extra crate is needed; HKCU only, nothing machine-wide.

use std::process::Command;

pub const MENU_TEXT: &str = "P2P VC: status/commit";
const KEYS: &[(&str, &str)] = &[
    // right click on a folder, right click inside an open folder
    (r"HKCU\Software\Classes\Directory\shell\P2PVC", "%1"),
    (r"HKCU\Software\Classes\Directory\Background\shell\P2PVC", "%V"),
];

/// The `reg.exe` argument lists that install (`enable`) or remove the entries. Pure, so it can be tested anywhere.
pub fn reg_commands(exe: &str, enable: bool) -> Vec<Vec<String>> {
    let s = |v: &str| v.to_string();
    let mut out = Vec::new();
    for (key, placeholder) in KEYS {
        if enable {
            out.push(vec![s("add"), s(key), s("/ve"), s("/d"), s(MENU_TEXT), s("/f")]);
            out.push(vec![s("add"), s(key), s("/v"), s("Icon"), s("/d"), format!("\"{exe}\""), s("/f")]);
            out.push(vec![s("add"), format!("{key}\\command"), s("/ve"), s("/d"), format!("\"{exe}\" --open \"{placeholder}\""), s("/f")]);
        } else {
            out.push(vec![s("delete"), s(key), s("/f")]);
        }
    }
    out
}

fn reg(args: &[String]) -> Result<bool, String> {
    if !cfg!(windows) {
        return Err("Menu Eksploratora działa tylko w Windows.".into());
    }
    Command::new("reg").args(args).output().map(|o| o.status.success()).map_err(|e| e.to_string())
}

pub fn is_installed() -> bool {
    reg(&["query".into(), KEYS[0].0.into()]).unwrap_or(false)
}

pub fn install() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    for args in reg_commands(&exe.to_string_lossy(), true) {
        if !reg(&args)? {
            // Do not leave a half-written entry behind.
            let _ = uninstall();
            return Err("Nie udało się zapisać wpisu w rejestrze (HKCU).".into());
        }
    }
    Ok(())
}

pub fn uninstall() -> Result<(), String> {
    for args in reg_commands("", false) {
        // A missing key is fine: the goal is that it is gone.
        let _ = reg(&args)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commands_touch_only_hkcu_and_quote_the_exe() {
        let add = reg_commands(r"C:\Program Files\p2pvc\app.exe", true);
        assert!(add.iter().flatten().filter(|a| a.starts_with("HKCU")).count() >= 4);
        assert!(add.iter().flatten().all(|a| !a.starts_with("HKLM") && !a.starts_with("HKEY_LOCAL_MACHINE")));
        let command = add.iter().flatten().find(|a| a.contains("--open")).unwrap();
        assert_eq!(command, r#""C:\Program Files\p2pvc\app.exe" --open "%1""#);
        let del = reg_commands("", false);
        assert!(del.iter().all(|c| c[0] == "delete" && c[1].starts_with(r"HKCU\Software\Classes\")));
    }
}
