//! NSKeyedArchiver decoding (accessibility.md §2.1–2.2).
//!
//! A keyed archive is a binary plist whose `$objects` list holds every
//! object once; references between them are UIDs. Decoding follows the UIDs
//! from the root and turns known Foundation classes into plain values. Cycles
//! and runaway sharing are cut off by a path check, a depth limit and an
//! expansion budget.

use std::io::Cursor;

use plist::Value as P;
use serde_json::{Map, Value, json};

/// Default number of object expansions one archive may take: instances, and
/// plain lists or dictionaries reached through a UID.
pub const DEFAULT_BUDGET: usize = 400_000;
/// Nesting deeper than this decodes as null.
pub const MAX_DEPTH: usize = 200;
/// Archives wrapped in archives, at most this many.
pub const MAX_LAYERS: usize = 4;

/// One decoded value.
#[derive(Debug, Clone, PartialEq)]
pub enum Decoded {
    Null,
    Bool(bool),
    /// Signed or unsigned 64-bit integers both fit.
    Int(i128),
    Real(f64),
    Str(String),
    Data(Vec<u8>),
    List(Vec<Decoded>),
    /// Ordered pairs; keys may be integers.
    Dict(Vec<(Decoded, Decoded)>),
    /// An instance of a class not decoded further.
    Object {
        class: String,
        fields: Vec<(String, Decoded)>,
    },
}

impl Decoded {
    /// A field of a generic object.
    pub fn field(&self, name: &str) -> Option<&Decoded> {
        match self {
            Decoded::Object { fields, .. } => fields.iter().find_map(|(k, v)| (k == name).then_some(v)),
            _ => None,
        }
    }

    pub fn class(&self) -> Option<&str> {
        match self {
            Decoded::Object { class, .. } => Some(class),
            _ => None,
        }
    }

    pub fn as_int(&self) -> Option<i128> {
        match self {
            Decoded::Int(i) => Some(*i),
            _ => None,
        }
    }

    pub fn as_str(&self) -> Option<&str> {
        match self {
            Decoded::Str(s) => Some(s),
            _ => None,
        }
    }

    pub fn is_null(&self) -> bool {
        matches!(self, Decoded::Null)
    }

    /// The text of a `Str`, or of an object whose class name contains
    /// `AttributedString`, read (recursively) from its `NSString` field.
    /// `None` for every other value, or when that field is missing.
    pub fn text(&self) -> Option<&str> {
        match self {
            Decoded::Str(s) => Some(s),
            Decoded::Object { class, .. } if class.contains("AttributedString") => self.field("NSString")?.text(),
            _ => None,
        }
    }

    /// The JSON `raw` form (accessibility.md §5.6).
    pub fn to_json(&self) -> Value {
        match self {
            Decoded::Null => Value::Null,
            Decoded::Bool(b) => json!(b),
            Decoded::Int(i) => int_json(*i),
            Decoded::Real(r) => serde_json::Number::from_f64(*r).map(Value::Number).unwrap_or(Value::Null),
            Decoded::Str(s) => json!(s),
            Decoded::Data(d) => json!({"$data": d.len()}),
            Decoded::List(items) => Value::Array(items.iter().map(Decoded::to_json).collect()),
            Decoded::Dict(pairs) => {
                let mut m = Map::new();
                for (k, v) in pairs {
                    m.insert(key_text(k), v.to_json());
                }
                Value::Object(m)
            }
            Decoded::Object { class, fields } => {
                let entries = std::iter::once(("$class".to_string(), json!(class)))
                    .chain(fields.iter().map(|(k, v)| (k.clone(), v.to_json())));
                Value::Object(entries.collect())
            }
        }
    }
}

fn int_json(i: i128) -> Value {
    if let Ok(v) = i64::try_from(i) {
        json!(v)
    } else if let Ok(v) = u64::try_from(i) {
        json!(v)
    } else {
        json!(i as f64)
    }
}

fn key_text(k: &Decoded) -> String {
    match k {
        Decoded::Str(s) => s.clone(),
        Decoded::Int(i) => i.to_string(),
        other => other.to_json().to_string(),
    }
}

/// Decode one archive with the default budget.
pub fn decode(bytes: &[u8]) -> Result<Decoded, String> {
    decode_with_budget(bytes, DEFAULT_BUDGET)
}

/// Decode one archive, allowing at most `budget` object expansions.
pub fn decode_with_budget(bytes: &[u8], budget: usize) -> Result<Decoded, String> {
    let top = P::from_reader(Cursor::new(bytes)).map_err(|e| format!("not a plist: {e}"))?;
    let dict = top.as_dictionary().ok_or("archive is not a dictionary")?;
    let objects = dict.get("$objects").and_then(P::as_array).ok_or("archive has no $objects")?;
    let root = match dict.get("$top") {
        Some(P::Dictionary(t)) => t.get("root").or_else(|| t.values().next()),
        _ => None,
    }
    .ok_or("archive has no $top root")?;
    let mut d = Decoder { objects, budget, used: 0, path: Vec::new() };
    d.value(root, 0)
}

/// Decode, then keep decoding while the result is bytes of another archive.
pub fn decode_layers(bytes: &[u8]) -> Result<Decoded, String> {
    decode_layers_with_budget(bytes, DEFAULT_BUDGET)
}

pub fn decode_layers_with_budget(bytes: &[u8], budget: usize) -> Result<Decoded, String> {
    let mut current = decode_with_budget(bytes, budget)?;
    for _ in 1..MAX_LAYERS {
        match &current {
            Decoded::Data(inner) if inner.starts_with(b"bplist00") => {
                current = decode_with_budget(inner, budget)?;
            }
            _ => return Ok(current),
        }
    }
    match &current {
        Decoded::Data(inner) if inner.starts_with(b"bplist00") => Err("too many nested archive layers".into()),
        _ => Ok(current),
    }
}

struct Decoder<'a> {
    objects: &'a [P],
    budget: usize,
    used: usize,
    /// UIDs being expanded on the current path.
    path: Vec<u64>,
}

impl Decoder<'_> {
    fn value(&mut self, v: &P, depth: usize) -> Result<Decoded, String> {
        if depth > MAX_DEPTH {
            return Ok(Decoded::Null);
        }
        Ok(match v {
            P::Uid(u) => return self.uid(u.get(), depth + 1),
            P::Boolean(b) => Decoded::Bool(*b),
            P::Integer(i) => {
                Decoded::Int(i.as_signed().map(i128::from).or_else(|| i.as_unsigned().map(i128::from)).unwrap_or(0))
            }
            P::Real(r) => Decoded::Real(*r),
            P::String(s) => Decoded::Str(s.clone()),
            P::Data(d) => Decoded::Data(d.clone()),
            P::Date(d) => Decoded::Str(d.to_xml_format()),
            P::Array(items) => {
                let mut out = Vec::with_capacity(items.len());
                for item in items {
                    out.push(self.value(item, depth + 1)?);
                }
                Decoded::List(out)
            }
            P::Dictionary(dict) => {
                let mut out = Vec::with_capacity(dict.len());
                for (k, item) in dict {
                    out.push((Decoded::Str(k.clone()), self.value(item, depth + 1)?));
                }
                Decoded::Dict(out)
            }
            _ => Decoded::Null,
        })
    }

    fn uid(&mut self, index: u64, depth: usize) -> Result<Decoded, String> {
        if index == 0 {
            return Ok(Decoded::Null);
        }
        let obj =
            self.objects.get(index as usize).ok_or_else(|| format!("archive points at missing object {index}"))?;
        if let P::String(s) = obj
            && s == "$null"
        {
            return Ok(Decoded::Null);
        }
        let instance = obj.as_dictionary().filter(|d| d.contains_key("$class"));
        if instance.is_none() && !matches!(obj, P::Array(_) | P::Dictionary(_)) {
            return self.value(obj, depth);
        }
        if depth > MAX_DEPTH || self.path.contains(&index) {
            return Ok(Decoded::Null);
        }
        self.used += 1;
        if self.used > self.budget {
            return Err("archive unfolds into too many objects".into());
        }
        self.path.push(index);
        let result = match instance {
            Some(dict) => self.instance(dict, depth),
            None => self.value(obj, depth),
        };
        self.path.pop();
        result
    }

    fn class_name(&self, dict: &plist::Dictionary) -> String {
        let class_obj = match dict.get("$class") {
            Some(P::Uid(u)) => self.objects.get(u.get() as usize),
            _ => None,
        };
        class_obj
            .and_then(P::as_dictionary)
            .and_then(|c| c.get("$classname"))
            .and_then(P::as_string)
            .unwrap_or("")
            .to_string()
    }

    /// The list the value under `key` decodes to; empty when the key is
    /// missing or holds anything but a list.
    fn list_of(&mut self, dict: &plist::Dictionary, key: &str, depth: usize) -> Result<Vec<Decoded>, String> {
        match dict.get(key).map(|v| self.value(v, depth + 1)).transpose()? {
            Some(Decoded::List(items)) => Ok(items),
            _ => Ok(Vec::new()),
        }
    }

    fn instance(&mut self, dict: &plist::Dictionary, depth: usize) -> Result<Decoded, String> {
        const COLLECTION_CLASSES: [&str; 6] =
            ["NSArray", "NSMutableArray", "NSSet", "NSMutableSet", "NSOrderedSet", "NSMutableOrderedSet"];
        let class = self.class_name(dict);
        if COLLECTION_CLASSES.contains(&class.as_str()) {
            return Ok(Decoded::List(self.list_of(dict, "NS.objects", depth)?));
        }
        match class.as_str() {
            "NSDictionary" | "NSMutableDictionary" => self.dictionary_instance(dict, depth),
            "NSString" | "NSMutableString" => self.string_instance(dict, depth),
            "NSData" | "NSMutableData" => match dict.get("NS.data").map(|d| self.value(d, depth + 1)).transpose()? {
                Some(Decoded::Data(d)) => Ok(Decoded::Data(d)),
                _ => Ok(Decoded::Data(Vec::new())),
            },
            _ => {
                let mut fields = Vec::with_capacity(dict.len());
                for (k, v) in dict {
                    if k == "$class" {
                        continue;
                    }
                    fields.push((k.clone(), self.value(v, depth + 1)?));
                }
                Ok(Decoded::Object { class, fields })
            }
        }
    }

    /// Keys decode before values, so the key list is walked first.
    fn dictionary_instance(&mut self, dict: &plist::Dictionary, depth: usize) -> Result<Decoded, String> {
        let keys = self.list_of(dict, "NS.keys", depth)?;
        let values = self.list_of(dict, "NS.objects", depth)?;
        Ok(Decoded::Dict(keys.into_iter().zip(values).collect()))
    }

    /// `NS.string` when present, else the lossy UTF-8 of `NS.bytes`, else empty.
    fn string_instance(&mut self, dict: &plist::Dictionary, depth: usize) -> Result<Decoded, String> {
        if let Some(s) = dict.get("NS.string") {
            return match self.value(s, depth + 1)? {
                Decoded::Str(s) => Ok(Decoded::Str(s)),
                _ => Ok(Decoded::Str(String::new())),
            };
        }
        match dict.get("NS.bytes") {
            Some(P::Data(b)) => Ok(Decoded::Str(String::from_utf8_lossy(b).into_owned())),
            _ => Ok(Decoded::Str(String::new())),
        }
    }
}

/// Writing small keyed archives (the question archive and test fixtures).
pub mod write {
    use plist::{Dictionary, Uid, Value as P};

    pub fn uid(i: u64) -> P {
        P::Uid(Uid::new(i))
    }

    /// `{$classname, $classes}` for a class and its ancestors.
    pub fn class(chain: &[&str]) -> P {
        let mut d = Dictionary::new();
        d.insert("$classname".into(), P::String(chain[0].into()));
        d.insert("$classes".into(), P::Array(chain.iter().map(|c| P::String((*c).into())).collect()));
        P::Dictionary(d)
    }

    /// A dictionary from pairs, in order.
    pub fn dict(pairs: Vec<(&str, P)>) -> P {
        let mut d = Dictionary::new();
        for (k, v) in pairs {
            d.insert(k.into(), v);
        }
        P::Dictionary(d)
    }

    /// The archive bytes for `$objects` with the root at UID 1.
    pub fn archive(objects: Vec<P>) -> Vec<u8> {
        let top = dict(vec![
            ("$version", P::Integer(100_000u64.into())),
            ("$archiver", P::String("NSKeyedArchiver".into())),
            ("$top", dict(vec![("root", uid(1))])),
            ("$objects", P::Array(objects)),
        ]);
        let mut out = Vec::new();
        top.to_writer_binary(&mut out).expect("writing a plist to memory");
        out
    }

    /// A builder that appends objects and hands back their UIDs.
    #[derive(Default)]
    pub struct Builder {
        pub objects: Vec<P>,
    }

    impl Builder {
        pub fn new() -> Self {
            Builder { objects: vec![P::String("$null".into())] }
        }
        /// Reserve a slot (to be filled with `set`), for the root at UID 1.
        pub fn reserve(&mut self) -> u64 {
            self.objects.push(P::String("$null".into()));
            (self.objects.len() - 1) as u64
        }
        pub fn set(&mut self, at: u64, v: P) {
            self.objects[at as usize] = v;
        }
        pub fn add(&mut self, v: P) -> P {
            self.objects.push(v);
            uid((self.objects.len() - 1) as u64)
        }
        pub fn add_class(&mut self, chain: &[&str]) -> P {
            self.add(class(chain))
        }
        /// An instance of `chain[0]` with these fields.
        pub fn instance(&mut self, chain: &[&str], fields: Vec<(&str, P)>) -> P {
            let at = self.reserve();
            let c = self.add_class(chain);
            let mut pairs = fields;
            pairs.push(("$class", c));
            self.set(at, dict(pairs));
            uid(at)
        }
        pub fn string(&mut self, s: &str) -> P {
            self.add(P::String(s.into()))
        }
        pub fn array(&mut self, items: Vec<P>) -> P {
            self.instance(&["NSArray", "NSObject"], vec![("NS.objects", P::Array(items))])
        }
        pub fn dictionary(&mut self, keys: Vec<P>, values: Vec<P>) -> P {
            self.instance(
                &["NSDictionary", "NSObject"],
                vec![("NS.keys", P::Array(keys)), ("NS.objects", P::Array(values))],
            )
        }
        pub fn finish(self) -> Vec<u8> {
            archive(self.objects)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::write::*;
    use super::*;
    use plist::Value as P;

    #[test]
    fn accessibility_t10_dictionary_with_integer_keys() {
        let mut b = Builder::new();
        let root = b.reserve();
        let k3 = P::Integer(3u64.into());
        let k21 = P::Integer(21u64.into());
        let s = b.string("설정");
        let rect = b.string("{{0, 0}, {430, 932}}");
        let val =
            b.instance(&["NSValue", "NSObject"], vec![("NS.rectval", rect), ("NS.special", P::Integer(4u64.into()))]);
        let c = b.add_class(&["NSDictionary", "NSObject"]);
        b.set(
            root,
            dict(vec![("NS.keys", P::Array(vec![k3, k21])), ("NS.objects", P::Array(vec![s, val])), ("$class", c)]),
        );
        let d = decode(&b.finish()).unwrap();
        let Decoded::Dict(pairs) = d else { panic!("not a dict") };
        assert_eq!(pairs[0], (Decoded::Int(3), Decoded::Str("설정".into())));
        assert_eq!(pairs[1].0, Decoded::Int(21));
        assert_eq!(pairs[1].1.class(), Some("NSValue"));
        assert_eq!(pairs[1].1.field("NS.rectval"), Some(&Decoded::Str("{{0, 0}, {430, 932}}".into())));
    }

    #[test]
    fn accessibility_t10_self_reference_and_null() {
        let mut b = Builder::new();
        let root = b.reserve();
        let c = b.add_class(&["Thing", "NSObject"]);
        b.set(root, dict(vec![("me", uid(1)), ("nothing", uid(0)), ("$class", c)]));
        let d = decode(&b.finish()).unwrap();
        assert_eq!(d.class(), Some("Thing"));
        assert_eq!(d.field("me"), Some(&Decoded::Null));
        assert_eq!(d.field("nothing"), Some(&Decoded::Null));
    }

    #[test]
    fn accessibility_t10_mutual_siblings_hit_the_budget() {
        const BUDGET: usize = 50_000;
        // A tab bar whose buttons each list every other button as a sibling.
        // UIDs 1..=n are the buttons, n + 1 is their class. The number of
        // distinct paths from the root grows factorially with n.
        let tab_bar = |n: u64| {
            let mut objects = vec![P::String("$null".into())];
            objects.extend((1..=n).map(|i| {
                let mut button: plist::Dictionary =
                    (1..=n).filter(|j| *j != i).map(|j| (format!("sibling{j}"), uid(j))).collect();
                button.insert("$class".into(), uid(n + 1));
                P::Dictionary(button)
            }));
            objects.push(class(&["TabButton", "NSObject"]));
            archive(objects)
        };

        // A small group fits the same budget, and each button is cut off
        // where the path comes back to the root.
        let small = decode_with_budget(&tab_bar(4), BUDGET).unwrap();
        assert_eq!(small.class(), Some("TabButton"));
        let neighbour = small.field("sibling2").expect("sibling2 is expanded");
        assert_eq!(neighbour.field("sibling1"), Some(&Decoded::Null));

        let bytes = tab_bar(10);
        let started = std::time::Instant::now();
        let err = decode_with_budget(&bytes, BUDGET).unwrap_err();
        assert!(err.contains("too many objects"), "{err}");
        assert!(started.elapsed() < std::time::Duration::from_secs(5));
    }

    #[test]
    fn accessibility_t10_hello_is_not_an_archive() {
        assert!(decode(b"hello").unwrap_err().starts_with("not a plist: "));
    }

    #[test]
    fn missing_parts_name_the_problem() {
        let mut out = Vec::new();
        P::Array(vec![]).to_writer_binary(&mut out).unwrap();
        assert_eq!(decode(&out).unwrap_err(), "archive is not a dictionary");
        let mut out = Vec::new();
        dict(vec![("$top", dict(vec![("root", uid(1))]))]).to_writer_binary(&mut out).unwrap();
        assert_eq!(decode(&out).unwrap_err(), "archive has no $objects");
        let mut out = Vec::new();
        dict(vec![("$objects", P::Array(vec![]))]).to_writer_binary(&mut out).unwrap();
        assert_eq!(decode(&out).unwrap_err(), "archive has no $top root");
        let bytes =
            archive(vec![P::String("$null".into()), dict(vec![("x", uid(9)), ("$class", uid(2))]), class(&["A"])]);
        assert_eq!(decode(&bytes).unwrap_err(), "archive points at missing object 9");
    }

    #[test]
    fn layers_unwrap_and_stop_at_four() {
        let inner = archive(vec![P::String("$null".into()), P::String("deep".into())]);
        let wrap = |bytes: Vec<u8>| {
            let mut b = Builder::new();
            let root = b.reserve();
            let c = b.add_class(&["NSMutableData", "NSData", "NSObject"]);
            b.set(root, dict(vec![("NS.data", P::Data(bytes)), ("$class", c)]));
            b.finish()
        };
        let two = wrap(inner.clone());
        assert_eq!(decode_layers(&two).unwrap(), Decoded::Str("deep".into()));
        let four = wrap(wrap(wrap(inner.clone())));
        assert_eq!(decode_layers(&four).unwrap(), Decoded::Str("deep".into()));
        let five = wrap(four);
        assert_eq!(decode_layers(&five).unwrap_err(), "too many nested archive layers");
    }

    #[test]
    fn strings_data_and_json_form() {
        let mut b = Builder::new();
        let root = b.reserve();
        let s = b.instance(&["NSMutableString", "NSString", "NSObject"], vec![("NS.string", P::String("hi".into()))]);
        let bytes = b.instance(&["NSString", "NSObject"], vec![("NS.bytes", P::Data(b"yo".to_vec()))]);
        let data = b.instance(&["NSData", "NSObject"], vec![("NS.data", P::Data(vec![1, 2, 3]))]);
        let text = b.string("plain");
        let attr = b.instance(&["NSAttributedString", "NSObject"], vec![("NSString", text)]);
        let c = b.add_class(&["NSArray", "NSObject"]);
        b.set(
            root,
            dict(vec![
                ("NS.objects", P::Array(vec![s, bytes, data, attr, P::Real(f64::NAN), P::Boolean(true)])),
                ("$class", c),
            ]),
        );
        let d = decode(&b.finish()).unwrap();
        let Decoded::List(items) = &d else { panic!() };
        assert_eq!(items[3].text(), Some("plain"));
        assert_eq!(
            d.to_json(),
            json!(["hi", "yo", {"$data": 3}, {"$class": "NSAttributedString", "NSString": "plain"}, null, true])
        );
    }
}
