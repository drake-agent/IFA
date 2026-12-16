//! Dead-pub ratchet: every `pub fn`, `pub struct`, `pub enum` and `pub const` of the library must be named, as a
//! whole word in comment-free code, by some other library file, `src/main.rs` or a `tests/**/*.rs` file. An item
//! nothing else names is dead (or should be private) and fails, unless `dead-pub-baseline.txt` lists it. A baseline
//! entry that is no longer dead, or whose item is gone, fails too. `scripts/check.sh baselines` fails on a baseline
//! line the target branch lacks, so the list only shrinks.

mod source;

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

const BASELINE: &str = "dead-pub-baseline.txt";

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// One file's code with comments and strings blanked (`source::File::bare`), and whether its `pub` items are checked
/// (library files) or it only counts as a user (`src/main.rs`, test files).
struct Src {
    rel: String,
    bare: String,
    declares: bool,
}

fn words(bare: &str) -> BTreeSet<&str> {
    let re = regex::Regex::new(r"\b[A-Za-z_][A-Za-z0-9_]*\b").unwrap();
    re.find_iter(bare).map(|m| m.as_str()).collect()
}

fn pub_items(bare: &str) -> BTreeSet<String> {
    let re = regex::Regex::new(
        r"\bpub\s+(?:(?:(?:const|async|unsafe)\s+)*fn\s+(\w+)|struct\s+(\w+)|enum\s+(\w+)|const\s+(\w+)\s*:)",
    )
    .unwrap();
    re.captures_iter(bare).filter_map(|c| (1..=4).find_map(|i| c.get(i)).map(|m| m.as_str().to_string())).collect()
}

/// `<path> <name>` per line; `#` starts a comment. Returns the entries and any malformed lines.
fn parse_baseline(text: &str) -> (BTreeSet<(String, String)>, Vec<String>) {
    let mut entries = BTreeSet::new();
    let mut errors = Vec::new();
    for (i, raw) in text.lines().enumerate() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        match line.split_whitespace().collect::<Vec<_>>().as_slice() {
            [path, name] => {
                entries.insert((path.to_string(), name.to_string()));
            }
            _ => errors.push(format!("{BASELINE} line {}: expected `<path> <name>`, got `{raw}`", i + 1)),
        }
    }
    (entries, errors)
}

/// The `(path, name)` of every declared `pub` item no other file names.
fn dead_items(srcs: &[Src]) -> BTreeSet<(String, String)> {
    // Inline modules come as several entries of one file; a file is one unit here.
    let mut by_file: BTreeMap<&str, (String, bool)> = BTreeMap::new();
    for s in srcs {
        let e = by_file.entry(&s.rel).or_insert_with(|| (String::new(), s.declares));
        e.0.push_str(&s.bare);
        e.0.push('\n');
    }
    let word_sets: BTreeMap<&str, BTreeSet<&str>> =
        by_file.iter().map(|(rel, (bare, _))| (*rel, words(bare))).collect();
    let mut dead = BTreeSet::new();
    for (rel, (bare, declares)) in &by_file {
        if !declares {
            continue;
        }
        for name in pub_items(bare) {
            let used = word_sets.iter().any(|(other, ws)| other != rel && ws.contains(name.as_str()));
            if !used {
                dead.insert((rel.to_string(), name));
            }
        }
    }
    dead
}

/// Failures for `srcs` against `baseline`.
fn check(srcs: &[Src], baseline: &str) -> Vec<String> {
    let (allowed, mut failures) = parse_baseline(baseline);
    let dead = dead_items(srcs);
    for (path, name) in dead.difference(&allowed) {
        failures.push(format!("{path}: pub item `{name}` is named by no other file"));
    }
    for (path, name) in allowed.difference(&dead) {
        failures
            .push(format!("{BASELINE}: stale entry `{path} {name}` (the item is used now or gone): delete its line"));
    }
    failures
}

fn failure_message(failures: &[String]) -> String {
    let mut msg = String::from("Dead-pub ratchet failed:\n");
    for f in failures {
        msg.push_str(&format!("  {f}\n"));
    }
    msg.push_str(&format!(
        "For a dead item: make it private or delete it; for an item that is used without being named, name it from \
         the code or test that uses it. {BASELINE} only shrinks (scripts/check.sh baselines): new lines fail in CI. \
         For a stale line: delete it."
    ));
    msg
}

fn test_files(dir: &Path, out: &mut Vec<PathBuf>) {
    let mut entries: Vec<_> =
        fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())).flatten().collect();
    entries.sort_by_key(|e| e.path());
    for ent in entries {
        let path = ent.path();
        if path.is_dir() {
            test_files(&path, out);
        } else if path.extension().is_some_and(|e| e == "rs") {
            out.push(path);
        }
    }
}

/// The real tree: library files declare and use, `src/main.rs` and every `tests/**/*.rs` only use.
fn tree() -> Vec<Src> {
    let root = repo();
    let mut srcs: Vec<Src> = source::library()
        .into_iter()
        .map(|f| Src { declares: f.rel != "src/main.rs", rel: f.rel, bare: f.bare })
        .collect();
    let mut tests = Vec::new();
    test_files(&root.join("tests"), &mut tests);
    for path in tests {
        let rel = path.strip_prefix(&root).unwrap().to_string_lossy().replace('\\', "/");
        let text = fs::read_to_string(&path).unwrap_or_else(|e| panic!("{rel}: {e}"));
        srcs.push(Src { rel, bare: source::strip(&text).1, declares: false });
    }
    srcs
}

#[test]
fn no_new_dead_pub_item_and_no_stale_baseline_entry() {
    // Real case: a refactor leaves a `pub fn` behind that nothing calls any more; this repo's own tree.
    let baseline = fs::read_to_string(repo().join(BASELINE)).expect(BASELINE);
    let failures = check(&tree(), &baseline);
    assert!(failures.is_empty(), "{}", failure_message(&failures));
}

/// In-memory files, run through the same comment and string stripping as the real tree.
fn fixture(files: &[(&str, &str, bool)]) -> Vec<Src> {
    files
        .iter()
        .map(|(rel, text, declares)| Src { rel: rel.to_string(), bare: source::strip(text).1, declares: *declares })
        .collect()
}

const LIB: &str = "pub struct Clock;\npub fn used() {}\npub fn only_here() { used(); }\n";
const USER: &str = "// only_here\nfn f() { let _ = \"only_here\"; crate::clock::used(); }\n";

#[test]
fn self_test_a_new_dead_item_fails_and_names_file_and_item() {
    // Real case: someone adds a `pub fn` no other file calls; a mention in a comment or a string is not a use.
    let srcs =
        fixture(&[("src/clock.rs", LIB, true), ("src/main.rs", USER, false), ("tests/t.rs", "use x::Clock;", false)]);
    let failures = check(&srcs, "");
    assert_eq!(failures, vec!["src/clock.rs: pub item `only_here` is named by no other file"]);
    let msg = failure_message(&failures);
    assert!(msg.contains("make it private or delete it") && msg.contains("only shrinks"), "{msg}");
}

#[test]
fn self_test_a_baselined_dead_item_passes() {
    // Real case: dead code that was already there when the ratchet landed stays allowed until someone removes it.
    let srcs =
        fixture(&[("src/clock.rs", LIB, true), ("src/main.rs", USER, false), ("tests/t.rs", "use x::Clock;", false)]);
    assert_eq!(check(&srcs, "# header\nsrc/clock.rs only_here\n"), Vec::<String>::new());
}

#[test]
fn self_test_a_stale_baseline_entry_fails() {
    // Real case: a baselined item gets a caller, or is deleted, and its baseline line stays behind.
    let srcs = fixture(&[
        ("src/clock.rs", LIB, true),
        ("src/main.rs", "fn f() { ifa::clock::only_here(); ifa::clock::used(); }", false),
        ("tests/t.rs", "use x::Clock;", false),
    ]);
    assert_eq!(
        check(&srcs, "src/clock.rs only_here\nsrc/clock.rs gone_fn\n"),
        vec![
            "dead-pub-baseline.txt: stale entry `src/clock.rs gone_fn` (the item is used now or gone): delete its line",
            "dead-pub-baseline.txt: stale entry `src/clock.rs only_here` (the item is used now or gone): delete its line",
        ]
    );
}

#[test]
fn self_test_item_kinds_main_and_malformed_lines() {
    // Real case: every checked item kind is found, `pub(crate)` and binary-only items are not checked, and a
    // hand-edited baseline line that loses its name is reported.
    let lib = "pub const fn a() {}\npub async fn b() {}\npub enum C {}\npub const D: u8 = 0;\npub(crate) fn e() {}\n\
               pub type F = u8;\n";
    let srcs = fixture(&[("src/x.rs", lib, true), ("src/main.rs", "pub fn g() {}", false)]);
    assert_eq!(
        check(&srcs, "broken\n"),
        vec![
            "dead-pub-baseline.txt line 1: expected `<path> <name>`, got `broken`",
            "src/x.rs: pub item `C` is named by no other file",
            "src/x.rs: pub item `D` is named by no other file",
            "src/x.rs: pub item `a` is named by no other file",
            "src/x.rs: pub item `b` is named by no other file",
        ]
    );
}
