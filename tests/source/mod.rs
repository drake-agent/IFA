//! A small reader of the crate's own source for the structure tests. It
//! finds the library's files by following `mod` declarations from
//! src/lib.rs (so `#[cfg(test)]` modules and their files are left out),
//! drops comments and every other `#[cfg(test)]` item, and reads the
//! `crate::` and `super::` paths a file names.

#![allow(dead_code)]

use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

/// One library file.
pub struct File {
    /// Path from the repository root, with `/`.
    pub rel: String,
    /// The module it holds, from the crate root: `["device", "session"]`.
    pub module: Vec<String>,
    /// The source without comments and test items; strings kept.
    pub code: String,
    /// The same with the inside of every string and char literal blanked,
    /// so nothing in a string reads as code. Same length as `code`.
    pub bare: String,
}

impl File {
    /// The top-level module the file belongs to (`lib` for src/lib.rs).
    pub fn top(&self) -> String {
        self.module.first().cloned().unwrap_or_else(|| "lib".into())
    }
}

fn root() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR"))
}

/// Every file of the library, from src/lib.rs down, and the binary's
/// src/main.rs (module `main`).
pub fn library() -> Vec<File> {
    let mut out = Vec::new();
    walk(&root().join("src/lib.rs"), Vec::new(), true, &mut out);
    walk(&root().join("src/main.rs"), vec!["main".into()], true, &mut out);
    out
}

fn walk(path: &Path, module: Vec<String>, mod_rs: bool, out: &mut Vec<File>) {
    let text = std::fs::read_to_string(path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
    let (code, bare) = strip(&text);
    let (code, bare) = drop_test_items(&code, &bare);
    let here = path.parent().unwrap();
    let children = if mod_rs { here.to_path_buf() } else { here.join(path.file_stem().unwrap()) };
    let rel = path.strip_prefix(root()).unwrap().to_string_lossy().replace('\\', "/");
    split(&rel, module, code, bare, here, &children, out);
}

/// One module's text: its inline `mod x { … }` blocks become modules of
/// their own (same file), its `mod x;` files are walked.
fn split(
    rel: &str,
    module: Vec<String>,
    code: String,
    bare: String,
    here: &Path,
    children: &Path,
    out: &mut Vec<File>,
) {
    let decl = regex::Regex::new(r"((?:#\[[^\]]*\]\s*)*)(?:pub(?:\s*\([^)]*\))?\s+)?\bmod\s+(\w+)\s*([;{])").unwrap();
    let path_attr = regex::Regex::new(r#"#\[\s*path\s*=\s*"([^"]*)"\s*\]"#).unwrap();
    let mut kids = Vec::new();
    let mut inline = Vec::new();
    let mut skip_to = 0;
    for m in decl.captures_iter(&bare) {
        let whole = m.get(0).unwrap();
        if whole.start() < skip_to {
            continue;
        }
        let name = m[2].to_string();
        let mut child = module.clone();
        child.push(name.clone());
        if &m[3] == "{" {
            let open = whole.end() - 1;
            let mut depth = 0;
            let close = bare[open..]
                .char_indices()
                .find_map(|(k, ch)| {
                    match ch {
                        '{' => depth += 1,
                        '}' => depth -= 1,
                        _ => {}
                    }
                    (depth == 0).then_some(open + k)
                })
                .expect("inline module closes");
            skip_to = close;
            inline.push((child, open, close));
            continue;
        }
        let attrs = &code[m.get(1).unwrap().range()];
        let file = match path_attr.captures(attrs) {
            Some(p) => here.join(&p[1]),
            None if children.join(format!("{name}.rs")).exists() => children.join(format!("{name}.rs")),
            None => children.join(&name).join("mod.rs"),
        };
        let mod_rs = file.file_name().is_some_and(|n| n == "mod.rs");
        kids.push((file, child, mod_rs));
    }
    let blank = |s: &str| s.chars().map(|c| if c == '\n' { '\n' } else { ' ' }).collect::<String>();
    let (mut code, mut bare) = (code, bare);
    for (child, open, close) in inline.into_iter().rev() {
        let (inner_code, inner_bare) = (code[open + 1..close].to_string(), bare[open + 1..close].to_string());
        code.replace_range(open + 1..close, &blank(&inner_code));
        bare.replace_range(open + 1..close, &blank(&inner_bare));
        let name = child.last().unwrap().clone();
        split(rel, child, inner_code, inner_bare, here, &children.join(name), out);
    }
    out.push(File { rel: rel.to_string(), module, code, bare });
    for (file, module, mod_rs) in kids {
        walk(&file, module, mod_rs, out);
    }
}

/// Comments become spaces (newlines kept). `code` keeps strings; `bare`
/// keeps only their quotes.
pub fn strip(text: &str) -> (String, String) {
    let c: Vec<char> = text.chars().collect();
    let mut code = String::with_capacity(text.len());
    let mut bare = String::with_capacity(text.len());
    // Blanks keep the byte length, so offsets in `bare` hold in `code`.
    let blank = |ch: char| if ch == '\n' { "\n".to_string() } else { " ".repeat(ch.len_utf8()) };
    let ident = |ch: char| ch.is_alphanumeric() || ch == '_';
    let mut i = 0;
    while i < c.len() {
        let ch = c[i];
        let next = c.get(i + 1).copied();
        if ch == '/' && next == Some('/') {
            while i < c.len() && c[i] != '\n' {
                code.push_str(&blank(c[i]));
                bare.push_str(&blank(c[i]));
                i += 1;
            }
            continue;
        }
        if ch == '/' && next == Some('*') {
            let mut depth = 0;
            while i < c.len() {
                if c[i] == '/' && c.get(i + 1) == Some(&'*') {
                    depth += 1;
                    code.push_str("  ");
                    bare.push_str("  ");
                    i += 2;
                } else if c[i] == '*' && c.get(i + 1) == Some(&'/') {
                    depth -= 1;
                    code.push_str("  ");
                    bare.push_str("  ");
                    i += 2;
                    if depth == 0 {
                        break;
                    }
                } else {
                    code.push_str(&blank(c[i]));
                    bare.push_str(&blank(c[i]));
                    i += 1;
                }
            }
            continue;
        }
        // A raw string: r"…", r#"…"#, br#"…"#.
        let prev_ident = i > 0 && ident(c[i - 1]);
        if ch == 'r' && !prev_ident || (ch == 'b' && next == Some('r') && !prev_ident) {
            let start = if ch == 'b' { i + 2 } else { i + 1 };
            let mut j = start;
            while j < c.len() && c[j] == '#' {
                j += 1;
            }
            if c.get(j) == Some(&'"') {
                let hashes = j - start;
                // Copy the opening.
                for &x in &c[i..=j] {
                    code.push(x);
                    bare.push(x);
                }
                let mut k = j + 1;
                loop {
                    assert!(k < c.len(), "unterminated raw string");
                    if c[k] == '"' && (0..hashes).all(|h| c.get(k + 1 + h) == Some(&'#')) {
                        break;
                    }
                    code.push(c[k]);
                    bare.push_str(&blank(c[k]));
                    k += 1;
                }
                for &x in &c[k..k + 1 + hashes] {
                    code.push(x);
                    bare.push(x);
                }
                i = k + 1 + hashes;
                continue;
            }
        }
        if ch == '"' {
            code.push('"');
            bare.push('"');
            i += 1;
            while i < c.len() && c[i] != '"' {
                if c[i] == '\\' {
                    code.push(c[i]);
                    bare.push(' ');
                    i += 1;
                }
                code.push(c[i]);
                bare.push_str(&blank(c[i]));
                i += 1;
            }
            code.push('"');
            bare.push('"');
            i += 1;
            continue;
        }
        if ch == '\'' {
            // A char literal ('x', '\n', '\u{1F600}'); otherwise a lifetime.
            let end = if next == Some('\\') {
                (i + 3..c.len()).find(|&k| c[k] == '\'')
            } else if c.get(i + 2) == Some(&'\'') {
                Some(i + 2)
            } else {
                None
            };
            if let Some(end) = end {
                code.push('\'');
                bare.push('\'');
                for &x in &c[i + 1..end] {
                    code.push(x);
                    bare.push_str(&blank(x));
                }
                code.push('\'');
                bare.push('\'');
                i = end + 1;
                continue;
            }
        }
        code.push(ch);
        bare.push(ch);
        i += 1;
    }
    (code, bare)
}

/// Blank every item that carries `#[cfg(test)]`, in both texts (found on
/// `bare`, where no brace hides in a string).
pub fn drop_test_items(code: &str, bare: &str) -> (String, String) {
    assert_eq!(code.len(), bare.len());
    let b: Vec<char> = bare.bytes().map(char::from).collect();
    let mut code = code.as_bytes().to_vec();
    let mut bare = bare.as_bytes().to_vec();
    let marker: Vec<char> = "#[cfg(test)]".chars().collect();
    let mut i = 0;
    while i + marker.len() <= b.len() {
        if b[i..i + marker.len()] != marker[..] {
            i += 1;
            continue;
        }
        let end = item_end(&b, i + marker.len());
        // The item starts and ends on ASCII, so whole characters are blanked.
        for k in i..end {
            if code[k] != b'\n' {
                code[k] = b' ';
                bare[k] = b' ';
            }
        }
        i = end;
    }
    (String::from_utf8(code).unwrap(), String::from_utf8(bare).unwrap())
}

/// Where the item that starts at `i` (after an attribute) ends: after its
/// `;` or closing `}`, before a `,` or a closing bracket that ends the list
/// it sits in.
fn item_end(b: &[char], mut i: usize) -> usize {
    // Further attributes.
    loop {
        while i < b.len() && b[i].is_whitespace() {
            i += 1;
        }
        if b.get(i) == Some(&'#') && b.get(i + 1) == Some(&'[') {
            let mut depth = 0;
            while i < b.len() {
                match b[i] {
                    '[' => depth += 1,
                    ']' => {
                        depth -= 1;
                        if depth == 0 {
                            i += 1;
                            break;
                        }
                    }
                    _ => {}
                }
                i += 1;
            }
        } else {
            break;
        }
    }
    let mut depth = 0i64;
    while i < b.len() {
        match b[i] {
            '(' | '[' => depth += 1,
            '{' => depth += 1,
            ')' | ']' => {
                depth -= 1;
                if depth < 0 {
                    return i;
                }
            }
            '}' => {
                depth -= 1;
                if depth < 0 {
                    return i;
                }
                if depth == 0 {
                    // `use a::{b};` goes on to its `;`.
                    let mut k = i + 1;
                    while k < b.len() && b[k].is_whitespace() {
                        k += 1;
                    }
                    return if b.get(k) == Some(&';') { k + 1 } else { i + 1 };
                }
            }
            ';' if depth == 0 => return i + 1,
            ',' if depth == 0 => return i,
            _ => {}
        }
        i += 1;
    }
    i
}

/// The modules (as crate paths) a file names through `crate::` and
/// `super::` paths, groups included: `use crate::{a, b::{c}}` names `a`
/// and `b`, and `super::x` in `device/session.rs` names `device::x`.
/// In the binary (module `main` and below) `ifa::` is the external path to
/// the library and reads like `crate::` does inside it.
pub fn paths(module: &[String], bare: &str) -> BTreeSet<Vec<String>> {
    let c: Vec<char> = bare.chars().collect();
    let ident = |ch: char| ch.is_alphanumeric() || ch == '_';
    let mut out = BTreeSet::new();
    let mut i = 0;
    while i < c.len() {
        if !c[i].is_alphabetic() || (i > 0 && (ident(c[i - 1]) || c[i - 1] == ':')) {
            i += 1;
            continue;
        }
        let word: String = c[i..].iter().take_while(|&&ch| ident(ch)).collect();
        let after_word = i + word.chars().count();
        let mut base: Vec<String> = match word.as_str() {
            "crate" => Vec::new(),
            "ifa" if module.first().map(String::as_str) == Some("main") => Vec::new(),
            "super" => module[..module.len().saturating_sub(1)].to_vec(),
            _ => {
                i = after_word;
                continue;
            }
        };
        let mut j = after_word;
        // `super::super::…`
        let mut first: Option<Segment> = None;
        while let Some(k) = sep(&c, j) {
            match segment(&c, k) {
                (Segment::Name(n), end) if n == "super" => {
                    base.pop();
                    j = end;
                }
                (s, end) => {
                    first = Some(s);
                    j = end;
                    break;
                }
            }
        }
        match first {
            Some(Segment::Name(n)) if n != "self" => {
                let mut p = base.clone();
                p.push(n);
                out.insert(p);
            }
            Some(Segment::Group(names)) => {
                for n in names {
                    let mut p = base.clone();
                    if n != "self" {
                        p.push(n);
                    }
                    if !p.is_empty() {
                        out.insert(p);
                    }
                }
            }
            // `pub(super)`, a glob, or `self`.
            _ => {}
        }
        i = j.max(i + 1);
    }
    out
}

enum Segment {
    Name(String),
    /// The first name of each item of a `{…}` group.
    Group(Vec<String>),
    Other,
}

/// After `::` (spaces allowed) at `j`, where the next segment starts.
fn sep(c: &[char], mut j: usize) -> Option<usize> {
    while j < c.len() && c[j].is_whitespace() {
        j += 1;
    }
    if c.get(j) == Some(&':') && c.get(j + 1) == Some(&':') {
        j += 2;
        while j < c.len() && c[j].is_whitespace() {
            j += 1;
        }
        Some(j)
    } else {
        None
    }
}

fn segment(c: &[char], j: usize) -> (Segment, usize) {
    let ident = |ch: char| ch.is_alphanumeric() || ch == '_';
    if c.get(j) == Some(&'{') {
        let mut depth = 0;
        let mut names = Vec::new();
        let mut name = String::new();
        let mut past_first = false;
        let mut k = j + 1;
        while k < c.len() {
            match c[k] {
                '{' => depth += 1,
                '}' if depth == 0 => break,
                '}' => depth -= 1,
                _ if depth > 0 => {}
                ',' => {
                    if !name.is_empty() {
                        names.push(std::mem::take(&mut name));
                    }
                    past_first = false;
                }
                ch if ident(ch) && !past_first => name.push(ch),
                _ => {
                    if !name.is_empty() {
                        names.push(std::mem::take(&mut name));
                        past_first = true;
                    }
                }
            }
            k += 1;
        }
        if !name.is_empty() {
            names.push(name);
        }
        return (Segment::Group(names), k + 1);
    }
    let name: String = c[j..].iter().take_while(|&&ch| ident(ch)).collect();
    if name.is_empty() {
        return (Segment::Other, j + 1);
    }
    let end = j + name.chars().count();
    (Segment::Name(name), end)
}

/// The top-level modules a file names, its own left out.
pub fn imports(file: &File) -> BTreeSet<String> {
    let own = file.top();
    paths(&file.module, &file.bare).into_iter().filter_map(|p| p.first().cloned()).filter(|m| *m != own).collect()
}

/// The body of `fn name` in `bare` text (from its `{` to the matching `}`),
/// or `None` when there is no such function.
pub fn fn_body<'a>(bare: &'a str, name: &str) -> Option<&'a str> {
    let re = regex::Regex::new(&format!(r"\bfn\s+{name}\b")).unwrap();
    let at = re.find(bare)?.end();
    let open = at + bare[at..].find('{')?;
    let mut depth = 0;
    for (k, ch) in bare[open..].char_indices() {
        match ch {
            '{' => depth += 1,
            '}' => {
                depth -= 1;
                if depth == 0 {
                    return Some(&bare[open..open + k + 1]);
                }
            }
            _ => {}
        }
    }
    None
}
