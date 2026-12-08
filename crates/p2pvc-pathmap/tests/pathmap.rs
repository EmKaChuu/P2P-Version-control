use p2pvc_pathmap::*;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn roots(project: &str, pairs: &[(&str, &str)]) -> RootMap {
    RootMap::from_parts(project, pairs).unwrap()
}

fn canon(text: &str, r: &RootMap) -> String {
    canonicalize_str(text, r).text
}

fn expand(text: &str, r: &RootMap) -> String {
    expand_str(text, r).text
}

#[test]
fn drive_boundary_rejects_https_and_glued_letters() {
    assert!(detect("see https://example.com/a/b and ftp://host/x").is_empty());
    assert!(detect("key:\\value  abcC:\\x  Note:/y").is_empty());
    let spans = detect("see https://example.com/a and D:/x/y.");
    assert_eq!(spans.len(), 1);
    assert_eq!(spans[0].text("see https://example.com/a and D:/x/y."), "D:/x/y");
    assert_eq!(spans[0].style.separator, Separator::Slash);
}

#[test]
fn detects_styles() {
    let text = r#"a=D:\proj\a.txt b="D:\My Dir\b.txt" c=D:\\proj\\c.txt d=file:///D:/my%20dir/d.txt e=\\nas\share\e.txt f='D:/q/f.txt'"#;
    let spans = detect(text);
    assert_eq!(spans.len(), 6, "{spans:?}");
    assert_eq!(spans[0].text(text), r"D:\proj\a.txt");
    assert_eq!((spans[0].style.separator, spans[0].style.escaping), (Separator::Backslash, Escaping::None));
    assert_eq!(spans[1].text(text), r"D:\My Dir\b.txt"); // quoted: spaces allowed
    assert_eq!(spans[1].style.quote, Quote::Double);
    assert_eq!(spans[2].text(text), r"D:\\proj\\c.txt");
    assert_eq!(spans[2].style.escaping, Escaping::JsonDoubleBackslash);
    assert_eq!(spans[3].text(text), "file:///D:/my%20dir/d.txt");
    assert_eq!(spans[3].style.escaping, Escaping::UrlEncoded);
    assert_eq!(spans[3].segments, vec!["my dir", "d.txt"]);
    assert_eq!(spans[4].kind, PathKind::Unc("nas".into()));
    assert_eq!(spans[4].segments, vec!["share", "e.txt"]);
    assert_eq!(spans[5].style.quote, Quote::Single);
}

#[test]
fn unquoted_paths_stop_at_terminators() {
    let text = "x=D:\\a\\b;y=D:\\c\\d, (D:\\e\\f) <D:\\g> D:\\h i D:\\j.";
    let ends: Vec<&str> = detect(text).iter().map(|s| s.text(text)).collect();
    assert_eq!(ends, vec!["D:\\a\\b", "D:\\c\\d", "D:\\e\\f", "D:\\g", "D:\\h", "D:\\j"]);
}

#[test]
fn json_unc_and_escaped_quote() {
    let text = r#"{"p":"\\\\nas\\share\\x\\y.bin","q":"\"D:\\a\\b\""}"#;
    let spans = detect(text);
    assert_eq!(spans.len(), 2, "{spans:?}");
    assert_eq!(spans[0].style.escaping, Escaping::JsonDoubleBackslash);
    assert_eq!(spans[0].segments, vec!["share", "x", "y.bin"]);
    assert_eq!(spans[1].text(text), r"D:\\a\\b");
}

#[test]
fn canonical_form_and_style_flags() {
    let r = roots(r"D:\proj", &[("ASSETS", r"\\nas\share\lib")]);
    assert_eq!(canon(r"p=D:\proj\a\b.txt", &r), "p={PROJECT|b}/a/b.txt");
    assert_eq!(canon("p=D:/proj/a/b.txt", &r), "p={PROJECT}/a/b.txt");
    assert_eq!(canon(r#""D:\\proj\\a.txt""#, &r), r#""{PROJECT|j}/a.txt""#);
    assert_eq!(canon("file:///D:/proj/my%20dir/x.png", &r), "{PROJECT|u}/my%20dir/x.png");
    assert_eq!(canon("d:/proj/x", &r), "{PROJECT|l}/x");
    assert_eq!(canon("D:/proj", &r), "{PROJECT|e}/");
    assert_eq!(canon("D:/proj/", &r), "{PROJECT}/");
    assert_eq!(canon(r"\\nas\share\lib\m.fbx", &r), "{ASSETS|b}/m.fbx");
    // host written in another case: the original root text is recorded inline
    let c = canon(r"\\NAS\SHARE\LIB\m.fbx", &r);
    assert_eq!(c, "{ASSETS|bc:%5C%5CNAS%5CSHARE%5CLIB}/m.fbx");
    assert_eq!(expand(&c, &r), r"\\NAS\SHARE\LIB\m.fbx");
}

#[test]
fn byte_exact_roundtrip_same_device() {
    let r = roots(r"D:\proj", &[("ASSETS", r"E:\Biblioteka"), ("NAS", r"\\nas\share\lib")]);
    let samples = [
        "datadir=D:/proj/data\nbase=\"D:/proj/my dir/x\"\n",
        r#"{"a":"D:\\proj\\x\\y.txt","b":"E:\\Biblioteka\\m.fbx","c":"C:\\buildbot\\out"}"#,
        r"@echo off\r\nset P=D:\proj\bin\tool.exe /i E:\Biblioteka\a.cfg",
        "u=file:///E:/Biblioteka/a%20b/c.png end",
        r"share=\\nas\share\lib\a\b.dat;other=\\nas\share\other\z",
        "mixed=D:\\proj/a\\b and d:\\PROJ\\x and D:\\Proj\\Case",
        "dots=D:/proj/a. trailing=D:/proj/dir/ root=D:/proj end",
        "literal={PROJECT}/x and {{ASSETS}/y and {UNKNOWN}/z {PROJECT|zz}/q",
        "D:/proj/a{PROJECT}/b D:/proj/\u{00e9}\u{4e2d}/f.txt \"D:/proj/q r/s\"",
        "",
        "no paths here at all: 12:30 https://x.y/z",
    ];
    for s in samples {
        let c = canonicalize_str(s, &r);
        assert_eq!(expand(&c.text, &r), s, "sample {s:?} -> {:?}", c.text);
    }
}

#[test]
fn remap_to_other_device_preserves_style() {
    let a = roots(r"D:\proj", &[]);
    let b = roots(r"E:\work\proj", &[]);
    let src = "datadir=D:/proj/data\n{\"x\":\"D:\\\\proj\\\\x.txt\"}\nset P=D:\\proj\\bin\\t.exe\nurl=file:///D:/proj/my%20dir/a.png\nlower=d:/proj/z\n";
    let canonical = canon(src, &a);
    assert!(!canonical.contains("D:") && !canonical.contains("d:"));
    let on_b = expand(&canonical, &b);
    assert_eq!(on_b, "datadir=E:/work/proj/data\n{\"x\":\"E:\\\\work\\\\proj\\\\x.txt\"}\nset P=E:\\work\\proj\\bin\\t.exe\nurl=file:///E:/work/proj/my%20dir/a.png\nlower=e:/work/proj/z\n");
    // and back: device B's text canonicalizes to the same canonical form
    assert_eq!(canon(&on_b, &b), canonical);
}

#[test]
fn outside_roots_untouched_and_longest_root_wins() {
    let r = roots(r"D:\proj", &[("LIB", r"D:\proj\lib")]);
    let src = r"a=C:\buildbot\x b=D:\project\y c=D:\proj\lib\m d=D:\proj\src\n";
    let out = canon(src, &r);
    assert_eq!(out, r"a=C:\buildbot\x b=D:\project\y c={LIB|b}/m d={PROJECT|b}/src/n");
    assert_eq!(expand(&out, &r), src);
}

#[test]
fn mixed_separators_below_the_root_are_rewritten_verbatim() {
    let r = roots(r"D:\redm-server", &[]);
    let src = r"plugin-dir=D:\redm-server\mariadb/lib/plugin";
    let c = canonicalize_str(src, &r);
    assert!(c.skipped.is_empty(), "{:?}", c.skipped);
    assert_eq!(c.text, r"plugin-dir={PROJECT|bm}/\mariadb/lib/plugin");
    assert_eq!(expand(&c.text, &r), src);
    // another device keeps the remainder as written
    let other = roots(r"E:\w\srv", &[]);
    assert_eq!(expand(&c.text, &other), r"plugin-dir=E:\w\srv\mariadb/lib/plugin");
    // forward-slash root style with a backslash below it
    let f = canonicalize_str(r"x=D:/redm-server/a\b/c y", &r);
    assert_eq!(expand(&f.text, &r), r"x=D:/redm-server/a\b/c y");
    assert!(f.text.starts_with("x={PROJECT|m}/"));
    // mixed separators inside the root itself, and dot segments, are still skipped
    let r2 = roots(r"D:\redm\server", &[]);
    let n = canonicalize_str(r"a=D:\redm/server\x b=D:\redm\server\a/../b", &r2);
    assert!(n.rewrites.is_empty(), "{:?}", n.rewrites);
    assert_eq!(n.skipped.len(), 2);
}

#[test]
fn case_differences_in_the_root_roundtrip_on_the_same_device() {
    let r = roots(r"D:\redm-server", &[]);
    let src = r"a=d:\RedM-Server\x b=D:/REDM-SERVER/y/z c=D:\redm-server\ok d=D:\redm-serverX\no";
    let c = canonicalize_str(src, &r);
    assert!(c.skipped.is_empty());
    assert_eq!(c.rewrites.len(), 3); // `redm-serverX` is not a directory-boundary match
    assert!(c.text.contains(r"{PROJECT|blc:d:%5CRedM-Server}/x"), "{}", c.text);
    assert_eq!(expand(&c.text, &r), src);
    // case inside a mixed-separator path too
    let m = canonicalize_str(r"p=D:\Redm-Server\a/b", &r);
    assert_eq!(expand(&m.text, &r), r"p=D:\Redm-Server\a/b");
    // other device: its own root exactly as configured
    let other = roots(r"E:\Work", &[]);
    assert_eq!(expand(&c.text, &other), r"a=e:\Work\x b=E:/Work/y/z c=E:\Work\ok d=D:\redm-serverX\no");
    // recorded casing is not used for a different root
    assert_eq!(expand("{PROJECT|c:D%3A%5CELSEWHERE}/x", &r), "D:/redm-server/x");
}

#[test]
fn crafted_tokens_do_not_escape_the_root() {
    let r = roots(r"D:\proj", &[("ASSETS", r"E:\lib")]);
    for t in ["{ASSETS}/../../Users/x", "{PROJECT}/a/./b", "{PROJECT}//x", r"{PROJECT|m}/\a/../b", "{PROJECT|m}/a/b", "{PROJECT|e}/a"] {
        let e = expand_str(t, &r);
        assert_eq!(e.text, t, "{t}");
        assert_eq!(e.expanded, 0);
    }
    assert_eq!(expand("{ASSETS}/a/b", &r), "E:/lib/a/b");
}

#[test]
fn unresolved_tokens_stay_and_literals_are_escaped() {
    let r = roots(r"D:\proj", &[]);
    let e = expand_str("p={ASSETS}/a/b q={PROJECT}/c", &r);
    assert_eq!(e.text, "p={ASSETS}/a/b q=D:/proj/c");
    assert_eq!(e.unresolved, vec!["ASSETS"]);
    // a literal that looks like a mapped token survives a round trip through the canonical form
    let lit = "text {PROJECT}/not-a-path";
    let c = canon(lit, &r);
    assert_eq!(c, "text {{PROJECT}/not-a-path");
    assert_eq!(expand(&c, &r), lit);
}

#[test]
fn utf16_and_latin1_text_roundtrip() {
    let m = PathMapper::new(roots(r"D:\proj", &[]));
    let text = "path=D:\\proj\\\u{0142}\\a.txt\r\n";
    let mut utf16 = vec![0xFF, 0xFE];
    utf16.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
    let c = m.canonicalize_bytes("a.ini", &utf16).expect("utf-16 text is rewritten");
    assert_ne!(c, utf16);
    assert_eq!(m.expand_bytes("a.ini", &c).unwrap(), utf16);

    let latin1 = b"p=D:\\proj\\caf\xe9\\x.txt\r\n".to_vec(); // invalid UTF-8, plain 8-bit text
    let c = m.canonicalize_bytes("a.bat", &latin1).unwrap();
    assert!(c.starts_with(b"p={PROJECT|b}/caf\xe9/x.txt"));
    assert_eq!(m.expand_bytes("a.bat", &c).unwrap(), latin1);
}

struct Fixed;

impl BinaryHandler for Fixed {
    fn name(&self) -> &'static str {
        "fixed"
    }
    fn matches(&self, file_name: &str, _head: &[u8]) -> bool {
        file_name.ends_with(".fx")
    }
    fn canonicalize(&self, data: &[u8], _: &RootMap) -> p2pvc_pathmap::Result<Option<Vec<u8>>> {
        Ok(Some(data.iter().map(|b| b.to_ascii_uppercase()).collect()))
    }
    fn expand(&self, data: &[u8], _: &RootMap) -> p2pvc_pathmap::Result<Option<Vec<u8>>> {
        Ok(Some(data.iter().map(|b| b.to_ascii_lowercase()).collect()))
    }
}

#[test]
fn binary_files_are_reported_but_not_rewritten() {
    let m = PathMapper::new(roots(r"D:\proj", &[]));
    let mut bin = vec![0u8, 1, 2, 3];
    bin.extend_from_slice(b"\0D:\\proj\\data\\a.bin\0junk\0C:\\buildbot\\work\\out.pdb\0");
    bin.extend([0x01, 0x02]);
    bin.extend("E:\\Other\\x.dll".encode_utf16().flat_map(u16::to_le_bytes));
    bin.extend([0, 0, 9]);
    assert!(m.canonicalize_bytes("tool.exe", &bin).is_none());
    assert!(m.expand_bytes("tool.exe", &bin).is_none());
    let (binary, refs) = m.scan_bytes("tool.exe", &bin);
    assert!(binary);
    let texts: Vec<(&str, Option<&str>, Option<StringEncoding>)> = refs.iter().map(|r| (r.text.as_str(), r.token.as_deref(), r.binary)).collect();
    assert_eq!(
        texts,
        vec![
            (r"D:\proj\data\a.bin", Some("PROJECT"), Some(StringEncoding::Ascii)),
            (r"C:\buildbot\work\out.pdb", None, Some(StringEncoding::Ascii)),
            (r"E:\Other\x.dll", None, Some(StringEncoding::Utf16Le)),
        ]
    );
    assert_eq!(&bin[refs[0].offset..refs[0].offset + refs[0].byte_len], br"D:\proj\data\a.bin");

    // a registered handler takes over its own files only
    let mut reg = HandlerRegistry::new();
    reg.register(Arc::new(Fixed));
    let m2 = PathMapper::new(roots(r"D:\proj", &[])).with_registry(reg);
    assert_ne!(m.fingerprint(), m2.fingerprint());
    assert_eq!(m2.canonicalize_bytes("a.fx", b"\0abc").unwrap(), b"\0ABC");
    assert!(m2.canonicalize_bytes("a.exe", &bin).is_none());
}

fn refs_of(files: &[(&str, &str)]) -> FolderReport {
    let m = PathMapper::new(roots(r"D:\proj", &[]));
    FolderReport {
        files: files
            .iter()
            .map(|(rel, text)| FileReport { rel: rel.to_string(), binary: false, refs: m.scan_bytes(rel, text.as_bytes()).1 })
            .collect(),
        skipped_large: 0,
    }
}

#[test]
fn suggestions_group_by_common_prefix() {
    let report = refs_of(&[
        ("a.json", r#"{"a":"E:\\Biblioteka\\models\\x.fbx","b":"E:\\Biblioteka\\textures\\y.png","c":"D:\\proj\\own.txt"}"#),
        ("b.cfg", "lib=E:/Biblioteka/sounds/z.ogg\ntools=F:/Tools/bin/t.exe\nsys=C:/Windows/System32/x.dll\n"),
        ("c.cfg", "again=E:/Biblioteka/models/q.fbx\nunc=\\\\nas\\share\\lib\\m.dat\n"),
    ]);
    let roots = roots(r"D:\proj", &[("BIBLIOTEKA", r"Z:\somewhere")]);
    let s = suggest_roots(&report, &roots);
    let got: Vec<(&str, &str, usize, usize)> = s.iter().map(|x| (x.token.as_str(), x.path.as_str(), x.references, x.files)).collect();
    assert_eq!(got, vec![("BIBLIOTEKA_2", r"E:\Biblioteka", 4, 3), ("BIN", r"F:\Tools\bin", 1, 1), ("LIB", r"\\nas\share\lib", 1, 1)]);
}

#[test]
fn missing_finder_by_hash_name_and_size() {
    let dir = tempfile::tempdir().unwrap();
    let lib = dir.path().join("lib");
    fs::create_dir_all(lib.join("sub/deep")).unwrap();
    fs::create_dir_all(lib.join("other")).unwrap();
    fs::write(lib.join("sub/deep/Model.fbx"), b"the right content").unwrap();
    fs::write(lib.join("other/model.fbx"), b"another version!!").unwrap(); // same length, different bytes
    fs::write(lib.join("other/renamed.bin"), b"the right content").unwrap();
    fs::write(lib.join("other/unrelated.txt"), b"zzz").unwrap();
    let idx = FileIndex::build(&[lib.clone()]).unwrap();
    assert_eq!(idx.len(), 4);

    let hash = *blake3::hash(b"the right content").as_bytes();
    let wanted = Wanted { name: "model.fbx".into(), size: Some(17), hash: Some(hash) };
    let found = idx.find(&wanted);
    let by: Vec<(String, Confidence)> = found.iter().map(|c| (c.path.file_name().unwrap().to_string_lossy().into_owned(), c.confidence)).collect();
    assert_eq!(by[0].1, Confidence::ExactHash);
    assert!(by.contains(&("renamed.bin".to_string(), Confidence::ExactHash)));
    assert!(by.contains(&("model.fbx".to_string(), Confidence::ContentDiffers)));
    assert_eq!(found.iter().filter(|c| c.auto_fix_allowed()).count(), 2);

    // without a hash nothing may be applied automatically
    let weak = idx.find(&Wanted { name: "model.fbx".into(), size: Some(17), hash: None });
    assert_eq!(weak.len(), 2);
    assert!(weak.iter().all(|c| c.confidence == Confidence::NameAndSize && !c.auto_fix_allowed()));
    let by_name = idx.find(&Wanted::from_path(r"D:\old\place\Model.FBX"));
    assert!(by_name.iter().all(|c| c.confidence == Confidence::NameOnly));
    assert!(idx.find(&Wanted::from_path("D:/nothing.here")).is_empty());
}

#[test]
fn roots_files_roundtrip() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    declare_root(repo, "ASSETS", Some("Shared library")).unwrap();
    assert!(declare_root(repo, "bad name", None).is_err());
    let m = RootMap::load(repo).unwrap();
    assert_eq!(m.unmapped(), vec!["ASSETS"]);
    assert!(m.get("ASSETS").is_none());
    assert!(repo.join(DECL_FILE).is_file(), "declarations are a versioned repo-root file");
    assert!(!repo.join(".p2pvc").join("roots.toml").exists());
    set_local_root(repo, "ASSETS", "d:/Biblioteka/").unwrap();
    set_local_root(repo, "NEWONE", r"\\nas\share").unwrap();
    assert!(set_local_root(repo, "PROJECT", r"D:\x").is_err());
    assert!(set_local_root(repo, "REL", "relative/dir").is_err());
    add_search_dir(repo, r"E:\Downloads").unwrap();
    let m = RootMap::load(repo).unwrap();
    assert_eq!(m.get("ASSETS").unwrap().to_native_string(), r"D:\Biblioteka");
    assert_eq!(m.get("NEWONE").unwrap().to_native_string(), r"\\nas\share");
    assert_eq!(m.search_dirs().len(), 1);
    let list = m.list();
    assert_eq!(list[0].token, "PROJECT");
    assert_eq!(list[1].description.as_deref(), Some("Shared library"));
    let again = RootMap::load(repo).unwrap();
    assert_eq!(again.fingerprint(), m.fingerprint());
    set_local_root(repo, "ASSETS", r"E:\other").unwrap();
    assert_ne!(RootMap::load(repo).unwrap().fingerprint(), m.fingerprint());
}

fn fixture_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join("server")
}

#[test]
fn fixture_corpus_remaps_and_leaves_portable_files_alone() {
    let a = PathMapper::new(roots(r"D:\redm-server", &[("LIBRARY", r"D:\Biblioteka")]));
    let b = PathMapper::new(roots(r"E:\work\redm-server", &[("LIBRARY", r"G:\libs")]));
    let mut changed = Vec::new();
    for rel in ["mariadb/data/my.ini", "txData/default/config.json", "start.bat", "server.cfg"] {
        let data = fs::read(fixture_dir().join(rel)).unwrap();
        match a.canonicalize_bytes(rel, &data) {
            None => assert!(rel == "start.bat" || rel == "server.cfg", "{rel} should contain mappable paths"),
            Some(canonical) => {
                changed.push(rel);
                let text = String::from_utf8(canonical.clone()).unwrap();
                assert!(!text.contains("redm-server"), "{text}");
                assert!(text.contains("buildbot"), "foreign paths stay: {text}");
                assert_eq!(a.expand_bytes(rel, &canonical).unwrap(), data, "same-device round trip of {rel}");
                let remote = String::from_utf8(b.expand_bytes(rel, &canonical).unwrap()).unwrap();
                assert!(!remote.contains("D:"), "{remote}");
                if rel.ends_with("my.ini") {
                    assert!(remote.contains("datadir=E:/work/redm-server/mariadb/data"));
                    assert!(remote.contains("log_error=\"E:/work/redm-server/mariadb/data/error.log\""));
                } else {
                    assert!(remote.contains(r"E:\\work\\redm-server\\resources"));
                    assert!(remote.contains(r"G:\\libs\\models"));
                    assert!(remote.contains("https://docs.example.com/guide"));
                    assert!(remote.contains(r"C:\\buildbot\\out"));
                }
            }
        }
    }
    assert_eq!(changed, vec!["mariadb/data/my.ini", "txData/default/config.json"]);
}

#[test]
fn folder_scan_reports_without_modifying() {
    let m = PathMapper::new(roots(r"D:\redm-server", &[]));
    let before = fs::read(fixture_dir().join("mariadb/data/my.ini")).unwrap();
    let report = scan_folder(&fixture_dir(), &m).unwrap();
    assert_eq!(fs::read(fixture_dir().join("mariadb/data/my.ini")).unwrap(), before);
    let rels: Vec<&str> = report.files.iter().map(|f| f.rel.as_str()).collect();
    assert_eq!(rels, vec!["mariadb/data/my.ini", "txData/default/config.json"]);
    let foreign: Vec<&str> = report.all_refs().filter(|(_, r)| !r.in_root()).map(|(_, r)| r.text.as_str()).collect();
    assert!(foreign.contains(&"C:/buildbot/mariadb/lib/plugin") && foreign.contains(&r"D:\\Biblioteka\\models"));
    let suggestions = suggest_roots(&report, m.roots());
    assert_eq!(suggestions.iter().map(|s| (s.token.as_str(), s.path.as_str())).collect::<Vec<_>>(), vec![("BUILDBOT", r"C:\buildbot"), ("MODELS", r"D:\Biblioteka\models")]);
}

#[test]
fn legacy_declarations_are_still_read_and_migrated() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    fs::create_dir_all(repo.join(".p2pvc")).unwrap();
    fs::write(repo.join(".p2pvc").join("roots.toml"), "[roots.OLD]\ndescription = \"legacy\"\n").unwrap();
    let m = RootMap::load(repo).unwrap();
    assert_eq!(m.unmapped(), vec!["OLD"]);
    set_local_root(repo, "NEW", r"E:\new").unwrap();
    let text = fs::read_to_string(repo.join(DECL_FILE)).unwrap();
    assert!(text.contains("OLD") && text.contains("NEW"), "{text}");
    assert!(fs::read_to_string(repo.join(".p2pvc").join("local").join("roots.toml")).unwrap().contains("E:"));
}

#[test]
fn invalid_tokens_in_the_versioned_declarations_are_skipped_with_a_warning() {
    let dir = tempfile::tempdir().unwrap();
    let repo = dir.path();
    // a peer committed one bad token (lower case, a path trick, an escape sequence) next to good ones
    fs::write(repo.join(DECL_FILE), "[roots.GOOD]\ndescription = \"fine\"\n[roots.bad]\n[\"roots\".\"A/../B\"]\n[roots.\"\\u001b[31mRED\"]\n[roots.ALSO_OK]\n").unwrap();
    let m = RootMap::load(repo).expect("one bad token must not block the repository");
    assert_eq!(m.unmapped(), vec!["ALSO_OK", "GOOD"]);
    assert_eq!(m.warnings().len(), 3, "{:?}", m.warnings());
    assert!(m.warnings().iter().all(|w| w.contains("invalid token")));
    assert!(m.warnings().iter().any(|w| w.contains("bad")));
    // the warning shows the token escaped (Debug), never the raw escape character
    assert!(m.warnings().iter().all(|w| !w.contains('\u{1b}')), "{:?}", m.warnings());
    // a clean file has no warnings
    fs::write(repo.join(DECL_FILE), "[roots.GOOD]\n").unwrap();
    assert!(RootMap::load(repo).unwrap().warnings().is_empty());
}
