//! Local registry of repositories (`repos.json` in the p2pvc home) and the app settings (`app-settings.json`).

use p2pvc_net::util::{now_secs, write_atomic};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Entry {
    pub path: String,
    pub name: String,
    pub added_at: u64,
}

/// Serializes read-modify-write cycles of the registry within this process.
static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

fn file(home: &Path) -> PathBuf {
    home.join("repos.json")
}

pub fn list(home: &Path) -> Result<Vec<Entry>, String> {
    match fs::read_to_string(file(home)) {
        Ok(text) => serde_json::from_str(&text).map_err(|e| format!("bad repos.json: {e}")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Vec::new()),
        Err(e) => Err(e.to_string()),
    }
}

fn save(home: &Path, list: &[Entry]) -> Result<(), String> {
    let text = serde_json::to_string_pretty(list).map_err(|e| e.to_string())?;
    write_atomic(&file(home), text.as_bytes()).map_err(|e| e.to_string())
}

/// Absolute form of a user-typed folder (no symlink resolution, no `\\?\` prefix).
pub fn absolute(path: &str) -> Result<PathBuf, String> {
    let trimmed = path.trim().trim_matches('"');
    if trimmed.is_empty() {
        return Err("Podaj Ĺ›cieĹĽkÄ™ folderu.".into());
    }
    std::path::absolute(trimmed).map_err(|e| e.to_string())
}

fn same(a: &str, b: &str) -> bool {
    if cfg!(windows) {
        a.eq_ignore_ascii_case(b)
    } else {
        a == b
    }
}

/// Registers a folder (already a repository). Registering twice keeps one entry.
pub fn add(home: &Path, path: &Path) -> Result<Entry, String> {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let text = path.to_string_lossy().into_owned();
    let mut list = list(home)?;
    if let Some(e) = list.iter().find(|e| same(&e.path, &text)) {
        return Ok(e.clone());
    }
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| text.clone());
    let entry = Entry { path: text, name, added_at: now_secs() };
    list.push(entry.clone());
    save(home, &list)?;
    Ok(entry)
}

/// Removes the registry entry only; the folder is never touched.
pub fn remove(home: &Path, path: &str) -> Result<bool, String> {
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let mut list = list(home)?;
    let before = list.len();
    list.retain(|e| !same(&e.path, path));
    if list.len() == before {
        return Ok(false);
    }
    save(home, &list)?;
    Ok(true)
}

/// App settings. Unknown or invalid values fall back to defaults when read.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Settings {
    pub theme: String,
    pub lang: String,
    /// "all" or "last".
    pub history_mode: String,
    /// Versions kept per device when `history_mode` is "last". Stored now, enforced later.
    pub history_keep: u32,
    /// Serve repositories in the background while the app is open.
    pub auto_serve: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Settings { theme: "default".into(), lang: "pl".into(), history_mode: "all".into(), history_keep: 20, auto_serve: true }
    }
}

pub const THEMES: &[&str] = &["default", "funicular", "light"];
pub const LANGS: &[&str] = &["pl", "en"];

impl Settings {
    fn sanitize(mut self) -> Settings {
        let d = Settings::default();
        if !THEMES.contains(&self.theme.as_str()) {
            self.theme = d.theme;
        }
        if !LANGS.contains(&self.lang.as_str()) {
            self.lang = d.lang;
        }
        if !matches!(self.history_mode.as_str(), "all" | "last") {
            self.history_mode = d.history_mode;
        }
        self.history_keep = self.history_keep.clamp(1, 100_000);
        self
    }

    pub fn load(home: &Path) -> Settings {
        fs::read_to_string(home.join("app-settings.json")).ok().and_then(|t| serde_json::from_str::<Settings>(&t).ok()).unwrap_or_default().sanitize()
    }

    pub fn save(self, home: &Path) -> Result<Settings, String> {
        let s = self.sanitize();
        let text = serde_json::to_string_pretty(&s).map_err(|e| e.to_string())?;
        write_atomic(&home.join("app-settings.json"), text.as_bytes()).map_err(|e| e.to_string())?;
        Ok(s)
    }
}
