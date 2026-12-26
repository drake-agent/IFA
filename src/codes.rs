//! Every `error.code` ifa answers with. Code that makes or checks a failure
//! names one of these constants, never a string (`tests/layers.rs` checks
//! it), so a new code is a line here and a visible change to `ALL`.

macro_rules! codes {
    ($($name:ident = $text:literal,)*) => {
        $(pub const $name: &str = $text;)*
        /// Every code, sorted.
        pub const ALL: &[&str] = &[$($text),*];
        #[cfg(test)]
        const NAMES: &[&str] = &[$(stringify!($name)),*];
    };
}

codes! {
    AMBIGUOUS_APP = "ambiguous_app",
    AMBIGUOUS_SELECTOR = "ambiguous_selector",
    APP_NOT_FOUND = "app_not_found",
    APP_RULE_REFUSED = "app_rule_refused",
    APPS_FAILED = "apps_failed",
    ASSERT_FAILED = "assert_failed",
    AX_TIMEOUT = "ax_timeout",
    AX_UNAVAILABLE = "ax_unavailable",
    CAPTURE_ENDED = "capture_ended",
    CAPTURE_RUNNING = "capture_running",
    CLIPBOARD_FAILED = "clipboard_failed",
    CONFIG_INVALID = "config_invalid",
    CONNECTION_SAVE_FAILED = "connection_save_failed",
    CONTROL_CENTER_OPEN = "control_center_open",
    CONTROL_CENTER_UNAVAILABLE = "control_center_unavailable",
    COVERED = "covered",
    DAEMON_CONNECTION_LOST = "daemon_connection_lost",
    DAEMON_OUTDATED = "daemon_outdated",
    DAEMON_TIMEOUT = "daemon_timeout",
    DAEMON_UNREACHABLE = "daemon_unreachable",
    DIAGNOSTIC_FILE = "diagnostic_file",
    DISPLAY_CHANGED = "display_changed",
    DISPLAY_MISMATCH = "display_mismatch",
    DISPLAY_UNKNOWN = "display_unknown",
    FAILED = "failed",
    FOCUS_LIST_UNAVAILABLE = "focus_list_unavailable",
    FOCUS_NOT_CHANGED = "focus_not_changed",
    GUARDED_ACTION = "guarded_action",
    INPUT_FAILED = "input_failed",
    INPUT_UNAVAILABLE = "input_unavailable",
    INVALID_ARGUMENT = "invalid_argument",
    KEYBOARD_FAILED = "keyboard_failed",
    LAUNCH_FAILED = "launch_failed",
    LAUNCH_NOT_VERIFIED = "launch_not_verified",
    LIST_UNCERTAIN = "list_uncertain",
    LISTEN_FAILED = "listen_failed",
    MEDIA_FAILED = "media_failed",
    MULTIPLE_DEVICES = "multiple_devices",
    NO_CAPTURE = "no_capture",
    NO_DEVICE = "no_device",
    NO_FOCUSED_FIELD = "no_focused_field",
    NO_FRAME = "no_frame",
    NO_RECORDING = "no_recording",
    NO_SCREEN_SIZE = "no_screen_size",
    NO_VALUE = "no_value",
    NO_VIDEO = "no_video",
    NOT_FOUND = "not_found",
    NOT_PAIRED = "not_paired",
    OFF_SCREEN = "off_screen",
    PAUSED_FOR_HUMAN = "paused_for_human",
    PHONE_NOT_READY = "phone_not_ready",
    PHONES_FAILED = "phones_failed",
    READ_FAILED = "read_failed",
    RECORD_FAILED = "record_failed",
    RECORDING_RUNNING = "recording_running",
    SCREENSHOT_FAILED = "screenshot_failed",
    SCRIPT_ERROR = "script_error",
    SCRIPT_FAILED = "script_failed",
    SCRIPT_NOT_FOUND = "script_not_found",
    SCRIPT_TIMEOUT = "script_timeout",
    SCRIPT_UNREADABLE = "script_unreadable",
    SERVICE_UNAVAILABLE = "service_unavailable",
    START_TIMEOUT = "start_timeout",
    STATE_WRITE_FAILED = "state_write_failed",
    STEP_FAILED = "step_failed",
    SYSLOG_FAILED = "syslog_failed",
    TIMEOUT = "timeout",
    TUNNEL_FAILED = "tunnel_failed",
    TYPE_NOT_VERIFIED = "type_not_verified",
    UNEXPECTED_APP = "unexpected_app",
    USBMUXD_UNREACHABLE = "usbmuxd_unreachable",
    WAIT_TIMEOUT = "wait_timeout",
    WIFI_CONNECT_FAILED = "wifi_connect_failed",
    WIFI_DEVICE_MISMATCH = "wifi_device_mismatch",
    WIFI_IDENTITY_UNAVAILABLE = "wifi_identity_unavailable",
    WIFI_SESSION_FAILED = "wifi_session_failed",
    WRITE_FAILED = "write_failed",
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_full_list_sorted_without_duplicates() {
        let mut sorted = ALL.to_vec();
        sorted.sort();
        sorted.dedup();
        assert_eq!(ALL, sorted.as_slice(), "keep ALL sorted, each code once");
        for (name, text) in NAMES.iter().zip(ALL) {
            assert_eq!(name.to_lowercase(), *text, "a constant is named after its code");
        }
        assert_eq!(ALL.len(), 77);
    }
}
