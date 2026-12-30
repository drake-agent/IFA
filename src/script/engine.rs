//! The QuickJS side of a run: one thread per run, holding its own runtime.
//! It reaches the phone only through `Msg::Call` and waits for the answer.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use rquickjs::allocator::{Allocator, RustAllocator};
use rquickjs::{Context, Ctx, Exception, Function, Object, Runtime, Value as JsValue, qjs};
use serde_json::{Map, Value};
use tokio::sync::mpsc::UnboundedSender;

const PRELUDE: &str = concat!(
    include_str!("coupang.js"),
    include_str!("kakao-rooms.js"),
    include_str!("list-overlap.js"),
    include_str!("toss.js"),
    include_str!("prelude.js"),
);
/// The file name the user's code is compiled under; stack frames carrying it
/// are the script's own.
const USER_FILE: &str = "script.js";
const ENTRY: &str = "__ifa_entry__";
pub(super) const MAX_LOGS: usize = 200;
pub(super) const MAX_LOG_CHARS: usize = 2000;
const STACK_LIMIT: usize = 1 << 20;
const THREAD_STACK: usize = 16 << 20;

/// From the engine thread to the run.
pub(super) enum Msg {
    Call { cmd: String, args: Value, reply: mpsc::Sender<Reply> },
    Finished(End),
}

/// The run's answer to one call.
pub(super) enum Reply {
    Answer(Value),
    /// The run is over: the engine must end without handing anything back.
    Stop,
}

/// How the user's code ended.
#[derive(Debug)]
pub(super) enum End {
    /// The returned value as JSON (`null` for `undefined`).
    Returned(Value),
    Threw(Thrown),
    /// The engine could not start or its result could not be read.
    Broken(String),
}

#[derive(Debug)]
pub(super) struct Thrown {
    pub message: String,
    pub line: Option<u64>,
    /// An `IfaError` from a call: the call name and its whole result.
    pub call: Option<(String, Value)>,
}

/// What the script leaves behind besides its end: logs and outputs.
#[derive(Default)]
pub(super) struct Kept {
    pub logs: Vec<String>,
    pub outputs: Map<String, Value>,
}

pub(super) struct Setup {
    pub code: String,
    pub args: Value,
    pub memory_mb: u64,
    pub stop: Arc<AtomicBool>,
    pub kept: Arc<Mutex<Kept>>,
    pub tx: UnboundedSender<Msg>,
}

/// Start the engine thread. It always sends one `Finished` before it exits
/// (unless the run is gone).
pub(super) fn start(setup: Setup) -> std::io::Result<()> {
    std::thread::Builder::new().name("ifa-script".into()).stack_size(THREAD_STACK).spawn(move || {
        let tx = setup.tx.clone();
        let end = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run_engine(setup)))
            .unwrap_or_else(|_| End::Broken("the script engine crashed".into()));
        let _ = tx.send(Msg::Finished(end));
    })?;
    Ok(())
}

/// Counts what the engine holds and keeps it under the memory limit.
///
/// Small allocations are let through and the interrupt handler (the path the
/// time limit uses) stops the run once the count passes the limit. A single
/// large allocation that would cross the limit is refused at once, since it
/// could finish before the next interrupt check. Either way `over` records
/// it, and the run ends with the out-of-memory error. QuickJS's own limit
/// (counted with the platform's `_msize` on Windows) is not used.
struct Counted {
    used: Arc<AtomicUsize>,
    over: Arc<AtomicBool>,
    limit: usize,
    /// Even small allocations fail past this (far above the limit).
    hard_cap: usize,
}

/// Allocations this big are refused once the run crosses the memory limit.
const LARGE: usize = 64 << 10;
/// Allocations below this size still succeed inside the unwind reserve past `hard_cap`
/// so QuickJS can build its out-of-memory error/backtrace instead of dereferencing null.
const UNWIND_SMALL: usize = 2 << 10;
const UNWIND_RESERVE: usize = 1 << 20;

impl Counted {
    /// Whether `more` bytes may be taken now.
    fn admits(&self, more: usize) -> bool {
        let after = self.used.load(Ordering::Relaxed).saturating_add(more);
        if after > self.limit {
            self.over.store(true, Ordering::SeqCst);
            if more >= LARGE
                || (after > self.hard_cap
                    && (more >= UNWIND_SMALL || after > self.hard_cap.saturating_add(UNWIND_RESERVE)))
            {
                return false;
            }
        }
        true
    }
}

// SAFETY: every pointer handed out comes from `RustAllocator`, and every
// pointer taken back is passed to it unchanged.
unsafe impl Allocator for Counted {
    fn alloc(&mut self, size: usize) -> *mut u8 {
        if !self.admits(size) {
            return std::ptr::null_mut();
        }
        let p = RustAllocator.alloc(size);
        if !p.is_null() {
            // SAFETY: `p` was just allocated by `RustAllocator`.
            self.used.fetch_add(unsafe { RustAllocator::usable_size(p) }, Ordering::Relaxed);
        }
        p
    }

    fn calloc(&mut self, count: usize, size: usize) -> *mut u8 {
        if !self.admits(count.saturating_mul(size)) {
            return std::ptr::null_mut();
        }
        let p = RustAllocator.calloc(count, size);
        if !p.is_null() {
            // SAFETY: `p` was just allocated by `RustAllocator`.
            self.used.fetch_add(unsafe { RustAllocator::usable_size(p) }, Ordering::Relaxed);
        }
        p
    }

    unsafe fn dealloc(&mut self, ptr: *mut u8) {
        // SAFETY: the caller hands back a pointer this allocator gave out.
        unsafe {
            self.used.fetch_sub(RustAllocator::usable_size(ptr), Ordering::Relaxed);
            RustAllocator.dealloc(ptr)
        }
    }

    unsafe fn realloc(&mut self, ptr: *mut u8, new_size: usize) -> *mut u8 {
        // SAFETY: the caller hands back a pointer this allocator gave out.
        let old = unsafe { RustAllocator::usable_size(ptr) };
        if new_size > old && !self.admits(new_size - old) {
            return std::ptr::null_mut();
        }
        // SAFETY: as above; on failure the old block stays valid and counted.
        let p = unsafe { RustAllocator.realloc(ptr, new_size) };
        if !p.is_null() {
            // SAFETY: `p` was just (re)allocated by `RustAllocator`.
            let now = unsafe { RustAllocator::usable_size(p) };
            self.used.fetch_add(now, Ordering::Relaxed);
            self.used.fetch_sub(old, Ordering::Relaxed);
        }
        p
    }

    unsafe fn usable_size(ptr: *mut u8) -> usize {
        // SAFETY: the caller hands back a pointer this allocator gave out.
        unsafe { RustAllocator::usable_size(ptr) }
    }
}

/// What ends the run early: the run's stop flag, or the script going past
/// the memory limit. The interrupt handler, the promise-job loop and every
/// blocking host call (`sleep`, a phone call) read it through `hit`/`check`.
#[derive(Clone)]
struct Halt {
    stop: Arc<AtomicBool>,
    over: Arc<AtomicBool>,
}

impl Halt {
    fn hit(&self) -> bool {
        self.stop.load(Ordering::SeqCst) || self.over.load(Ordering::SeqCst)
    }

    /// An uncatchable error once the run must end. Past the memory limit
    /// `run_engine` replaces it with the out-of-memory error.
    fn check<'js>(&self, ctx: &Ctx<'js>) -> rquickjs::Result<()> {
        if self.over.load(Ordering::SeqCst) {
            return Err(uncatchable(ctx, "the script ran out of memory"));
        }
        if self.stop.load(Ordering::SeqCst) {
            return Err(uncatchable(ctx, "the script was stopped"));
        }
        Ok(())
    }
}

fn run_engine(setup: Setup) -> End {
    let limit = (setup.memory_mb as usize) << 20;
    let used = Arc::new(AtomicUsize::new(0));
    let over = Arc::new(AtomicBool::new(false));
    let counted = Counted {
        used: used.clone(),
        over: over.clone(),
        limit,
        hard_cap: limit.saturating_mul(2).saturating_add(16 << 20),
    };
    let Ok(rt) = Runtime::new_with_alloc(counted) else {
        return End::Broken("the script engine could not start".into());
    };
    rt.set_max_stack_size(STACK_LIMIT);
    let halt = Halt { stop: setup.stop.clone(), over: over.clone() };
    let seen = halt.clone();
    rt.set_interrupt_handler(Some(Box::new(move || {
        if used.load(Ordering::Relaxed) > limit {
            seen.over.store(true, Ordering::SeqCst);
        }
        seen.hit()
    })));
    let Ok(context) = Context::full(&rt) else {
        return End::Broken("the script engine could not start".into());
    };
    let end = context.with(|ctx| run_in(&ctx, &setup, &halt));
    // Promise jobs the script left (a dynamic `import()` rejection, `.then`,
    // the rest of an `async` function). They run before the memory check, so
    // an allocation in a job counts like one at top level.
    while !halt.hit() {
        match rt.execute_pending_job() {
            Ok(true) => continue,
            Ok(false) => break,
            Err(e) => {
                // rquickjs wraps the job's context without taking a reference,
                // so dropping the error would free the context one time too
                // many (a QuickJS assertion when a job is interrupted).
                // SAFETY: the context is alive; this reference is the one the
                // drop below gives back.
                unsafe { qjs::JS_DupContext(e.0.as_raw().as_ptr()) };
                break;
            }
        }
    }
    // Past the limit the run fails, even if the script caught the error or
    // freed the memory again.
    if over.load(Ordering::SeqCst) {
        return End::Threw(Thrown {
            message: format!("out of memory: the script held more than {} MiB", setup.memory_mb),
            line: None,
            call: None,
        });
    }
    end
}

fn run_in<'js>(ctx: &Ctx<'js>, setup: &Setup, halt: &Halt) -> End {
    if let Err(reason) = install(ctx, setup, halt) {
        return End::Broken(reason);
    }
    let entry = match compile(ctx, &setup.code) {
        Ok(f) => f,
        Err(()) => return End::Threw(thrown(ctx, &setup.code)),
    };
    let args = match ctx.json_parse(setup.args.to_string()) {
        Ok(v) => v,
        Err(_) => return End::Broken("the script arguments could not be read".into()),
    };
    match entry.call::<_, JsValue>((args,)) {
        Ok(v) => {
            if v.is_undefined() || v.is_null() {
                return End::Returned(Value::Null);
            }
            match ctx.json_stringify(v) {
                Ok(Some(s)) => match s.to_string().ok().and_then(|s| serde_json::from_str(&s).ok()) {
                    Some(v) => End::Returned(v),
                    None => End::Broken("the script's result could not be read".into()),
                },
                Ok(None) => End::Returned(Value::Null),
                Err(_) => {
                    let t = thrown(ctx, &setup.code);
                    End::Threw(t)
                }
            }
        }
        Err(_) => End::Threw(thrown(ctx, &setup.code)),
    }
}

/// Compile the user's code as the body of `function (args)` in strict mode,
/// under its own file name so its stack frames can be told apart.
fn compile<'js>(ctx: &Ctx<'js>, code: &str) -> Result<Function<'js>, ()> {
    let source = format!("globalThis.{ENTRY} = function (args) {{'use strict';{code}\n}};");
    let src = std::ffi::CString::new(source).map_err(|_| {
        let _ = Exception::throw_syntax(ctx, "the script contains a NUL character");
    })?;
    let file = std::ffi::CString::new(USER_FILE).expect("no NUL");
    let raw = ctx.as_raw().as_ptr();
    // SAFETY: `raw` is the live context of `ctx`; the returned value is
    // freed right away, the function is read back through the safe API.
    unsafe {
        let v =
            qjs::JS_Eval(raw, src.as_ptr(), src.as_bytes().len() as _, file.as_ptr(), qjs::JS_EVAL_TYPE_GLOBAL as _);
        if qjs::JS_IsException(v) {
            return Err(());
        }
        qjs::JS_FreeValue(raw, v);
    }
    let globals = ctx.globals();
    let f: Function = globals.get(ENTRY).map_err(|_| ())?;
    let _ = globals.remove(ENTRY);
    Ok(f)
}

fn install<'js>(ctx: &Ctx<'js>, setup: &Setup, halt: &Halt) -> Result<(), String> {
    let broken = |_| "the script engine could not start".to_string();
    let tx = setup.tx.clone();
    let stop = setup.stop.clone();
    let before_call = halt.clone();
    let send =
        Function::new(ctx.clone(), move |ctx: Ctx<'js>, cmd: String, args: String| -> rquickjs::Result<String> {
            before_call.check(&ctx)?;
            let args: Value = serde_json::from_str(&args).unwrap_or_else(|_| Value::Object(Map::new()));
            let (reply_tx, reply_rx) = mpsc::channel();
            if tx.send(Msg::Call { cmd, args, reply: reply_tx }).is_err() {
                stop.store(true, Ordering::SeqCst);
                return Err(uncatchable(&ctx, "the script was stopped"));
            }
            match reply_rx.recv() {
                Ok(Reply::Answer(v)) => Ok(v.to_string()),
                Ok(Reply::Stop) | Err(_) => {
                    stop.store(true, Ordering::SeqCst);
                    Err(uncatchable(&ctx, "the script was stopped"))
                }
            }
        })
        .map_err(broken)?;

    let kept = setup.kept.clone();
    let add_log = Function::new(ctx.clone(), move |line: String| {
        let mut k = kept.lock().unwrap_or_else(|e| e.into_inner());
        if k.logs.len() < MAX_LOGS {
            k.logs.push(line.chars().take(MAX_LOG_CHARS).collect());
        }
    })
    .map_err(broken)?;

    let kept = setup.kept.clone();
    let set_output = Function::new(ctx.clone(), move |key: String, json: String| {
        let v = serde_json::from_str(&json).unwrap_or(Value::Null);
        kept.lock().unwrap_or_else(|e| e.into_inner()).outputs.insert(key, v);
    })
    .map_err(broken)?;

    let halt = halt.clone();
    let wait = Function::new(ctx.clone(), move |ctx: Ctx<'js>, ms: f64| -> rquickjs::Result<()> {
        let until = Instant::now() + Duration::from_millis(ms.clamp(0.0, 600_000.0) as u64);
        loop {
            halt.check(&ctx)?;
            let now = Instant::now();
            if now >= until {
                return Ok(());
            }
            std::thread::sleep((until - now).min(Duration::from_millis(10)));
        }
    })
    .map_err(broken)?;

    let prelude: Function = ctx.eval(PRELUDE).map_err(|_| "the script globals could not be set up".to_string())?;
    prelude
        .call::<_, ()>((send, add_log, set_output, wait, crate::registry::script_globals().to_string()))
        .map_err(|_| "the script globals could not be set up".to_string())
}

/// An error no `catch` in the script can hold on to.
fn uncatchable<'js>(ctx: &Ctx<'js>, message: &str) -> rquickjs::Error {
    match Exception::from_message(ctx.clone(), message) {
        Ok(e) => {
            let v = e.into_value();
            // SAFETY: `v` is a live error object of this context.
            unsafe { qjs::JS_SetUncatchableError(ctx.as_raw().as_ptr(), v.as_raw()) };
            ctx.throw(v)
        }
        Err(e) => e,
    }
}

/// Read the pending exception: its message, line, and the failed call if it
/// is an `IfaError`.
fn thrown<'js>(ctx: &Ctx<'js>, code: &str) -> Thrown {
    let value = ctx.catch();
    let lines = code.lines().count().max(1) as u64;
    let Some(obj) = value.as_object().cloned() else {
        let message = if let Some(s) = value.as_string() {
            s.to_string().unwrap_or_default()
        } else if value.is_null() || value.is_undefined() {
            "the script failed (out of memory?)".to_string()
        } else {
            ctx.json_stringify(value.clone()).ok().flatten().and_then(|s| s.to_string().ok()).unwrap_or_default()
        };
        return Thrown { message, line: None, call: None };
    };
    let text = |o: &Object<'js>, k: &str| -> Option<String> {
        let v: JsValue = o.get(k).ok()?;
        if v.is_undefined() || v.is_null() {
            return None;
        }
        v.as_string().and_then(|s| s.to_string().ok())
    };
    let message = text(&obj, "message").unwrap_or_else(|| {
        ctx.json_stringify(value.clone()).ok().flatten().and_then(|s| s.to_string().ok()).unwrap_or_default()
    });
    let stack = text(&obj, "stack").unwrap_or_default();
    let line = user_line(&stack)
        .or_else(|| obj.get::<_, JsValue>("lineNumber").ok().and_then(|v| v.as_number()).map(|n| n as u64));
    let line = line.map(|l| l.clamp(1, lines));
    let call = if text(&obj, "name").as_deref() == Some("IfaError") {
        let cmd = text(&obj, "cmd");
        let result = obj
            .get::<_, JsValue>("result")
            .ok()
            .and_then(|r| ctx.json_stringify(r).ok().flatten())
            .and_then(|s| s.to_string().ok())
            .and_then(|s| serde_json::from_str::<Value>(&s).ok())
            .filter(Value::is_object);
        cmd.zip(result)
    } else {
        None
    };
    Thrown { message, line, call }
}

/// The first `script.js:<line>` in a stack text.
pub(super) fn user_line(stack: &str) -> Option<u64> {
    let mut rest = stack;
    let tag = format!("{USER_FILE}:");
    while let Some(i) = rest.find(&tag) {
        let after = &rest[i + tag.len()..];
        let digits: String = after.chars().take_while(char::is_ascii_digit).collect();
        if let Ok(n) = digits.parse() {
            return Some(n);
        }
        rest = after;
    }
    None
}
