//! The daemon's one script recording (scripting.md §1.7). `start` takes a
//! first reading and creates the recording's saved script; while it runs
//! the daemon reads the phone every [`POLL`] (`poll`), and each settled
//! screen change becomes one step (`infer`). The file on disk is rewritten
//! (atomically) whenever the script it would hold changes, so a daemon that
//! ends in any way leaves every settled step. `save` (`record-script stop`)
//! writes the final text and may rename it; the `record_script` command
//! (`crate::scripts`) checks the names people give.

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
    /// The recording's saved-script name and file (`<dir>/<name>.js`).
    name: String,
    dir: PathBuf,
    path: PathBuf,
    /// The text last written to `path`.
    written: String,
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
    fn new(name: String, dir: &Path, first: Screen) -> Live {
        let mut live = Live {
            path: script_path(dir, &name),
            dir: dir.to_path_buf(),
            name,
            written: String::new(),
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
        let watch = &self.watch;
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

/// The daemon's one script recording.
#[derive(Default)]
pub struct Slot {
    live: Option<Live>,
    /// A write that failed and ended the recording, told by the next
    /// `record_script` call.
    failed: Option<Fail>,
}

impl Slot {
    /// Whether a recording runs.
    pub fn live(&self) -> bool {
        self.live.is_some()
    }

    /// While a recording runs, up to `max` after its start: the daemon
    /// stays and keeps reading. A recording left running longer is no longer
    /// read; its file holds every step it settled.
    pub fn holds_daemon(&self, max: Duration) -> bool {
        self.live.as_ref().is_some_and(|l| l.started.elapsed() < max)
    }

    /// One look at the phone while recording (the daemon calls this every
    /// [`POLL`]). A reading that fails is skipped. When the script changed
    /// (a settled step, or a field value that hides one) the file is
    /// rewritten before this returns.
    pub async fn poll(&mut self, phone: &mut Session, max: Duration) {
        if !self.holds_daemon(max) {
            return;
        }
        if let Ok(r) = phone.reading(Fresh::Force, false, Default::default()).await
            && let Some(live) = self.live.as_mut()
        {
            live.see(r.screen);
            self.write(&[]);
        }
    }

    /// Start recording from what the phone shows now, into `<dir>/<name>.js`
    /// (else a generated name), created now as a new private file; the
    /// first screen's name. A taken name or a folder it cannot write is
    /// refused and nothing is recorded.
    pub async fn start(&mut self, phone: &mut Session, name: Option<String>, dir: &Path) -> Res<String> {
        self.check_free()?;
        let first = phone.reading(Fresh::Force, false, Default::default()).await?;
        let name = name.unwrap_or_else(|| free_name(dir));
        let mut live = Live::new(name, dir, first.screen);
        let (text, _) = live.render(&[]);
        save_new(dir, &live.name, &text)?;
        live.written = text;
        let shown = live.trail[0].clone();
        self.live = Some(live);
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
    /// launches by bundle id, the final text written. With `name` (other
    /// than its own) the file is then renamed; a taken name is refused and
    /// the file and the recording stay as they are.
    pub async fn save(&mut self, phone: &mut Session, name: Option<String>) -> Res<Saved> {
        let live = self.running()?;
        let rename = name.filter(|n| *n != live.name);
        if let Some(n) = &rename
            && exists(&live.dir, n)
        {
            return Err(taken(&live.dir, n));
        }
        let last = phone.reading(Fresh::Force, false, Default::default()).await.ok();
        let apps = phone.list_apps(false).await.unwrap_or_default();
        let live = self.running()?;
        if let Some(r) = last {
            live.note(&r.screen, false);
            if infer::changed(&live.settled, &r.screen) {
                live.settle(r.screen);
            }
        }
        let Some(counts) = self.write(&apps) else {
            return Err(self.failed.take().expect("the failed write"));
        };
        let live = self.live.as_mut().expect("a live recording");
        if let Some(n) = rename {
            let to = script_path(&live.dir, &n);
            match crate::video::mp4::publish(&live.path, &to) {
                Ok(()) => {
                    live.path = to;
                    live.name = n;
                }
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Err(taken(&live.dir, &n)),
                Err(e) => return Err(write_failed(&to, &e)),
            }
        }
        let live = self.live.take().expect("a live recording");
        Ok(Saved {
            path: live.path,
            name: live.name,
            known: counts.known,
            unknown: counts.unknown,
            skipped: counts.skipped,
        })
    }

    /// Rewrite the file when its script changed. A write that fails (or
    /// finds the file changed by something else) ends the recording,
    /// leaves the file as it was, and is told by the next call.
    fn write(&mut self, apps: &[AppEntry]) -> Option<Counts> {
        let live = self.live.as_mut().expect("a live recording");
        let (text, counts) = live.render(apps);
        if text == live.written {
            return Some(counts);
        }
        match replace(&live.path, &live.written, &text) {
            Ok(()) => {
                live.written = text;
                Some(counts)
            }
            Err(e) => {
                let f = write_failed(&live.path, &e).hint(t(
                    "기록은 끝났습니다. 마지막으로 저장된 단계까지는 이 파일에 남아 있습니다.",
                    "The recording ended. The file keeps every step saved before this.",
                ));
                crate::log::line(&format!("the script recording ended: {}", f.message));
                self.live = None;
                self.failed = Some(f);
                None
            }
        }
    }

    /// The daemon is stopping: the recording ends where its file is.
    pub fn end(&mut self) {
        if let Some(live) = self.live.take() {
            crate::log::line(&format!("the script recording ended with the daemon: {}", live.path.display()));
        }
    }
}

/// Replace `path` (still holding `before`, else refused) with `text`
/// through a private temp file in the same folder (never a `.js` name).
fn replace(path: &Path, before: &str, text: &str) -> std::io::Result<()> {
    match std::fs::read_to_string(path) {
        Ok(now) if now == before => {}
        Ok(_) => return Err(std::io::Error::other("the file was changed by something else")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(std::io::Error::other("the file was removed or moved by something else"));
        }
        Err(e) => return Err(e),
    }
    crate::paths::write_atomic_private(path, text.as_bytes())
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

/// Write `<dir>/<name>.js` as a new private file; never over an existing one.
fn save_new(dir: &Path, name: &str, text: &str) -> Res<PathBuf> {
    let path = script_path(dir, name);
    let fail = |e: std::io::Error| write_failed(&path, &e);
    std::fs::create_dir_all(dir).map_err(fail)?;
    let mut file = match crate::paths::create_private_new(&path) {
        Ok(f) => f,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => return Err(taken(dir, name)),
        Err(e) => return Err(fail(e)),
    };
    if let Err(e) = file.write_all(text.as_bytes()).and_then(|()| file.sync_all()) {
        drop(file);
        let _ = std::fs::remove_file(&path);
        return Err(fail(e));
    }
    Ok(path)
}
