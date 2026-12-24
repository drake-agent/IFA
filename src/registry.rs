//! The one command table. Each entry carries everything the rest of ifa
//! needs to know about a command: its budget, the code that runs it, its
//! argument keys, whether it sends input or needs the launched app in front,
//! its script global and whether it is an MCP tool. The daemon's dispatch,
//! the strict argument checks, the script globals, the script and batch
//! input/front-app rules and the MCP checks are all read from here.
//!
//! How to add a command: one entry in `COMMANDS` and its handler file. A
//! handler that checks its keys strictly owns the key list (`.args` names
//! it); the registry depends on the handlers, never the reverse.

use std::future::Future;
use std::pin::Pin;
use std::time::Duration;

use serde_json::{Value, json};

use crate::actions;
use crate::ctx::Ctx;
use crate::reply::{Fields, Res};

/// A running phone command.
pub type Pending<'a> = Pin<Box<dyn Future<Output = Res<Fields>> + Send + 'a>>;
/// The code of a phone command: its context and its `args`.
pub type Handler = for<'a> fn(&'a mut Ctx, Value) -> Pending<'a>;

/// What runs a command.
#[derive(Clone, Copy)]
pub enum Run {
    /// A phone command, run on the daemon's phone context (and from scripts
    /// and batches when it has a script global).
    Phone(Handler),
    // Answered by the daemon itself.
    Ping,
    Shutdown,
    Status,
    Batch,
    Script,
    DropTunnel,
    MediaStatus,
    /// The live view: a reply line, then frames on the same connection.
    View,
}

/// Who may call a command.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Reach {
    /// A daemon request.
    Daemon,
    /// A daemon request only when `IFA_DEBUG=1`.
    Debug,
    /// Only from a script or a batch step (no daemon request, no budget).
    Script,
}

/// Whether a call counts in a script's or a batch's `inputs_sent`
/// (scripting.md §1.4, §2.3).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Input {
    /// Never sends input.
    No,
    /// Sends input: counted when it succeeds or its outcome is `done`/`unknown`.
    Sends,
    /// As `Sends`, and also counted on any failure except `invalid_argument`
    /// (it may have scrolled before failing).
    SendsEvenFailing,
}

/// How a script global turns its JS arguments into the call's arguments
/// (scripting.md §1.2). The names are the prelude's makers.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Shape {
    /// `(opts) => call(cmd, {...opts})`
    Opts,
    /// `(x, opts) => call(cmd, {...opts, <key>: x})`
    First(&'static str),
    /// `(x, opts) => call(cmd, {...opts, <key>: String(x)})`
    FirstText(&'static str),
    /// `(how, opts)`: a string goes under `<key>`, an object is merged in.
    Merged(&'static str),
    /// `() => call(cmd, {})`
    NoArgs,
    /// `(spec) => call(cmd, {...spec}).value`
    Value,
}

/// A script global: its JS name and how it builds the call.
#[derive(Clone, Copy)]
pub struct Global {
    pub name: &'static str,
    pub shape: Shape,
    /// The code a script call runs instead of the command's own (`tap`
    /// waits for its target and lets it settle first).
    pub run: Option<Handler>,
    /// Keys a script call takes besides the command's own.
    pub extra_args: &'static [&'static str],
}

/// One command.
#[derive(Clone, Copy)]
pub struct Command {
    pub name: &'static str,
    pub reach: Reach,
    pub budget_secs: u64,
    pub run: Run,
    /// Every argument key the command takes. For commands that check their
    /// arguments strictly (`actions::strict`), the only keys accepted.
    pub args: &'static [&'static str],
    /// Keys the daemon takes that the MCP tool's schema does not offer.
    pub not_in_mcp: &'static [&'static str],
    pub input: Input,
    /// A script or batch must find the launched app in front first (§1.4).
    pub front: bool,
    pub global: Option<Global>,
    /// `ifa_<name>` is an MCP tool.
    pub tool: bool,
}

/// Budget for any name not listed.
pub const DEFAULT_BUDGET_SECS: u64 = 90;

const fn cmd(name: &'static str, run: Run) -> Command {
    Command {
        name,
        reach: Reach::Daemon,
        budget_secs: DEFAULT_BUDGET_SECS,
        run,
        args: &[],
        not_in_mcp: &[],
        input: Input::No,
        front: false,
        global: None,
        tool: false,
    }
}

impl Command {
    const fn budget(self, budget_secs: u64) -> Command {
        Command { budget_secs, ..self }
    }
    const fn reach(self, reach: Reach) -> Command {
        Command { reach, ..self }
    }
    const fn args(self, args: &'static [&'static str]) -> Command {
        Command { args, ..self }
    }
    const fn not_in_mcp(self, not_in_mcp: &'static [&'static str]) -> Command {
        Command { not_in_mcp, ..self }
    }
    const fn input(self, input: Input) -> Command {
        Command { input, ..self }
    }
    const fn front(self) -> Command {
        Command { front: true, ..self }
    }
    const fn tool(self) -> Command {
        Command { tool: true, ..self }
    }
    const fn global(self, name: &'static str, shape: Shape) -> Command {
        Command { global: Some(Global { name, shape, run: None, extra_args: &[] }), ..self }
    }
    const fn scripted(self, run: Handler, extra_args: &'static [&'static str]) -> Command {
        match self.global {
            Some(g) => Command { global: Some(Global { run: Some(run), extra_args, ..g }), ..self },
            None => self,
        }
    }
}

/// `Run::Phone` for an `async fn(&mut Ctx, Value) -> Res<Fields>`.
macro_rules! phone {
    ($f:path) => {{
        fn handler(ctx: &mut Ctx, args: Value) -> Pending<'_> {
            Box::pin($f(ctx, args))
        }
        handler as Handler
    }};
}

/// Every command. Daemon commands come first, in the order of
/// `daemon_budget.txt`; the script-only calls follow.
pub const COMMANDS: &[Command] = &[
    cmd("ping", Run::Ping),
    cmd("shutdown", Run::Shutdown),
    cmd("read", Run::Phone(phone!(actions::read)))
        .args(actions::READ_ARGS)
        .not_in_mcp(&["raw"])
        .global("read", Shape::Opts)
        .tool(),
    cmd("find", Run::Phone(phone!(actions::find)))
        .args(actions::FIND_ARGS)
        .global("find", Shape::First("selector"))
        .tool(),
    cmd("tap", Run::Phone(phone!(actions::tap)))
        .args(actions::TAP_ARGS)
        .input(Input::Sends)
        .front()
        .global("tap", Shape::First("target"))
        .scripted(phone!(actions::tap_scripted), actions::TAP_SCRIPT_ARGS)
        .tool(),
    cmd("swipe", Run::Phone(phone!(actions::swipe)))
        .args(actions::SWIPE_ARGS)
        .input(Input::Sends)
        .front()
        .global("swipe", Shape::Merged("direction"))
        .tool(),
    cmd("pinch", Run::Phone(phone!(actions::pinch)))
        .args(actions::PINCH_ARGS)
        .input(Input::Sends)
        .front()
        .global("pinch", Shape::Merged("direction"))
        .tool(),
    cmd("scroll", Run::Phone(phone!(actions::scroll)))
        .args(actions::SCROLL_ARGS)
        .input(Input::SendsEvenFailing)
        .front()
        .global("scroll", Shape::First("direction"))
        .tool(),
    cmd("type", Run::Phone(phone!(crate::typing::run)))
        .args(crate::typing::ARGS)
        .input(Input::Sends)
        .front()
        .global("type", Shape::FirstText("text"))
        .tool(),
    cmd("key", Run::Phone(phone!(actions::key)))
        .args(actions::KEY_ARGS)
        .input(Input::Sends)
        .front()
        .global("key", Shape::First("key"))
        .tool(),
    cmd("button", Run::Phone(phone!(actions::button)))
        .args(actions::BUTTON_ARGS)
        .input(Input::Sends)
        .front()
        .global("button", Shape::First("button"))
        .tool(),
    cmd("launch", Run::Phone(phone!(actions::launch)))
        .args(actions::LAUNCH_ARGS)
        .input(Input::Sends)
        .global("launch", Shape::First("app"))
        .tool(),
    cmd("apps", Run::Phone(phone!(actions::apps))).global("apps", Shape::NoArgs).tool(),
    cmd("screenshot", Run::Phone(phone!(Ctx::screenshot))).args(&["path"]).tool(),
    cmd("batch", Run::Batch).budget(600).args(&["steps", "check_ready"]).tool(),
    cmd("script", Run::Script)
        .budget(900)
        .args(&["code", "args", "script", "source", "check_ready"])
        .not_in_mcp(&["script", "source"])
        .tool(),
    cmd("doctor", Run::Phone(phone!(crate::doctor::run))).budget(120).args(&["no_touch_test", "fix_wifi"]).tool(),
    cmd("ready", Run::Phone(phone!(crate::ready::run))).tool(),
    cmd("dnd", Run::Phone(phone!(crate::dnd::run))).args(crate::dnd::ARGS).tool(),
    cmd("syslog", Run::Phone(phone!(Ctx::syslog)))
        .args(&[
            "action",
            "app",
            "process",
            "pid",
            "level",
            "buffer_entries",
            "buffer_mb",
            "output",
            "max_mb",
            "after",
            "grep",
            "max",
        ])
        .global("syslog", Shape::First("action"))
        .tool(),
    cmd("record", Run::Phone(phone!(Ctx::record)))
        .args(&["action", "path", "display"])
        .global("record", Shape::First("action"))
        .tool(),
    cmd("view", Run::View).args(&["display"]),
    cmd("record_script", Run::Phone(phone!(crate::scripts::record))).args(crate::scripts::RECORD_ARGS).tool(),
    cmd("status", Run::Status),
    cmd("debug_drop_tunnel", Run::DropTunnel).reach(Reach::Debug),
    cmd("debug_media_status", Run::MediaStatus).reach(Reach::Debug),
    cmd("wait_for", Run::Phone(phone!(actions::wait_for)))
        .reach(Reach::Script)
        .args(&["selector", "timeout_ms"])
        .global("waitFor", Shape::First("selector")),
    cmd("read_field", Run::Phone(phone!(actions::read_field)))
        .reach(Reach::Script)
        .args(&["selector", "take", "regex", "timeout_ms"])
        .front()
        .global("readField", Shape::Value),
    cmd("read_list", Run::Phone(phone!(crate::listread::run)))
        .reach(Reach::Script)
        .args(&["row", "columns", "key", "group", "stop_below", "until", "direction", "max_scrolls", "limit", "name"])
        .input(Input::SendsEvenFailing)
        .front()
        .global("readList", Shape::Opts),
];

/// The command of this name.
pub fn command(name: &str) -> Option<&'static Command> {
    COMMANDS.iter().find(|c| c.name == name)
}

/// The command a daemon request names, if this daemon serves it.
pub fn daemon_command(name: &str, debug: bool) -> Option<&'static Command> {
    command(name).filter(|c| c.reach == Reach::Daemon || (debug && c.reach == Reach::Debug))
}

/// The argument keys of a command (empty for a name that is not one).
pub fn args_of(name: &str) -> &'static [&'static str] {
    command(name).map_or(&[], |c| c.args)
}

/// The code a script or batch call runs; `None` when scripts cannot call it.
pub fn script_handler(name: &str) -> Option<Handler> {
    let c = command(name)?;
    let g = c.global?;
    match (g.run, c.run) {
        (Some(h), _) | (None, Run::Phone(h)) => Some(h),
        _ => None,
    }
}

fn is_zero_count(v: Option<&Value>) -> bool {
    match v {
        Some(Value::Number(n)) => n.as_u64() == Some(0),
        Some(Value::String(s)) => s.trim().parse::<u64>().ok() == Some(0),
        _ => false,
    }
}

/// Whether `cmd` with `args` can send device input.
/// `read_list` with `max_scrolls == 0` only reads the current screen and sends no input.
pub(crate) fn command_sends_input(cmd: &str, args: &Value) -> bool {
    if cmd == "read_list" && is_zero_count(args.get("max_scrolls")) {
        return false;
    }
    input_of(cmd) != Input::No
}

pub(crate) fn map_sends_input(cmd: &str, args: &serde_json::Map<String, Value>) -> bool {
    if cmd == "read_list" && is_zero_count(args.get("max_scrolls")) {
        return false;
    }
    input_of(cmd) != Input::No
}

/// Run a phone command; for input commands, enforce human-takeover pause both
/// before and after the handler runs, and settle the outcome on real inputs sent.
pub async fn on_phone(ctx: &mut Ctx, cmd: &str, handler: Handler, args: Value) -> Res<Fields> {
    let enforces_pause = command_sends_input(cmd, &args) || cmd == "dnd" || cmd == "doctor";
    if enforces_pause {
        ctx.session.check_pause()?;
    }
    let before = ctx.session.inputs();
    let result = handler(ctx, args).await;
    if enforces_pause && let Err(f) = ctx.session.check_pause() {
        let mut merged = match result {
            Err(existing) if existing.code == crate::codes::PAUSED_FOR_HUMAN => existing,
            Err(existing) => {
                let mut m = f;
                if let Some(cr) = existing.extra.get("clipboard_restored") {
                    m = m.with("clipboard_restored", cr.clone());
                }
                m
            }
            Ok(fields) => {
                let mut m = f;
                if let Some(cr) = fields.get("clipboard_restored") {
                    m = m.with("clipboard_restored", cr.clone());
                }
                m
            }
        };
        if ctx.session.clipboard_unrestored() {
            merged = merged.with("clipboard_restored", false);
        }
        return ctx.session.settle(before, Err(merged));
    }
    ctx.session.settle(before, result)
}

/// A call from a script or a batch step: any command with a script global,
/// run by its script handler.
pub async fn script_call(ctx: &mut Ctx, cmd: &str, args: Value) -> Res<Fields> {
    let r = match script_handler(cmd) {
        Some(handler) => on_phone(ctx, cmd, handler, args).await,
        None => Err(crate::reply::Fail::invalid(format!("unknown command `{cmd}`"))),
    };
    // A call may have reconnected: end at once what ran on the dropped
    // tunnel, so the next call sees it ended with the reset's reason.
    ctx.after_reset().await;
    r
}

/// Whether a call sends input, or may have (§1.4).
pub fn input_of(name: &str) -> Input {
    command(name).map_or(Input::No, |c| c.input)
}

/// Whether a script call must find the launched app in front (§1.4).
pub fn front_checked(name: &str) -> bool {
    command(name).is_some_and(|c| c.front)
}

/// The script globals that send a call, for the prelude: a JSON list of
/// `[global, call, maker, key]`.
pub fn script_globals() -> Value {
    let rows: Vec<Value> = COMMANDS
        .iter()
        .filter_map(|c| {
            let g = c.global?;
            let (maker, key) = match g.shape {
                Shape::Opts => ("opts", None),
                Shape::First(k) => ("first", Some(k)),
                Shape::FirstText(k) => ("firstText", Some(k)),
                Shape::Merged(k) => ("merged", Some(k)),
                Shape::NoArgs => ("noArgs", None),
                Shape::Value => ("value", None),
            };
            Some(json!([g.name, c.name, maker, key]))
        })
        .collect();
    Value::Array(rows)
}

pub fn budget_secs(name: &str) -> u64 {
    command(name).filter(|c| c.reach != Reach::Script).map_or(DEFAULT_BUDGET_SECS, |c| c.budget_secs)
}

pub fn budget(name: &str) -> Duration {
    Duration::from_secs(budget_secs(name))
}

/// MCP tools in canonical order (also the `tools/list` order). `devices`,
/// `connect`, `run` and `scripts` are answered by the MCP process or map to
/// `script`.
pub const TOOLS: &[&str] = &[
    "ifa_devices",
    "ifa_connect",
    "ifa_read",
    "ifa_find",
    "ifa_tap",
    "ifa_swipe",
    "ifa_pinch",
    "ifa_scroll",
    "ifa_type",
    "ifa_key",
    "ifa_button",
    "ifa_launch",
    "ifa_apps",
    "ifa_dnd",
    "ifa_syslog",
    "ifa_screenshot",
    "ifa_record",
    "ifa_record_script",
    "ifa_batch",
    "ifa_script",
    "ifa_run",
    "ifa_scripts",
    "ifa_doctor",
    "ifa_ready",
];

/// A batch step kind: the call it sends and whether the front-app check
/// runs before it (scripting.md §2.3).
#[derive(Clone, Copy, Debug)]
pub struct StepKind {
    pub kind: &'static str,
    pub call: Option<&'static str>,
    pub front: bool,
}

const fn step(kind: &'static str, call: Option<&'static str>) -> StepKind {
    StepKind { kind, call, front: true }
}

/// Batch step kinds in canonical order. Every kind but `wait_for` runs the
/// front-app check; a kind counts in `inputs_sent` when its call sends input.
pub const STEPS: &[StepKind] = &[
    step("launch", Some("launch")),
    StepKind { front: false, ..step("wait_for", Some("wait_for")) },
    step("tap", Some("tap")),
    step("type", Some("type")),
    step("swipe", Some("swipe")),
    step("pinch", Some("pinch")),
    step("scroll_until", Some("scroll")),
    step("read_field", Some("read_field")),
    step("read_list", Some("read_list")),
    step("assert", Some("wait_for")),
    step("button", Some("button")),
    step("key", Some("key")),
    step("sleep", None),
];

/// The step kind of this name.
pub fn step_kind(kind: &str) -> Option<&'static StepKind> {
    STEPS.iter().find(|s| s.kind == kind)
}

impl StepKind {
    /// A successful step of this kind counts in the batch's `inputs_sent`.
    pub fn sends_input(&self) -> bool {
        self.call.is_some_and(|c| input_of(c) != Input::No)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    fn daemon_commands() -> Vec<&'static Command> {
        COMMANDS.iter().filter(|c| c.reach != Reach::Script).collect()
    }

    #[test]
    fn budgets_match_the_acceptance_list() {
        let text = include_str!("../spec/acceptance-data/daemon_budget.txt");
        let lines: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        assert_eq!(lines.len(), 27);
        for line in &lines {
            let (name, secs) = line.split_once(' ').unwrap();
            assert_eq!(format!("{}s", budget_secs(name)), secs, "{name}");
        }
        let daemon = daemon_commands();
        let names: Vec<&str> = lines.iter().take(daemon.len()).map(|l| l.split(' ').next().unwrap()).collect();
        assert_eq!(names, daemon.iter().map(|c| c.name).collect::<Vec<_>>());
        // Script-only calls follow the daemon commands and have no budget line.
        let first_script = COMMANDS.iter().position(|c| c.reach == Reach::Script).unwrap();
        assert_eq!(first_script, daemon.len());
    }

    #[test]
    fn step_kinds_match_the_acceptance_list() {
        let text = include_str!("../spec/acceptance-data/step_kinds.txt");
        let kinds: Vec<&str> = text.lines().filter(|l| !l.trim().is_empty()).collect();
        assert_eq!(kinds, STEPS.iter().map(|s| s.kind).collect::<Vec<_>>());
        for s in STEPS {
            if let Some(call) = s.call {
                assert!(script_handler(call).is_some(), "step {} sends `{call}`, which scripts cannot call", s.kind);
            }
        }
    }

    #[test]
    fn every_forwarded_tool_is_a_command() {
        // Answered by the MCP process, or mapped to `script`.
        const LOCAL_TOOLS: &[&str] = &["ifa_devices", "ifa_connect", "ifa_run", "ifa_scripts"];
        for t in TOOLS {
            let name = t.strip_prefix("ifa_").unwrap();
            if !LOCAL_TOOLS.contains(t) {
                assert!(command(name).is_some_and(|c| c.tool && c.reach == Reach::Daemon), "{t}");
            }
        }
        for c in COMMANDS.iter().filter(|c| c.tool) {
            assert!(TOOLS.contains(&format!("ifa_{}", c.name).as_str()), "{} is a tool but not listed", c.name);
        }
    }

    /// A new command needs only its entry here and its handler: every entry
    /// is dispatched by the daemon or by scripts, and runs some code.
    #[test]
    fn every_command_is_dispatched() {
        let names: BTreeSet<&str> = COMMANDS.iter().map(|c| c.name).collect();
        assert_eq!(names.len(), COMMANDS.len(), "a name is listed twice");
        for c in COMMANDS {
            match c.reach {
                Reach::Daemon => assert!(daemon_command(c.name, false).is_some(), "{}", c.name),
                Reach::Debug => {
                    assert!(daemon_command(c.name, false).is_none(), "{}", c.name);
                    assert!(daemon_command(c.name, true).is_some(), "{}", c.name);
                }
                Reach::Script => {
                    assert!(daemon_command(c.name, true).is_none(), "{}", c.name);
                    assert!(script_handler(c.name).is_some(), "{} has no script handler", c.name);
                }
            }
            if c.global.is_some() {
                assert!(script_handler(c.name).is_some(), "{} has a global but no phone handler", c.name);
            }
            if c.input != Input::No || c.front {
                assert!(c.global.is_some(), "{}: input/front rules only apply to script calls", c.name);
            }
        }
        let globals: BTreeSet<&str> = COMMANDS.iter().filter_map(|c| c.global.map(|g| g.name)).collect();
        assert_eq!(globals.len(), COMMANDS.iter().filter(|c| c.global.is_some()).count(), "a global is listed twice");
        assert!(daemon_command("no_such_command", true).is_none());
    }

    /// The whitespace-joined text of the spec.
    fn spec() -> String {
        include_str!("../spec/scripting.md").split_whitespace().collect::<Vec<_>>().join(" ")
    }

    /// The backticked names in the spec text between `start` and `end`.
    fn names_between(text: &str, start: &str, end: &str) -> BTreeSet<String> {
        let from = text.find(start).unwrap_or_else(|| panic!("spec text `{start}` is gone")) + start.len();
        let to = from + text[from..].find(end).unwrap_or_else(|| panic!("spec text `{end}` is gone"));
        text[from..to].split('`').skip(1).step_by(2).map(str::to_string).collect()
    }

    fn set(names: impl Iterator<Item = &'static str>) -> BTreeSet<String> {
        names.map(str::to_string).collect()
    }

    /// scripting.md §1.4: the calls front-checked, the calls counted as input,
    /// and the two counted even when they fail.
    #[test]
    fn script_rules_are_the_spec_lists() {
        let s = spec();
        let front = names_between(&s, "Before each of", "the latest reading must list");
        assert_eq!(front, set(COMMANDS.iter().filter(|c| c.front).map(|c| c.name)));
        let unchecked = names_between(&s, "banners and Focus, and a screen summary of 6 labels.", "are not checked");
        let scriptable = set(COMMANDS.iter().filter(|c| c.global.is_some()).map(|c| c.name));
        assert_eq!(front.union(&unchecked).cloned().collect::<BTreeSet<_>>(), scriptable);
        let input = names_between(&s, "calls that sent input or may have:", "— counted when");
        assert_eq!(input, set(COMMANDS.iter().filter(|c| c.input != Input::No).map(|c| c.name)));
        let failing = names_between(&s, "counted when the result is", "are also counted when they fail");
        let failing: BTreeSet<String> = failing.into_iter().filter(|n| command(n).is_some()).collect();
        assert_eq!(failing, set(COMMANDS.iter().filter(|c| c.input == Input::SendsEvenFailing).map(|c| c.name)));
        let never = names_between(&s, "A call cut off by the time limit counts if it is one of these.", "never count");
        assert_eq!(input.union(&never).cloned().collect::<BTreeSet<_>>(), scriptable);
    }

    /// scripting.md §2.3: the kinds that count as input, and the front-app
    /// check before every kind but `wait_for`.
    #[test]
    fn batch_rules_are_the_spec_lists() {
        let s = spec();
        let input = names_between(&s, "Batch `inputs_sent` counts successful", "steps, plus");
        assert_eq!(input, set(STEPS.iter().filter(|k| k.sends_input()).map(|k| k.kind)));
        let unchecked = names_between(&s, "evaluate `when`, then — except for", "— the front-app check");
        assert_eq!(unchecked, set(STEPS.iter().filter(|k| !k.front).map(|k| k.kind)));
    }

    /// scripting.md §1.2: the globals and the calls they send.
    #[test]
    fn script_globals_are_the_spec_table() {
        let text = include_str!("../spec/scripting.md");
        let table = &text[text.find("| Global | Call sent").unwrap()..text.find("`log`, `output`, `sleep`").unwrap()];
        let mut want = BTreeSet::new();
        for row in table.lines().skip(2) {
            let cells: Vec<&str> = row.split('|').map(str::trim).collect();
            if cells.len() < 3 || cells[2].starts_with("none") {
                continue;
            }
            let global = cells[1].trim_matches('`').split('(').next().unwrap().to_string();
            let call = cells[2].split('`').nth(1).unwrap().to_string();
            want.insert((global, call));
        }
        let got: BTreeSet<(String, String)> =
            COMMANDS.iter().filter_map(|c| c.global.map(|g| (g.name.to_string(), c.name.to_string()))).collect();
        assert_eq!(got, want);
    }

    /// The MCP schema of every forwarded tool offers exactly the command's
    /// argument keys (less the ones kept from MCP).
    #[test]
    fn mcp_schemas_offer_the_command_arguments() {
        for c in COMMANDS.iter().filter(|c| c.tool) {
            let tool = format!("ifa_{}", c.name);
            let (_, schema) = crate::mcp::tools::tool(&tool).unwrap();
            let props: BTreeSet<&str> = schema["properties"].as_object().unwrap().keys().map(String::as_str).collect();
            let args: BTreeSet<&str> = c.args.iter().filter(|a| !c.not_in_mcp.contains(a)).copied().collect();
            assert_eq!(props, args, "{tool}");
        }
    }
}
