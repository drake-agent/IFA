//! Structure rules read from the source: only `src/env.rs` reads the
//! environment, error codes are `src/codes.rs` constants, and dependencies
//! run one way. A top-level module may use the layers below its own, and
//! modules of its own layer as long as no cycle forms; never a layer above
//! (src/lib.rs). The test reads every `crate::` and `super::` path of the
//! library (groups included, test code left out; `tests/source`) and fails
//! on an upward import or on a cycle between top-level modules.

mod source;

use std::collections::{BTreeMap, BTreeSet};

use source::{File, library, paths};

/// Top to bottom. A top-level module (a file in src/ or a folder) sits in
/// exactly one layer.
const LAYERS: &[(&str, &[&str])] = &[
    ("surfaces", &["main", "cli", "client", "daemon", "mcp", "script", "batch", "human", "viewer"]),
    ("commands", &["registry"]),
    (
        "handlers",
        &["actions", "typing", "dnd", "listread", "doctor", "diagnose", "devices", "connect", "scripts", "ready"],
    ),
    ("context", &["ctx"]),
    ("streams", &["syslog", "record", "view"]),
    ("device", &["device", "video", "ddi"]),
    ("reading", &["ax", "selector", "geometry", "guard", "rules", "keys"]),
    ("model", &["model"]),
    ("transport", &["usbmux", "route", "addr", "wireless"]),
    ("base", &["build", "reply", "codes", "config", "env", "log", "paths", "i18n", "events", "clock"]),
];

fn layer(module: &str) -> usize {
    LAYERS
        .iter()
        .position(|(_, mods)| mods.contains(&module))
        .unwrap_or_else(|| panic!("module `{module}` is in no layer: add it to LAYERS"))
}

/// `from -> to` for every top-level module a file of `from` names.
fn edges(files: &[File]) -> BTreeMap<String, BTreeSet<String>> {
    let mut out: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for file in files {
        let from = file.top();
        if from == "lib" {
            continue;
        }
        let entry = out.entry(from).or_default();
        entry.extend(source::imports(file));
    }
    out
}

#[test]
fn no_module_imports_a_layer_above_its_own() {
    let mut breaks = Vec::new();
    for (from, tos) in edges(&library()) {
        for to in tos {
            if layer(&to) < layer(&from) {
                breaks.push(format!("{from} -> {to}"));
            }
        }
    }
    assert!(breaks.is_empty(), "upward imports (a lower layer uses a higher one): {breaks:#?}");
}

/// Every module reachable from `start`.
fn reach(graph: &BTreeMap<String, BTreeSet<String>>, start: &str) -> BTreeSet<String> {
    let mut seen = BTreeSet::new();
    let mut todo = vec![start.to_string()];
    while let Some(m) = todo.pop() {
        for next in graph.get(&m).into_iter().flatten() {
            if seen.insert(next.clone()) {
                todo.push(next.clone());
            }
        }
    }
    seen
}

/// The groups of top-level modules that reach each other.
fn cycles(graph: &BTreeMap<String, BTreeSet<String>>) -> Vec<BTreeSet<String>> {
    let reached: BTreeMap<&String, BTreeSet<String>> = graph.keys().map(|m| (m, reach(graph, m))).collect();
    let mut groups: Vec<BTreeSet<String>> = Vec::new();
    for (m, r) in &reached {
        if !r.contains(*m) || groups.iter().any(|g| g.contains(*m)) {
            continue;
        }
        let group: BTreeSet<String> =
            r.iter().filter(|o| reached.get(o).is_some_and(|back| back.contains(*m))).cloned().collect();
        groups.push(group);
    }
    groups
}

#[test]
fn top_level_modules_form_no_cycle() {
    let graph = edges(&library());
    let found: Vec<String> = cycles(&graph)
        .into_iter()
        .map(|g| {
            let inside: Vec<String> = g
                .iter()
                .flat_map(|a| graph[a].iter().filter(|b| g.contains(*b)).map(move |b| format!("{a} -> {b}")))
                .collect();
            inside.join(", ")
        })
        .collect();
    assert!(found.is_empty(), "modules that depend on each other (move the shared piece down): {found:#?}");
}

/// `src/env.rs` is the one place that reads the environment.
#[test]
fn only_the_env_module_reads_the_environment() {
    let mut found = Vec::new();
    for file in library() {
        if file.rel == "src/env.rs" {
            continue;
        }
        for line in file.code.lines() {
            if line.contains("env::var") || line.contains("\"IFA_") {
                found.push(format!("{}: {}", file.rel, line.trim()));
            }
        }
    }
    assert!(found.is_empty(), "read it through `crate::env` instead: {found:#?}");
}

/// A failure's code is a `crate::codes` constant, never a string: no string
/// literal outside `src/codes.rs` equals a code.
#[test]
fn error_codes_are_named_by_constants() {
    // Words that are spelled like a code but are not one: `(file, text)`.
    const NOT_CODES: &[(&str, &str)] = &[
        ("src/record/report.rs", r#""state": "failed""#),
        ("src/cli/phones.rs", r#"("failed", json!(failed))"#),
        ("src/human.rs", r#"v["failed"]"#),
    ];
    let literal = regex::Regex::new(r#""([a-z][a-z_]*)""#).unwrap();
    let mut found = Vec::new();
    for file in library() {
        if file.rel == "src/codes.rs" {
            continue;
        }
        for line in file.code.lines() {
            if NOT_CODES.iter().any(|(f, text)| *f == file.rel && line.contains(text)) {
                continue;
            }
            for c in literal.captures_iter(line) {
                if ifa::codes::ALL.contains(&&c[1]) {
                    found.push(format!("{}: {}", file.rel, line.trim()));
                }
            }
        }
    }
    assert!(found.is_empty(), "use the `crate::codes` constant: {found:#?}");
}

fn names(module: &[&str], text: &str) -> Vec<String> {
    let module: Vec<String> = module.iter().map(|s| s.to_string()).collect();
    let (code, bare) = source::strip(text);
    let (_, bare) = source::drop_test_items(&code, &bare);
    paths(&module, &bare).into_iter().map(|p| p.join("::")).collect()
}

#[test]
fn the_import_reader_sees_groups_paths_and_super() {
    let text = "use crate::{a, b::{c, d}, e::f};\nlet x = crate::g::h();\nuse crate::i::{j, k};";
    assert_eq!(names(&["x"], text), ["a", "b", "e", "g", "i"]);
    assert_eq!(names(&["x"], "use crate::{clock, paths as state_paths};"), ["clock", "paths"]);
    // `super::` resolves from the file's module.
    assert_eq!(names(&["device", "session"], "use super::fake::Fake;"), ["device::fake"]);
    assert_eq!(names(&["actions"], "use super::{gate, x::y};"), ["gate", "x"]);
    assert_eq!(names(&["a", "b", "c"], "use super::super::z;"), ["a::z"]);
    // Nothing inside a string or a comment, and `//` in a string cuts nothing.
    let text = "let u = \"http://x\"; let v = crate::real::f(); // crate::comment\nlet s = \"crate::string\"; /* crate::block */";
    assert_eq!(names(&["x"], text), ["real"]);
    assert_eq!(names(&["x"], "pub(super) fn f() {}"), Vec::<String>::new());
}

#[test]
fn test_code_is_left_out_and_what_follows_is_read() {
    let text = "use crate::a;\n#[cfg(test)]\nmod tests {\n    use crate::b;\n    fn f() { let s = \"}\"; }\n}\npub use crate::c::d;\n#[cfg(test)]\nuse crate::e::{f, g};\n#[cfg(test)]\nfn t() { crate::h::i(); }\nuse crate::j;";
    assert_eq!(names(&["x"], text), ["a", "c", "j"]);
}

#[test]
fn a_cycle_is_found() {
    let mut g: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (a, b) in [("a", "b"), ("b", "c"), ("c", "a"), ("c", "d"), ("d", "e")] {
        g.entry(a.into()).or_default().insert(b.into());
    }
    let found: Vec<Vec<String>> = cycles(&g).into_iter().map(|s| s.into_iter().collect()).collect();
    assert_eq!(found, [["a", "b", "c"]]);
}

#[test]
fn the_binary_reaches_the_library_through_ifa() {
    // Only the binary (main and its modules) reads `ifa::` as the library.
    assert_eq!(names(&["main"], "fn main() { std::process::exit(ifa::cli::main()); }"), ["cli"]);
    assert_eq!(names(&["main", "x"], "use ifa::{clock, paths::p};"), ["clock", "paths"]);
    assert_eq!(names(&["device"], "use ifa::cli;"), Vec::<String>::new());
    // Strings, comments and other crates' paths name nothing.
    let text = "let s = \"ifa::string\"; // ifa::comment\nuse serde::ifa::q;\nuse other::x;";
    assert_eq!(names(&["main"], text), Vec::<String>::new());
    // The real binary reaches `cli`.
    let graph = edges(&library());
    assert!(graph.get("main").is_some_and(|tos| tos.contains("cli")), "main -> cli is missing: {graph:#?}");
}

/// No other hand-written list of command names: a line or a `[...]`
/// naming two or more commands is a second table. The CLI's clap
/// definitions and the MCP descriptions are the only other places that
/// name every command.
#[test]
fn no_other_command_lists_in_src() {
    use ifa::registry::COMMANDS;
    const ALLOWED: &[&str] = &[
        "registry.rs",
        // clap definitions, and `--human` printers keyed by CLI command
        // (most of them CLI-only: devices, setup, run, ...).
        "cli/args.rs",
        "human.rs",
        // MCP schemas and descriptions.
        "mcp/tools.rs",
        // Element roles ("button", "key") that share a command's name.
        "guard.rs",
    ];
    let quoted: Vec<String> = COMMANDS.iter().map(|c| format!("\"{}\"", c.name)).collect();
    let count = |piece: &str| quoted.iter().filter(|q| piece.contains(q.as_str())).count();
    let mut found = Vec::new();
    for file in library() {
        let rel = file.rel.strip_prefix("src/").unwrap_or(&file.rel).to_string();
        if ALLOWED.contains(&rel.as_str()) {
            continue;
        }
        let code = file.code.as_str();
        for (i, line) in code.lines().enumerate() {
            if count(line) >= 2 {
                found.push(format!("{rel}:{}: {}", i + 1, line.trim()));
            }
        }
        // Lists spread over several lines (one-line ones are caught above).
        let mut rest = code;
        while let Some(at) = rest.find("&[") {
            let end = rest[at..].find(']').map_or(rest.len(), |e| at + e);
            let list = &rest[at..end];
            if list.contains('\n') && count(list) >= 2 {
                found.push(format!("{rel}: {}", list.split_whitespace().collect::<Vec<_>>().join(" ")));
            }
            rest = &rest[end..];
        }
    }
    assert!(found.is_empty(), "command names listed outside the registry: {found:#?}");
    // The prelude builds its globals from the table; it names no call.
    let prelude = include_str!("../src/script/prelude.js");
    for c in COMMANDS {
        assert!(!prelude.contains(&format!("'{}'", c.name)), "prelude.js names `{}`", c.name);
    }
}

/// Print the graph (`cargo test --test layers -- --ignored --nocapture`).
#[test]
#[ignore]
fn print_the_graph() {
    for (from, tos) in edges(&library()) {
        let at = LAYERS.iter().find(|(_, mods)| mods.contains(&from.as_str())).map_or("?", |l| l.0);
        println!("{from} ({at}) -> {tos:?}");
    }
}

/// The numbered layer list of architecture.md §1 and the "N-layer" figures
/// of the docs follow `LAYERS`.
#[test]
fn architecture_doc_lists_the_layers() {
    let root = env!("CARGO_MANIFEST_DIR");
    let read = |rel: &str| std::fs::read_to_string(format!("{root}/{rel}")).unwrap_or_else(|e| panic!("{rel}: {e}"));
    let page = read("docs/explanation/architecture.md");
    let item = regex::Regex::new(r"^(\d+)\. \*\*([a-z]+)\*\* — (.*)$").unwrap();
    let tick = regex::Regex::new(r"`([^`]+)`").unwrap();
    let documented: Vec<(String, BTreeSet<String>)> = page
        .lines()
        .skip_while(|l| !l.starts_with("### Strict one-way module layers"))
        .skip(1)
        .take_while(|l| !l.starts_with("## "))
        .filter_map(|l| item.captures(l))
        .map(|c| (c[2].to_string(), tick.captures_iter(&c[3]).map(|m| m[1].to_string()).collect()))
        .collect();
    let real: Vec<(String, BTreeSet<String>)> =
        LAYERS.iter().map(|(n, mods)| (n.to_string(), mods.iter().map(|m| m.to_string()).collect())).collect();
    assert_eq!(documented, real, "architecture.md §1 layer list drifted from LAYERS");

    let figure = regex::Regex::new(r"(\d+)-layer").unwrap();
    for (rel, text) in [("docs/explanation/architecture.md", page.clone()), ("llms.txt", read("llms.txt"))] {
        let n: usize =
            figure.captures(&text).unwrap_or_else(|| panic!("{rel}: `N-layer` figure not found"))[1].parse().unwrap();
        assert_eq!(n, LAYERS.len(), "{rel}: `{n}-layer` but LAYERS has {} layers", LAYERS.len());
    }
}
