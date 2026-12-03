//! One kept log line: how a raw log from the phone becomes an entry, how
//! much room it takes in the ring, and how it prints in a reply or a file.

use serde_json::{Map, Value, json};

use crate::model::link::{LogItem, RawLog};

/// Replies show at most this many characters of a message.
pub const REPLY_CHARS: usize = 500;

/// Severity, in the order filters use (not the device's numeric codes).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Level {
    Debug,
    Info,
    Notice,
    Error,
    Fault,
}

impl Level {
    /// Case-insensitive; Apple's `default` is `notice`.
    pub fn parse(s: &str) -> Option<Level> {
        match s.trim().to_ascii_lowercase().as_str() {
            "debug" => Some(Level::Debug),
            "info" => Some(Level::Info),
            "notice" | "default" => Some(Level::Notice),
            "error" => Some(Level::Error),
            "fault" => Some(Level::Fault),
            _ => None,
        }
    }

    /// The lowercase name used in replies and files.
    pub fn name(self) -> &'static str {
        // Indexed by declaration order, which is also the filter order.
        const NAMES: [&str; 5] = ["debug", "info", "notice", "error", "fault"];
        NAMES[self as usize]
    }
}

/// An entry as the buffer and the file hold it.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub seq: u64,
    pub time: String,
    pub pid: u32,
    pub process: String,
    pub sender: String,
    pub level: String,
    pub label: Option<(String, String)>,
    pub message: String,
}

/// The text after the last `/` (trailing slashes ignored).
pub fn last_component(path: &str) -> &str {
    let trimmed = path.trim_end_matches('/');
    trimmed.rsplit('/').next().unwrap_or(trimmed)
}

/// `YYYY-MM-DDTHH:MM:SS.ffffffZ`. The sub-second field is read as
/// microseconds (what idevice 0.1.68 really delivers), clamped.
pub fn format_time(unix_secs: i64, sub: u32) -> String {
    let micros = sub.min(999_999);
    let d = crate::clock::date_from_days(unix_secs.div_euclid(86_400));
    let s = unix_secs.rem_euclid(86_400);
    format!("{:04}-{:02}-{:02}T{:02}:{:02}:{:02}.{micros:06}Z", d.year, d.month, d.day, s / 3600, s / 60 % 60, s % 60)
}

impl Entry {
    pub fn from_raw(raw: &RawLog, seq: u64) -> Entry {
        let level = match Level::parse(&raw.level) {
            Some(l) => l.name().to_string(),
            None => raw.level.to_ascii_lowercase(),
        };
        Entry {
            seq,
            time: format_time(raw.unix_secs, raw.sub),
            pid: raw.pid,
            process: last_component(&raw.filename).to_string(),
            sender: last_component(&raw.image_name).to_string(),
            level,
            label: raw.label.clone(),
            message: raw.message.clone(),
        }
    }

    /// Room the entry takes in the ring's byte budget. Always above its JSON size.
    pub fn weight(&self) -> u64 {
        const OVERHEAD: usize = std::mem::size_of::<Entry>() + 96;
        let label = self.label.as_ref().map_or(0, |(s, c)| s.len() + c.len());
        (OVERHEAD + self.time.len() + self.process.len() + self.sender.len() + label + self.message.len()) as u64
    }

    /// The entry as JSON. `cut` = reply form (message cut to 500 characters).
    pub fn to_json(&self, cut: bool) -> Value {
        let mut m = Map::new();
        m.insert("seq".into(), json!(self.seq));
        m.insert("time".into(), json!(self.time));
        m.insert("pid".into(), json!(self.pid));
        m.insert("process".into(), json!(self.process));
        m.insert("sender".into(), json!(self.sender));
        m.insert("level".into(), json!(self.level));
        if let Some((subsystem, category)) = &self.label {
            m.insert("subsystem".into(), json!(subsystem));
            m.insert("category".into(), json!(category));
        }
        match cut.then(|| cut_chars(&self.message, REPLY_CHARS)).flatten() {
            Some(short) => {
                m.insert("message".into(), json!(short));
                m.insert("message_cut".into(), json!(true));
            }
            None => {
                m.insert("message".into(), json!(self.message));
            }
        }
        Value::Object(m)
    }
}

/// The first `n` characters when the text is longer, else `None`.
pub fn cut_chars(text: &str, n: usize) -> Option<&str> {
    text.char_indices().nth(n).map(|(i, _)| &text[..i])
}

/// How an error from the relay stream is taken: an entry the library could
/// not parse is skipped (`Unparsed`); one that lost its place in the stream
/// (`leading byte`) and any other error end the stream. For the phone side.
pub fn classify_stream_error(unexpected_response: bool, text: &str) -> LogItem {
    if unexpected_response && !text.contains("leading byte") {
        LogItem::Unparsed
    } else {
        LogItem::End(text.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn raw(file: &str, level: &str, msg: &str) -> RawLog {
        RawLog {
            unix_secs: 1_763_514_123,
            sub: 4005,
            pid: 1,
            filename: file.into(),
            image_name: file.into(),
            level: level.into(),
            label: None,
            message: msg.into(),
        }
    }

    #[test]
    fn syslog_t1_entry_shape() {
        let midnight = crate::clock::days_from_date(crate::clock::Date { year: 2028, month: 3, day: 1 }) * 86_400;
        let labeled = RawLog {
            unix_secs: midnight - 1,
            sub: 42,
            pid: 9001,
            filename: "/test/Notes.app/Notes".into(),
            image_name: "/usr/lib/libsqlite3.dylib".into(),
            level: "Error".into(),
            label: Some(("com.apple.notes".into(), "storage".into())),
            message: "save failed\n\"draft\" kept at C:\\temp".into(),
        };
        let wire = serde_json::to_string(&Entry::from_raw(&labeled, 41).to_json(true)).unwrap();
        assert_eq!(
            wire,
            r#"{"seq":41,"time":"2028-02-29T23:59:59.000042Z","pid":9001,"process":"Notes","sender":"libsqlite3.dylib","level":"error","subsystem":"com.apple.notes","category":"storage","message":"save failed\n\"draft\" kept at C:\\temp"}"#
        );
        let unlabeled = RawLog {
            unix_secs: midnight,
            sub: u32::MAX,
            pid: 27,
            filename: "/usr/libexec/locationd".into(),
            image_name: "/System/Library/CoreRoutine".into(),
            level: "Notice".into(),
            label: None,
            message: "new day".into(),
        };
        assert_eq!(
            Entry::from_raw(&unlabeled, 42).to_json(true),
            json!({
                "seq": 42, "time": "2028-03-01T00:00:00.999999Z", "pid": 27, "process": "locationd",
                "sender": "CoreRoutine", "level": "notice", "message": "new day"
            })
        );
        let alias = RawLog { level: "Default".into(), ..unlabeled };
        assert_eq!(Entry::from_raw(&alias, 43).level, "notice");
    }

    #[test]
    fn syslog_t2_message_cut() {
        let long = "x".repeat(900);
        let e = Entry::from_raw(&raw("/a/b", "info", &long), 1);
        let reply = e.to_json(true);
        assert_eq!(reply["message"].as_str().unwrap().chars().count(), 500);
        assert_eq!(reply["message_cut"], true);
        let file = e.to_json(false);
        assert_eq!(file["message"].as_str().unwrap().len(), 900);
        assert!(file.get("message_cut").is_none());
        let short = Entry::from_raw(&raw("/a/b", "info", "hi"), 1).to_json(true);
        assert!(short.get("message_cut").is_none());
        let hangul = "가".repeat(600);
        let k = Entry::from_raw(&raw("/a/b", "info", &hangul), 1).to_json(true);
        assert_eq!(k["message"].as_str().unwrap().chars().count(), 500);
        assert_eq!(k["message_cut"], true);
        // exactly 500 is not cut
        let five = Entry::from_raw(&raw("/a/b", "info", &"y".repeat(500)), 1).to_json(true);
        assert!(five.get("message_cut").is_none());
    }

    #[test]
    fn syslog_t7_stream_errors() {
        assert_eq!(classify_stream_error(true, "unknown log level byte value 9"), LogItem::Unparsed);
        assert!(matches!(classify_stream_error(true, "expected leading byte 0x02, got 0x41"), LogItem::End(_)));
        assert_eq!(
            classify_stream_error(false, "connection reset by peer"),
            LogItem::End("connection reset by peer".into())
        );
    }

    #[test]
    fn syslog_t8_level_order() {
        let mut levels: Vec<Level> =
            ["Fault", "Debug", "Error", "Notice", "Info"].iter().map(|s| Level::parse(s).unwrap()).collect();
        levels.sort();
        let names: Vec<&str> = levels.iter().map(|l| l.name()).collect();
        assert_eq!(names, ["debug", "info", "notice", "error", "fault"]);
        assert_eq!(Level::parse("DEFAULT"), Some(Level::Notice));
        assert_eq!(Level::parse("loud"), None);
    }

    #[test]
    fn weight_above_json_size() {
        let message = "Lantern Atlas finished preparing the overnight route for 서울 and Zürich. Cached museum notes, ferry times and the café map are ready for offline reading 🧭 while the traveler's preferred language remains 한국어.";
        let mut record = raw("/Applications/LanternAtlas.app/LanternAtlas", "info", message);
        for label in [None, Some(("org.example.lantern-atlas".to_string(), "offline-routes".to_string()))] {
            record.label = label;
            let entry = Entry::from_raw(&record, 8_204);
            let json = serde_json::to_string(&entry.to_json(false)).unwrap();
            assert!(json.contains("Lantern Atlas finished preparing"));
            assert!(entry.weight() > json.len() as u64, "weight {} for JSON size {}", entry.weight(), json.len());
        }
    }
}
