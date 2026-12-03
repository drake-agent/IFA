//! The attribute question archive (accessibility.md §3).

use plist::Value as P;

use crate::ax::archive::write::{archive, class, dict, uid};

fn int(v: u64) -> P {
    P::Integer(v.into())
}

/// Bytes for the `processDataFromHost:` byte-array argument.
pub fn attribute_request(key: (i64, u64), attribute: u32) -> Vec<u8> {
    let (pid, object_id) = key;
    let request = dict(vec![
        ("requestType", int(2)),
        ("attributeType", int(u64::from(attribute))),
        ("actionType", int(0)),
        ("clientType", int(0)),
        ("translation", uid(2)),
        ("parameters", uid(0)),
        ("$class", uid(5)),
    ]);
    let element = dict(vec![
        ("pid", P::Integer(pid.into())),
        ("objectID", uid(3)),
        ("isApplicationElement", P::Boolean(false)),
        ("didPopuldateAppInfo", P::Boolean(true)),
        ("rawElementData", uid(0)),
        ("bridgeDelegateToken", uid(0)),
        ("$class", uid(4)),
    ]);
    let inner = archive(vec![
        P::String("$null".into()),
        request,
        element,
        int(object_id),
        class(&["AXPTranslationObject", "NSObject"]),
        class(&["AXPTranslatorRequest", "NSObject"]),
    ]);
    archive(vec![
        P::String("$null".into()),
        dict(vec![("NS.data", P::Data(inner)), ("$class", uid(2))]),
        class(&["NSMutableData", "NSData", "NSObject"]),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ax::archive::{Decoded, decode, decode_layers};
    use crate::ax::dump::element_key;

    #[test]
    fn accessibility_t13_question_round_trips() {
        let key = (2383, 13597625945791341321);
        let bytes = attribute_request(key, 21);
        // The outer layer is a data object wrapping the inner archive.
        let Decoded::Data(inner) = decode(&bytes).unwrap() else { panic!("outer is not data") };
        assert!(inner.starts_with(b"bplist00"));
        let req = decode_layers(&bytes).unwrap();
        assert_eq!(req.class(), Some("AXPTranslatorRequest"));
        assert_eq!(req.field("requestType"), Some(&Decoded::Int(2)));
        assert_eq!(req.field("attributeType"), Some(&Decoded::Int(21)));
        assert_eq!(req.field("actionType"), Some(&Decoded::Int(0)));
        assert_eq!(req.field("parameters"), Some(&Decoded::Null));
        let t = req.field("translation").unwrap();
        assert_eq!(element_key(t), Some(key));
        assert_eq!(t.field("didPopuldateAppInfo"), Some(&Decoded::Bool(true)));
        assert_eq!(t.field("isApplicationElement"), Some(&Decoded::Bool(false)));
    }

    #[test]
    fn question_structure_is_exact() {
        let bytes = attribute_request((7, 9), 53);
        let outer = P::from_reader(std::io::Cursor::new(&bytes)).unwrap();
        let d = outer.as_dictionary().unwrap();
        assert_eq!(d.keys().collect::<Vec<_>>(), ["$version", "$archiver", "$top", "$objects"]);
        let objs = d["$objects"].as_array().unwrap();
        assert_eq!(objs.len(), 3);
        assert_eq!(objs[0].as_string(), Some("$null"));
        let inner_bytes = objs[1].as_dictionary().unwrap()["NS.data"].as_data().unwrap();
        let inner = P::from_reader(std::io::Cursor::new(inner_bytes)).unwrap();
        let objs = inner.as_dictionary().unwrap()["$objects"].as_array().unwrap();
        assert_eq!(objs.len(), 6);
        assert_eq!(objs[3].as_unsigned_integer(), Some(9));
        let classes = objs[5].as_dictionary().unwrap()["$classes"].as_array().unwrap();
        assert_eq!(classes.len(), 2);
    }
}
