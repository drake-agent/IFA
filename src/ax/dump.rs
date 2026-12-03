//! Translator responses: dumps, answers, notifications (accessibility.md
//! §2.3–2.5).

use std::collections::{BTreeMap, HashSet};

use serde_json::Value;

use crate::ax::archive::{self, Decoded};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Pass {
    Initial,
    Additional,
}

/// One element's attributes in a dump.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct ElementData {
    pub key: (i64, u64),
    pub application: bool,
    /// Batch attributes (request type 5), decoded to the raw JSON form.
    pub batch: BTreeMap<u32, Value>,
    /// Single answers (request type 3), kept apart.
    pub single: BTreeMap<u32, Value>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Dump {
    pub pass: Pass,
    pub apps: Vec<(i64, u64)>,
    pub elements: Vec<ElementData>,
}

#[derive(Debug, Clone, PartialEq)]
pub enum Payload {
    Dump(Dump),
    Notification(i64),
    Answer {
        key: (i64, u64),
        attribute: u32,
        value: Option<Value>,
    },
    /// A dump type other than the two passes.
    Ignored,
}

const NOT_RESPONSE: &str = "payload is not a translator response";

/// A named field of an object, or a string-keyed entry of a dictionary.
pub(crate) fn get<'a>(d: &'a Decoded, name: &str) -> Option<&'a Decoded> {
    match d {
        Decoded::Object { .. } => d.field(name),
        Decoded::Dict(pairs) => pairs.iter().find_map(|(k, v)| (k.as_str() == Some(name)).then_some(v)),
        _ => None,
    }
}

/// `(pid, objectID)` of an `AXPTranslationObject`.
pub fn element_key(d: &Decoded) -> Option<(i64, u64)> {
    if d.class() != Some("AXPTranslationObject") {
        return None;
    }
    let pid = i64::try_from(d.field("pid")?.as_int()?).ok()?;
    let oid = d.field("objectID")?.as_int()?;
    let oid = u64::try_from(oid).or_else(|_| i64::try_from(oid).map(|v| v as u64)).ok()?;
    Some((pid, oid))
}

/// The same key read back from the raw JSON form.
pub fn element_key_json(v: &Value) -> Option<(i64, u64)> {
    if v.get("$class")?.as_str()? != "AXPTranslationObject" {
        return None;
    }
    let pid = v.get("pid")?.as_i64()?;
    let oid = v.get("objectID")?;
    let oid = oid.as_u64().or_else(|| oid.as_i64().map(|i| i as u64))?;
    Some((pid, oid))
}

fn attribute_number(d: Option<&Decoded>) -> Option<u32> {
    d?.as_int().and_then(|i| u32::try_from(i).ok())
}

/// Decode the byte array of one `processDataFromRemoteDevice:` message.
pub fn parse_payload(bytes: &[u8]) -> Result<Payload, String> {
    let root = archive::decode_layers(bytes)?;
    let result = get(&root, "resultData").ok_or(NOT_RESPONSE)?;
    if let Some(tree) = get(result, "treeDump") {
        let pass = match get(result, "treeDumpType").and_then(Decoded::as_str) {
            Some("AXPTreeDumpTypeInitialDump") => Pass::Initial,
            Some("AXPTreeDumpTypeAdditionalData") => Pass::Additional,
            _ => return Ok(Payload::Ignored),
        };
        return Ok(Payload::Dump(read_dump(pass, tree)?));
    }
    if let Some(n) = get(&root, "notification").and_then(Decoded::as_int).filter(|n| *n != 0) {
        return Ok(Payload::Notification(n as i64));
    }
    let key = get(&root, "associatedTranslationObject").and_then(element_key);
    let attribute = attribute_number(get(&root, "attribute"));
    match (key, attribute) {
        (Some(key), Some(attribute)) => {
            let value = (!result.is_null()).then(|| result.to_json());
            Ok(Payload::Answer { key, attribute, value })
        }
        _ => Err(NOT_RESPONSE.into()),
    }
}

fn read_dump(pass: Pass, tree: &Decoded) -> Result<Dump, String> {
    let Decoded::List(entries) = tree else {
        return Err("treeDump is not a list".into());
    };
    let mut dump = Dump { pass, apps: Vec::new(), elements: Vec::new() };
    let mut index: std::collections::HashMap<(i64, u64), usize> = Default::default();
    let mut slot = |dump: &mut Dump, key: (i64, u64)| -> usize {
        *index.entry(key).or_insert_with(|| {
            dump.elements.push(ElementData { key, ..Default::default() });
            dump.elements.len() - 1
        })
    };
    for entry in entries {
        let kind = get(entry, "associatedRequestType").and_then(Decoded::as_int);
        let Some(result) = get(entry, "resultData") else { continue };
        match kind {
            Some(4) => {
                let Some(key) = element_key(result) else { continue };
                let i = slot(&mut dump, key);
                dump.elements[i].application = true;
                if !dump.apps.contains(&key) {
                    dump.apps.push(key);
                }
            }
            Some(5) => {
                let Some(key) = get(entry, "associatedTranslationObject").and_then(element_key) else { continue };
                let i = slot(&mut dump, key);
                if let Decoded::Dict(pairs) = result {
                    for (k, v) in pairs {
                        if let Some(n) = k.as_int().and_then(|n| u32::try_from(n).ok()) {
                            dump.elements[i].batch.insert(n, v.to_json());
                        }
                    }
                }
            }
            Some(3) => {
                let Some(key) = get(entry, "associatedTranslationObject").and_then(element_key) else { continue };
                let Some(n) = attribute_number(get(entry, "attribute")) else { continue };
                let i = slot(&mut dump, key);
                dump.elements[i].single.insert(n, result.to_json());
            }
            _ => {}
        }
    }
    Ok(dump)
}

impl Dump {
    /// No element or no application: an animation frame, never used.
    pub fn is_empty(&self) -> bool {
        self.elements.is_empty() || self.apps.is_empty()
    }

    fn keys(&self) -> HashSet<(i64, u64)> {
        self.elements.iter().map(|e| e.key).collect()
    }

    pub fn same_elements(&self, other: &Dump) -> bool {
        self.elements.len() == other.elements.len() && self.keys() == other.keys()
    }

    /// Copy in what a second pass of the same elements adds; false if it does not belong.
    pub fn merge_second(&mut self, second: &Dump) -> bool {
        if !self.same_elements(second) {
            return false;
        }
        for el in &mut self.elements {
            let Some(other) = second.elements.iter().find(|o| o.key == el.key) else { continue };
            for (n, v) in &other.batch {
                el.batch.entry(*n).or_insert_with(|| v.clone());
            }
            for (n, v) in &other.single {
                el.single.entry(*n).or_insert_with(|| v.clone());
            }
            el.application |= other.application;
        }
        true
    }

    pub fn element(&self, key: (i64, u64)) -> Option<&ElementData> {
        self.elements.iter().find(|e| e.key == key)
    }
}

#[cfg(test)]
pub(crate) mod fixtures {
    //! Small translator-response archives for tests.
    use plist::Value as P;

    use crate::ax::archive::write::Builder;

    pub fn calculator(name: &str) -> Vec<u8> {
        std::fs::read(format!("{}/spec/acceptance-data/{name}", env!("CARGO_MANIFEST_DIR"))).unwrap()
    }

    fn key(b: &mut Builder, (pid, oid): (i64, u64)) -> P {
        b.instance(
            &["AXPTranslationObject", "NSObject"],
            vec![("pid", P::Integer(pid.into())), ("objectID", P::Integer(oid.into()))],
        )
    }

    fn response(b: &mut Builder, fields: Vec<(&str, P)>) -> P {
        b.instance(&["AXPTranslatorResponse", "NSObject"], fields)
    }

    /// An answer to an attribute question.
    pub fn answer(k: (i64, u64), attribute: u32, value: Option<&str>) -> Vec<u8> {
        let mut b = Builder::new();
        let root = b.reserve();
        let kv = key(&mut b, k);
        let v = match value {
            Some(s) => b.string(s),
            None => crate::ax::archive::write::uid(0),
        };
        let c = b.add_class(&["AXPTranslatorResponse", "NSObject"]);
        b.set(
            root,
            crate::ax::archive::write::dict(vec![
                ("resultData", v),
                ("attribute", P::Integer(u64::from(attribute).into())),
                ("associatedTranslationObject", kv),
                ("notification", P::Integer(0u64.into())),
                ("$class", c),
            ]),
        );
        b.finish()
    }

    pub fn notification(n: u64) -> Vec<u8> {
        let mut b = Builder::new();
        let root = b.reserve();
        let empty = b.dictionary(vec![], vec![]);
        let c = b.add_class(&["AXPTranslatorResponse", "NSObject"]);
        b.set(
            root,
            crate::ax::archive::write::dict(vec![
                ("resultData", empty),
                ("notification", P::Integer(n.into())),
                ("$class", c),
            ]),
        );
        b.finish()
    }

    /// A dump with one application and `labels` children.
    pub fn small_dump(kind: &str, app: (i64, u64), labels: &[&str]) -> Vec<u8> {
        let mut b = Builder::new();
        let root = b.reserve();
        let mut entries = Vec::new();
        let app_key = key(&mut b, app);
        entries
            .push(response(&mut b, vec![("resultData", app_key), ("associatedRequestType", P::Integer(4u64.into()))]));
        for (i, label) in labels.iter().enumerate() {
            let k = key(&mut b, (app.0, 1000 + i as u64));
            let l = b.string(label);
            let attrs = b.dictionary(vec![P::Integer(3u64.into())], vec![l]);
            entries.push(response(
                &mut b,
                vec![
                    ("resultData", attrs),
                    ("associatedTranslationObject", k),
                    ("associatedRequestType", P::Integer(5u64.into())),
                ],
            ));
        }
        let list = b.array(entries);
        let t = b.string(kind);
        let result = b.dictionary(vec![b_str("treeDump"), b_str("treeDumpType")], vec![list, t]);
        let c = b.add_class(&["AXPTranslatorResponse", "NSObject"]);
        b.set(root, crate::ax::archive::write::dict(vec![("resultData", result), ("$class", c)]));
        b.finish()
    }

    /// A first pass with no elements (an animation frame).
    pub fn empty_dump() -> Vec<u8> {
        let mut b = Builder::new();
        let root = b.reserve();
        let list = b.array(vec![]);
        let t = b.string("AXPTreeDumpTypeInitialDump");
        let result = b.dictionary(vec![b_str("treeDump"), b_str("treeDumpType")], vec![list, t]);
        let c = b.add_class(&["AXPTranslatorResponse", "NSObject"]);
        b.set(root, crate::ax::archive::write::dict(vec![("resultData", result), ("$class", c)]));
        b.finish()
    }

    fn b_str(s: &str) -> P {
        P::String(s.into())
    }
}

#[cfg(test)]
mod tests {
    use super::fixtures::*;
    use super::*;

    const APP: (i64, u64) = (37894, 11947042753945729747);

    fn dump_of(name: &str) -> Dump {
        match parse_payload(&calculator(name)).unwrap() {
            Payload::Dump(d) => d,
            other => panic!("not a dump: {other:?}"),
        }
    }

    #[test]
    fn accessibility_t1_initial_and_second_pass() {
        let first = dump_of("calculator-initial.bin");
        assert_eq!(first.pass, Pass::Initial);
        assert_eq!(first.apps, vec![APP]);
        assert_eq!(first.elements.len(), 25);
        assert!(!first.is_empty());
        let second = dump_of("calculator-additional.bin");
        assert_eq!(second.pass, Pass::Additional);
        assert_eq!(second.elements.len(), 25);
        assert!(first.same_elements(&second));
    }

    #[test]
    fn merge_adds_identifiers_only_for_the_same_elements() {
        let mut first = dump_of("calculator-initial.bin");
        let second = dump_of("calculator-additional.bin");
        assert!(first.elements.iter().all(|e| !e.batch.contains_key(&25)));
        assert!(first.merge_second(&second));
        assert!(first.elements.iter().filter(|e| !e.application).all(|e| e.batch.contains_key(&25)));
        let mut other = first.clone();
        other.elements.pop();
        assert!(!other.merge_second(&second));
    }

    #[test]
    fn accessibility_t9_bad_bytes_are_errors() {
        assert!(parse_payload(b"").is_err());
        assert!(parse_payload(b"bplist00").is_err());
        let whole = calculator("calculator-initial.bin");
        assert!(parse_payload(&whole[..whole.len() / 2]).is_err());
    }

    #[test]
    fn answers_and_notifications() {
        let k = (2383, 13597625945791341321);
        assert_eq!(
            parse_payload(&answer(k, 53, Some("hi"))).unwrap(),
            Payload::Answer { key: k, attribute: 53, value: Some(Value::String("hi".into())) }
        );
        assert_eq!(
            parse_payload(&answer(k, 21, None)).unwrap(),
            Payload::Answer { key: k, attribute: 21, value: None }
        );
        assert_eq!(parse_payload(&notification(1001)).unwrap(), Payload::Notification(1001));
    }

    #[test]
    fn small_dump_fixture_parses() {
        let d = match parse_payload(&small_dump("AXPTreeDumpTypeInitialDump", (5, 6), &["a", "b"])).unwrap() {
            Payload::Dump(d) => d,
            _ => panic!(),
        };
        assert_eq!(d.elements.len(), 3);
        assert_eq!(parse_payload(&small_dump("Other", (5, 6), &[])).unwrap(), Payload::Ignored);
        let empty = match parse_payload(&small_dump("AXPTreeDumpTypeInitialDump", (5, 6), &[])).unwrap() {
            Payload::Dump(d) => d,
            _ => panic!(),
        };
        assert!(!empty.is_empty());
    }
}
