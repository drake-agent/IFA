//! The reference docs against the sources they describe: a doc table, list
//! or figure that no longer matches the code, a spec data file or the CLI
//! fails here, naming the drifted item. A table or figure the check expects
//! but cannot find fails too, so a reworded doc never passes silently.

mod common;

use std::collections::BTreeSet;
use std::path::Path;

use regex::Regex;
use serde_json::Value;

const ROOT: &str = env!("CARGO_MANIFEST_DIR");

fn read(rel: &str) -> String {
    std::fs::read_to_string(Path::new(ROOT).join(rel)).unwrap_or_else(|e| panic!("cannot read {rel}: {e}"))
}

/// The lines of the `## <title>` section of a page.
fn section(page: &str, title: &str) -> String {
    let head = format!("## {title}");
    let start = page.lines().position(|l| l.trim_end() == head).unwrap_or_else(|| panic!("no section `{head}`"));
    page.lines().skip(start + 1).take_while(|l| !l.starts_with("## ")).collect::<Vec<_>>().join("\n")
}

/// The cells of every data row of the first table in `text`.
fn rows(text: &str, what: &str) -> Vec<Vec<String>> {
    let table: Vec<&str> =
        text.lines().skip_while(|l| !l.starts_with('|')).take_while(|l| l.starts_with('|')).collect();
    assert!(table.len() > 2, "no table found in {what}");
    table
        .iter()
        .skip(2)
        .map(|l| l.trim().trim_matches('|').split(" | ").map(|c| c.trim().to_string()).collect())
        .collect()
}

/// The backticked words of `text`, in order.
fn ticks(text: &str) -> Vec<String> {
    let re = Regex::new(r"`([^`]+)`").unwrap();
    re.captures_iter(text).map(|c| c[1].to_string()).collect()
}

fn set(items: &[String]) -> BTreeSet<String> {
    items.iter().cloned().collect()
}

fn lines(rel: &str) -> Vec<String> {
    read(rel).lines().map(|l| l.trim().to_string()).filter(|l| !l.is_empty()).collect()
}

fn reference() -> String {
    read("docs/reference/index.md")
}

/// The number `re` captures in `text`; fails when the figure is gone.
fn figure(text: &str, re: &str, what: &str) -> usize {
    Regex::new(re).unwrap().captures(text).unwrap_or_else(|| panic!("{what}: figure `{re}` not found"))[1]
        .parse()
        .unwrap()
}

fn mcp_tools() -> Vec<Value> {
    serde_json::from_str(&read("spec/acceptance-data/mcp_tools_schema.json")).unwrap()
}

#[test]
fn cli_table_lists_the_visible_commands_in_order() {
    let table = rows(&section(&reference(), "CLI Commands"), "CLI Commands");
    let documented: Vec<String> =
        table.iter().filter(|r| !r[0].contains("*(hidden)*")).map(|r| r[0].trim_matches('`').to_string()).collect();
    let real: Vec<String> = common::COMMAND_ORDER.iter().filter(|c| **c != "help").map(|c| c.to_string()).collect();
    assert_eq!(documented, real, "docs/reference/index.md CLI Commands table drifted from `ifa --help`");
}

#[test]
fn mcp_table_matches_the_schema() {
    let table = rows(&section(&reference(), "MCP Tools"), "MCP Tools");
    let tools = mcp_tools();
    let names: Vec<String> = table.iter().map(|r| r[0].trim_matches('`').to_string()).collect();
    let real: Vec<String> = tools.iter().map(|t| t["name"].as_str().unwrap().to_string()).collect();
    assert_eq!(names, real, "MCP Tools table lists other tools than mcp_tools_schema.json");
    for (row, tool) in table.iter().zip(&tools) {
        let documented = set(&ticks(&row[1]));
        let required: BTreeSet<String> = tool["inputSchema"]["required"]
            .as_array()
            .unwrap()
            .iter()
            .map(|v| v.as_str().unwrap().to_string())
            .collect();
        assert_eq!(documented, required, "required args of {} drifted from mcp_tools_schema.json", row[0]);
    }
}

#[test]
fn environment_table_matches_the_variables() {
    let table = rows(&section(&reference(), "Environment Variables"), "Environment Variables");
    let documented: BTreeSet<String> = table.iter().map(|r| r[0].trim_matches('`').to_string()).collect();
    let real: BTreeSet<String> = ifa::env::VARIABLES
        .iter()
        .filter(|v| v.starts_with("IFA_") || v.starts_with("USBMUXD_"))
        .map(|v| v.to_string())
        .collect();
    let missing: Vec<_> = real.difference(&documented).collect();
    let stale: Vec<_> = documented.difference(&real).collect();
    assert!(
        missing.is_empty() && stale.is_empty(),
        "Environment Variables table: undocumented {missing:?}, not in env::VARIABLES {stale:?}"
    );
}

#[test]
fn step_kind_sentence_matches_the_list() {
    let page = reference();
    let paragraph = page
        .split("\n\n")
        .find(|p| p.contains("step_kinds.txt`]("))
        .expect("the Batch step kinds sentence naming step_kinds.txt is gone");
    let after = paragraph
        .split("step_kinds.txt`](")
        .nth(1)
        .and_then(|r| r.split_once(')'))
        .expect("step_kinds.txt link is broken")
        .1;
    let mut in_code = false;
    let mut end = after.len();
    let mut chars = after.char_indices().peekable();
    while let Some((i, c)) = chars.next() {
        match c {
            '`' => in_code = !in_code,
            '.' if !in_code && chars.peek().is_none_or(|(_, n)| n.is_whitespace()) => {
                end = i;
                break;
            }
            _ => {}
        }
    }
    let sentence = &after[..end];
    assert_eq!(
        ticks(sentence),
        lines("spec/acceptance-data/step_kinds.txt"),
        "Batch step kinds sentence drifted from step_kinds.txt"
    );
}

#[test]
fn budget_table_matches_the_budget_file() {
    let budgets: Vec<(String, String)> = lines("spec/acceptance-data/daemon_budget.txt")
        .iter()
        .map(|l| {
            let (name, secs) = l.split_once(' ').unwrap_or_else(|| panic!("bad budget line `{l}`"));
            (name.to_string(), secs.trim().to_string())
        })
        .collect();
    let table = rows(&section(&reference(), "Daemon Time Budgets"), "Daemon Time Budgets");
    let mut named = BTreeSet::new();
    let mut problems = Vec::new();
    for row in &table {
        let budget = row[0].trim_matches('`').replace(' ', "");
        for name in ticks(&row[1]) {
            if !named.insert(name.clone()) {
                problems.push(format!("`{name}` is named more than once"));
            }
            match budgets.iter().find(|(n, _)| *n == name) {
                None => problems.push(format!("`{name}` is not in daemon_budget.txt")),
                Some((_, secs)) if *secs != budget => {
                    problems.push(format!("`{name}` is {budget} in the table but {secs} in daemon_budget.txt"))
                }
                Some(_) => {}
            }
        }
    }
    for (name, _) in &budgets {
        if !named.contains(name) && !name.starts_with("debug_") && name != "no_such_command" {
            problems.push(format!("`{name}` of daemon_budget.txt is named in no row"));
        }
    }
    assert!(problems.is_empty(), "Daemon Time Budgets table drifted: {problems:#?}");
}

#[test]
fn count_figures_match_the_real_counts() {
    let tools = mcp_tools().len();
    let kinds = lines("spec/acceptance-data/step_kinds.txt").len();
    let commands = common::COMMAND_ORDER.iter().filter(|c| **c != "help").count();
    let index = reference();
    let llms = read("llms.txt");
    let mcp_row =
        index.lines().find(|l| l.starts_with('|') && l.contains("spec/mcp.md")).expect("spec/mcp.md row is gone");
    let checks: [(&str, &str, &str, usize); 7] = [
        ("docs/reference/index.md", &index, r"serves (\d+) tools", tools),
        ("docs/reference/index.md spec/mcp.md row", mcp_row, r"(\d+) tools", tools),
        ("docs/reference/index.md", &index, r"(\d+) canonical step kinds", kinds),
        ("llms.txt", &llms, r"exposes (\d+) tools", tools),
        ("llms.txt", &llms, r"all (\d+) visible CLI commands", commands),
        ("llms.txt", &llms, r"all (\d+) MCP tools", tools),
        ("llms.txt", &llms, r"(\d+) batch step kinds", kinds),
    ];
    let mut problems = Vec::new();
    for (what, text, re, real) in checks {
        let found = figure(text, re, what);
        if found != real {
            problems.push(format!("{what}: `{re}` says {found}, the real count is {real}"));
        }
    }
    assert!(problems.is_empty(), "count figures drifted: {problems:#?}");
}

/// The pages that explain what an outcome lets a caller do.
const OUTCOME_PAGES: [&str; 6] = [
    "README.md",
    "llms.txt",
    "docs/reference/index.md",
    "docs/tutorials/getting-started.md",
    "docs/explanation/architecture.md",
    "spec/cli.md",
];

/// Every hand-written page for users and agents.
fn pages() -> Vec<String> {
    let mut out = vec!["README.md".to_string(), "llms.txt".to_string()];
    let mut folders = vec!["docs".to_string(), "spec".to_string()];
    while let Some(folder) = folders.pop() {
        for entry in std::fs::read_dir(Path::new(ROOT).join(&folder)).unwrap() {
            let entry = entry.unwrap();
            let rel = format!("{folder}/{}", entry.file_name().to_string_lossy());
            if entry.file_type().unwrap().is_dir() {
                folders.push(rel);
            } else if rel.ends_with(".md") {
                out.push(rel);
            }
        }
    }
    out
}

fn prose(text: &str) -> String {
    text.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase()
}

// Real case: a page promises a retry is safe in its own words, and stays
// behind when the promise changes.
#[test]
fn outcomes_are_explained_in_the_words_of_the_code() {
    use ifa::reply::Outcome;
    let mut problems = Vec::new();
    for page in OUTCOME_PAGES {
        for outcome in [Outcome::NotSent, Outcome::Unknown] {
            if !prose(&read(page)).contains(outcome.meaning()) {
                problems.push(format!("{page}: does not say `{}` for `{}`", outcome.meaning(), outcome.as_str()));
            }
        }
    }
    for page in pages() {
        let text = prose(&read(&page));
        let promises = text.matches("safe to retry").count() + text.matches("safe to try again").count();
        if promises != text.matches(Outcome::NotSent.meaning()).count() {
            problems.push(format!("{page}: promises a safe retry in other words than Outcome::meaning"));
        }
    }
    assert!(problems.is_empty(), "outcome texts drifted from src/reply.rs: {problems:#?}");
}

#[test]
fn cited_paths_exist() {
    let link = Regex::new(r#"\]\(([^)\s]+)(?:\s+"[^"]*")?\)"#).unwrap();
    let ext = Regex::new(r"\.[A-Za-z0-9]+$").unwrap();
    let mut missing = Vec::new();
    for page in ["AGENTS.md", "llms.txt"] {
        let text = read(page);
        let mut targets: Vec<String> = link
            .captures_iter(&text)
            .map(|c| c[1].to_string())
            .filter(|t| !t.contains("://") && !t.starts_with('#') && !t.starts_with("mailto:"))
            .map(|t| t.split('#').next().unwrap().to_string())
            .collect();
        if page == "AGENTS.md" {
            targets
                .extend(ticks(&text).into_iter().filter(|t| !t.contains(' ') && (t.contains('/') || ext.is_match(t))));
        }
        for t in targets {
            if !Path::new(ROOT).join(&t).exists() {
                missing.push(format!("{page}: {t}"));
            }
        }
    }
    assert!(missing.is_empty(), "paths that do not exist: {missing:#?}");
}

/// The pages llms-full.txt bundles, in order.
const LLMS_FULL_SOURCES: [&str; 8] = [
    "README.md",
    "docs/README.md",
    "docs/tutorials/getting-started.md",
    "docs/how-to/connect-mcp-agents.md",
    "docs/how-to/write-automation-scripts.md",
    "docs/how-to/configure-safety-guard.md",
    "docs/reference/index.md",
    "docs/explanation/architecture.md",
];

/// Set to `1` to let `regenerate_llms_full` write; a plain `cargo test -- --ignored` leaves the file alone.
const REGENERATE_OPT_IN: &str = "REGENERATE_LLMS_FULL";

const REGENERATE_LLMS_FULL: &str =
    "REGENERATE_LLMS_FULL=1 cargo test --locked --test docs_drift -- --ignored regenerate_llms_full";

/// One `# === <path> ===` section per source: the header, a blank line, then the page.
fn llms_full_sections() -> Vec<(&'static str, String)> {
    LLMS_FULL_SOURCES.iter().map(|p| (*p, format!("# === {p} ===\n\n{}", read(p)))).collect()
}

/// The llms-full.txt text: the sections joined by one blank line.
fn build_llms_full() -> String {
    llms_full_sections().into_iter().map(|(_, s)| s).collect::<Vec<_>>().join("\n")
}

/// The section of `text` that starts with the header of `path`, up to the next header.
fn bundled_section<'a>(text: &'a str, path: &str) -> Option<&'a str> {
    let header = format!("# === {path} ===\n");
    let start = if text.starts_with(&header) { 0 } else { text.find(&format!("\n{header}"))? + 1 };
    let rest = &text[start..];
    let end = rest[header.len()..].find("\n\n# === ").map_or(rest.len(), |i| header.len() + i + 1);
    Some(&rest[..end])
}

#[test]
fn llms_full_is_the_bundled_docs() {
    let built = build_llms_full();
    let current = read("llms-full.txt");
    if current == built {
        return;
    }
    let drifted: Vec<&str> = llms_full_sections()
        .iter()
        .filter(|(p, s)| bundled_section(&current, p) != Some(s.as_str()))
        .map(|(p, _)| *p)
        .collect();
    panic!(
        "llms-full.txt is not README.md plus the docs pages it bundles; drifted sections: {drifted:?} \
         (an empty list means the section order or the text between sections differs). \
         Regenerate it with `{REGENERATE_LLMS_FULL}`"
    );
}

#[test]
#[ignore = "writes llms-full.txt; run to regenerate it"]
fn regenerate_llms_full() {
    if std::env::var(REGENERATE_OPT_IN).as_deref() != Ok("1") {
        eprintln!("llms-full.txt left as is; regenerate it with `{REGENERATE_LLMS_FULL}`");
        return;
    }
    std::fs::write(Path::new(ROOT).join("llms-full.txt"), build_llms_full()).expect("cannot write llms-full.txt");
}

#[test]
fn llms_txt_core_links_are_bundled() {
    let link = Regex::new(r#"\]\(([^)\s]+)(?:\s+"[^"]*")?\)"#).unwrap();
    let text = read("llms.txt");
    let left_out: BTreeSet<String> = link
        .captures_iter(&text)
        .map(|c| c[1].split('#').next().unwrap().to_string())
        .filter(|t| t == "README.md" || t.starts_with("docs/"))
        .filter(|t| !LLMS_FULL_SOURCES.contains(&t.as_str()))
        .collect();
    assert!(left_out.is_empty(), "llms.txt links core pages llms-full.txt leaves out: {left_out:?}");
}
