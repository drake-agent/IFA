//! The command line: every command, flag and positional argument.

use clap::{Parser, Subcommand};

use crate::addr::parse_ip;
use crate::reply::Outcome;

fn after_help() -> String {
    format!(
        "\
Output is one JSON object per call (pretty on a terminal, one line otherwise); add --human for plain text.

Exit codes:
  0  ok
  1  failed: {} (when `outcome` is `not_sent`)
  2  outcome unknown: {}",
        Outcome::NotSent.meaning(),
        Outcome::Unknown.meaning()
    )
}

#[derive(Debug, Parser)]
#[command(
    name = "ifa",
    version,
    about = "Read and operate a real iPhone: accessibility tree, touch, keys, media, logs, scripts"
)]
#[command(after_help = after_help())]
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

// Declares the subcommands in one place. Each `Variant => "name"` entry becomes
// a variant carrying `#[command(name = "name")]` and the matching arm of
// `name()`. An optional `{ ... }` body makes it a struct variant; a field's
// `=> (...)` is passed through unchanged as that field's `#[arg(...)]`.
// Doc comments and other attributes on variants and fields are kept as written.
macro_rules! commands {
    (
        $(#[$enum_meta:meta])*
        $vis:vis enum $Enum:ident {
            $(
                $(#[$meta:meta])*
                $Variant:ident => $name:literal $({
                    $(
                        $(#[$field_meta:meta])*
                        $field:ident: $ty:ty $(=> ($($arg:tt)*))?
                    ),* $(,)?
                })?
            ),* $(,)?
        }
    ) => {
        $(#[$enum_meta])*
        $vis enum $Enum {
            $(
                $(#[$meta])*
                #[command(name = $name)]
                $Variant $({
                    $(
                        $(#[$field_meta])*
                        $(#[arg($($arg)*)])?
                        $field: $ty,
                    )*
                })?,
            )*
        }

        impl $Enum {
            /// The name the command is called by.
            pub fn name(&self) -> &'static str {
                match self {
                    $(Self::$Variant { .. } => $name,)*
                }
            }
        }
    };
}

commands! {
    #[derive(Debug, Subcommand)]
    pub enum Command {
        /// List connected phones and whether each is ready
        Devices => "devices",

        /// Check a paired phone at an IP address and remember the address
        Connect => "connect" {
            /// The phone's IP address (link-local IPv6 needs %<interface number>)
            ip: String => (long, required = true, value_parser = parse_ip),
        },

        /// Collect a diagnostics file to attach to an issue
        Diagnose => "diagnose" {
            /// Where to write the report (default: a new file in this folder)
            output: Option<String> => (short, long),
            /// Also watch Wi-Fi discovery
            wifi: bool => (long),
            /// Seconds to watch Wi-Fi discovery
            duration: u64 => (long, default_value_t = 30, value_parser = clap::value_parser!(u64).range(1..=300)),
            /// Seconds the captured ifa command may run
            command_timeout: u64 => (long, default_value_t = 120, value_parser = clap::value_parser!(u64).range(1..=900)),
            /// An ifa command to run once and capture
            ifa_command: Vec<String> => (last = true),
        },

        /// Walk through first-time setup until the phone is ready
        Setup => "setup" {
            /// Turn on the phone's Wi-Fi connection flags over USB
            fix_wifi: bool => (long),
        },

        /// Check everything ifa needs on the phone
        Doctor => "doctor" {
            /// Skip the check that scrolls Settings down and back
            no_touch_test: bool => (long),
            /// Turn on the phone's Wi-Fi connection flags over USB
            fix_wifi: bool => (long),
        },

        /// Check, without touching the phone, that it can run a scenario now
        Ready => "ready",

        /// Read the screen's accessibility tree
        Read => "read" {
            /// Only the front app
            app: bool => (long),
            /// Include elements that are off screen
            all: bool => (long),
            /// Wait for identifiers (a little slower)
            full: bool => (long),
            /// Add every raw attribute
            raw: bool => (long),
            /// Accept a cached reading at most this many ms old
            max_age: Option<u64> => (long),
        },

        /// List the elements a selector matches
        Find => "find" {
            /// What to look for
            selector: String,
            /// Include elements that are off screen
            all: bool => (long),
        },

        /// Tap an element or a point
        Tap => "tap" {
            /// A selector, or a point as x,y
            target: String,
            /// Hold for this many ms
            long: Option<u64> => (long),
            /// Tap twice
            double: bool => (long),
            /// Do not wait for the screen to settle afterwards
            no_wait: bool => (long),
        },

        /// Swipe in a direction or between two points
        Swipe => "swipe" {
            /// up, down, left, right, or x1,y1,x2,y2
            direction: String,
            /// Length of the swipe in ms
            duration: Option<u64> => (long),
            /// Ease to a stop instead of flicking
            drag: bool => (long),
        },

        /// Pinch, spread or rotate with two fingers
        Pinch => "pinch" {
            /// in or out
            direction: Option<String>,
            /// Scale factor (0.25 to 4)
            scale: Option<f64> => (long),
            /// Rotation in degrees, clockwise (-180 to 180)
            rotate: Option<f64> => (long, allow_negative_numbers = true),
            /// Centre: a selector or x,y (default: middle of the screen)
            at: Option<String> => (long),
            /// Length of the gesture in ms
            duration: Option<u64> => (long),
        },

        /// Scroll once, or until an element shows
        Scroll => "scroll" {
            /// up or down
            direction: String,
            /// Keep scrolling until this selector is on screen
            until: Option<String> => (long),
            /// Most scrolls when using --until
            max: Option<u32> => (long),
        },

        /// Type text into the focused field
        Type => "type" {
            /// The text to paste
            text: String => (allow_hyphen_values = true),
            /// Empty the field first
            clear: bool => (long),
            /// Press Return afterwards
            submit: bool => (long),
        },

        /// Press a key or a key combination
        Key => "key" {
            /// Key name or combo
            key: String,
        },

        /// Press a hardware button
        Button => "button" {
            /// home, lock, volume_up or volume_down
            button: String,
        },

        /// Launch an app and check it came to the front
        Launch => "launch" {
            /// Bundle id or app name
            app: String,
            /// Quit the running app first
            restart: bool => (long),
            /// A link for the app to open
            url: Option<String> => (long),
            /// An environment variable for the new process (repeatable)
            env: Vec<String> => (long, value_name = "K=V"),
            /// Launch arguments for the new process
            arguments: Vec<String> => (last = true),
        },

        /// List installed apps
        Apps => "apps",

        /// Save a PNG of the screen
        Screenshot => "screenshot" {
            /// File to write (default: a new file in this folder)
            output: Option<String> => (short, long),
        },

        /// Record the screen to MP4
        Record => "record" {
            /// start, stop or status
            action: String,
            /// File to write
            output: Option<String> => (short, long),
            /// Which display to record
            display: Option<i64> => (long),
        },

        /// Watch the screen live in a browser (serves a page on 127.0.0.1)
        View => "view" {
            /// Port on 127.0.0.1 (default: any free port)
            port: u16 => (long, default_value_t = 0),
            /// Which display to watch
            display: Option<i64> => (long),
        },

        /// Watch a person use the phone and save it as a script
        RecordScript => "record-script" {
            /// start, stop or status
            action: String,
            /// The saved script's name (default: recorded-<time>)
            name: Option<String> => (long),
        },

        /// Run a JSON list of steps
        Batch => "batch" {
            /// A JSON file, or - for stdin
            file: String,
            /// Check the phone is ready first; nothing is sent if a check fails
            check_ready: bool => (long),
        },

        /// Run a JavaScript file
        Script => "script" {
            /// A .js file, or - for stdin
            file: String,
            /// An argument for the script (repeatable)
            arg: Vec<String> => (long = "arg", value_name = "K=V"),
            /// Check the phone is ready first; nothing is sent if a check fails
            check_ready: bool => (long),
        },

        /// Run a saved script by name
        Run => "run" {
            /// The saved script's name
            name: String,
            /// An argument for the script (repeatable)
            arg: Vec<String> => (long = "arg", value_name = "K=V"),
            /// Check the phone is ready first; nothing is sent if a check fails
            check_ready: bool => (long),
            /// Run on several phones at once: all, or UDIDs separated by commas
            phones: Option<String> => (long, value_name = "all|UDID,..."),
        },

        /// List saved scripts
        Scripts => "scripts",

        /// Serve the phone as MCP tools on stdio
        Mcp => "mcp" {
            /// Only these tools, comma separated
            tools: Option<String> => (long),
        },

        /// Turn Do Not Disturb on or off
        Dnd => "dnd" {
            /// on, off or status
            action: String,
        },

        /// Capture the phone's log in the background
        Syslog => "syslog" {
            /// start, read, stop or status
            action: String,
            /// Keep entries of this process (repeatable)
            process: Vec<String> => (long),
            /// Keep entries of this app (repeatable)
            app: Vec<String> => (long),
            /// Ask the phone for this pid only
            pid: Option<u32> => (long),
            /// Lowest level kept: debug, info, notice, error, fault
            level: Option<String> => (long),
            /// Also write entries to this JSON Lines file
            output: Option<String> => (short, long),
            /// Rotate the file at this many MB
            max_mb: Option<u64> => (long),
            /// Most entries kept in memory
            buffer_entries: Option<u64> => (long),
            /// Most MB kept in memory
            buffer_mb: Option<u64> => (long),
            /// Only entries after this cursor
            after: Option<u64> => (long),
            /// Only entries whose message matches this regex
            grep: Option<String> => (long),
            /// Most entries returned
            max: Option<u64> => (long),
        },

        /// Stop the phone's background daemon
        Stop => "stop",

        /// Run the resident process for a phone
        #[command(hide = true)]
        Daemon => "daemon",

        /// Send a raw command to the daemon
        #[command(hide = true)]
        Debug => "debug" {
            /// Daemon command name
            command: String,
        },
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

    #[test]
    fn macro_fields_parse_and_name_matches() {
        let cli = Cli::try_parse_from(["ifa", "tap", "Send", "--double", "--long", "500"]).unwrap();
        assert_eq!(cli.command.name(), "tap");
        match cli.command {
            Command::Tap { target, long, double, no_wait } => {
                assert_eq!(target, "Send");
                assert_eq!(long, Some(500));
                assert!(double);
                assert!(!no_wait);
            }
            other => panic!("parsed as {other:?}"),
        }

        let cli = Cli::try_parse_from(["ifa", "diagnose"]).unwrap();
        match cli.command {
            Command::Diagnose { duration, command_timeout, wifi, .. } => {
                assert_eq!(duration, 30);
                assert_eq!(command_timeout, 120);
                assert!(!wifi);
            }
            other => panic!("parsed as {other:?}"),
        }

        assert_eq!(Command::Devices.name(), "devices");
        assert_eq!(Command::Daemon.name(), "daemon");
        assert_eq!(Command::Key { key: "a".into() }.name(), "key");
    }
}
