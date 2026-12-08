//! Proposes root tokens from the absolute paths found in a folder. Nothing is applied: the user approves.

use crate::detect::PathKind;
use crate::report::FolderReport;
use crate::roots::{RootMap, PROJECT};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Suggestion {
    /// Proposed token name (unique among declared tokens and other suggestions).
    pub token: String,
    /// Common folder of the paths in the group, as found in the files (`D:\Biblioteka`).
    pub path: String,
    pub references: usize,
    /// Number of distinct files that mention the folder.
    pub files: usize,
    pub examples: Vec<String>,
}

/// Folders that belong to the operating system or an installation, not to a project.
const SYSTEM_DIRS: &[&str] = &["windows", "program files", "program files (x86)", "programdata", "$recycle.bin", "system volume information"];

struct Group {
    kind: PathKind,
    prefix: Vec<String>,
    references: usize,
    files: BTreeSet<String>,
    examples: Vec<String>,
}

/// The folder part of a path: a last segment with an extension is taken for a file name.
fn dir_segments(segments: &[String], trailing_sep: bool, is_unc: bool) -> &[String] {
    let min = usize::from(is_unc); // a UNC path keeps its share
    match segments.last() {
        Some(last) if !trailing_sep && segments.len() > min && last.rfind('.').is_some_and(|i| i > 0) => &segments[..segments.len() - 1],
        _ => segments,
    }
}

fn token_name(prefix: &[String], kind: &PathKind) -> String {
    let base = match (prefix.last(), kind) {
        (Some(last), _) => last.clone(),
        (None, PathKind::Drive(c)) => format!("DRIVE_{c}"),
        (None, PathKind::Unc(h)) => h.clone(),
    };
    let mut name = String::new();
    for c in base.chars() {
        let c = if c.is_ascii_alphanumeric() { c.to_ascii_uppercase() } else { '_' };
        if c != '_' || !name.ends_with('_') {
            name.push(c);
        }
    }
    let mut name = name.trim_matches('_').to_string();
    if name.is_empty() {
        name = "ROOT".into();
    }
    if !name.as_bytes()[0].is_ascii_uppercase() {
        name = format!("R_{name}");
    }
    name.truncate(28);
    name
}

fn display_path(g: &Group) -> String {
    match &g.kind {
        PathKind::Drive(c) => format!("{}:\\{}", c.to_ascii_uppercase(), g.prefix.join("\\")),
        PathKind::Unc(h) => format!("\\\\{h}\\{}", g.prefix.join("\\")),
    }
}

/// Groups the absolute paths outside every mapped root by common folder and proposes a token for each group
/// (most referenced first). Paths below the repository root (`PROJECT`) and operating-system folders are skipped.
pub fn suggest_roots(report: &FolderReport, roots: &RootMap) -> Vec<Suggestion> {
    let mut groups: BTreeMap<String, Group> = BTreeMap::new();
    for (file, r) in report.all_refs().filter(|(_, r)| !r.in_root()) {
        let is_unc = matches!(r.kind, PathKind::Unc(_));
        let dir = dir_segments(&r.segments, r.trailing_sep, is_unc);
        let first = dir.first().map(|s| s.to_lowercase());
        if first.as_deref().is_some_and(|f| SYSTEM_DIRS.contains(&f)) && !is_unc {
            continue;
        }
        let key = match &r.kind {
            PathKind::Drive(c) => format!("{}:/{}", c.to_ascii_lowercase(), first.clone().unwrap_or_default()),
            PathKind::Unc(h) => format!("//{}/{}", h.to_lowercase(), first.clone().unwrap_or_default()),
        };
        let g = groups.entry(key).or_insert_with(|| Group { kind: r.kind.clone(), prefix: dir.to_vec(), references: 0, files: BTreeSet::new(), examples: Vec::new() });
        let common = g.prefix.iter().zip(dir).take_while(|(a, b)| a.eq_ignore_ascii_case(b)).count();
        g.prefix.truncate(common);
        g.references += 1;
        g.files.insert(file.to_string());
        if g.examples.len() < 3 && !g.examples.contains(&r.text) {
            g.examples.push(r.text.clone());
        }
    }
    let mut taken: BTreeSet<String> = roots.list().into_iter().map(|i| i.token).collect();
    taken.insert(PROJECT.into());
    let mut groups: Vec<Group> = groups.into_values().collect();
    groups.sort_by(|a, b| b.references.cmp(&a.references).then_with(|| display_path(a).cmp(&display_path(b))));
    let mut out = Vec::new();
    for g in groups {
        let base = token_name(&g.prefix, &g.kind);
        let mut token = base.clone();
        let mut n = 2;
        while taken.contains(&token) {
            token = format!("{base}_{n}");
            n += 1;
        }
        taken.insert(token.clone());
        out.push(Suggestion { token, path: display_path(&g), references: g.references, files: g.files.len(), examples: g.examples });
    }
    out
}
