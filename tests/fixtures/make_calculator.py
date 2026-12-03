#!/usr/bin/env python3
"""Generate two synthetic Calculator accessibility replies with Python’s plist encoder.

The imagined screen and its object IDs are defined here. Run this file to regenerate
both checked-in archives; the Rust tests need no Python installation.
"""
import plistlib
from pathlib import Path

PID = 611
ROOT_OID = 9000
APP_NAME = "연산 연습"
SCREEN_W, SCREEN_H = 390, 844
LABEL, ROLE, FRAME, TRAITS, HINT, IDENT = 3, 45, 21, 77, 23, 25
ROOT_LIST_A, ROOT_LIST_B = 9, 8
KEYS = ["MC", "MR", "M+", "÷", "7", "8", "9", "×", "4", "5", "6", "−",
        "1", "2", "3", "+", "±", "0", ",", "="]
HINTS = {"MC": "저장 공간 비우기", "±": "부호 바꾸기"}


def build_elements():
    els = [dict(label=APP_NAME, role=1, traits=0, frame=(0, 0, SCREEN_W, SCREEN_H)),
           dict(label="도움말", ident="help", role=2, traits=1,
                frame=(18, 50, 60, 36), attributed=True),
           dict(label="색상", ident="palette", role=2, traits=1,
                frame=(292, 50, 80, 36), attributed=True),
           dict(ident="line.result", role=4, traits=0, frame=(14, 102, 362, 44)),
           dict(ident="line.input:73", role=4, traits=0, frame=(14, 154, 362, 60))]
    for i, key in enumerate(KEYS):
        row, col = divmod(i, 4)
        el = dict(label=key, ident=f"pad.{i}", role=2, traits=32,
                  frame=(18 + 90 * col, 280 + 96 * row, 78, 70))
        if key in HINTS:
            el["hint"] = HINTS[key]
        els.append(el)
    for n, el in enumerate(els):
        el["oid"] = ROOT_OID + n
    assert len(els) == 25 and els[-1]["oid"] == 9024
    return els


class KeyedArchive:
    """Minimal NSKeyedArchiver writer: $null slot, shared class records, UIDs."""

    def __init__(self):
        self.objects = ["$null"]
        self.classes = {}

    def add(self, value):
        self.objects.append(value)
        return plistlib.UID(len(self.objects) - 1)

    def instance(self, name, fields, parents=()):
        uid = self.add(None)  # reserve slot first, like Foundation does
        if name not in self.classes:
            self.classes[name] = self.add(
                {"$classname": name, "$classes": [name, *parents, "NSObject"]})
        self.objects[uid.data] = {**fields, "$class": self.classes[name]}
        return uid

    def array(self, uids):
        return self.instance("NSArray", {"NS.objects": list(uids)})

    def dictionary(self, pairs):
        # Keys are archived objects referenced by UID; never raw dict keys.
        keys = [self.add(k) for k, _ in pairs]
        return self.instance("NSDictionary",
                             {"NS.keys": keys, "NS.objects": [v for _, v in pairs]})

    def rect(self, x, y, w, h):
        return self.instance("NSValue",
                             {"NS.rectval": self.add("{{%d,%d},{%d,%d}}" % (x, y, w, h))})

    def attributed(self, text):
        return self.instance("NSAttributedString", {"NSString": self.add(text)})

    def data(self, blob):
        return self.instance("NSData", {"NS.data": blob})

    def encode(self, root):
        return plistlib.dumps({"$version": 100000, "$archiver": "NSKeyedArchiver",
                               "$top": {"root": root}, "$objects": self.objects},
                              fmt=plistlib.FMT_BINARY, sort_keys=True)


def response(ar, rtype, result, assoc=None):
    fields = {"associatedRequestType": rtype, "resultData": result}
    if assoc is not None:
        fields["associatedTranslationObject"] = assoc
    return ar.instance("AXPTranslatorResponse", fields)


def initial_attrs(ar, el, children, tobj):
    pairs = []
    if "label" in el:
        text = el["label"]
        pairs.append((LABEL, ar.attributed(text) if el.get("attributed") else ar.add(text)))
    pairs += [(ROLE, ar.add(el["role"])), (FRAME, ar.rect(*el["frame"])),
              (TRAITS, ar.add(el["traits"]))]
    if "hint" in el:
        pairs.append((HINT, ar.add(el["hint"])))
    if el["oid"] == ROOT_OID:
        kids = [tobj[c["oid"]] for c in children]
        pairs += [(ROOT_LIST_A, ar.array(kids)), (ROOT_LIST_B, ar.array(kids))]
    return pairs


def build_pass(elements, initial):
    ar = KeyedArchive()
    tobj = {el["oid"]: ar.instance("AXPTranslationObject",
                                   {"pid": PID, "objectID": el["oid"]})
            for el in elements}
    children = elements[1:]
    entries = [response(ar, 4, tobj[ROOT_OID])]
    for el in (elements if initial else children):
        if initial:
            attrs = initial_attrs(ar, el, children, tobj)
        else:
            attrs = [(IDENT, ar.add(el["ident"]))]
        entries.append(response(ar, 5, ar.dictionary(attrs), tobj[el["oid"]]))
    kind = "AXPTreeDumpTypeInitialDump" if initial else "AXPTreeDumpTypeAdditionalData"
    dump = ar.dictionary([("treeDumpType", ar.add(kind)),
                          ("treeDump", ar.array(entries))])
    inner = ar.encode(response(ar, 0, dump))
    outer = KeyedArchive()
    return outer.encode(outer.data(inner))


def check(blob):
    outer = plistlib.loads(blob)
    wrapper = outer["$objects"][outer["$top"]["root"].data]
    inner = plistlib.loads(wrapper["NS.data"])
    assert inner["$archiver"] == "NSKeyedArchiver"
    assert all(isinstance(o, (str, int, dict)) for o in inner["$objects"])


def main():
    out_dir = Path(__file__).resolve().parents[2] / "spec" / "acceptance-data"
    out_dir.mkdir(parents=True, exist_ok=True)
    elements = build_elements()
    for name, initial in (("calculator-initial.bin", True),
                          ("calculator-additional.bin", False)):
        blob = build_pass(elements, initial)
        check(blob)
        (out_dir / name).write_bytes(blob)
        print(f"wrote {out_dir / name} ({len(blob)} bytes)")


if __name__ == "__main__":
    main()
