//! Input reaches the phone only through the gate (src/device/gate.rs). The
//! phone link is a private field of `Session` (src/device/session.rs), so
//! only that file can call the link's input methods; these tests check that
//! the field stays private and that each of the session's methods that can
//! send input runs the gate's `check` first, so a new input path fails here
//! until it is gated.

mod source;

use std::collections::{BTreeMap, BTreeSet};

/// The link's methods that send something to the phone (src/model/link.rs).
const RAW_INPUT: &[&str] = &["send_gesture", "keyboard_attach", "keyboard_press", "clipboard_set", "launch"];

/// Files that may name them: the trait, the real phone that implements it,
/// and the session that holds the link with the gate beside it (the fake
/// phone is test code and not read).
const MAY_NAME_RAW: &[&str] =
    &["src/model/link.rs", "src/device/phone.rs", "src/device/phone/", "src/device/session.rs", "src/device/gate.rs"];

/// Where `Session`'s methods live.
const SESSION_FILES: &[&str] = &["src/device/session.rs", "src/device/gate.rs"];

/// Values only a checked input method makes; a method that takes one needs
/// no check of its own (`restore_clipboard` takes the `Pasted` of a paste).
const PROOFS: &[&str] = &["Pasted"];

fn calls_raw(body: &str) -> bool {
    static RAW: std::sync::OnceLock<regex::Regex> = std::sync::OnceLock::new();
    RAW.get_or_init(|| regex::Regex::new(&format!(r"\.\s*({})\s*\(", RAW_INPUT.join("|"))).unwrap()).is_match(body)
}

#[test]
fn only_the_session_calls_the_links_input() {
    let mut found = Vec::new();
    for file in source::library() {
        if MAY_NAME_RAW.iter().any(|p| file.rel == *p || (p.ends_with('/') && file.rel.starts_with(p))) {
            continue;
        }
        for (n, line) in file.bare.lines().enumerate() {
            if calls_raw(line) {
                found.push(format!("{}:{}: {}", file.rel, n + 1, line.trim()));
            }
        }
    }
    assert!(
        found.is_empty(),
        "the link's input is reached outside device/session.rs: send it through a gated Session method: {found:#?}"
    );
}

#[test]
fn the_link_stays_private_to_the_session() {
    let session = source::library().into_iter().find(|f| f.rel == "src/device/session.rs").unwrap();
    let field = regex::Regex::new(r"(?m)^\s*(pub[^\n]*?\s)?link\s*:\s*Box<dyn Link>").unwrap();
    let m = field.captures(&session.bare).expect("Session keeps its link in a field `link: Box<dyn Link>`");
    assert!(m.get(1).is_none(), "`Session.link` must stay private");
    let handed_out = regex::Regex::new(r"fn\s+\w+[^{;]*->[^{;]*dyn\s+Link").unwrap();
    assert!(!handed_out.is_match(&session.bare), "no Session method may hand out the link");
}

/// One function of a file: whether it is visible outside its module
/// (`pub`, `pub(crate)`), its signature and its body.
struct Func {
    public: bool,
    signature: String,
    body: String,
}

fn functions(bare: &str) -> BTreeMap<String, Func> {
    let head = regex::Regex::new(r"(?m)^\s*(pub(?:\s*\(\s*(\w+)\s*\))?\s+)?(?:async\s+)?fn\s+(\w+)").unwrap();
    let mut out = BTreeMap::new();
    for m in head.captures_iter(bare) {
        let name = m[3].to_string();
        let public = m.get(1).is_some() && m.get(2).is_none_or(|v| v.as_str() == "crate");
        let start = m.get(0).unwrap().end();
        let Some(open) = bare[start..].find(['{', ';']).map(|i| start + i) else { continue };
        if &bare[open..=open] == ";" {
            continue;
        }
        let signature = bare[start..open].to_string();
        let body = source::fn_body(&bare[m.get(0).unwrap().start()..], &name).unwrap_or_default().to_string();
        out.insert(name, Func { public, signature, body });
    }
    out
}

/// The public functions that reach a raw input call, directly or through
/// private functions of the same files, and do not run `self.check(` first
/// (nor take a proof).
fn ungated(funcs: &BTreeMap<String, Func>) -> BTreeSet<String> {
    let mut raw: BTreeSet<String> = funcs.iter().filter(|(_, f)| calls_raw(&f.body)).map(|(n, _)| n.clone()).collect();
    loop {
        let more: BTreeSet<String> = funcs
            .iter()
            .filter(|(n, f)| !raw.contains(*n) && raw.iter().any(|r| f.body.contains(&format!("self.{r}("))))
            .map(|(n, _)| n.clone())
            .collect();
        if more.is_empty() {
            break;
        }
        raw.extend(more);
    }
    raw.into_iter()
        .filter(|n| {
            let f = &funcs[n];
            let proof = PROOFS.iter().any(|p| f.signature.contains(p));
            f.public && !f.body.contains("self.check(") && !proof
        })
        .collect()
}

#[test]
fn every_session_input_method_checks_with_the_gate() {
    let files: Vec<source::File> =
        source::library().into_iter().filter(|f| SESSION_FILES.contains(&f.rel.as_str())).collect();
    assert_eq!(files.len(), SESSION_FILES.len());
    let mut funcs = BTreeMap::new();
    for f in &files {
        funcs.extend(functions(&f.bare));
    }
    let gated: Vec<&String> = funcs.iter().filter(|(_, f)| f.body.contains("self.check(")).map(|(n, _)| n).collect();
    // The ones there are now; a new input method adds itself here.
    for name in ["press", "send_keys", "paste", "press_return", "launch_app"] {
        assert!(gated.contains(&&name.to_string()), "`Session::{name}` no longer checks with the gate");
    }
    let bad = ungated(&funcs);
    assert!(bad.is_empty(), "these Session methods can send input without `self.check(`: {bad:#?}");
    // A proof is made only where the gate was asked.
    for proof in PROOFS {
        let makers: Vec<&String> =
            funcs.iter().filter(|(_, f)| f.body.contains(&format!("{proof} {{"))).map(|(n, _)| n).collect();
        for n in makers {
            assert!(funcs[n].body.contains("self.check("), "`{proof}` is made in `{n}`, which does not check");
        }
    }
}

#[test]
fn the_check_finds_an_ungated_method() {
    let text = "impl Session {\n    pub async fn good(&mut self) { self.check(Intent::Launch).await?; self.link.launch(r).await }\n    pub async fn bad(&mut self) { self.raw_keys().await }\n    async fn raw_keys(&mut self) { self.link.keyboard_press(&[]).await }\n    pub fn put_back(&mut self, p: Pasted) { self.link.clipboard_set(&p.saved) }\n    pub fn reads(&self) { self.link.latest() }\n}\n";
    let (code, bare) = source::strip(text);
    let (_, bare) = source::drop_test_items(&code, &bare);
    let bad: Vec<String> = ungated(&functions(&bare)).into_iter().collect();
    assert_eq!(bad, ["bad"]);
}
