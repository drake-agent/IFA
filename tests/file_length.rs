//! File-length backstop: no hand-written source file may pass 1500 lines, and a file already past it (listed in
//! `file-length-baseline.txt` with its count) may not grow. Files past 800 lines get a weekly design look from a
//! Dasks keeper card instead; this test only stops the runaway case.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};

const LIMIT: usize = 1500;
/// Hand-written source lives here: the Rust crate and the Node app API. `vendor/` (a patched upstream crate) is not
/// ours to shape and is not scanned.
const SCAN_DIRS: &[&str] = &["src", "app-api"];
const EXTENSIONS: &[&str] = &["rs", "mjs", "js", "sh", "py", "swift"];
/// Folders never scanned, each with its reason.
const SKIP_DIRS: &[(&str, &str)] = &[
    ("target", "build output"),
    ("tests", "test code: shaped by the cases it covers, not by module jobs"),
    ("test", "test code: shaped by the cases it covers, not by module jobs"),
    ("fixtures", "test fixtures: data, not code"),
    ("node_modules", "vendored packages"),
];

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// Lines as an editor shows them: newline count, plus one for a last line without a newline.
fn count_lines(text: &str) -> usize {
    if text.is_empty() {
        return 0;
    }
    let n = text.matches('\n').count();
    if text.ends_with('\n') { n } else { n + 1 }
}

fn walk(root: &Path, dir: &Path, out: &mut Vec<String>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for ent in entries.flatten() {
        let name = ent.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') {
            continue;
        }
        let path = ent.path();
        let Ok(kind) = ent.file_type() else { continue };
        if kind.is_dir() {
            if !SKIP_DIRS.iter().any(|(d, _)| *d == name) {
                walk(root, &path, out);
            }
        } else if kind.is_file() && path.extension().and_then(|e| e.to_str()).is_some_and(|e| EXTENSIONS.contains(&e)) {
            let rel = path.strip_prefix(root).unwrap_or(&path);
            out.push(rel.to_string_lossy().replace('\\', "/"));
        }
    }
}

fn source_files(root: &Path) -> Vec<String> {
    let mut out = Vec::new();
    for d in SCAN_DIRS {
        walk(root, &root.join(d), &mut out);
    }
    out.sort();
    out
}

/// `<path> <line count>` per line; `#` starts a comment. Returns the limits and any malformed lines.
fn parse_baseline(text: &str) -> (BTreeMap<String, usize>, Vec<String>) {
    let mut limits = BTreeMap::new();
    let mut errors = Vec::new();
    for (i, raw) in text.lines().enumerate() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let parts: Vec<&str> = line.split_whitespace().collect();
        match (parts.as_slice(), parts.get(1).and_then(|n| n.parse::<usize>().ok())) {
            ([path, _], Some(n)) => {
                limits.insert((*path).to_string(), n);
            }
            _ => {
                errors.push(format!("file-length-baseline.txt line {}: expected `<path> <lines>`, got `{raw}`", i + 1))
            }
        }
    }
    (limits, errors)
}

/// Failures and warnings for the tree at `root` against `baseline`.
fn check(root: &Path, baseline: &str) -> (Vec<String>, Vec<String>) {
    let (limits, mut failures) = parse_baseline(baseline);
    let files = source_files(root);
    for f in &files {
        let lines = count_lines(&fs::read_to_string(root.join(f)).unwrap_or_default());
        match limits.get(f) {
            Some(&max) if lines > max => {
                failures.push(format!("{f}: {lines} lines, limit {max} (baselined at {max}; it may not grow)"))
            }
            None if lines > LIMIT => {
                failures.push(format!("{f}: {lines} lines, limit {LIMIT} (new files may not pass {LIMIT} lines)"))
            }
            _ => {}
        }
    }
    let seen: BTreeSet<&String> = files.iter().collect();
    let warnings = limits.keys().filter(|p| !seen.contains(p)).map(|p| format!("stale baseline entry: {p}")).collect();
    (failures, warnings)
}

fn failure_message(failures: &[String]) -> String {
    let mut msg = String::from("File-length backstop failed:\n");
    for f in failures {
        msg.push_str(&format!("  {f}\n"));
    }
    msg.push_str(&format!(
        "A file this big probably does several jobs: list them and regroup the module by job (split what does two \
         jobs, merge slices of one). Moving lines into a new file to get under {LIMIT} is not a fix. Ask before \
         raising a number in file-length-baseline.txt and say why in the PR body."
    ));
    msg
}

#[test]
fn no_source_file_passes_1500_lines_and_no_baselined_file_grows() {
    // Real case: agents append to the file they have open until it does several jobs; this repo's own tree.
    let root = repo();
    let baseline = fs::read_to_string(root.join("file-length-baseline.txt")).expect("file-length-baseline.txt");
    let (failures, warnings) = check(&root, &baseline);
    for w in &warnings {
        eprintln!("warning: {w}");
    }
    assert!(failures.is_empty(), "{}", failure_message(&failures));
}

fn scratch(files: &[(&str, usize)]) -> tempfile::TempDir {
    let root = tempfile::tempdir().expect("tempdir");
    for (path, lines) in files {
        let full = root.path().join(path);
        fs::create_dir_all(full.parent().expect("parent")).expect("mkdir");
        fs::write(full, "x\n".repeat(*lines)).expect("write");
    }
    root
}

#[test]
fn a_new_file_past_the_limit_fails_and_names_the_limit() {
    // Real case: a module grows one card at a time until it crosses 1500 lines.
    let s = scratch(&[("src/a/big.rs", 1501), ("src/a/ok.rs", 1500)]);
    let (failures, _) = check(s.path(), "");
    assert_eq!(failures, vec!["src/a/big.rs: 1501 lines, limit 1500 (new files may not pass 1500 lines)"]);
    assert!(failure_message(&failures).contains("regroup the module by job"));
}

#[test]
fn a_baselined_file_may_shrink_but_not_grow() {
    // Real case: a file that was already past the limit when the backstop landed gets one more feature.
    let s = scratch(&[("src/a/big.rs", 2001)]);
    assert_eq!(
        check(s.path(), "src/a/big.rs 2000\n").0,
        vec!["src/a/big.rs: 2001 lines, limit 2000 (baselined at 2000; it may not grow)"]
    );
    assert!(check(s.path(), "src/a/big.rs 2001\n").0.is_empty());
    assert!(check(s.path(), "src/a/big.rs 2500\n").0.is_empty());
}

#[test]
fn skipped_folders_and_malformed_baseline_lines() {
    // Real case: test files and build output are not module code; a hand-edited baseline loses its count.
    let s = scratch(&[("tests/huge.rs", 3000), ("app-api/test/big.test.mjs", 3000), ("src/target/gen.rs", 3000)]);
    let (failures, warnings) = check(s.path(), "src/gone.rs 1600\nbroken-line\n");
    assert_eq!(failures, vec!["file-length-baseline.txt line 2: expected `<path> <lines>`, got `broken-line`"]);
    assert_eq!(warnings, vec!["stale baseline entry: src/gone.rs"]);
}
