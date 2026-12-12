//! Seeded random inputs for the three parsers that read untrusted text or
//! bytes: the keyed-archive decoder (bytes from the phone), the usbmuxd
//! header, socket-address and row parsers (bytes from usbmuxd), and the
//! selector parser (text agents type). Every case draws from its own
//! `StdRng` seeded by `seed + case`, so a failure names its seed and case
//! index and replays alone.

use std::any::Any;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::Path;
use std::time::Duration;

use plist::{Dictionary, Uid, Value as P};
use rand::rngs::StdRng;
use rand::{Rng, SeedableRng};

use ifa::ax::archive::{DEFAULT_BUDGET, decode_layers_with_budget, decode_with_budget};
use ifa::selector::{Selector, Text};
use ifa::usbmux::{Exchange, LIST_DEVICES, READ_PAIR_RECORD, check_header, decode_sockaddr, parse_row};

/// Generated cases per property loop.
const CASES: u64 = 1500;

fn panic_text(p: &(dyn Any + Send)) -> String {
    p.downcast_ref::<&str>()
        .map(|s| s.to_string())
        .or_else(|| p.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "non-text panic".into())
}

/// Run `CASES` cases of `check`, each with its own rng; any panic inside a
/// case, a failed assertion included, is re-raised naming the seed and case.
fn cases(name: &str, seed: u64, mut check: impl FnMut(&mut StdRng, u64)) {
    for case in 0..CASES {
        let mut rng = StdRng::seed_from_u64(seed.wrapping_add(case));
        if let Err(p) = catch_unwind(AssertUnwindSafe(|| check(&mut rng, case))) {
            panic!("{name}: seed {seed:#x} case {case}: {}", panic_text(p.as_ref()));
        }
    }
}

fn pick<'a, T>(rng: &mut StdRng, items: &'a [T]) -> &'a T {
    &items[rng.gen_range(0..items.len())]
}

fn random_bytes(rng: &mut StdRng, max: usize) -> Vec<u8> {
    let n = rng.gen_range(0..=max);
    (0..n).map(|_| rng.r#gen()).collect()
}

// ---------------------------------------------------------------- archive

const CLASSES: &[&str] = &[
    "NSArray",
    "NSMutableArray",
    "NSSet",
    "NSOrderedSet",
    "NSDictionary",
    "NSMutableDictionary",
    "NSString",
    "NSMutableString",
    "NSData",
    "NSMutableData",
    "NSAttributedString",
    "AXElement",
    "",
];

const FIELDS: &[&str] = &["NS.objects", "NS.keys", "NS.string", "NS.bytes", "NS.data", "NSString", "label", "kids"];

fn uid(i: u64) -> P {
    P::Uid(Uid::new(i))
}

/// A plain plist value, possibly a reference to any object (or one past
/// the end).
fn archive_leaf(rng: &mut StdRng, n: u64) -> P {
    match rng.gen_range(0..10) {
        0..=3 => uid(rng.gen_range(0..n + 2)),
        4 => P::String(pick(rng, &["$null", "hi", "설정", ""]).to_string()),
        5 => P::Integer(rng.r#gen::<i64>().into()),
        6 => P::Integer(rng.r#gen::<u64>().into()),
        7 => P::Real(*pick(rng, &[f64::NAN, f64::INFINITY, -0.0, 1.5])),
        8 => P::Boolean(rng.r#gen()),
        _ => P::Data(random_bytes(rng, 8)),
    }
}

fn archive_list(rng: &mut StdRng, n: u64) -> P {
    let len = rng.gen_range(0..4);
    P::Array((0..len).map(|_| archive_leaf(rng, n)).collect())
}

fn archive_object(rng: &mut StdRng, n: u64, nest: u32) -> P {
    let mut d = Dictionary::new();
    match rng.gen_range(0..10) {
        0 | 1 => {
            let name = pick(rng, CLASSES).to_string();
            d.insert("$classname".into(), P::String(name.clone()));
            d.insert("$classes".into(), P::Array(vec![P::String(name), P::String("NSObject".into())]));
        }
        2..=6 => {
            d.insert("$class".into(), uid(rng.gen_range(0..n + 1)));
            for _ in 0..rng.gen_range(0..4) {
                let key = pick(rng, FIELDS).to_string();
                let value = match rng.gen_range(0..6) {
                    0 | 1 => archive_list(rng, n),
                    2 if nest < 2 => P::Data(random_archive(rng, nest + 1)),
                    _ => archive_leaf(rng, n),
                };
                d.insert(key, value);
            }
        }
        7 => return archive_list(rng, n),
        _ => return archive_leaf(rng, n),
    }
    P::Dictionary(d)
}

/// Archive-shaped bytes: a `$objects` table of instances, classes, lists
/// and leaves that point at each other, sometimes with a part missing.
fn random_archive(rng: &mut StdRng, nest: u32) -> Vec<u8> {
    let n = rng.gen_range(1..10u64);
    let mut objects = vec![P::String("$null".into())];
    objects.extend((1..n).map(|_| archive_object(rng, n, nest)));
    let mut top = Dictionary::new();
    if rng.gen_bool(0.95) {
        let mut t = Dictionary::new();
        t.insert(pick(rng, &["root", "other"]).to_string(), archive_leaf(rng, n));
        top.insert("$top".into(), P::Dictionary(t));
    }
    if rng.gen_bool(0.95) {
        top.insert("$objects".into(), P::Array(objects));
    }
    top.insert("$archiver".into(), P::String("NSKeyedArchiver".into()));
    let mut out = Vec::new();
    P::Dictionary(top).to_writer_binary(&mut out).expect("writing a plist to memory");
    out
}

fn mutate(rng: &mut StdRng, mut bytes: Vec<u8>) -> Vec<u8> {
    for _ in 0..rng.gen_range(1..=6) {
        let len = bytes.len();
        match rng.gen_range(0..5) {
            0 if len > 0 => bytes[rng.gen_range(0..len)] ^= 1 << rng.gen_range(0..8),
            1 if len > 0 => bytes[rng.gen_range(0..len)] = rng.r#gen(),
            2 => bytes.truncate(rng.gen_range(0..=len)),
            3 => bytes.insert(rng.gen_range(0..=len), rng.r#gen()),
            4 if len > 0 => {
                bytes.remove(rng.gen_range(0..len));
            }
            _ => {}
        }
    }
    bytes
}

fn fixture(name: &str) -> Vec<u8> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR")).join("spec/acceptance-data").join(name);
    std::fs::read(&path).unwrap_or_else(|e| panic!("reading {}: {e}", path.display()))
}

type Decode = fn(&[u8], usize) -> Result<ifa::ax::archive::Decoded, String>;

#[test]
fn archive_decoders_never_panic_and_a_low_limit_ok_holds_at_the_default() {
    const SEED: u64 = 0x1FA0_A5C1;
    let fixtures = [fixture("calculator-initial.bin"), fixture("calculator-additional.bin")];
    let decoders: [(&str, Decode); 2] =
        [("decode_with_budget", decode_with_budget), ("decode_layers_with_budget", decode_layers_with_budget)];
    let mut ok_pairs = [0u32; 2];
    cases("archive", SEED, |rng, _| {
        let bytes = match rng.gen_range(0..3) {
            0 => {
                let mut b = if rng.gen_bool(0.5) { b"bplist00".to_vec() } else { Vec::new() };
                b.extend(random_bytes(rng, 64));
                b
            }
            1 => random_archive(rng, 0),
            _ => {
                let base = pick(rng, &fixtures).clone();
                mutate(rng, base)
            }
        };
        let limit = rng.gen_range(1..=1000);
        for (i, (name, decode)) in decoders.iter().enumerate() {
            let low = decode(&bytes, limit);
            let full = decode(&bytes, DEFAULT_BUDGET);
            if let Ok(v) = low {
                let full = full.unwrap_or_else(|e| panic!("{name}: Ok at limit {limit} but Err at the default: {e}"));
                assert_eq!(format!("{v:?}"), format!("{full:?}"), "{name}: limit {limit} and the default differ");
                ok_pairs[i] += 1;
            }
        }
    });
    for (i, (name, _)) in decoders.iter().enumerate() {
        assert!(ok_pairs[i] > 0, "archive: seed {SEED:#x}: {name} never decoded Ok at a low limit");
    }
}

/// A plain list (no `$class`) reached through a UID that lists itself twice,
/// and a chain of lists that each list the next one twice: both once
/// unfolded into 2^100 paths. The first is now a cycle cut to null, the
/// second runs into the object limit.
#[test]
fn archive_shared_plain_lists_stay_bounded() {
    let self_list = ifa::ax::archive::write::archive(vec![P::String("$null".into()), P::Array(vec![uid(1), uid(1)])]);
    for decode in [decode_with_budget, decode_layers_with_budget] {
        let d = decode(&self_list, DEFAULT_BUDGET).expect("a self-listing list decodes");
        assert_eq!(format!("{d:?}"), "List([Null, Null])");
    }
    let mut chain = vec![P::String("$null".into())];
    chain.extend((1..120).map(|i| P::Array(vec![uid(i + 1), uid(i + 1)])));
    chain.push(P::String("leaf".into()));
    let chain = ifa::ax::archive::write::archive(chain);
    let err = decode_with_budget(&chain, 50_000).expect_err("a doubling chain of lists");
    assert!(err.contains("too many objects"), "{err}");
}

#[test]
fn archive_fixtures_exceed_a_limit_of_one() {
    for name in ["calculator-initial.bin", "calculator-additional.bin"] {
        let bytes = fixture(name);
        assert!(decode_layers_with_budget(&bytes, DEFAULT_BUDGET).is_ok(), "{name} decodes at the default");
        let err = decode_layers_with_budget(&bytes, 1).expect_err(name);
        assert!(err.contains("too many objects"), "{name}: {err}");
    }
}

// ----------------------------------------------------------------- usbmux

fn header(rng: &mut StdRng, ex: &Exchange) -> [u8; 16] {
    let valid = rng.gen_bool(0.6);
    let len = if valid && ex.max_len >= 16 && rng.gen_bool(0.8) {
        rng.gen_range(16..=ex.max_len)
    } else {
        let any = rng.r#gen();
        *pick(rng, &[0, 15, 16, 17, ex.max_len, ex.max_len.wrapping_add(1), u32::MAX, any])
    };
    let mut word = |good: u32| if valid && rng.gen_bool(0.9) { good } else { rng.r#gen() };
    let words = [len, word(1), word(8), word(ex.tag)];
    let mut h = [0u8; 16];
    for (i, w) in words.iter().enumerate() {
        h[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
    }
    h
}

#[test]
fn usbmux_header_lengths_stay_within_max_len() {
    const SEED: u64 = 0x1FA0_0001;
    let mut ok = [0u32; 3];
    cases("check_header", SEED, |rng, case| {
        let kind = (case % 3) as usize;
        let ex = match kind {
            0 => LIST_DEVICES,
            1 => READ_PAIR_RECORD,
            _ => Exchange {
                name: "Random",
                tag: rng.r#gen(),
                max_len: if rng.gen_bool(0.4) { rng.gen_range(0..64) } else { rng.r#gen() },
                limit: Duration::from_millis(rng.gen_range(0..10_000)),
            },
        };
        let h = header(rng, &ex);
        if let Ok(n) = check_header(&h, &ex) {
            let total = n.checked_add(16).expect("16 + n overflows");
            assert!(total as u64 <= u64::from(ex.max_len), "Ok({n}) past max_len {} for {h:?}", ex.max_len);
            ok[kind] += 1;
        }
    });
    for (kind, name) in ["LIST_DEVICES", "READ_PAIR_RECORD", "random"].iter().enumerate() {
        assert!(ok[kind] > 0, "check_header: seed {SEED:#x}: never Ok for {name}");
    }
}

/// Bytes shaped like a socket address: a family in either layout, then
/// random bytes of a length around the IPv4 and IPv6 sizes.
fn sockaddr(rng: &mut StdRng) -> Vec<u8> {
    let any = rng.gen_range(0..40);
    let len = *pick(rng, &[0, 1, 2, 8, 15, 16, 17, 27, 28, 29, any]);
    let mut b: Vec<u8> = (0..len).map(|_| rng.r#gen()).collect();
    if len >= 2 && rng.gen_bool(0.8) {
        let any = rng.r#gen();
        let family = *pick(rng, &[2u8, 10, 23, 30, any]);
        if rng.gen_bool(0.5) {
            b[0] = *pick(rng, &[16, 28]);
            b[1] = family;
        } else {
            b[0] = family;
            b[1] = 0;
        }
        if len >= 10 && rng.gen_bool(0.5) {
            b[8] = 0xfe;
            b[9] = 0x80;
        }
    }
    b
}

#[test]
fn usbmux_sockaddr_never_panics() {
    cases("decode_sockaddr", 0x1FA0_0002, |rng, _| {
        let b = if rng.gen_bool(0.2) { random_bytes(rng, 40) } else { sockaddr(rng) };
        let any = rng.r#gen();
        let index = *pick(rng, &[0, 1, u32::MAX, any]);
        let _ = decode_sockaddr(&b, index);
    });
}

fn random_plist(rng: &mut StdRng, depth: u32) -> P {
    match rng.gen_range(0..if depth < 3 { 9 } else { 7 }) {
        0 => P::String(pick(rng, &["", "USB", "Network", "PHONE", "한"]).to_string()),
        1 => P::Integer(rng.r#gen::<i64>().into()),
        2 => P::Integer(rng.r#gen::<u64>().into()),
        3 => P::Real(*pick(rng, &[f64::NAN, -1.0, 1e300])),
        4 => P::Boolean(rng.r#gen()),
        5 => P::Data(random_bytes(rng, 32)),
        6 => P::Uid(Uid::new(rng.r#gen())),
        7 => P::Array((0..rng.gen_range(0..4)).map(|_| random_plist(rng, depth + 1)).collect()),
        _ => {
            let keys = ["DeviceID", "Properties", "SerialNumber", "ConnectionType", "NetworkAddress", "x"];
            let mut d = Dictionary::new();
            for _ in 0..rng.gen_range(0..4) {
                d.insert(pick(rng, &keys).to_string(), random_plist(rng, depth + 1));
            }
            P::Dictionary(d)
        }
    }
}

/// A ListDevices row, mostly well formed, often a Network connection.
fn device_row(rng: &mut StdRng) -> P {
    let mut props = Dictionary::new();
    if rng.gen_bool(0.9) {
        props.insert("SerialNumber".into(), P::String(pick(rng, &["", "00008110-000A", "phone"]).to_string()));
    }
    if rng.gen_bool(0.9) {
        props
            .insert("ConnectionType".into(), P::String(pick(rng, &["Network", "Network", "USB", "Other"]).to_string()));
    }
    if rng.gen_bool(0.9) {
        let addr = if rng.gen_bool(0.1) { random_plist(rng, 3) } else { P::Data(sockaddr(rng)) };
        props.insert("NetworkAddress".into(), addr);
    }
    if rng.gen_bool(0.5) {
        props.insert("InterfaceIndex".into(), P::Integer(rng.r#gen::<u64>().into()));
    }
    let mut d = Dictionary::new();
    if rng.gen_bool(0.9) {
        let id = if rng.gen_bool(0.9) { P::Integer(rng.r#gen::<u64>().into()) } else { random_plist(rng, 3) };
        d.insert("DeviceID".into(), id);
    }
    d.insert("Properties".into(), P::Dictionary(props));
    P::Dictionary(d)
}

#[test]
fn usbmux_rows_never_panic() {
    let mut network_ok = 0;
    cases("parse_row", 0x1FA0_0003, |rng, _| {
        let item = if rng.gen_bool(0.3) { random_plist(rng, 0) } else { device_row(rng) };
        if let Ok(row) = parse_row(&item)
            && row.address.is_some()
        {
            network_ok += 1;
        }
    });
    assert!(network_ok > 0, "parse_row: seed {:#x}: no Network row ever parsed", 0x1FA0_0003);
}

// --------------------------------------------------------------- selector

const SELECTOR_TOKENS: &[&str] = &[
    "label",
    "value",
    "role",
    "id",
    "within",
    "index",
    "=",
    "~=",
    "~",
    "/",
    "\\",
    "\\/",
    "\"",
    "'",
    " ",
    "\t",
    "a",
    "Z",
    "0",
    "42",
    "é",
    "한",
    "*",
    "(",
    "[",
    ".",
    "+",
    "?",
    "within=\"",
    "index=",
    "label/",
    "\\\"",
];

#[test]
fn selector_parse_never_panics() {
    cases("selector parse", 0x1FA0_5E1E, |rng, _| {
        let s: String = (0..rng.gen_range(0..14))
            .map(|_| {
                if rng.gen_bool(0.15) {
                    char::from_u32(rng.gen_range(0..0x3_0000)).unwrap_or('x').to_string()
                } else {
                    pick(rng, SELECTOR_TOKENS).to_string()
                }
            })
            .collect();
        if let Ok(sel) = Selector::parse(&s) {
            let _ = Selector::parse(&sel.describe());
        }
    });
}

fn plain_text(rng: &mut StdRng) -> String {
    const CHARS: &[u8] = b"abcXYZ019 ";
    (0..rng.gen_range(0..8)).map(|_| *pick(rng, CHARS) as char).collect()
}

fn subset_text(rng: &mut StdRng) -> Text {
    match rng.gen_range(0..3) {
        0 => Text::Exact(plain_text(rng)),
        1 => Text::Contains(plain_text(rng)),
        _ => loop {
            const CHARS: &[u8] = b"aZ9.*+?";
            let p: String = (0..rng.gen_range(0..6)).map(|_| *pick(rng, CHARS) as char).collect();
            if let Ok(r) = regex::Regex::new(&p) {
                break Text::Pattern(r);
            }
        },
    }
}

/// A selector inside the subset `describe()` writes in parse grammar: at
/// least one term, plain text values, simple regexes, a lowercase role and
/// `within` at most one level deep.
fn subset_selector(rng: &mut StdRng, nested: bool) -> Selector {
    loop {
        let mut s = Selector::default();
        if rng.gen_bool(0.5) {
            s.label = Some(subset_text(rng));
        }
        if rng.gen_bool(0.4) {
            s.value = Some(subset_text(rng));
        }
        if rng.gen_bool(0.4) {
            s.role = Some((0..rng.gen_range(1..8)).map(|_| rng.gen_range(b'a'..=b'z') as char).collect());
        }
        if rng.gen_bool(0.4) {
            s.id = Some(subset_text(rng));
        }
        if !nested && rng.gen_bool(0.3) {
            s.within = Some(Box::new(subset_selector(rng, true)));
        }
        if rng.gen_bool(0.3) {
            s.index = Some(if rng.gen_bool(0.5) { rng.gen_range(0..10) } else { rng.r#gen::<u32>() as usize });
        }
        if s != Selector::default() {
            return s;
        }
    }
}

#[test]
fn selector_describe_parses_back_on_the_subset() {
    cases("selector round trip", 0x1FA0_5E1F, |rng, _| {
        let s = subset_selector(rng, false);
        let text = s.describe();
        match Selector::parse(&text) {
            Ok(back) => assert_eq!(back, s, "{text}"),
            Err(e) => panic!("{text}: {}", e.message),
        }
    });
}
