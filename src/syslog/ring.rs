//! The capture's buffer: a ring bounded by entry count and by bytes, with
//! gap-free seqs and the paging rules of `read` (syslog.md §6–7).

use std::collections::VecDeque;

use regex::Regex;
use serde_json::{Map, Value, json};

use super::entry::Entry;

pub struct Ring {
    held: VecDeque<(Entry, u64)>,
    bytes: u64,
    max_entries: u64,
    max_bytes: u64,
    /// Seq of the newest kept entry; 0 when nothing was kept.
    newest: u64,
}

/// One page of `read`.
#[derive(Debug, Clone, PartialEq)]
pub struct Page {
    pub entries: Vec<Entry>,
    pub cursor: u64,
    pub more: bool,
    pub dropped: u64,
}

impl Ring {
    pub fn new(max_entries: u64, max_bytes: u64) -> Ring {
        Ring { held: VecDeque::new(), bytes: 0, max_entries, max_bytes, newest: 0 }
    }

    /// The seq the next pushed entry gets.
    pub fn next_seq(&self) -> u64 {
        self.newest + 1
    }

    pub fn newest(&self) -> u64 {
        self.newest
    }

    pub fn len(&self) -> usize {
        self.held.len()
    }

    pub fn is_empty(&self) -> bool {
        self.held.is_empty()
    }

    pub fn bytes(&self) -> u64 {
        self.bytes
    }

    /// Seq of the oldest held entry, or newest + 1 when nothing is held.
    fn oldest_held(&self) -> u64 {
        self.held.front().map_or(self.newest + 1, |(e, _)| e.seq)
    }

    pub fn evicted(&self) -> u64 {
        self.oldest_held() - 1
    }

    /// Keep an entry (its seq is set here); evict the oldest until both
    /// limits hold. Returns the seq.
    pub fn push(&mut self, mut entry: Entry) -> u64 {
        self.newest += 1;
        entry.seq = self.newest;
        let w = entry.weight();
        self.held.push_back((entry, w));
        self.bytes += w;
        while self.held.len() as u64 > self.max_entries || self.bytes > self.max_bytes {
            match self.held.pop_front() {
                Some((_, w)) => self.bytes -= w,
                None => break,
            }
        }
        self.newest
    }

    /// Index of the first held entry with seq > after.
    fn start_after(&self, after: u64) -> usize {
        let oldest = self.oldest_held();
        if after < oldest { 0 } else { ((after - oldest + 1) as usize).min(self.held.len()) }
    }

    /// Held entries with seq > `after` matching `grep`, at most `max`, oldest first.
    pub fn read(&self, after: u64, grep: Option<&Regex>, max: usize) -> Page {
        let dropped = self.oldest_held().saturating_sub(after.saturating_add(1));
        let hits = |e: &Entry| grep.is_none_or(|g| g.is_match(&e.message));
        let mut entries = Vec::new();
        let mut it = self.held.iter().skip(self.start_after(after)).map(|(e, _)| e).filter(|e| hits(e));
        for e in it.by_ref() {
            entries.push(e.clone());
            if entries.len() >= max {
                break;
            }
        }
        let more = entries.len() >= max && it.next().is_some();
        let cursor = if more { entries.last().map_or(self.newest, |e| e.seq) } else { self.newest };
        Page { entries, cursor, more, dropped }
    }

    /// For `stop`: how many held entries match, and the latest `max` of them.
    pub fn query(&self, grep: Option<&Regex>, max: usize) -> (u64, Vec<Entry>) {
        let hits: Vec<&Entry> =
            self.held.iter().map(|(e, _)| e).filter(|e| grep.is_none_or(|g| g.is_match(&e.message))).collect();
        let tail = hits[hits.len().saturating_sub(max)..].iter().map(|e| (*e).clone()).collect();
        (hits.len() as u64, tail)
    }

    /// The `buffer` object of a status report.
    pub fn report(&self) -> Value {
        let mut m = Map::new();
        m.insert("entries".into(), json!(self.held.len()));
        m.insert("bytes".into(), json!(self.bytes));
        m.insert("max_entries".into(), json!(self.max_entries));
        m.insert("max_bytes".into(), json!(self.max_bytes));
        m.insert("evicted".into(), json!(self.evicted()));
        if let Some((e, _)) = self.held.front() {
            m.insert("oldest_seq".into(), json!(e.seq));
        }
        if self.newest > 0 {
            m.insert("newest_seq".into(), json!(self.newest));
        }
        Value::Object(m)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn e(msg: &str) -> Entry {
        Entry {
            seq: 0,
            time: "2026-11-19T01:02:03.004005Z".into(),
            pid: 1,
            process: "P".into(),
            sender: "S".into(),
            level: "info".into(),
            label: None,
            message: msg.into(),
        }
    }

    fn ring(cap: u64) -> Ring {
        Ring::new(cap, u64::MAX)
    }

    fn fill(r: &mut Ring, n: u64) {
        for _ in 0..n {
            let s = r.next_seq();
            r.push(e(&format!("m{s}")));
        }
    }

    fn seqs(p: &Page) -> Vec<u64> {
        p.entries.iter().map(|e| e.seq).collect()
    }

    #[test]
    fn syslog_t9_entry_limit() {
        let mut buffer = ring(3);
        let empty = buffer.report();
        assert!(empty.get("oldest_seq").is_none());
        assert!(empty.get("newest_seq").is_none());
        assert_eq!(empty["evicted"], 0);

        // Message, assigned sequence, retained count, oldest sequence, evicted count.
        for (message, sequence, retained, oldest, evicted) in [
            ("m1", 1, 1, 1, 0),
            ("m2", 2, 2, 1, 0),
            ("m3", 3, 3, 1, 0),
            ("m4", 4, 3, 2, 1),
            ("m5", 5, 3, 3, 2),
            ("m6", 6, 3, 4, 3),
        ] {
            assert_eq!(buffer.push(e(message)), sequence);
            let report = buffer.report();
            assert_eq!(report["entries"], json!(retained), "after {message}");
            assert_eq!(report["oldest_seq"], json!(oldest), "after {message}");
            assert_eq!(report["newest_seq"], json!(sequence), "after {message}");
            assert_eq!(report["evicted"], json!(evicted), "after {message}");
            assert_eq!(report["max_entries"], json!(3), "after {message}");
        }

        let retained: Vec<String> = buffer.read(0, None, 50).entries.into_iter().map(|entry| entry.message).collect();
        assert_eq!(retained, ["m4", "m5", "m6"]);
    }

    #[test]
    fn syslog_t10_byte_limit() {
        let w = e("m1").weight();
        let mut r = Ring::new(100, 3 * w);
        fill(&mut r, 5);
        assert_eq!(r.len(), 3);
        assert_eq!(r.bytes(), 3 * w);
        assert_eq!(r.report()["oldest_seq"], 3);
        r.push(e(&"h".repeat(w as usize)));
        assert!(r.bytes() <= 3 * w);
        let b = r.report();
        assert_eq!(
            (b["newest_seq"].clone(), b["oldest_seq"].clone(), b["entries"].clone()),
            (json!(6), json!(5), json!(2))
        );
        assert_eq!(r.bytes(), r.held.iter().map(|(x, _)| x.weight()).sum::<u64>());
    }

    #[test]
    fn syslog_t11_oversized_entry() {
        let w = e("m1").weight();
        let mut r = Ring::new(100, 2 * w);
        r.push(e("m1"));
        r.push(e(&"x".repeat(10_000)));
        let b = r.report();
        assert_eq!((b["entries"].clone(), b["bytes"].clone(), b["evicted"].clone()), (json!(0), json!(0), json!(2)));
        let p = r.read(0, None, 50);
        assert_eq!((p.entries.len(), p.cursor, p.dropped), (0, 2, 2));
        assert_eq!(r.push(e("m3")), 3);
        assert_eq!(seqs(&r.read(2, None, 50)), [3]);
    }

    #[test]
    fn syslog_t12_read_from_zero() {
        let mut r = ring(4);
        fill(&mut r, 6);
        let p = r.read(0, None, 50);
        assert_eq!((seqs(&p), p.cursor, p.more, p.dropped), (vec![3, 4, 5, 6], 6, false, 2));
        let mut r = ring(3);
        fill(&mut r, 3);
        let p = r.read(0, None, 50);
        assert_eq!((seqs(&p), p.cursor, p.dropped), (vec![1, 2, 3], 3, 0));
    }

    #[test]
    fn syslog_t13_read_after() {
        let mut r = ring(4);
        fill(&mut r, 6);
        let p = r.read(4, None, 50);
        assert_eq!((seqs(&p), p.cursor, p.dropped), (vec![5, 6], 6, 0));
        let p = r.read(2, None, 50);
        assert_eq!((seqs(&p), p.dropped), (vec![3, 4, 5, 6], 0));
        let mut r = ring(4);
        fill(&mut r, 10);
        let p = r.read(3, None, 50);
        assert_eq!((seqs(&p), p.dropped, p.cursor), (vec![7, 8, 9, 10], 3, 10));
    }

    #[test]
    fn syslog_t14_after_past_newest() {
        let mut r = ring(10);
        fill(&mut r, 3);
        let p = r.read(3, None, 50);
        assert_eq!((p.entries.len(), p.cursor), (0, 3));
        let p = r.read(5000, None, 50);
        assert_eq!((p.entries.len(), p.cursor, p.dropped), (0, 3, 0));
        let empty = ring(10);
        assert_eq!(empty.read(0, None, 50).cursor, 0);
        let p = empty.read(u64::MAX, None, 50);
        assert_eq!((p.cursor, p.dropped), (0, 0));
    }

    #[test]
    fn syslog_t15_grep_no_match() {
        let mut r = ring(10);
        fill(&mut r, 5);
        let g = Regex::new("hit").unwrap();
        let p = r.read(1, Some(&g), 50);
        assert_eq!((p.entries.len(), p.cursor, p.more), (0, 5, false));
        r.push(e("a hit"));
        assert_eq!(seqs(&r.read(5, Some(&g), 50)), [6]);
    }

    #[test]
    fn syslog_t16_pages() {
        let mut r = ring(10);
        fill(&mut r, 7);
        let p = r.read(0, None, 3);
        assert_eq!((seqs(&p), p.cursor, p.more), (vec![1, 2, 3], 3, true));
        let p = r.read(3, None, 3);
        assert_eq!((seqs(&p), p.cursor, p.more), (vec![4, 5, 6], 6, true));
        let p = r.read(6, None, 3);
        assert_eq!((seqs(&p), p.cursor, p.more), (vec![7], 7, false));
        let p = r.read(4, None, 3);
        assert_eq!((seqs(&p), p.cursor, p.more), (vec![5, 6, 7], 7, false));
    }

    #[test]
    fn syslog_t17_grep_pages() {
        let mut r = ring(20);
        for s in 1..=10 {
            r.push(e(if s % 3 == 0 { "hit" } else { "miss" }));
        }
        let g = Regex::new("hit").unwrap();
        let p = r.read(0, Some(&g), 2);
        assert_eq!((seqs(&p), p.cursor, p.more), (vec![3, 6], 6, true));
        let p = r.read(6, Some(&g), 2);
        assert_eq!((seqs(&p), p.cursor, p.more), (vec![9], 10, false));
    }

    #[test]
    fn syslog_t18_paging_equals_one_read() {
        let mut r = ring(100);
        for s in 1..=60 {
            r.push(e(if s % 4 == 0 { "hit" } else { "miss" }));
        }
        let g = Regex::new("hit").unwrap();
        let all = seqs(&r.read(0, Some(&g), 1000));
        for page in [1, 2, 3, 7, 15] {
            let (mut after, mut got) = (0, Vec::new());
            loop {
                let p = r.read(after, Some(&g), page);
                assert!(p.cursor >= after);
                assert_eq!(p.dropped, 0);
                got.extend(seqs(&p));
                after = p.cursor;
                if !p.more {
                    break;
                }
            }
            assert_eq!(got, all, "page {page}");
            assert_eq!(after, 60);
        }
    }

    #[test]
    fn syslog_t19_paging_with_eviction() {
        let mut r = ring(5);
        let push = |r: &mut Ring| {
            let s = r.next_seq();
            r.push(e(if s.is_multiple_of(2) { "hit" } else { "miss" }));
        };
        for _ in 0..8 {
            push(&mut r);
        }
        let g = Regex::new("hit").unwrap();
        let p = r.read(0, Some(&g), 2);
        assert_eq!((seqs(&p), p.cursor, p.more, p.dropped), (vec![4, 6], 6, true, 3));
        for _ in 0..4 {
            push(&mut r);
        }
        let p = r.read(6, Some(&g), 2);
        assert_eq!((seqs(&p), p.cursor, p.more, p.dropped), (vec![8, 10], 10, true, 1));
        let p = r.read(10, Some(&g), 2);
        assert_eq!((seqs(&p), p.cursor, p.more, p.dropped), (vec![12], 12, false, 0));
    }

    #[test]
    fn syslog_t20_paging_invariants() {
        for (cap, page, burst) in [(6u64, 3usize, 4u64), (5, 1, 2), (10, 4, 9), (3, 2, 5), (50, 7, 1)] {
            let mut r = ring(cap);
            let (mut after, mut returned, mut dropped, mut last) = (0u64, 0u64, 0u64, 0u64);
            for round in 0..40 {
                fill(&mut r, burst);
                if round % 3 == 2 {
                    continue;
                }
                let p = r.read(after, None, page);
                for s in seqs(&p) {
                    assert!(s > last, "{cap},{page},{burst}");
                    last = s;
                }
                returned += p.entries.len() as u64;
                dropped += p.dropped;
                if !p.more {
                    assert_eq!(p.cursor, r.newest());
                }
                after = p.cursor;
            }
            // drain what is left
            loop {
                let p = r.read(after, None, page);
                returned += p.entries.len() as u64;
                dropped += p.dropped;
                after = p.cursor;
                if !p.more {
                    break;
                }
            }
            assert_eq!(returned + dropped, r.newest(), "{cap},{page},{burst}");
        }
    }

    #[test]
    fn query_latest() {
        let mut r = ring(10);
        fill(&mut r, 4);
        let (n, tail) = r.query(None, 2);
        assert_eq!((n, tail.iter().map(|e| e.seq).collect::<Vec<_>>()), (4, vec![3, 4]));
        assert_eq!(r.query(None, 0).1.len(), 0);
    }
}
