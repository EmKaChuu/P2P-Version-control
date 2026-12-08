//! `.p2pvcattributes` parser (stub: parsed, not used by any operation yet).
//!
//! One rule per line: `<glob> <attr>...`, with gitignore-style globs and `#` comments.
//! Attributes: `lockable`, `-lockable`, `text`, `binary`. Later rules override earlier ones.

use ignore::gitignore::{Gitignore, GitignoreBuilder};
use std::path::Path;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct FileAttrs {
    pub lockable: bool,
    /// `Some(true)` = text, `Some(false)` = binary, `None` = detect from content.
    pub text: Option<bool>,
}

pub struct Attributes {
    rules: Vec<(Gitignore, Vec<String>)>,
}

impl Attributes {
    pub fn parse(source: &str) -> Self {
        let mut rules = Vec::new();
        for line in source.lines().map(str::trim).filter(|l| !l.is_empty() && !l.starts_with('#')) {
            let mut words = line.split_whitespace();
            let Some(glob) = words.next() else { continue };
            let attrs: Vec<String> = words.map(str::to_string).collect();
            let mut b = GitignoreBuilder::new("");
            if b.add_line(None, glob).is_ok() {
                if let Ok(g) = b.build() {
                    rules.push((g, attrs));
                }
            }
        }
        Attributes { rules }
    }

    pub fn lookup(&self, rel_path: &str) -> FileAttrs {
        let mut out = FileAttrs::default();
        for (glob, attrs) in &self.rules {
            if !glob.matched(Path::new(rel_path), false).is_ignore() {
                continue;
            }
            for a in attrs {
                match a.as_str() {
                    "lockable" => out.lockable = true,
                    "-lockable" => out.lockable = false,
                    "text" => out.text = Some(true),
                    "binary" | "-text" => out.text = Some(false),
                    _ => {}
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rules_match_and_override() {
        let a = Attributes::parse("# comment\n*.psd lockable binary\n*.txt text\nart/** lockable\nart/notes.txt -lockable\n");
        assert_eq!(a.lookup("x/y/a.psd"), FileAttrs { lockable: true, text: Some(false) });
        assert_eq!(a.lookup("readme.txt"), FileAttrs { lockable: false, text: Some(true) });
        assert!(a.lookup("art/model.blend").lockable);
        assert!(!a.lookup("art/notes.txt").lockable);
        assert_eq!(a.lookup("src/main.rs"), FileAttrs::default());
    }
}
