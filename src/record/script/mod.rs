//! The daemon's one script recording (scripting.md §1.7). `start` takes a
//! first reading; while it runs the daemon reads the phone every [`POLL`]
//! (`poll`), and each settled screen change becomes one step (`infer`).
//! The recording lives only in a private draft in the state folder
//! (`<state dir>/record-script/<udid>.draft`), rewritten atomically whenever
//! the script it would hold changes. `save` (`record-script stop`) writes the
//! final draft and publishes it once into the scripts folder without
//! replacing anything; a draft a daemon left behind is published by
//! [`recover`] at the next start of that phone's daemon. The
//! `record_script` command (`crate::scripts`) checks the names people give.

pub mod infer;
#[cfg(test)]
mod tests;

use std::io::Write;
use std::path::{Path, PathBuf};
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

struct Live {
    /// The name given at `start`, if any.
    name: Option<String>,
    /// The scripts folder `stop` publishes into.
    dir: PathBuf,
    /// The draft text last written (its name line included).
    written: String,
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
    /// Every settled screen's title, for the description.
    trail: Vec<String>,
    seen_apps: Vec<String>,
    /// The watch list: field values seen in any reading (§1.7). A phone
    /// string holding one is never written.
    watch: Vec<String>,
    steps: Vec<Step>,
}

impl Live {
    fn new(name: Option<String>, dir: &Path, first: Screen) -> Live {
        let mut live = Live {
            dir: dir.to_path_buf(),
            name,
            written: String::new(),
            watched: 0,
            started: Instant::now(),
            settled: first.clone(),
            entered: first.clone(),
            fresh: false,
            candidate: None,
            trail: vec![infer::screen_name(&first)],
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
        if let Step::Tap { target: sel, scroll, .. } = &mut step {
            *scroll = self.fresh || !infer::visible(sel, &self.entered);
        }
        let launched_fresh = matches!(step, Step::Launch { restart: true, .. });
        if let Step::Launch { app, .. } = &step
            && !self.seen_apps.contains(app)
        {
            self.seen_apps.push(app.clone());
        }
        infer::push(&mut self.steps, step);
        let name = infer::screen_name(&now);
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

    /// The script as it stands: every step with the watch list so far
    /// (§1.7), launches by bundle id where `apps` names one; and its counts.
    fn render(&self, apps: &[AppEntry]) -> (String, Counts) {
        self.render_with(apps, &self.watch)
    }

    /// The same, hidden against `watch` only.
    fn render_with(&self, apps: &[AppEntry], watch: &[String]) -> (String, Counts) {
        let steps: Vec<Step> = self.steps.iter().cloned().map(|s| infer::hide(resolve(s, apps), watch)).collect();
        let trail: Vec<&str> =
            self.trail.iter().map(|n| if infer::shows(n, watch) { "?" } else { n.as_str() }).collect();
        let trail = trail.join(" › ");
        let description = t(&format!("기록한 흐름: {trail}"), &format!("Recorded flow: {trail}"));
        let known = steps.iter().filter(|s| s.known()).count();
        let skipped = steps.iter().filter(|s| s.skipped()).count();
        let counts = Counts { known, unknown: steps.len() - known - skipped, skipped };
        (infer::script(&description, &steps), counts)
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
/// `path`, or (with `error`) left at `path` in the draft folder.
#[derive(Debug, Clone, PartialEq)]
pub struct Recovered {
    pub path: PathBuf,
    pub error: Option<String>,
}

/// The daemon's one script recording, and its phone's draft folder.
pub struct Slot {
    udid: String,
    drafts: PathBuf,
    live: Option<Live>,
    /// A write that failed and ended the recording, told by the next
    /// `record_script` call.
    failed: Option<Fail>,
    /// A failed write had to hide a new watch-list value: the draft must be
    /// made unpublishable; retried every tick and at exit until done.
    scrub: bool,
    /// Drafts recovered (or left), told by the next `record_script` call.
    recovered: Vec<Recovered>,
}

impl Slot {
    /// The slot of phone `udid`, its draft in `drafts` (nothing is touched
    /// on disk here).
    pub fn new(udid: &str, drafts: PathBuf) -> Slot {
        Slot { udid: udid.to_string(), drafts, live: None, failed: None, scrub: false, recovered: Vec::new() }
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

    fn draft(&self) -> PathBuf {
        draft_path(&self.drafts, &self.udid)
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

    /// Start recording from what the phone shows now, into a new draft
    /// (nothing goes to `dir`, the scripts folder, before `stop`); the
    /// first screen's name. A leftover draft is recovered first. A draft
    /// folder it cannot write is refused and nothing is recorded.
    pub async fn start(&mut self, phone: &mut Session, name: Option<String>, dir: &Path) -> Res<String> {
        self.check_free()?;
        let first = phone.reading(Fresh::Force, false, Default::default()).await?;
        self.try_scrub();
        let recovered = recover(&self.udid, &self.drafts, dir);
        self.recovered.extend(recovered);
        let draft = self.draft();
        let marked = std::fs::symlink_metadata(marker_path(&self.drafts, &self.udid)).is_ok();
        if !marked && std::fs::symlink_metadata(&draft).is_ok() {
            return Err(write_failed(&draft, &std::io::Error::other("an earlier recording's draft is still here"))
                .hint(t(
                    "이전 기록을 아직 scripts 폴더에 저장하지 못했습니다. 그 폴더에 쓸 수 있는지 확인하세요.",
                    "An earlier recording could not be saved to the scripts folder yet. Check that it can be written.",
                )));
        }
        crate::paths::create_dir_synced(&self.drafts)
            .and_then(|()| crate::paths::private_dir(&self.drafts))
            .map_err(|e| write_failed(&self.drafts, &e))?;
        let live = Live::new(name, dir, first.screen);
        let shown = live.trail[0].clone();
        self.live = Some(live);
        if self.write(&[], None).is_none() {
            // Nothing was recorded: the failure is this call's answer.
            return Err(self.failed.take().expect("the failed write"));
        }
        if marked {
            // The marked draft was just replaced by this clean one.
            let _ = std::fs::remove_file(marker_path(&self.drafts, &self.udid));
            let _ = crate::paths::sync_dir(&self.drafts);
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
        let published = match publish_new(&live.dir, &name, &text) {
            Ok(p) => p,
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Err(taken(&live.dir, &name)),
            Err(e) => {
                return Err(write_failed(&script_path(&live.dir, &name), &e).hint(t(
                    "기록은 계속됩니다. 폴더를 고친 뒤 다시 멈추세요.",
                    "The recording goes on. Fix the folder, then stop again.",
                )));
            }
        };
        self.live = None;
        let draft = self.draft();
        // The draft goes only once the published file is durable; a draft
        // left is found by recovery next to the same text and only removed.
        if published.durable
            && let Err(e) = std::fs::remove_file(&draft).and_then(|()| crate::paths::sync_dir(&self.drafts))
        {
            crate::log::line(&format!("the published recording's draft stays: {}: {e}", draft.display()));
        }
        let path = published.path;
        Ok(Saved { path, name, known: counts.known, unknown: counts.unknown, skipped: counts.skipped })
    }

    /// Rewrite the draft when its script (or the name it will take) changed.
    /// A write that fails ends the recording, leaves the last good draft for
    /// recovery, and is told by the next call; when that write had to hide
    /// a new watch-list value, the draft is made unpublishable instead.
    fn write(&mut self, apps: &[AppEntry], final_name: Option<&str>) -> Option<Counts> {
        let draft = self.draft();
        let drafts = self.drafts.clone();
        let live = self.live.as_mut().expect("a live recording");
        let (text, counts) = live.render(apps);
        let name = final_name.or(live.name.as_deref()).unwrap_or("");
        let content = format!("{name}\n{text}");
        if content == live.written {
            live.watched = live.watch.len();
            return Some(counts);
        }
        let result = crate::paths::write_atomic_private(&draft, content.as_bytes())
            .and_then(|()| crate::paths::sync_dir(&drafts));
        match result {
            Ok(()) => {
                live.written = content;
                live.watched = live.watch.len();
                Some(counts)
            }
            Err(e) => {
                // Would the newest watch-list values have hidden anything?
                // Judged on the text on disk too: it was rendered with other
                // app names than this write.
                let new = &live.watch[live.watched..];
                let hides = !live.written.is_empty()
                    && (live.render_with(apps, &live.watch[..live.watched]).0 != text
                        || infer::shows(draft_text(&live.written), new));
                let hint = if hides {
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
                let f = write_failed(&draft, &e).hint(hint);
                crate::log::line(&format!("the script recording ended: {}", f.message));
                self.live = None;
                self.failed = Some(f);
                if hides {
                    self.scrub = true;
                    self.try_scrub();
                }
                None
            }
        }
    }

    /// Make a draft that may show a typed value unpublishable: delete it,
    /// else empty it in place, else mark it for this phone.
    fn try_scrub(&mut self) {
        if !self.scrub {
            return;
        }
        let draft = self.draft();
        let gone = match std::fs::remove_file(&draft) {
            Ok(()) => true,
            Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        };
        let emptied = || {
            let f = std::fs::OpenOptions::new().write(true).truncate(true).open(&draft)?;
            f.sync_all()
        };
        let marked = || crate::paths::write_atomic_private(&marker_path(&self.drafts, &self.udid), b"");
        // Done only once the folder holding that change is synced.
        if (gone || emptied().is_ok() || marked().is_ok()) && crate::paths::sync_dir(&self.drafts).is_ok() {
            crate::log::line(&format!("the dropped recording's draft is unpublishable: {}", draft.display()));
            self.scrub = false;
        }
    }

    /// Housekeeping: retry making a dropped draft unpublishable.
    pub fn tick(&mut self) {
        self.try_scrub();
    }

    /// The daemon is stopping: the recording ends where its draft is (the
    /// next start of this phone's daemon publishes it).
    pub fn end(&mut self) {
        self.try_scrub();
        if self.live.take().is_some() {
            crate::log::line(&format!("the script recording ended with the daemon: {}", self.draft().display()));
        }
    }
}

/// `<drafts>/<udid>.draft`: the running recording (its name line, then the script).
fn draft_path(drafts: &Path, udid: &str) -> PathBuf {
    drafts.join(format!("{udid}.draft"))
}

/// `<drafts>/<udid>.hidden`: that phone's draft must never be published.
fn marker_path(drafts: &Path, udid: &str) -> PathBuf {
    drafts.join(format!("{udid}.hidden"))
}

/// The script part of a draft (after its name line).
fn draft_text(content: &str) -> &str {
    content.split_once('\n').map_or("", |(_, text)| text)
}

/// A draft taken out for publishing: `<udid>-<32 hex>.claim`.
fn claim_path(drafts: &Path, udid: &str) -> PathBuf {
    drafts.join(format!("{udid}-{}.claim", crate::paths::hex32()))
}

/// Whether `file` is one of `udid`'s claims.
fn is_claim_of(file: &str, udid: &str) -> bool {
    file.strip_suffix(".claim").and_then(|f| f.len().checked_sub(33).map(|at| f.split_at(at))).is_some_and(
        |(owner, hex)| owner == udid && hex.starts_with('-') && hex[1..].bytes().all(|b| b.is_ascii_hexdigit()),
    )
}

/// Publish what phone `udid`'s daemons left in `drafts` into `scripts`:
/// a marked draft is removed, never published; an empty one is removed; any
/// other is first taken out of its place (a claim), then published under its
/// name if free, else a free one, and removed. A target already holding the
/// same text means it was published: the draft is only removed. What cannot
/// be published stays and is reported with its error. Run once at the start
/// of the phone's daemon, before it takes any command (and before a new
/// recording starts).
pub fn recover(udid: &str, drafts: &Path, scripts: &Path) -> Vec<Recovered> {
    let mut out = Vec::new();
    let draft = draft_path(drafts, udid);
    let marker = marker_path(drafts, udid);
    if std::fs::symlink_metadata(&marker).is_ok() {
        let gone = match std::fs::remove_file(&draft) {
            Ok(()) => true,
            Err(e) => e.kind() == std::io::ErrorKind::NotFound,
        };
        if gone && std::fs::remove_file(&marker).is_ok() {
            let _ = crate::paths::sync_dir(drafts);
        }
    } else {
        match std::fs::read(&draft) {
            Ok(bytes) if draft_text(&String::from_utf8_lossy(&bytes)).is_empty() => {
                let _ = std::fs::remove_file(&draft);
                let _ = crate::paths::sync_dir(drafts);
            }
            Ok(_) => {
                let claim = claim_path(drafts, udid);
                match std::fs::rename(&draft, &claim).and_then(|()| crate::paths::sync_dir(drafts)) {
                    Ok(()) => {}
                    Err(e) if std::fs::symlink_metadata(&draft).is_ok() => {
                        out.push(Recovered { path: draft.clone(), error: Some(e.to_string()) });
                    }
                    Err(_) => {}
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => out.push(Recovered { path: draft.clone(), error: Some(e.to_string()) }),
        }
    }
    let mut claims: Vec<PathBuf> = std::fs::read_dir(drafts)
        .map(|rd| {
            rd.flatten().filter(|e| is_claim_of(&e.file_name().to_string_lossy(), udid)).map(|e| e.path()).collect()
        })
        .unwrap_or_default();
    claims.sort();
    for claim in claims {
        let r = publish_claim(&claim, scripts).and_then(|p| {
            let Some(p) = p else {
                std::fs::remove_file(&claim)?;
                crate::paths::sync_dir(drafts)?;
                return Ok(None);
            };
            if p.durable {
                std::fs::remove_file(&claim)?;
                crate::paths::sync_dir(drafts)?;
            }
            Ok(Some(p.path))
        });
        match r {
            Ok(Some(path)) => {
                crate::log::line(&format!("a recording left behind was saved: {}", path.display()));
                out.push(Recovered { path, error: None });
            }
            Ok(None) => {}
            Err(e) => {
                crate::log::line(&format!("a recording left behind was not saved: {}: {e}", claim.display()));
                out.push(Recovered { path: claim, error: Some(e.to_string()) });
            }
        }
    }
    out
}

/// Publish one claimed draft; `None` when it held no script (or only its
/// own exact text sat at the target: published before, nothing to do but
/// remove it, reported as that path).
fn publish_claim(claim: &Path, scripts: &Path) -> std::io::Result<Option<Published>> {
    let content = std::fs::read_to_string(claim)?;
    let (name, text) = content.split_once('\n').unwrap_or(("", ""));
    if text.is_empty() {
        return Ok(None);
    }
    let mut name = name.to_string();
    for _ in 0..100 {
        if !name.is_empty() {
            let target = script_path(scripts, &name);
            if std::fs::read(&target).is_ok_and(|now| now == text.as_bytes()) {
                // Published before; the claim goes only once that file's
                // folder is synced.
                let durable = crate::paths::sync_dir(scripts).is_ok();
                return Ok(Some(Published { path: target, durable }));
            }
            match publish_new(scripts, &name, text) {
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                other => return other.map(Some),
            }
        }
        // A new name is written into the claim before it is used, so a
        // recovery cut short finds it there and never publishes twice.
        name = free_name(scripts);
        crate::paths::write_atomic_private(claim, format!("{name}\n{text}").as_bytes())?;
        crate::paths::sync_dir(claim.parent().unwrap_or(Path::new(".")))?;
    }
    Err(std::io::Error::other("no free name for the script"))
}

/// A script put in the scripts folder: where, and whether its folder sync
/// finished (only then may its draft go).
struct Published {
    path: PathBuf,
    durable: bool,
}

/// Put `text` at `<dir>/<name>.js` as a new private file, never over
/// anything there (`AlreadyExists`): a private temp file of a short fixed
/// length name in `dir`, synced, linked or renamed to the target without
/// replacing, then the folder synced. Once the target is there it is
/// published, even when that last sync fails.
fn publish_new(dir: &Path, name: &str, text: &str) -> std::io::Result<Published> {
    let target = script_path(dir, name);
    crate::paths::create_dir_synced(dir)?;
    let tmp = dir.join(format!(".rec-{}.tmp", crate::paths::hex32()));
    let result = (|| {
        let mut f = crate::paths::create_private_new(&tmp)?;
        f.write_all(text.as_bytes())?;
        f.sync_all()?;
        drop(f);
        crate::paths::set_mode(&tmp, 0o600)?;
        crate::video::mp4::publish(&tmp, &target)
    })();
    let _ = std::fs::remove_file(&tmp);
    result?;
    let durable = match crate::paths::sync_dir(dir) {
        Ok(()) => true,
        Err(e) => {
            crate::log::line(&format!("a published script's folder did not sync: {}: {e}", target.display()));
            false
        }
    };
    Ok(Published { path: target, durable })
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
