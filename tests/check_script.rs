//! `scripts/check.sh` is the one check loop CI and agents share. These tests run the script in a scratch copy of the
//! repo with recording `cargo` and `node` stubs first on `PATH`, so they check which commands run, in which order and
//! with which flags, without building anything. A second group reads `.github/workflows/ci.yml` and checks that the
//! linux, macos and app-api jobs call the script.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

fn repo() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

const RUST_STEPS: &[&str] = &[
    "cargo fmt --check",
    "cargo clippy --all-targets --locked -- -D warnings",
    "cargo nextest run --locked --profile ci",
    "cargo test --doc --locked",
];

/// A recording stub: appends `<name> <args>` to `$TRACE`, plus `state=<dir>` for `node --test`, and exits 1 when the
/// call matches `$FAIL_AT` (a substring of the recorded line) or a `--check`ed file contains `SYNTAX_ERROR`.
const STUB: &str = r#"#!/bin/sh
name=$(basename "$0")
line="$name $*"
printf '%s\n' "$line" >> "$TRACE"
if [ "$name" = node ] && [ "$1" = --test ]; then
  printf 'state=%s\n' "${IFA_FLEET_STATE_DIR:-}" >> "$TRACE"
  [ -n "${IFA_FLEET_STATE_DIR:-}" ] && [ -d "$IFA_FLEET_STATE_DIR" ] && : > "$IFA_FLEET_STATE_DIR/marker"
fi
if [ "$name" = node ] && [ "$1" = --check ] && grep -q SYNTAX_ERROR "$2"; then exit 1; fi
case "$line" in *"${FAIL_AT:-@@never@@}"*) exit 1 ;; esac
exit 0
"#;

struct Scratch {
    dir: tempfile::TempDir,
}

impl Scratch {
    /// A copy of the script with a small app-api tree and stub tools.
    fn new() -> Scratch {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("repo");
        let script = root.join("scripts/check.sh");
        fs::create_dir_all(script.parent().unwrap()).unwrap();
        fs::copy(repo().join("scripts/check.sh"), &script).unwrap();
        for rel in ["app-api/server.mjs", "app-api/lib/fleet.mjs", "app-api/test/a.test.mjs", "app-api/test/b.test.mjs"]
        {
            let to = root.join(rel);
            fs::create_dir_all(to.parent().unwrap()).unwrap();
            fs::write(to, "export {};\n").unwrap();
        }
        let bin = dir.path().join("bin");
        fs::create_dir_all(&bin).unwrap();
        for name in ["cargo", "node"] {
            let p = bin.join(name);
            fs::write(&p, STUB).unwrap();
            fs::set_permissions(&p, fs::Permissions::from_mode(0o755)).unwrap();
        }
        Scratch { dir }
    }

    fn root(&self) -> PathBuf {
        self.dir.path().join("repo")
    }

    fn trace_path(&self) -> PathBuf {
        self.dir.path().join("trace")
    }

    fn path_env(&self) -> String {
        format!("{}:{}", self.dir.path().join("bin").display(), std::env::var("PATH").unwrap_or_default())
    }

    fn command(&self, program: &Path, fail_at: Option<&str>) -> Command {
        let mut cmd = Command::new(program);
        cmd.current_dir(self.root())
            .env("PATH", self.path_env())
            .env("TRACE", self.trace_path())
            .env("IFA_FLEET_STATE_DIR", self.dir.path().join("operator-fleet"));
        match fail_at {
            Some(f) => cmd.env("FAIL_AT", f),
            None => cmd.env_remove("FAIL_AT"),
        };
        cmd
    }

    fn run(&self, args: &[&str], fail_at: Option<&str>) -> Output {
        let _ = fs::remove_file(self.trace_path());
        self.command(&self.root().join("scripts/check.sh"), fail_at).args(args).output().unwrap()
    }

    fn trace(&self) -> Vec<String> {
        fs::read_to_string(self.trace_path()).unwrap_or_default().lines().map(str::to_owned).collect()
    }

    /// The trace with app-api paths made relative to the scratch repo and the state line dropped.
    fn calls(&self) -> Vec<String> {
        let prefix = format!("{}/", self.root().display());
        self.trace().into_iter().filter(|l| !l.starts_with("state=")).map(|l| l.replace(&prefix, "")).collect()
    }
}

fn app_api_steps() -> Vec<String> {
    let mut checks: Vec<String> =
        ["app-api/lib/fleet.mjs", "app-api/server.mjs", "app-api/test/a.test.mjs", "app-api/test/b.test.mjs"]
            .iter()
            .map(|f| format!("node --check {f}"))
            .collect();
    checks.push("node --test app-api/test/a.test.mjs app-api/test/b.test.mjs".into());
    checks
}

fn sorted_checks(calls: &[String]) -> Vec<String> {
    let mut checks: Vec<String> = calls.iter().filter(|l| l.starts_with("node --check")).cloned().collect();
    checks.sort();
    let rest = calls.iter().filter(|l| !l.starts_with("node --check")).cloned();
    checks.extend(rest);
    checks
}

/// A6: the rust target runs the four linux checks with their exact flags, in order, and names each in its log.
#[test]
fn rust_target_runs_the_four_checks_in_order() {
    let s = Scratch::new();
    let out = s.run(&["rust"], None);
    let log = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{log}");
    assert_eq!(s.calls(), RUST_STEPS);
    for step in RUST_STEPS {
        assert!(log.contains(&format!("+ {step}")), "log does not name `{step}`: {log}");
    }
}

/// A8/A9/A12: the app-api target syntax-checks every `.mjs` file one by one, then runs the CI test glob; no cargo.
#[test]
fn app_api_target_checks_each_file_then_runs_every_test_file() {
    let s = Scratch::new();
    let out = s.run(&["app-api"], None);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(sorted_checks(&s.calls()), app_api_steps());
}

/// A12: no argument runs rust then app-api.
#[test]
fn no_argument_runs_both_targets() {
    let s = Scratch::new();
    let out = s.run(&[], None);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let calls = s.calls();
    assert_eq!(&calls[..4], RUST_STEPS);
    assert_eq!(sorted_checks(&calls[4..]), app_api_steps());
}

/// The deps target runs `cargo machete` alone and names it in its log; the no-argument run never does (above).
#[test]
fn deps_target_runs_cargo_machete_only() {
    let s = Scratch::new();
    let out = s.run(&["deps"], None);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(s.calls(), ["cargo machete"]);
    assert!(String::from_utf8_lossy(&out.stderr).contains("+ cargo machete"));
    assert!(!s.run(&["deps"], Some("cargo machete")).status.success());
}

fn git(root: &Path, args: &[&str]) {
    let out = Command::new("git")
        .current_dir(root)
        .args(["-c", "user.name=check", "-c", "user.email=check@example.invalid", "-c", "commit.gpgsign=false"])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "git {args:?}: {}", String::from_utf8_lossy(&out.stderr));
}

/// The baselines target lets a dead-code baseline only shrink against the base revision: an added line or a
/// one-for-one swap fails and is named, a removed line or a comment change passes, a baseline the base lacks is
/// being seeded and passes, and a base that does not resolve fails.
#[test]
fn baselines_target_lets_the_dead_code_baselines_only_shrink() {
    let s = Scratch::new();
    let root = s.root();
    let base_text = "# header\nsrc/a.rs one\nsrc/a.rs two\n";
    fs::write(root.join("dead-pub-baseline.txt"), base_text).unwrap();
    git(&root, &["init", "-q"]);
    git(&root, &["add", "dead-pub-baseline.txt"]);
    git(&root, &["commit", "-qm", "base"]);
    fs::write(root.join("app-api/test/dead-exports-baseline.txt"), "lib/x.mjs seeded\n").unwrap();
    let run = |pub_text: &str, base: &str| {
        fs::write(root.join("dead-pub-baseline.txt"), pub_text).unwrap();
        let mut cmd = s.command(&root.join("scripts/check.sh"), None);
        let out = cmd.env("BASELINE_BASE", base).arg("baselines").output().unwrap();
        (out.status.success(), String::from_utf8_lossy(&out.stderr).into_owned())
    };
    for shrunk in [base_text, "# new header\nsrc/a.rs  two\n", ""] {
        let (ok, log) = run(shrunk, "HEAD");
        assert!(ok, "{shrunk:?}: {log}");
    }
    for grown in ["src/a.rs one\nsrc/a.rs two\nsrc/b.rs three\n", "src/a.rs one\nsrc/b.rs three\n"] {
        let (ok, log) = run(grown, "HEAD");
        assert!(!ok, "{grown:?}: {log}");
        assert!(log.contains("dead-pub-baseline.txt only shrinks") && log.contains("  src/b.rs three"), "{log}");
        assert!(!log.contains("seeded"), "{log}");
    }
    let (ok, log) = run(base_text, "no-such-rev");
    assert!(!ok && log.contains("does not resolve"), "{log}");
    assert!(s.calls().is_empty(), "{:?}", s.calls());
}

/// A12: an unknown target or an extra argument prints usage, exits non-zero and runs nothing.
#[test]
fn unknown_target_prints_usage_and_runs_nothing() {
    let s = Scratch::new();
    for args in [&["bogus"][..], &["rust", "app-api"][..]] {
        let out = s.run(args, None);
        assert!(!out.status.success(), "{args:?}");
        assert!(String::from_utf8_lossy(&out.stderr).contains("usage"), "{args:?}");
        assert!(s.calls().is_empty(), "{args:?}: {:?}", s.calls());
    }
}

/// A5: the first failing step stops the script; nothing after it runs.
#[test]
fn first_failing_step_stops_the_script() {
    let s = Scratch::new();
    let all: Vec<String> = RUST_STEPS.iter().map(|s| s.to_string()).chain(["node --test".to_string()]).collect();
    for step in &all {
        let out = s.run(&[], Some(step));
        assert!(!out.status.success(), "{step}");
        let calls = s.calls();
        assert!(calls.last().unwrap().starts_with(step.as_str()), "{step}: {calls:?}");
    }
}

/// A8: a syntax error in any `.mjs` file, also one with a space in its name, fails before tests start.
#[test]
fn broken_module_anywhere_fails_before_tests() {
    for rel in ["app-api/bad one.mjs", "app-api/lib/bad one.mjs", "app-api/test/bad one.mjs"] {
        let s = Scratch::new();
        fs::write(s.root().join(rel), "SYNTAX_ERROR (\n").unwrap();
        let out = s.run(&["app-api"], None);
        assert!(!out.status.success(), "{rel}");
        let calls = s.calls();
        assert_eq!(calls.last().unwrap(), &format!("node --check {rel}"), "{rel}");
        assert!(!calls.iter().any(|l| l.starts_with("node --test")), "{rel}");
    }
}

/// R1: a folder the file listing cannot read fails the check before any file is syntax-checked or tested.
#[test]
fn unreadable_folder_fails_before_tests() {
    let s = Scratch::new();
    let locked = s.root().join("app-api/locked");
    fs::create_dir_all(&locked).unwrap();
    fs::write(locked.join("hidden.mjs"), "SYNTAX_ERROR (\n").unwrap();
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
    let out = s.run(&["app-api"], None);
    fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(!out.status.success());
    assert!(s.calls().is_empty(), "{:?}", s.calls());
}

/// A1/A3: the Node tests run against a fresh fleet state folder, never the inherited operator one, and it is removed
/// afterwards.
#[test]
fn app_api_tests_use_a_private_fleet_state_folder() {
    let s = Scratch::new();
    let operator = s.dir.path().join("operator-fleet");
    fs::create_dir_all(&operator).unwrap();
    fs::write(operator.join("state.json"), "{\"queued\":true}").unwrap();
    let out = s.run(&["app-api"], None);
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let state = s.trace().into_iter().find_map(|l| l.strip_prefix("state=").map(str::to_owned)).unwrap();
    assert!(!state.is_empty());
    assert_ne!(Path::new(&state), operator);
    assert!(!Path::new(&state).exists(), "private state folder left behind: {state}");
    assert_eq!(fs::read_dir(&operator).unwrap().count(), 1);
    assert_eq!(fs::read_to_string(operator.join("state.json")).unwrap(), "{\"queued\":true}");
}

#[test]
fn script_is_executable() {
    let mode = fs::metadata(repo().join("scripts/check.sh")).unwrap().permissions().mode();
    assert!(mode & 0o111 != 0, "scripts/check.sh is not executable");
}

/// The lines of one job in ci.yml: from `  <name>:` to the next two-space key.
fn job(name: &str) -> String {
    let ci = fs::read_to_string(repo().join(".github/workflows/ci.yml")).unwrap();
    let head = format!("  {name}:");
    let mut lines = ci.lines().skip_while(|l| *l != head);
    let mut out = vec![lines.next().unwrap_or_else(|| panic!("no job {name}")).to_owned()];
    out.extend(lines.take_while(|l| l.is_empty() || l.starts_with("   ") || l.starts_with("  #")).map(str::to_owned));
    out.join("\n")
}

fn before(text: &str, first: &str, second: &str) -> bool {
    match (text.find(first), text.find(second)) {
        (Some(a), Some(b)) => a < b,
        _ => false,
    }
}

/// A6/A7: linux and macos run the rust target; macos installs clippy and rustfmt, so its log shows clippy.
#[test]
fn linux_and_macos_jobs_run_the_rust_target() {
    for name in ["linux", "macos"] {
        let j = job(name);
        assert!(j.contains("components: rustfmt, clippy"), "{name}");
        assert!(j.contains("taiki-e/install-action@nextest"), "{name}");
        assert!(j.contains("Swatinem/rust-cache@v2"), "{name}");
        assert!(before(&j, "taiki-e/install-action@nextest", "run: scripts/check.sh rust"), "{name}");
        assert!(!j.contains("run: cargo"), "{name} still runs cargo inline");
    }
}

/// Only the linux job installs cargo-machete and runs the deps target, after the rust target, then the baselines
/// target on a checkout deep enough to hold HEAD^1.
#[test]
fn only_the_linux_job_runs_the_deps_and_baselines_targets() {
    let j = job("linux");
    assert!(j.contains("actions/checkout@v4\n        with:\n          fetch-depth: 2"));
    assert!(before(&j, "run: scripts/check.sh rust", "taiki-e/install-action@cargo-machete"));
    assert!(before(&j, "taiki-e/install-action@cargo-machete", "run: scripts/check.sh deps"));
    // A push to main compares with the pre-push tip, fetched first; other events leave the base at HEAD^1.
    assert!(before(&j, "run: scripts/check.sh deps", "if: github.event_name == 'push'"));
    assert!(before(&j, "run: git fetch --no-tags --depth=1 origin \"$BEFORE\"", "run: scripts/check.sh baselines"));
    assert!(j.contains("BEFORE: ${{ github.event.before }}"));
    assert!(j.contains(
        "run: scripts/check.sh baselines\n        env:\n          \
         BASELINE_BASE: ${{ github.event_name == 'push' && github.event.before || '' }}"
    ));
    for name in ["windows", "macos", "app-api"] {
        assert!(!job(name).contains("scripts/check.sh deps"), "{name}");
        assert!(!job(name).contains("scripts/check.sh baselines"), "{name}");
    }
}

/// A10: app-api keeps macOS, Node 22 and the OCR setup before the script.
#[test]
fn app_api_job_keeps_its_setup_before_the_script() {
    let j = job("app-api");
    assert!(j.contains("runs-on: macos-latest"));
    assert!(j.contains("actions/setup-node@v4\n        with:\n          node-version: 22"));
    assert!(before(&j, "node-version: 22", "run: scripts/check.sh app-api"));
    assert!(before(&j, "brew install tesseract tesseract-lang", "run: scripts/check.sh app-api"));
    assert!(before(&j, "pip install --break-system-packages Pillow", "run: scripts/check.sh app-api"));
    assert!(!j.contains("run: node"), "app-api still runs node inline");
}

/// A11: windows stays inline with its narrower scope and never calls the script.
#[test]
fn windows_job_stays_inline() {
    let j = job("windows");
    assert!(j.contains("run: cargo nextest run --locked --lib --bins --profile ci"));
    assert!(!j.contains("scripts/check.sh"));
}
