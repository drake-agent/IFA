//! The command line: every command, flag and positional argument.

use clap::{Args, Parser, Subcommand};

use crate::addr::parse_ip;

const AFTER_HELP: &str = "\
Output is one JSON object per call (pretty on a terminal, one line otherwise); add --human for plain text.

Exit codes:
  0  ok
  1  failed, and nothing was sent to the phone (safe to retry)
  2  outcome unknown: input may have reached the phone; read the screen before trying again";

#[derive(Debug, Parser)]
#[command(
    name = "ifa",
    version,
    about = "Read and operate a real iPhone: accessibility tree, touch, keys, media, logs, scripts"
)]
#[command(after_help = AFTER_HELP)]
pub struct Cli {
    /// The phone to use (default: IFA_UDID, then `udid` in config.toml, then the only connected phone)
    #[arg(long, global = true, value_name = "UDID", display_order = 900)]
    pub udid: Option<String>,

    /// Print the result as text for a person instead of JSON
    #[arg(long, global = true, display_order = 901)]
    pub human: bool,

    /// JSON output (the default; accepted for compatibility)
    #[arg(long, global = true, hide = true)]
    pub json: bool,

    #[command(subcommand)]
    pub command: Command,
}

impl Cli {
    /// `--udid`, an empty value counting as absent.
    pub fn udid(&self) -> Option<&str> {
        self.udid.as_deref().filter(|u| !u.is_empty())
    }
}

#[derive(Debug, Subcommand)]
pub enum Command {
    /// List connected phones and whether each is ready
    Devices,

    /// Check a paired phone at an IP address and remember the address
    Connect {
        /// The phone's IP address (link-local IPv6 needs %<interface number>)
        #[arg(long, required = true, value_parser = parse_ip)]
        ip: String,
    },

    /// Collect a diagnostics file to attach to an issue
    Diagnose {
        /// Where to write the report (default: a new file in this folder)
        #[arg(short, long)]
        output: Option<String>,
        /// Also watch Wi-Fi discovery
        #[arg(long)]
        wifi: bool,
        /// Seconds to watch Wi-Fi discovery
        #[arg(long, default_value_t = 30, value_parser = clap::value_parser!(u64).range(1..=300))]
        duration: u64,
        /// Seconds the captured ifa command may run
        #[arg(long, default_value_t = 120, value_parser = clap::value_parser!(u64).range(1..=900))]
        command_timeout: u64,
        /// An ifa command to run once and capture
        #[arg(last = true)]
        ifa_command: Vec<String>,
    },

    /// Walk through first-time setup until the phone is ready
    Setup {
        #[command(flatten)]
        repair: UsbRepair,
    },

    /// Check everything ifa needs on the phone
    Doctor {
        /// Skip the check that scrolls Settings down and back
        #[arg(long)]
        no_touch_test: bool,
        #[command(flatten)]
        repair: UsbRepair,
    },

    /// Read the screen's accessibility tree
    Read {
        /// Only the front app
        #[arg(long)]
        app: bool,
        #[command(flatten)]
        scope: ElementScope,
        /// Wait for identifiers (a little slower)
        #[arg(long)]
        full: bool,
        /// Add every raw attribute
        #[arg(long)]
        raw: bool,
        /// Accept a cached reading at most this many ms old
        #[arg(long)]
        max_age: Option<u64>,
    },

    /// List the elements a selector matches
    Find {
        /// What to look for
        selector: String,
        #[command(flatten)]
        scope: ElementScope,
    },

    /// Tap an element or a point
    Tap {
        /// A selector, or a point as x,y
        target: String,
        /// Hold for this many ms
        #[arg(long)]
        long: Option<u64>,
        /// Tap twice
        #[arg(long)]
        double: bool,
        /// Do not wait for the screen to settle afterwards
        #[arg(long)]
        no_wait: bool,
    },

    /// Swipe in a direction or between two points
    Swipe {
        /// up, down, left, right, or x1,y1,x2,y2
        direction: String,
        #[command(flatten)]
        timing: GestureTiming,
        /// Ease to a stop instead of flicking
        #[arg(long)]
        drag: bool,
    },

    /// Pinch, spread or rotate with two fingers
    Pinch {
        /// in or out
        direction: Option<String>,
        /// Scale factor (0.25 to 4)
        #[arg(long)]
        scale: Option<f64>,
        /// Rotation in degrees, clockwise (-180 to 180)
        #[arg(long, allow_negative_numbers = true)]
        rotate: Option<f64>,
        /// Centre: a selector or x,y (default: middle of the screen)
        #[arg(long)]
        at: Option<String>,
        #[command(flatten)]
        timing: GestureTiming,
    },

    /// Scroll once, or until an element shows
    Scroll {
        /// up or down
        direction: String,
        /// Keep scrolling until this selector is on screen
        #[arg(long)]
        until: Option<String>,
        /// Most scrolls when using --until
        #[arg(long)]
        max: Option<u32>,
    },

    /// Type text into the focused field
    Type {
        /// The text to paste
        #[arg(allow_hyphen_values = true)]
        text: String,
        /// Empty the field first
        #[arg(long)]
        clear: bool,
        /// Press Return afterwards
        #[arg(long)]
        submit: bool,
    },

    /// Press a key or a key combination
    Key {
        /// Key name or combo
        key: String,
    },

    /// Press a hardware button
    Button {
        /// home, lock, volume_up or volume_down
        button: String,
    },

    /// Launch an app and check it came to the front
    Launch {
        /// Bundle id or app name
        app: String,
        /// Quit the running app first
        #[arg(long)]
        restart: bool,
        /// An environment variable for the new process (repeatable)
        #[arg(long, value_name = "K=V")]
        env: Vec<String>,
        /// Launch arguments for the new process
        #[arg(last = true)]
        arguments: Vec<String>,
    },

    /// List installed apps
    Apps,

    /// Save a PNG of the screen
    Screenshot {
        #[command(flatten)]
        file: OutputFile,
    },

    /// Record the screen to MP4
    Record {
        /// start, stop or status
        action: String,
        #[command(flatten)]
        file: OutputFile,
        /// Which display to record
        #[arg(long)]
        display: Option<i64>,
    },

    /// Run a JSON list of steps
    Batch {
        /// A JSON file, or - for stdin
        file: String,
    },

    /// Run a JavaScript file
    Script {
        /// A .js file, or - for stdin
        file: String,
        #[command(flatten)]
        script_args: ScriptArgs,
    },

    /// Run a saved script by name
    Run {
        /// The saved script's name
        name: String,
        #[command(flatten)]
        script_args: ScriptArgs,
    },

    /// List saved scripts
    Scripts,

    /// Serve the phone as MCP tools on stdio
    Mcp {
        /// Only these tools, comma separated
        #[arg(long)]
        tools: Option<String>,
    },

    /// Turn Do Not Disturb on or off
    Dnd {
        /// on, off or status
        action: String,
    },

    /// Capture the phone's log in the background
    Syslog {
        /// start, read, stop or status
        action: String,
        #[command(flatten)]
        capture: LogCapture,
        #[command(flatten)]
        query: LogQuery,
    },

    /// Stop the phone's background daemon
    Stop,

    /// Run the resident process for a phone
    #[command(hide = true)]
    Daemon,

    /// Send a raw command to the daemon
    #[command(hide = true)]
    Debug {
        /// Daemon command name
        command: String,
    },
}

// Plain comments on the flattened groups below: a doc comment on an `Args`
// struct can become the `about` of the command that flattens it.

// Repairs `setup` and `doctor` can make to the phone over USB.
#[derive(Debug, Args)]
pub struct UsbRepair {
    /// Turn on the phone's Wi-Fi connection flags over USB
    #[arg(long)]
    pub fix_wifi: bool,
}

// Which elements of the screen `read` and `find` consider.
#[derive(Debug, Args)]
pub struct ElementScope {
    /// Include elements that are off screen
    #[arg(long)]
    pub all: bool,
}

// Named arguments handed to a script by `script` and `run`.
#[derive(Debug, Args)]
pub struct ScriptArgs {
    /// An argument for the script (repeatable)
    #[arg(long = "arg", value_name = "K=V")]
    pub arg: Vec<String>,
}

// How long a `swipe` or `pinch` gesture lasts.
#[derive(Debug, Args)]
pub struct GestureTiming {
    /// Length of the gesture in ms
    #[arg(long)]
    pub duration: Option<u64>,
}

// The file `screenshot` and `record` write.
#[derive(Debug, Args)]
pub struct OutputFile {
    /// File to write (default: a new file in this folder)
    #[arg(short, long)]
    pub output: Option<String>,
}

// What a `syslog` capture keeps, and where it keeps it.
#[derive(Debug, Args)]
pub struct LogCapture {
    /// Keep entries of this process (repeatable)
    #[arg(long)]
    pub process: Vec<String>,
    /// Keep entries of this app (repeatable)
    #[arg(long)]
    pub app: Vec<String>,
    /// Ask the phone for this pid only
    #[arg(long)]
    pub pid: Option<u32>,
    /// Lowest level kept: debug, info, notice, error, fault
    #[arg(long)]
    pub level: Option<String>,
    /// Also write entries to this JSON Lines file
    #[arg(short, long)]
    pub output: Option<String>,
    /// Rotate the file at this many MB
    #[arg(long)]
    pub max_mb: Option<u64>,
    /// Most entries kept in memory
    #[arg(long)]
    pub buffer_entries: Option<u64>,
    /// Most MB kept in memory
    #[arg(long)]
    pub buffer_mb: Option<u64>,
}

// Which captured `syslog` entries are returned.
#[derive(Debug, Args)]
pub struct LogQuery {
    /// Only entries after this cursor
    #[arg(long)]
    pub after: Option<u64>,
    /// Only entries whose message matches this regex
    #[arg(long)]
    pub grep: Option<String>,
    /// Most entries returned
    #[arg(long)]
    pub max: Option<u64>,
}

impl Command {
    /// The name the command is called by.
    pub fn name(&self) -> &'static str {
        match self {
            Command::Devices => "devices",
            Command::Connect { .. } => "connect",
            Command::Diagnose { .. } => "diagnose",
            Command::Setup { .. } => "setup",
            Command::Doctor { .. } => "doctor",
            Command::Read { .. } => "read",
            Command::Find { .. } => "find",
            Command::Tap { .. } => "tap",
            Command::Swipe { .. } => "swipe",
            Command::Pinch { .. } => "pinch",
            Command::Scroll { .. } => "scroll",
            Command::Type { .. } => "type",
            Command::Key { .. } => "key",
            Command::Button { .. } => "button",
            Command::Launch { .. } => "launch",
            Command::Apps => "apps",
            Command::Screenshot { .. } => "screenshot",
            Command::Record { .. } => "record",
            Command::Batch { .. } => "batch",
            Command::Script { .. } => "script",
            Command::Run { .. } => "run",
            Command::Scripts => "scripts",
            Command::Mcp { .. } => "mcp",
            Command::Dnd { .. } => "dnd",
            Command::Syslog { .. } => "syslog",
            Command::Stop => "stop",
            Command::Daemon => "daemon",
            Command::Debug { .. } => "debug",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ip_forms() {
        assert_eq!(parse_ip("192.0.2.1").unwrap(), "192.0.2.1");
        assert_eq!(parse_ip("fe80::1%12").unwrap(), "fe80::1%12");
        assert_eq!(parse_ip("2001:db8::1").unwrap(), "2001:db8::1");
        assert_eq!(parse_ip("0.0.0.0").unwrap_err(), "use a unicast iPhone address");
        assert_eq!(parse_ip("224.0.0.1").unwrap_err(), "use a unicast iPhone address");
        assert_eq!(parse_ip("192.0.2.1%3").unwrap_err(), "an IPv4 address cannot have an interface scope");
        assert_eq!(
            parse_ip("fe80::1").unwrap_err(),
            "a link-local IPv6 address needs a numeric interface, e.g. fe80::1%12"
        );
        assert_eq!(
            parse_ip("fe80::1%en0").unwrap_err(),
            "a link-local IPv6 address needs a numeric interface, e.g. fe80::1%12"
        );
        assert!(parse_ip("not-an-ip").is_err());
    }

    #[test]
    fn parser_is_consistent() {
        use clap::CommandFactory;
        Cli::command().debug_assert();
    }
}
