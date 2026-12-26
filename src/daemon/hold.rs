//! The only way to the session state: taking it registers the hold with the
//! watchdog (budget, start, holding client) and dropping the guard clears it,
//! so whatever holds the session is watched.

use std::ops::{Deref, DerefMut};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use tokio::sync::{Mutex, MutexGuard, watch};

use super::State;
use super::response::Back;

/// What holds the session: its budget, when it started, and for a request,
/// a second handle on its client's connection for the watchdog's last line.
#[derive(Clone)]
pub(super) struct Running {
    pub budget: Duration,
    pub started: Instant,
    pub back: Option<Arc<Back>>,
    pub pause_files: Vec<PathBuf>,
    pub may_send_input: bool,
    pub default_scope: bool,
}

/// The session state behind its fair lock, and who holds it now.
pub(super) struct Watched {
    state: Mutex<State>,
    running: watch::Sender<Option<Running>>,
}

/// The session, held and watched until dropped.
pub(super) struct Held<'a> {
    state: MutexGuard<'a, State>,
    running: &'a watch::Sender<Option<Running>>,
}

impl Watched {
    pub fn new(state: State) -> Watched {
        Watched { state: Mutex::new(state), running: watch::Sender::new(None) }
    }

    /// Who holds the session now (`None`: nobody); for queued requests and
    /// the watchdog.
    pub fn running(&self) -> &watch::Sender<Option<Running>> {
        &self.running
    }

    /// Wait for the session in arrival order, then hold it for at most
    /// `budget`; `back`: the holding request's client, if any.
    pub async fn take(&self, budget: Duration, back: Option<Arc<Back>>) -> Held<'_> {
        let state = self.state.lock().await;
        self.held(state, budget, back)
    }

    /// Hold the session only if nobody holds it now.
    pub fn try_take(&self, budget: Duration) -> Option<Held<'_>> {
        let state = self.state.try_lock().ok()?;
        Some(self.held(state, budget, None))
    }

    fn held<'a>(&'a self, state: MutexGuard<'a, State>, budget: Duration, back: Option<Arc<Back>>) -> Held<'a> {
        self.running.send_replace(Some(Running {
            budget,
            started: Instant::now(),
            back,
            pause_files: Vec::new(),
            may_send_input: false,
            default_scope: false,
        }));
        Held { state, running: &self.running }
    }
}

impl Held<'_> {
    pub fn note_pause(&self, pause_files: Vec<PathBuf>, may_send_input: bool, default_scope: bool) {
        self.running.send_modify(|slot| {
            if let Some(r) = slot.as_mut() {
                r.pause_files = pause_files;
                r.may_send_input = may_send_input;
                r.default_scope = default_scope;
            }
        });
    }
}

impl Drop for Held<'_> {
    fn drop(&mut self) {
        self.running.send_replace(None);
    }
}

impl Deref for Held<'_> {
    type Target = State;
    fn deref(&self) -> &State {
        &self.state
    }
}

impl DerefMut for Held<'_> {
    fn deref_mut(&mut self) -> &mut State {
        &mut self.state
    }
}
