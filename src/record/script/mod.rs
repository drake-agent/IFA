//! The daemon's one script recording (scripting.md §1.7). `start` takes a
//! first reading; while it runs the daemon reads the phone every [`POLL`]
//! (`poll`), and each settled screen change becomes one step (`infer`).
//! Each recording lives only in its own private draft in the state folder
//! (`<state dir>/record-script/<udid key>.<order>-<32 hex>.draft`, a new
//! file per `start`), rewritten atomically whenever the script it would
//! hold changes. `save` (`record-script stop`) writes the final draft and
//! publishes it once into the scripts folder without replacing anything;
//! drafts a daemon left behind are published by [`recover`] at the next
//! start of that phone's daemon. The `record_script` command
//! (`crate::scripts`) checks the names people give.

pub mod infer;
#[cfg(test)]
mod tests;

use std::collections::BTreeMap;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use crate::codes;
use crate::device::session::Session;
use crate::i18n::t;
use crate::model::link::{AppEntry, DisplayName, Fresh, apps_named};
use crate::model::tree::Screen;
use crate::reply::{Fail, Res};
use crate::selector::clean;
use infer::Step;

/// How often the daemon reads the phone while recording.
pub const POLL: Duration = Duration::from_millis(500);

const DRAFT: &str = "draft";
const CLAIM: &str = "claim";
const HIDDEN: &str = "hidden";

struct Live {
    /// The name given at `start`, if any.
    name: Option<String>,
    /// The scripts folder `stop` publishes into.
    dir: PathBuf,
    /// This recording's own draft file.
    draft: PathBuf,
    /// The draft text last written durably (its name line included).
    written: String,
    /// The phone strings that text holds: what a new watch-list value is
    /// checked against when a write fails.
    strings: Vec<String>,
    /// How much of the watch list that text was hidden against.
    watched: usize,
    started: Instant,
    /// The last settled screen.
    settled: Screen,
    /// The settled screen as it first came up (before any scrolling).
    entered: Screen,
    /// The current screen came up by launching its app fresh: its scroll
    /// position on replay is the app's first one, whatever it was here.
    fresh: bool,
    /// A different screen seen once, waiting for a second look.
    candidate: Option<Screen>,
    /// Every settled screen's title, for the description (`None`: the
    /// phone showed none).
    trail: Vec<Option<String>>,
    seen_apps: Vec<String>,
    /// The watch list: field values seen in any reading (§1.7). A phone
    /// string holding one is never written.
    watch: Vec<String>,
    steps: Vec<Step>,
}

impl Live {
    fn new(name: Option<String>, dir: &Path, draft: PathBuf, first: Screen) -> Live {
        let mut live = Live {
            dir: dir.to_path_buf(),
            name,
            draft,
            written: String::new(),
            strings: Vec::new(),
            watched: 0,
            started: Instant::now(),
            settled: first.clone(),
            entered: first.clone(),
            fresh: false,
            candidate: None,
            trail: vec![infer::screen_title(&first)],
            seen_apps: Vec::new(),
            watch: Vec::new(),
            steps: Vec::new(),
        };
        live.note(&first, true);
        // The app in front at the start is launched fresh on replay.
        if let Some(app) = infer::front(&first).and_then(|a| a.name.as_deref()).map(clean).filter(|n| !n.is_empty()) {
            live.seen_apps.push(app.clone());
            live.fresh = true;
            live.steps.push(Step::Launch { app, restart: true, wait: infer::wait_on(&first) });
        }
        live
    }

    /// Add a reading's field values to the watch list.
    fn note(&mut self, s: &Screen, start: bool) {
        for v in infer::watched_values(s, start) {
            if !self.watch.contains(&v) {
                self.watch.push(v);
            }
        }
    }

    /// Take one reading: the same screen refreshes the settled one; a
    /// different one counts once it is seen twice in a row.
    fn see(&mut self, now: Screen) {
        self.note(&now, false);
        if !infer::changed(&self.settled, &now) {
            self.settled = now;
            self.candidate = None;
            return;
        }
        match &self.candidate {
            Some(c) if !infer::changed(c, &now) => self.settle(now),
            _ => self.candidate = Some(now),
        }
    }

    fn settle(&mut self, now: Screen) {
        let mut step = infer::infer(&self.settled, &now, &self.seen_apps);
        // A target that was not on screen when its screen came up is
        // scrolled to first; so is any target right after a fresh launch.
        if let Step::Tap { target, scroll, .. } = &mut step {
            let target: &infer::Sel = target;
            *scroll = self.fresh || !infer::visible(target, &self.entered);
        }
        let launched_fresh = matches!(step, Step::Launch { restart: true, .. });
        if let Step::Launch { app, .. } = &step
            && !self.seen_apps.contains(app)
        {
            self.seen_apps.push(app.clone());
        }
        infer::push(&mut self.steps, step);
        let name = infer::screen_title(&now);
        if self.trail.last() != Some(&name) {
            self.trail.push(name);
        }
        if !infer::same_view(&self.settled, &now) {
            self.entered = now.clone();
            self.fresh = launched_fresh;
        }
        self.settled = now;
        self.candidate = None;
    }

    /// The script as it stands: every step hidden against the watch list
    /// (§1.7), launches by bundle id where `apps` names one; its counts;
    /// and the phone strings it holds.
    fn render(&self, apps: &[AppEntry]) -> (String, Counts, Vec<String>) {
        let steps: Vec<Step> = self.steps.iter().cloned().map(|s| infer::hide(resolve(s, apps), &self.watch)).collect();
        let mut strings: Vec<String> = steps.iter().flat_map(Step::phone_strings).map(String::from).collect();
        let mut trail = Vec::new();
        for n in &self.trail {
            match n {
                Some(n) if !infer::shows(n, &self.watch) => {
                    trail.push(n.as_str());
                    strings.push(n.clone());
                }
                _ => trail.push(infer::UNTITLED),
            }
        }
        let trail = trail.join(" › ");
        let description = t(&format!("기록한 흐름: {trail}"), &format!("Recorded flow: {trail}"));
        let known = steps.iter().filter(|s| s.known()).count();
        let skipped = steps.iter().filter(|s| s.skipped()).count();
        let counts = Counts { known, unknown: steps.len() - known - skipped, skipped };
        (infer::script(&description, &steps), counts, strings)
    }
}

struct Counts {
    known: usize,
    unknown: usize,
    skipped: usize,
}

/// A saved recording: where, under which name, and its step counts.
pub struct Saved {
    pub path: PathBuf,
    pub name: String,
    pub known: usize,
    pub unknown: usize,
    pub skipped: usize,
}

/// A draft a daemon left behind, as [`recover`] handled it: published at
/// `path`; removed unpublished (`removed`, `path` its draft); or (with
/// `error`) kept at `path` in the draft folder.
#[derive(Debug, Clone, PartialEq)]
pub struct Recovered {
    pub path: PathBuf,
    pub removed: bool,
    pub error: Option<String>,
}

impl Recovered {
    fn published(path: PathBuf) -> Recovered {
        Recovered { path, removed: false, error: None }
    }
    pub fn removed(path: PathBuf) -> Recovered {
        Recovered { path, removed: true, error: None }
    }
    fn kept(path: PathBuf, e: &std::io::Error) -> Recovered {
        Recovered { path, removed: false, error: Some(e.to_string()) }
    }
}

/// The daemon's one script recording, and its phone's draft folder.
pub struct Slot {
    /// The phone's UDID key: the start of each of its draft names.
    key: String,
    drafts: PathBuf,
    live: Option<Live>,
    /// A write that failed and ended the recording, told by the next
    /// `record_script` call.
    failed: Option<Fail>,
    /// Drafts of this daemon's recordings that may show a typed value and
    /// are not yet durably unpublishable; retried every tick and at exit.
    unpublish: Vec<PathBuf>,
    /// Drafts recovered (or left), told by the next `record_script` call.
    recovered: Vec<Recovered>,
}

impl Slot {
    /// The slot of phone `udid`, its drafts in `drafts` (nothing is touched
    /// on disk here).
    pub fn new(udid: &str, drafts: PathBuf) -> Slot {
        Slot {
            key: crate::paths::udid_key(udid),
            drafts,
            live: None,
            failed: None,
            unpublish: Vec::new(),
            recovered: Vec::new(),
        }
    }

    /// `status`: the running recording's start name and settled step
    /// count, or `None` when none runs; a failed write is told once.
    pub fn status(&mut self) -> Res<Option<(Option<String>, usize)>> {
        if let Some(f) = self.failed.take() {
            return Err(f);
        }
        Ok(self.live.as_ref().map(|l| (l.name.clone(), l.steps.len())))
    }

    /// Whether a recording runs.
    pub fn live(&self) -> bool {
        self.live.is_some()
    }

    /// Drafts recovered at the daemon's start, to tell once.
    pub fn add_recovered(&mut self, r: Vec<Recovered>) {
        self.recovered.extend(r);
    }

    /// What recovery did since the last `record_script` call (told once).
    pub fn take_recovered(&mut self) -> Vec<Recovered> {
        std::mem::take(&mut self.recovered)
    }

    /// While a recording runs, up to `max` after its start: the daemon
    /// stays and keeps reading. A recording left running longer is no longer
    /// read; its draft holds every step it settled.
    pub fn holds_daemon(&self, max: Duration) -> bool {
        self.live.as_ref().is_some_and(|l| l.started.elapsed() < max)
    }

    /// One look at the phone while recording (the daemon calls this every
    /// [`POLL`]). A reading that fails is skipped. When the script changed
    /// (a settled step, or a field value that hides one) the draft is
    /// rewritten before this returns.
    pub async fn poll(&mut self, phone: &mut Session, max: Duration) {
        if !self.holds_daemon(max) {
            return;
        }
        if let Ok(r) = phone.reading(Fresh::Force, false, Default::default()).await
            && let Some(live) = self.live.as_mut()
        {
            live.see(r.screen);
            self.write(&[], None);
        }
    }

    /// Start recording from what the phone shows now, into a new draft of
    /// its own (nothing goes to `dir`, the scripts folder, before `stop`);
    /// the first screen's name. The draft folder, the state folder and its
    /// parent are synced first; a draft folder it cannot make, sync or
    /// write is refused and nothing is recorded.
    pub async fn start(&mut self, phone: &mut Session, name: Option<String>, dir: &Path) -> Res<String> {
        self.check_free()?;
        let first = phone.reading(Fresh::Force, false, Default::default()).await?;
        self.try_unpublish();
        crate::paths::create_dir_synced(&self.drafts)
            .and_then(|()| crate::paths::private_dir(&self.drafts))
            .and_then(|()| crate::paths::sync_chain(&self.drafts))
            .map_err(|e| write_failed(&self.drafts, &e))?;
        let draft = new_draft(&self.drafts, &self.key).map_err(|e| write_failed(&self.drafts, &e))?;
        let live = Live::new(name, dir, draft, first.screen);
        let shown = live.trail[0].clone().unwrap_or_else(|| infer::UNTITLED.into());
        self.live = Some(live);
        if self.write(&[], None).is_none() {
            // Nothing was recorded: the failure is this call's answer.
            return Err(self.failed.take().expect("the failed write"));
        }
        Ok(shown)
    }

    /// Refuse a second `start` before anything else is checked; tell a
    /// failed write once.
    pub fn check_free(&mut self) -> Res<()> {
        if let Some(f) = self.failed.take() {
            return Err(f);
        }
        match self.live {
            Some(_) => Err(Fail::not_sent(codes::RECORDING_RUNNING, "a script recording is already running").hint(t(
                "먼저 `ifa record-script stop`으로 멈추세요.",
                "Stop it first with `ifa record-script stop`.",
            ))),
            None => Ok(()),
        }
    }

    /// The running recording; a failed write (told once), else `no_recording`.
    fn running(&mut self) -> Res<&mut Live> {
        if let Some(f) = self.failed.take() {
            return Err(f);
        }
        self.live.as_mut().ok_or_else(|| {
            Fail::not_sent(codes::NO_RECORDING, "no script recording to stop")
                .hint(t("먼저 `ifa record-script start`로 시작하세요.", "Start one with `ifa record-script start`."))
        })
    }

    /// End the recording: one last reading (where the person ended),
    /// launches by bundle id, the final draft written, then published once
    /// as `<dir>/<name>.js` (`name`, else the start name, else a free one)
    /// without replacing anything, and the draft removed. A taken name or a
    /// publish that fails is refused: the draft and the recording stay.
    pub async fn save(&mut self, phone: &mut Session, name: Option<String>) -> Res<Saved> {
        let live = self.running()?;
        let name = name.or_else(|| live.name.clone());
        if let Some(n) = &name
            && exists(&live.dir, n)
        {
            return Err(taken(&live.dir, n));
        }
        let last = phone.reading(Fresh::Force, false, Default::default()).await.ok();
        let live = self.running()?;
        if let Some(r) = last {
            live.note(&r.screen, false);
            if infer::changed(&live.settled, &r.screen) {
                live.settle(r.screen);
            }
        }
        // What the last reading settled or must hide is on disk before
        // anything else is awaited.
        if self.write(&[], None).is_none() {
            return Err(self.failed.take().expect("the failed write"));
        }
        let apps = phone.list_apps(false).await.unwrap_or_default();
        let live = self.running()?;
        let name = name.unwrap_or_else(|| free_name(&live.dir));
        let Some(counts) = self.write(&apps, Some(&name)) else {
            return Err(self.failed.take().expect("the failed write"));
        };
        let live = self.live.as_ref().expect("a live recording");
        let text = draft_text(&live.written).to_string();
        let published = match publish_new(&live.dir, &name, &text, &id_of(&live.draft)) {
            Ok(p) => p,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Err(taken(&live.dir, &name)),
            Err(e) => {
                return Err(write_failed(&script_path(&live.dir, &name), &e).hint(t(
                    "기록은 계속됩니다. 폴더를 고친 뒤 다시 멈추세요.",
                    "The recording goes on. Fix the folder, then stop again.",
                )));
            }
        };
        let draft = self.live.take().expect("a live recording").draft;
        // The draft goes only once the published file is durable, and the
        // recording's link only once the draft is gone: a draft left is
        // found by recovery as published through that link, and only removed.
        if published.durable {
            match std::fs::remove_file(&draft).and_then(|()| crate::paths::sync_dir(&self.drafts)) {
                Ok(()) => published.done(),
                Err(e) => crate::log::line(&format!("the published recording's draft stays: {}: {e}", draft.display())),
            }
        }
        let path = published.path;
        Ok(Saved { path, name, known: counts.known, unknown: counts.unknown, skipped: counts.skipped })
    }

    /// Rewrite the draft when its script (or the name it will take) changed.
    /// A write that fails ends the recording, leaves the last good draft for
    /// recovery, and is told by the next call; when a watch-list value new
    /// since the last durable write is in a phone string that draft holds,
    /// the draft is made unpublishable instead.
    fn write(&mut self, apps: &[AppEntry], final_name: Option<&str>) -> Option<Counts> {
        let live = self.live.as_mut().expect("a live recording");
        let (text, counts, strings) = live.render(apps);
        let name = final_name.or(live.name.as_deref()).unwrap_or("");
        let content = format!("{name}\n{text}");
        if content == live.written {
            live.watched = live.watch.len();
            live.strings = strings;
            return Some(counts);
        }
        let result = crate::paths::write_atomic_private(&live.draft, content.as_bytes())
            .and_then(|()| crate::paths::sync_dir(&self.drafts));
        let e = match result {
            Ok(()) => {
                live.written = content;
                live.strings = strings;
                live.watched = live.watch.len();
                return Some(counts);
            }
            Err(e) => e,
        };
        let new = &live.watch[live.watched..];
        let nothing = live.written.is_empty();
        let hides = nothing || live.strings.iter().any(|s| infer::shows(s, new));
        let hint = if nothing {
            t("아무것도 기록하지 않았습니다.", "Nothing was recorded.")
        } else if hides {
            t(
                "기록은 끝났습니다. 입력한 값이 남지 않도록 이 기록은 버립니다.",
                "The recording ended. It is dropped so no typed value stays in it.",
            )
        } else {
            t(
                "기록은 끝났습니다. 마지막으로 저장된 단계까지는 다음 시작 때 scripts 폴더에 저장됩니다.",
                "The recording ended. The steps saved before this go to the scripts folder at the next start.",
            )
        };
        let f = write_failed(&live.draft, &e).hint(hint);
        crate::log::line(&format!("the script recording ended: {}", f.message));
        let draft = self.live.take().expect("a live recording").draft;
        self.failed = Some(f);
        if hides {
            self.unpublish.push(draft);
            self.try_unpublish();
        }
        None
    }

    /// Retry making each dropped draft unpublishable; only those files.
    fn try_unpublish(&mut self) {
        let drafts = &self.drafts;
        self.unpublish.retain(|draft| match make_unpublishable(drafts, draft) {
            Ok(()) => {
                crate::log::line(&format!("the dropped recording's draft is unpublishable: {}", draft.display()));
                false
            }
            Err(_) => true,
        });
    }

    /// Housekeeping: retry making dropped drafts unpublishable.
    pub fn tick(&mut self) {
        self.try_unpublish();
    }

    /// The daemon is stopping: the recording ends where its draft is (the
    /// next start of this phone's daemon publishes it). A dropped draft
    /// still not unpublishable is logged; the daemon exits anyway.
    pub fn end(&mut self) {
        self.try_unpublish();
        for draft in &self.unpublish {
            crate::log::line(&format!("a dropped recording's draft is not unpublishable at exit: {}", draft.display()));
        }
        if let Some(live) = self.live.take() {
            crate::log::line(&format!("the script recording ended with the daemon: {}", live.draft.display()));
        }
    }
}

/// Delete `draft`, else empty it in place, else rename it to its `.hidden`
/// name; done only once `drafts`, its folder, is synced.
fn make_unpublishable(drafts: &Path, draft: &Path) -> std::io::Result<()> {
    let gone = match std::fs::remove_file(draft) {
        Ok(()) => true,
        Err(e) => e.kind() == std::io::ErrorKind::NotFound,
    };
    if !gone {
        let emptied = std::fs::OpenOptions::new().write(true).truncate(true).open(draft).and_then(|f| f.sync_all());
        if emptied.is_err() {
            std::fs::rename(draft, draft.with_extension(HIDDEN))?;
        }
    }
    crate::paths::sync_dir(drafts)
}

/// Draft names sort in start order: unix nanoseconds, kept increasing
/// within one process.
fn next_order() -> u64 {
    static LAST: AtomicU64 = AtomicU64::new(0);
    let now = crate::clock::unix_now().as_nanos() as u64;
    let mut last = LAST.load(Ordering::Relaxed);
    loop {
        let next = now.max(last + 1);
        match LAST.compare_exchange(last, next, Ordering::Relaxed, Ordering::Relaxed) {
            Ok(_) => return next,
            Err(seen) => last = seen,
        }
    }
}

/// A new empty private draft `<drafts>/<key>.<20-digit order>-<32 hex>.draft`,
/// never one that exists. Its order is above every pending file of that
/// phone (its daemon holds the phone's lock), so a clock set back between
/// daemon runs never sorts a later recording first.
fn new_draft(drafts: &Path, key: &str) -> std::io::Result<PathBuf> {
    let floor = std::fs::read_dir(drafts)?
        .flatten()
        .filter_map(|e| {
            let file = e.file_name().to_string_lossy().to_string();
            let (stem, _) = draft_file(&file, key)?;
            order_of(stem)?.checked_add(1)
        })
        .max()
        .unwrap_or(0);
    for _ in 0..100 {
        let order = next_order().max(floor);
        let path = drafts.join(format!("{key}.{order:020}-{}.{DRAFT}", crate::paths::hex32()));
        match crate::paths::create_private_new(&path) {
            Ok(_) => return Ok(path),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e),
        }
    }
    Err(std::io::Error::other("no free draft name"))
}

/// The stem and extension of `file` when it is exactly one of phone `key`'s
/// draft files: `<key>.<20 digits>-<32 hex>.<draft|claim|hidden>`.
fn draft_file<'a>(file: &'a str, key: &str) -> Option<(&'a str, &'a str)> {
    let (stem, ext) = file.rsplit_once('.')?;
    let (owner, rest) = stem.split_once('.')?;
    let (order, hex) = rest.split_once('-')?;
    let ok = [DRAFT, CLAIM, HIDDEN].contains(&ext)
        && owner == key
        && order.len() == 20
        && order.bytes().all(|b| b.is_ascii_digit())
        && hex.len() == 32
        && hex.bytes().all(|b| b.is_ascii_hexdigit());
    ok.then_some((stem, ext))
}

/// A draft stem's order (`<key>.<order>-<hex>`).
fn order_of(stem: &str) -> Option<u64> {
    stem.split_once('.')?.1.split_once('-')?.0.parse().ok()
}

/// The recording a draft file belongs to: the 32 hex of its name.
fn id_of(draft: &Path) -> String {
    let stem = draft.file_stem().unwrap_or_default().to_string_lossy();
    let id = stem.rsplit_once('-').map_or("", |(_, hex)| hex).to_string();
    assert_eq!(id.len(), 32, "a draft name ends in 32 hex: {}", draft.display());
    id
}

/// The script part of a draft (after its name line).
fn draft_text(content: &str) -> &str {
    content.split_once('\n').map_or("", |(_, text)| text)
}

/// Remove `path`; already gone is fine.
fn remove_if_there(path: &Path) -> std::io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

/// Publish what phone `udid`'s daemons left in `drafts` into `scripts`,
/// one recording at a time in start order. Only regular files named
/// exactly as that phone's drafts are touched. A recording with a
/// `.hidden` file, or an empty draft, is removed and never published; any
/// other is first taken out of its place (a claim), then published under
/// its name if free, else a free one, and removed. A target that is its
/// own earlier publish (see [`publish_new`]) is only reported. Each recording is reported: published,
/// removed, or kept with its error. Run once at the start of the phone's
/// daemon, before it takes any command.
pub fn recover(udid: &str, drafts: &Path, scripts: &Path) -> Vec<Recovered> {
    let key = crate::paths::udid_key(udid);
    let mut stems: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for entry in std::fs::read_dir(drafts).into_iter().flatten().flatten() {
        let file = entry.file_name().to_string_lossy().to_string();
        if let Some((stem, ext)) = draft_file(&file, &key)
            && entry.file_type().is_ok_and(|t| t.is_file())
        {
            stems.entry(stem.to_string()).or_default().push(ext.to_string());
        }
    }
    stems.iter().map(|(stem, exts)| recover_one(drafts, scripts, stem, exts)).collect()
}

/// One recording's files (`stem` with `exts`) handled as [`recover`] says.
fn recover_one(drafts: &Path, scripts: &Path, stem: &str, exts: &[String]) -> Recovered {
    let path = |ext: &str| drafts.join(format!("{stem}.{ext}"));
    let has = |ext: &str| exts.iter().any(|e| e == ext);
    let (draft, claim) = (path(DRAFT), path(CLAIM));
    let removed = |files: &[PathBuf], shown: PathBuf| {
        let r = files.iter().try_for_each(|f| remove_if_there(f)).and_then(|()| crate::paths::sync_dir(drafts));
        match r {
            Ok(()) => {
                crate::log::line(&format!("a recording left behind was removed unpublished: {}", shown.display()));
                Recovered::removed(shown)
            }
            Err(e) => Recovered::kept(shown, &e),
        }
    };
    if has(HIDDEN) {
        return removed(&[draft.clone(), claim, path(HIDDEN)], draft);
    }
    if has(DRAFT) {
        match std::fs::read(&draft) {
            Ok(bytes) if draft_text(&String::from_utf8_lossy(&bytes)).is_empty() => {
                return removed(std::slice::from_ref(&draft), draft.clone());
            }
            Ok(_) => {
                if let Err(e) = std::fs::rename(&draft, &claim).and_then(|()| crate::paths::sync_dir(drafts)) {
                    return Recovered::kept(draft, &e);
                }
            }
            Err(e) => return Recovered::kept(draft, &e),
        }
    }
    let r = publish_claim(&claim, scripts).and_then(|p| {
        if p.as_ref().is_none_or(|p| p.durable) {
            std::fs::remove_file(&claim)?;
            crate::paths::sync_dir(drafts)?;
        }
        Ok(p)
    });
    match r {
        Ok(Some(p)) => {
            crate::log::line(&format!("a recording left behind was saved: {}", p.path.display()));
            if p.durable {
                p.done();
            }
            Recovered::published(p.path)
        }
        Ok(None) => Recovered::removed(claim),
        Err(e) => {
            crate::log::line(&format!("a recording left behind was not saved: {}: {e}", claim.display()));
            Recovered::kept(claim, &e)
        }
    }
}

/// Publish one claimed draft; `None` when it held no script. Its own
/// earlier publish (cut short before the claim went) is found by
/// [`publish_new`] and reported as that path, nothing new written.
fn publish_claim(claim: &Path, scripts: &Path) -> std::io::Result<Option<Published>> {
    let content = std::fs::read_to_string(claim)?;
    let (head, text) = content.split_once('\n').unwrap_or(("", ""));
    if text.is_empty() {
        return Ok(None);
    }
    let id = id_of(claim);
    let mut name = head.to_string();
    for _ in 0..100 {
        if !name.is_empty() {
            match publish_new(scripts, &name, text, &id) {
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                other => return other.map(Some),
            }
        }
        // A new name is written into the claim before it is used, so a
        // recovery cut short tries that name again and finds its publish.
        name = free_name(scripts);
        crate::paths::write_atomic_private(claim, format!("{name}\n{text}").as_bytes())?;
        crate::paths::sync_dir(claim.parent().unwrap_or(Path::new(".")))?;
    }
    Err(std::io::Error::other("no free name for the script"))
}

/// A script put in the scripts folder: where, whether its folder sync
/// finished (only then may its draft go), and the recording's link to it.
struct Published {
    path: PathBuf,
    durable: bool,
    link: PathBuf,
}

impl Published {
    /// The draft is gone: the recording's link to its script goes too.
    fn done(&self) {
        if let Err(e) = remove_if_there(&self.link)
            .and_then(|()| crate::paths::sync_dir(self.link.parent().unwrap_or(Path::new("."))))
        {
            crate::log::line(&format!("a published script's link stays: {}: {e}", self.link.display()));
        }
    }
}

/// Put `text` at `<dir>/<name>.js` as a new private file for recording
/// `id`, never over anything there (`AlreadyExists`). The recording's link
/// `<dir>/.rec-<id>.tmp` is written private and synced, then hard-linked to
/// the target without replacing, and stays until [`Published::done`]: a
/// target that is that same file is this recording's own publish, cut short
/// before its draft went, and is only reported. A scripts folder made here
/// is synced into its parent first (a failure refuses the publish); the
/// folder is synced after the link. Once the target is there it is
/// published, even when that last sync fails. Where hard links are not
/// supported the link is renamed to the target instead.
fn publish_new(dir: &Path, name: &str, text: &str, id: &str) -> std::io::Result<Published> {
    let target = script_path(dir, name);
    crate::paths::create_dir_synced(dir)?;
    let link = dir.join(format!(".rec-{id}.tmp"));
    if !same_file(&link, &target) {
        remove_if_there(&link)?;
        let result = (|| {
            let mut f = crate::paths::create_private_new(&link)?;
            f.write_all(text.as_bytes())?;
            f.sync_all()?;
            drop(f);
            crate::paths::set_mode(&link, 0o600)?;
            match std::fs::hard_link(&link, &target) {
                Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => crate::video::mp4::publish(&link, &target),
                other => other,
            }
        })();
        if let Err(e) = result {
            let _ = std::fs::remove_file(&link);
            return Err(e);
        }
    }
    let durable = match crate::paths::sync_dir(dir) {
        Ok(()) => true,
        Err(e) => {
            crate::log::line(&format!("a published script's folder did not sync: {}: {e}", target.display()));
            false
        }
    };
    Ok(Published { path: target, durable, link })
}

/// Whether `a` and `b` are one file (Windows: the same bytes).
fn same_file(a: &Path, b: &Path) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        match (std::fs::symlink_metadata(a), std::fs::symlink_metadata(b)) {
            (Ok(x), Ok(y)) => x.dev() == y.dev() && x.ino() == y.ino(),
            _ => false,
        }
    }
    #[cfg(not(unix))]
    {
        matches!((std::fs::read(a), std::fs::read(b)), (Ok(x), Ok(y)) if x == y)
    }
}

fn write_failed(path: &Path, e: &std::io::Error) -> Fail {
    Fail::not_sent(codes::WRITE_FAILED, format!("{}: {e}", path.display()))
        .with("path", path.to_string_lossy().to_string())
}

/// A launch by the app's name becomes a launch by its bundle id when
/// exactly one installed app has that name.
fn resolve(step: Step, apps: &[AppEntry]) -> Step {
    match step {
        Step::Launch { app, restart, wait } => {
            let app = match apps_named(&app, apps, DisplayName::Trimmed).as_slice() {
                [one] => one.bundle_identifier.clone(),
                _ => app,
            };
            Step::Launch { app, restart, wait }
        }
        other => other,
    }
}

fn script_path(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("{name}.js"))
}

/// The refusal for a name a file already has.
pub fn taken(dir: &Path, name: &str) -> Fail {
    let path = script_path(dir, name);
    Fail::not_sent(codes::WRITE_FAILED, format!("{}: a saved script of this name already exists", path.display()))
        .hint(t(
            "기존 파일은 그대로 둡니다. `--name`으로 다른 이름을 주세요.",
            "The existing file is left as it is. Give another name with `--name`.",
        ))
        .with("path", path.to_string_lossy().to_string())
}

/// Whether anything is at `<dir>/<name>.js`.
pub fn exists(dir: &Path, name: &str) -> bool {
    std::fs::symlink_metadata(script_path(dir, name)).is_ok()
}

/// `recorded-<UTC stamp>`, with `-2`, `-3`… when that is taken.
fn free_name(dir: &Path) -> String {
    let base = format!("recorded-{}", crate::clock::stamp_utc_ms(crate::clock::unix_now()));
    let mut name = base.clone();
    let mut n = 1;
    while exists(dir, &name) {
        n += 1;
        name = format!("{base}-{n}");
    }
    name
}
