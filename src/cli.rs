//! The `ifa` command line: parse, select the phone, build the request, send
//! it to the phone's daemon (or answer locally), print one result.

pub mod args;
mod phones;
pub mod request;
mod setup;
pub mod wire;

use std::io::{IsTerminal, Write};
use std::sync::OnceLock;
use std::time::Instant;

use clap::Parser;
use serde_json::{Value, json};

use crate::reply::{Fail, Fields, Res, exit_code, success};
use crate::usbmux::{chosen_lenient, select_phone};
use args::{Cli, Command};

static START: OnceLock<Instant> = OnceLock::new();

/// Milliseconds since this process started its work.
pub fn elapsed_ms() -> u64 {
    START.get_or_init(Instant::now).elapsed().as_millis() as u64
}

/// When this process started its work.
pub fn process_start() -> Instant {
    *START.get_or_init(Instant::now)
}

/// The binary's entry point; the process exit code.
pub fn main() -> i32 {
    START.get_or_init(Instant::now);
    let cli = match Cli::try_parse() {
        Ok(c) => c,
        Err(e) => {
            let _ = e.print();
            return e.exit_code();
        }
    };
    let rt = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("ifa: {e}");
            return 1;
        }
    };
    if matches!(cli.command, Command::Daemon) {
        return match rt.block_on(select_phone(cli.udid())) {
            Ok(udid) => {
                drop(rt);
                crate::daemon::main(&udid)
            }
            Err(f) => print_result("daemon", &f.to_json(elapsed_ms()), false),
        };
    }
    let is_mcp = matches!(cli.command, Command::Mcp { .. });
    let code = rt.block_on(run(cli));
    if is_mcp {
        // The stdin reader may still be blocked in a read; do not wait for it.
        rt.shutdown_background();
    }
    code
}

/// Print a result as JSON (pretty on a terminal) or as text; its exit code.
pub fn print_result(cmd: &str, v: &Value, human: bool) -> i32 {
    let text = if human { crate::human::render(cmd, v) } else { json_text(v, std::io::stdout().is_terminal()) };
    let mut out = std::io::stdout().lock();
    let _ = writeln!(out, "{text}");
    let _ = out.flush();
    exit_code(v)
}

pub fn json_text(v: &Value, pretty: bool) -> String {
    if pretty { serde_json::to_string_pretty(v).unwrap_or_default() } else { v.to_string() }
}

fn fail_json(f: &Fail) -> Value {
    f.to_json(elapsed_ms())
}

async fn run(cli: Cli) -> i32 {
    let human = cli.human;
    let name = cli.command.name();
    let flag = cli.udid().map(str::to_string);
    let flag = flag.as_deref();
    let v = match &cli.command {
        Command::Devices => {
            let selected = chosen_lenient(flag);
            local(wire::devices(selected).await)
        }
        Command::Scripts => local(Ok(crate::scripts::listing())),
        Command::Diagnose { output, wifi, duration, command_timeout, ifa_command } => {
            local(wire::diagnose(diagnose_request(flag, output, *wifi, *duration, *command_timeout, ifa_command)).await)
        }
        Command::Setup { fix_wifi } => return setup::run(flag, *fix_wifi).await,
        Command::Mcp { tools } => return mcp(flag, tools.as_deref()).await,
        Command::View { port, display } => return view(flag, *port, *display, human).await,
        Command::Stop => match select_phone(flag).await {
            Ok(udid) => {
                let stop = crate::client::stop(&udid).await;
                let mut v = json!({"ok": true, "outcome": "done", "elapsed_ms": elapsed_ms(),
                    "stopped": stop == crate::client::Stop::Stopped});
                if stop == crate::client::Stop::StillRunning {
                    v["still_running"] = json!(true);
                }
                v
            }
            Err(f) => fail_json(&f),
        },
        Command::Connect { ip } => match select_phone(flag).await {
            Ok(udid) => local(crate::client::connect_wifi(&udid, ip).await),
            Err(f) => fail_json(&f),
        },
        Command::Daemon => unreachable!("handled before the runtime runs"),
        run @ Command::Run { phones: Some(list), .. } => phones::run(flag, list, run).await,
        other => send(flag, other).await,
    };
    print_result(name, &v, human)
}

fn local(r: Res<Fields>) -> Value {
    crate::reply::envelope(r, elapsed_ms())
}

/// The request for `diagnose`, which refuses a nested command itself.
fn diagnose_request(
    flag: Option<&str>,
    output: &Option<String>,
    wifi: bool,
    duration: u64,
    command_timeout: u64,
    command: &[String],
) -> wire::Diagnose {
    let name =
        output.clone().unwrap_or_else(|| request::default_diagnose_name(crate::clock::unix_now(), std::process::id()));
    wire::Diagnose {
        output: crate::paths::absolute(&name),
        wifi,
        duration_secs: duration,
        command_timeout_secs: command_timeout,
        command: command.to_vec(),
        selected: chosen_lenient(flag),
    }
}

/// A daemon command: select the phone, build the request, send it.
async fn send(flag: Option<&str>, command: &Command) -> Value {
    let udid = match select_phone(flag).await {
        Ok(u) => u,
        Err(f) => return fail_json(&f),
    };
    let (cmd, args) = match request::build(command, crate::clock::unix_now()) {
        Some(Ok(r)) => r,
        Some(Err(f)) => return fail_json(&f),
        None => return fail_json(&Fail::invalid(format!("`{}` is not a phone command", command.name()))),
    };
    if cmd == "doctor"
        && let Some(f) = crate::doctor::config_failure(&udid)
    {
        return local(Ok(f));
    }
    crate::client::forward(&udid, &cmd, args, flag.is_none(), process_start()).await
}

async fn mcp(flag: Option<&str>, tools: Option<&str>) -> i32 {
    // Several phones and no choice: start without a default; each call
    // then names its phone with `udid` (mcp.md).
    let default = match select_phone(flag).await {
        Ok(u) => Some(u),
        Err(f) if f.code == crate::codes::MULTIPLE_DEVICES => None,
        Err(f) => return print_result("mcp", &fail_json(&f), false),
    };
    match crate::mcp::serve(default, tools).await {
        Ok(()) => 0,
        Err(e) => {
            eprintln!("ifa mcp: {e}");
            1
        }
    }
}

/// `view`: listen, print the page's URL, serve until Ctrl-C.
async fn view(flag: Option<&str>, port: u16, display: Option<i64>, human: bool) -> i32 {
    let started = async {
        let udid = select_phone(flag).await?;
        let (listener, token, url) = crate::viewer::listen(port).await?;
        Ok::<_, Fail>((udid, listener, token, url))
    };
    let (udid, listener, token, url) = match started.await {
        Ok(x) => x,
        Err(f) => return print_result("view", &fail_json(&f), human),
    };
    if human {
        println!("Watching {udid} at {url}\nPress Ctrl-C to stop.");
        let _ = std::io::stdout().flush();
    } else {
        print_result("view", &ok_fields(crate::reply::obj([("udid", json!(udid)), ("url", json!(url))])), false);
    }
    crate::viewer::serve(listener, token, udid, display).await;
    0
}

/// Success envelope with the process's elapsed time.
pub fn ok_fields(fields: Fields) -> Value {
    success(fields, elapsed_ms())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn json_forms() {
        let v = json!({"ok": true, "a": [1, 2]});
        assert_eq!(json_text(&v, false), r#"{"ok":true,"a":[1,2]}"#);
        assert!(json_text(&v, true).contains('\n'));
    }
}
