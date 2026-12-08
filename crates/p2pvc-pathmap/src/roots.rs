//! Root tokens: the repository declares token names in `.p2pvcroots.toml` at the repository root (a normal,
//! versioned file next to `.p2pvcignore`); every device maps them to absolute local folders in
//! `.p2pvc/local/roots.toml` (never versioned). `PROJECT` is implicit and always the repository root.
//! A legacy `.p2pvc/roots.toml` (never versioned, because `.p2pvc` is skipped) is still read; declarations in
//! `.p2pvcroots.toml` win.
//!
//! ```toml
//! # .p2pvcroots.toml
//! [roots.ASSETS]
//! description = "Shared asset library"
//!
//! # .p2pvc/local/roots.toml
//! search = ['D:\Downloads']          # extra folders for the missing-file finder
//! [roots]
//! ASSETS = 'D:\Biblioteka'
//! ```

use crate::detect::PathKind;
use crate::{Error, Result};
use p2pvc_shared::path_guard::normalize_local_path;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

pub const PROJECT: &str = "PROJECT";
pub const META_DIR: &str = ".p2pvc";

/// `A-Z`, then `A-Z0-9_`, at most 32 characters.
pub fn is_valid_token(t: &str) -> bool {
    let b = t.as_bytes();
    (1..=32).contains(&b.len()) && b[0].is_ascii_uppercase() && b.iter().all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || *c == b'_')
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RootPrefix {
    /// Upper-case drive letter.
    Drive(char),
    /// `\\host\share\...`; the share is the first segment.
    Unc(String),
    Posix,
}

/// An absolute local folder split into a prefix and segments.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RootPath {
    pub prefix: RootPrefix,
    pub segments: Vec<String>,
}

impl RootPath {
    pub fn parse(input: &str) -> Result<RootPath> {
        let bad = || Error::Invalid(format!("not an absolute local path: {input}"));
        let trimmed = input.trim();
        let s: String = if let Some(rest) = trimmed.strip_prefix(r"\\?\UNC\") {
            format!(r"\\{rest}")
        } else {
            trimmed.strip_prefix(r"\\?\").unwrap_or(trimmed).to_string()
        };
        if s.starts_with("\\\\") || s.starts_with("//") {
            let parts: Vec<&str> = s.split(['\\', '/']).filter(|p| !p.is_empty()).collect();
            let invalid = |p: &&str| *p == "." || *p == ".." || p.chars().any(|c| c < ' ' || "<>:\"|?*".contains(c));
            if parts.len() < 2 || parts.iter().any(invalid) {
                return Err(bad());
            }
            return Ok(RootPath { prefix: RootPrefix::Unc(parts[0].to_string()), segments: parts[1..].iter().map(|p| p.to_string()).collect() });
        }
        let b = s.as_bytes();
        if b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' {
            let lp = normalize_local_path(&s, true).ok_or_else(bad)?;
            let segments = lp.path[3..].split('\\').filter(|p| !p.is_empty()).map(String::from).collect();
            return Ok(RootPath { prefix: RootPrefix::Drive(b[0].to_ascii_uppercase() as char), segments });
        }
        if s.starts_with('/') {
            let lp = normalize_local_path(&s, false).ok_or_else(bad)?;
            return Ok(RootPath { prefix: RootPrefix::Posix, segments: lp.path.split('/').filter(|p| !p.is_empty()).map(String::from).collect() });
        }
        Err(bad())
    }

    /// Windows-style roots compare case-insensitively.
    pub fn is_windows_like(&self) -> bool {
        !matches!(self.prefix, RootPrefix::Posix)
    }

    /// `D:\a\b`, `\\host\share\x` or `/a/b`.
    pub fn to_native_string(&self) -> String {
        match &self.prefix {
            RootPrefix::Drive(c) => format!("{c}:\\{}", self.segments.join("\\")),
            RootPrefix::Unc(h) => format!("\\\\{h}\\{}", self.segments.join("\\")),
            RootPrefix::Posix => format!("/{}", self.segments.join("/")),
        }
    }

    pub fn to_path_buf(&self) -> PathBuf {
        PathBuf::from(self.to_native_string())
    }

    /// Whether `kind`/`segments` (a detected path) lie under this root; returns nothing for other kinds of roots.
    fn contains(&self, kind: &PathKind, segments: &[String]) -> bool {
        let same_prefix = match (&self.prefix, kind) {
            (RootPrefix::Drive(a), PathKind::Drive(b)) => a.eq_ignore_ascii_case(b),
            (RootPrefix::Unc(a), PathKind::Unc(b)) => a.eq_ignore_ascii_case(b),
            _ => false,
        };
        same_prefix && segments.len() >= self.segments.len() && self.segments.iter().zip(segments).all(|(a, b)| a.eq_ignore_ascii_case(b))
    }
}

#[derive(Serialize, Deserialize, Default)]
struct DeclFile {
    #[serde(default)]
    roots: BTreeMap<String, Decl>,
}

#[derive(Serialize, Deserialize, Default)]
struct Decl {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    description: Option<String>,
}

#[derive(Serialize, Deserialize, Default)]
struct LocalFile {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    search: Vec<String>,
    #[serde(default)]
    roots: BTreeMap<String, String>,
}

/// One row of `roots list`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RootInfo {
    pub token: String,
    pub description: Option<String>,
    pub path: Option<RootPath>,
}

/// Declared tokens plus this device's mapping.
#[derive(Clone, Debug)]
pub struct RootMap {
    declared: BTreeMap<String, Option<String>>,
    /// `PROJECT` and every declared token that has a local path.
    resolved: BTreeMap<String, RootPath>,
    search: Vec<RootPath>,
    warnings: Vec<String>,
}

/// Versioned token declarations.
pub const DECL_FILE: &str = ".p2pvcroots.toml";

fn decl_path(repo: &Path) -> PathBuf {
    repo.join(DECL_FILE)
}

/// Pre-versioning location of the declarations; read-only.
fn legacy_decl_path(repo: &Path) -> PathBuf {
    repo.join(META_DIR).join("roots.toml")
}

fn local_path(repo: &Path) -> PathBuf {
    repo.join(META_DIR).join("local").join("roots.toml")
}

fn read_toml<T: for<'de> Deserialize<'de> + Default>(path: &Path) -> Result<T> {
    match fs::read_to_string(path) {
        Ok(s) => toml::from_str(&s).map_err(|e| Error::Config(format!("{}: {e}", path.display()))),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(T::default()),
        Err(e) => Err(e.into()),
    }
}

fn write_toml<T: Serialize>(path: &Path, value: &T) -> Result<()> {
    fs::create_dir_all(path.parent().expect("config path has a parent"))?;
    let text = toml::to_string_pretty(value).map_err(|e| Error::Config(e.to_string()))?;
    let tmp = path.with_extension("toml.tmp");
    fs::write(&tmp, text)?;
    fs::rename(&tmp, path).inspect_err(|_| {
        let _ = fs::remove_file(&tmp);
    })?;
    Ok(())
}

/// Absolute form of the repository folder as a [`RootPath`].
fn project_root(repo: &Path) -> Result<RootPath> {
    let abs = std::path::absolute(repo)?;
    RootPath::parse(&abs.to_string_lossy())
}

impl RootMap {
    /// Reads `.p2pvcroots.toml` (and the legacy `.p2pvc/roots.toml`) and `.p2pvc/local/roots.toml` of the
    /// repository folder `repo`.
    pub fn load(repo: &Path) -> Result<RootMap> {
        let mut decl: DeclFile = read_toml(&legacy_decl_path(repo))?;
        decl.roots.extend(read_toml::<DeclFile>(&decl_path(repo))?.roots);
        let local: LocalFile = read_toml(&local_path(repo))?;
        let mut map = RootMap { declared: BTreeMap::new(), resolved: BTreeMap::new(), search: Vec::new(), warnings: Vec::new() };
        map.resolved.insert(PROJECT.into(), project_root(repo)?);
        for (token, d) in decl.roots {
            if !is_valid_token(&token) {
                // The declarations are versioned, so a peer controls them: one bad entry must not block the repository.
                map.warnings.push(format!("ignored an invalid token name in the roots declarations: {token:?}"));
                continue;
            }
            map.declared.insert(token, d.description);
        }
        for (token, path) in local.roots {
            if token != PROJECT && map.declared.contains_key(&token) {
                map.resolved.insert(token, RootPath::parse(&path)?);
            }
        }
        map.search = local.search.iter().filter_map(|s| RootPath::parse(s).ok()).collect();
        Ok(map)
    }

    /// In-memory map (tests, other front ends): `PROJECT` plus `(token, path)` pairs, all declared.
    pub fn from_parts(project: &str, pairs: &[(&str, &str)]) -> Result<RootMap> {
        let mut map = RootMap { declared: BTreeMap::new(), resolved: BTreeMap::new(), search: Vec::new(), warnings: Vec::new() };
        map.resolved.insert(PROJECT.into(), RootPath::parse(project)?);
        for (token, path) in pairs {
            if !is_valid_token(token) {
                return Err(Error::Invalid(format!("invalid token name: {token}")));
            }
            map.declared.insert((*token).into(), None);
            map.resolved.insert((*token).into(), RootPath::parse(path)?);
        }
        Ok(map)
    }

    /// Problems found while loading that did not stop the load (invalid tokens in the versioned declarations were
    /// skipped). They contain peer-controlled text: escape control characters before printing.
    pub fn warnings(&self) -> &[String] {
        &self.warnings
    }

    /// The local path of a token that is mapped on this device.
    pub fn get(&self, token: &str) -> Option<&RootPath> {
        self.resolved.get(token)
    }

    /// Mapped tokens (`PROJECT` included), sorted by name.
    pub fn resolved(&self) -> impl Iterator<Item = (&str, &RootPath)> {
        self.resolved.iter().map(|(k, v)| (k.as_str(), v))
    }

    /// Declared tokens without a local path on this device.
    pub fn unmapped(&self) -> Vec<&str> {
        self.declared.keys().filter(|t| !self.resolved.contains_key(*t)).map(String::as_str).collect()
    }

    /// `PROJECT` first, then the declared tokens.
    pub fn list(&self) -> Vec<RootInfo> {
        let mut out = vec![RootInfo { token: PROJECT.into(), description: self.declared.get(PROJECT).cloned().flatten(), path: self.resolved.get(PROJECT).cloned() }];
        for (token, description) in self.declared.iter().filter(|(t, _)| *t != PROJECT) {
            out.push(RootInfo { token: token.clone(), description: description.clone(), path: self.resolved.get(token).cloned() });
        }
        out
    }

    pub fn search_dirs(&self) -> &[RootPath] {
        &self.search
    }

    /// The deepest root containing the detected path (ties: the lexicographically first token).
    pub fn find(&self, kind: &PathKind, segments: &[String]) -> Option<(&str, &RootPath)> {
        let mut best: Option<(&str, &RootPath)> = None;
        for (token, root) in &self.resolved {
            if root.contains(kind, segments) && best.is_none_or(|(_, b)| root.segments.len() > b.segments.len()) {
                best = Some((token, root));
            }
        }
        best
    }

    /// Identifies the mapping; stored with scan caches so that remapping invalidates them.
    pub fn fingerprint(&self) -> [u8; 32] {
        let mut h = blake3::Hasher::new();
        for (token, root) in &self.resolved {
            h.update(token.as_bytes()).update(&[0]).update(root.to_native_string().as_bytes()).update(&[0]);
        }
        *h.finalize().as_bytes()
    }
}

/// Declares `token` in the versioned `.p2pvcroots.toml` (keeps an existing description when `description` is `None`).
pub fn declare_root(repo: &Path, token: &str, description: Option<&str>) -> Result<()> {
    if !is_valid_token(token) {
        return Err(Error::Invalid(format!("invalid token name (use A-Z, 0-9, _; max 32): {token}")));
    }
    let path = decl_path(repo);
    let mut decl: DeclFile = read_toml(&path)?;
    if decl.roots.is_empty() {
        // First write: carry over declarations from the legacy unversioned file.
        decl.roots = read_toml::<DeclFile>(&legacy_decl_path(repo))?.roots;
    }
    let entry = decl.roots.entry(token.to_string()).or_default();
    if let Some(d) = description {
        entry.description = Some(d.to_string());
    }
    write_toml(&path, &decl)
}

/// Maps `token` to `path` on this device (declares the token first when it is new). `PROJECT` cannot be remapped.
pub fn set_local_root(repo: &Path, token: &str, path: &str) -> Result<()> {
    if token == PROJECT {
        return Err(Error::Invalid("PROJECT is always the repository root".into()));
    }
    let root = RootPath::parse(path)?;
    declare_root(repo, token, None)?;
    let file = local_path(repo);
    let mut local: LocalFile = read_toml(&file)?;
    local.roots.insert(token.to_string(), root.to_native_string());
    write_toml(&file, &local)
}

/// Sets this device's path for `token` without declaring the token in `.p2pvcroots.toml`. Used before the first
/// checkout of a cloned repository: the declaration arrives with the checkout, and entries for tokens that are
/// never declared are ignored when the map is loaded.
pub fn preset_local_root(repo: &Path, token: &str, path: &str) -> Result<()> {
    if token == PROJECT || !is_valid_token(token) {
        return Err(Error::Invalid(format!("invalid token name: {token}")));
    }
    let root = RootPath::parse(path)?;
    let file = local_path(repo);
    let mut local: LocalFile = read_toml(&file)?;
    local.roots.insert(token.to_string(), root.to_native_string());
    write_toml(&file, &local)
}

/// Adds a folder for the missing-file finder.
pub fn add_search_dir(repo: &Path, path: &str) -> Result<()> {
    let root = RootPath::parse(path)?.to_native_string();
    let file = local_path(repo);
    let mut local: LocalFile = read_toml(&file)?;
    if !local.search.contains(&root) {
        local.search.push(root);
    }
    write_toml(&file, &local)
}
