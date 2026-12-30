//! The MCP tool list: names come from the registry; each tool's input schema
//! and its one-line descriptions are written here.

use serde_json::{Map, Value, json};

fn prop(ty: Value, description: &str) -> Value {
    json!({ "type": ty, "description": description })
}

fn with(mut v: Value, key: &str, extra: Value) -> Value {
    if let Value::Object(m) = &mut v {
        m.insert(key.to_string(), extra);
    }
    v
}

fn bool_p(d: &str) -> Value {
    prop(json!("boolean"), d)
}
fn int_p(d: &str) -> Value {
    prop(json!("integer"), d)
}
fn str_p(d: &str) -> Value {
    prop(json!("string"), d)
}
fn enum_p(values: &[&str], d: &str) -> Value {
    with(str_p(d), "enum", json!(values))
}
fn selector_p(d: &str) -> Value {
    prop(json!(["string", "object"]), d)
}
fn point_p(d: &str) -> Value {
    let v = with(prop(json!("array"), d), "items", json!({"type": "number"}));
    with(with(v, "minItems", json!(2)), "maxItems", json!(2))
}
fn str_list_p(d: &str) -> Value {
    with(prop(json!("array"), d), "items", json!({"type": "string"}))
}

fn schema(props: Vec<(&str, Value)>, required: &[&str]) -> Value {
    let properties: Map<String, Value> = props.into_iter().map(|(k, v)| (k.to_string(), v)).collect();
    json!({
        "type": "object",
        "properties": properties,
        "required": required,
        "additionalProperties": false,
    })
}

/// Description and input schema of one tool.
pub fn tool(name: &str) -> Option<(&'static str, Value)> {
    let t = match name {
        "ifa_devices" => (
            "List the connected iPhones with their UDIDs and whether each is ready; pass a UDID as `udid` to other tools.",
            schema(vec![], &[]),
        ),
        "ifa_connect" => (
            "Check a USB-paired iPhone at an IP address and remember that address for later calls.",
            schema(vec![("ip", str_p("The phone's IP address; link-local IPv6 needs %<interface number>."))], &["ip"]),
        ),
        "ifa_read" => (
            "Read the screen's accessibility tree: apps, size and elements with roles, labels, values and frames.",
            schema(
                vec![
                    ("app", bool_p("Only the front app's elements.")),
                    ("all", bool_p("Include elements that are off screen.")),
                    ("full", bool_p("Wait for identifiers too (about 0.6 s more).")),
                    ("max_age_ms", int_p("Accept a cached reading at most this many ms old; omit for a fresh one.")),
                ],
                &[],
            ),
        ),
        "ifa_find" => (
            "List every element a selector matches on a fresh reading.",
            schema(
                vec![
                    ("selector", selector_p("A selector string or a selector object.")),
                    ("all", bool_p("Include elements that are off screen.")),
                ],
                &["selector"],
            ),
        ),
        "ifa_tap" => (
            "Tap one element or point once; the result says whether the screen changed.",
            schema(
                vec![
                    ("target", selector_p("A selector, or a point as \"x,y\".")),
                    ("long_ms", int_p("Hold for this many ms (1 to 60000).")),
                    ("double", bool_p("Tap twice.")),
                    ("no_wait", bool_p("Return without reading the settled screen.")),
                ],
                &["target"],
            ),
        ),
        "ifa_swipe" => (
            "Swipe one finger in a direction or from one point to another.",
            schema(
                vec![
                    ("direction", enum_p(&["up", "down", "left", "right"], "Which way the finger moves.")),
                    ("from", point_p("Start point [x, y] (with `to`).")),
                    ("to", point_p("End point [x, y] (with `from`).")),
                    ("duration_ms", int_p("Length of the swipe in ms (default 250, 50 to 10000).")),
                    ("drag", bool_p("Ease to a stop instead of flicking.")),
                ],
                &[],
            ),
        ),
        "ifa_pinch" => (
            "Pinch, spread or rotate with two fingers.",
            schema(
                vec![
                    ("direction", enum_p(&["in", "out"], "in shrinks to half, out grows to double.")),
                    (
                        "scale",
                        with(with(prop(json!("number"), "Scale factor."), "minimum", json!(0.25)), "maximum", json!(4)),
                    ),
                    (
                        "rotate",
                        with(
                            with(
                                prop(json!("number"), "Rotation in degrees, clockwise positive."),
                                "minimum",
                                json!(-180),
                            ),
                            "maximum",
                            json!(180),
                        ),
                    ),
                    ("at", selector_p("Centre: a selector or \"x,y\" (default: the middle of the screen).")),
                    ("duration_ms", int_p("Length of the gesture in ms (default 500, 100 to 10000).")),
                ],
                &[],
            ),
        ),
        "ifa_scroll" => (
            "Scroll one step, or keep scrolling until an element is on screen.",
            schema(
                vec![
                    ("direction", enum_p(&["up", "down"], "Which way the content moves into view.")),
                    ("until", selector_p("Stop once this selector is on screen and tappable.")),
                    ("max", int_p("Most scrolls with `until` (default 10, 1 to 100).")),
                ],
                &["direction"],
            ),
        ),
        "ifa_type" => (
            "Paste text into the focused field; check value_changed and warning, and never retype on a warning.",
            schema(
                vec![
                    ("text", str_p("The text to put in (may be empty with `clear`).")),
                    ("clear", bool_p("Empty the field first.")),
                    ("submit", bool_p("Press Return afterwards.")),
                ],
                &["text"],
            ),
        ),
        "ifa_key" => (
            "Press one key or key combination.",
            schema(vec![("key", str_p("A key name or a combo such as cmd+a."))], &["key"]),
        ),
        "ifa_button" => (
            "Press a hardware button.",
            schema(
                vec![("button", enum_p(&["home", "lock", "volume_up", "volume_down"], "Which button."))],
                &["button"],
            ),
        ),
        "ifa_launch" => (
            "Launch an app by bundle id or name and check that it came to the front.",
            schema(
                vec![
                    ("app", str_p("Bundle id, or the name shown under the icon.")),
                    ("restart", bool_p("Quit the running app first.")),
                    (
                        "foreground_timeout_ms",
                        int_p("Extend foreground verification for manual authentication (max 600000 ms)."),
                    ),
                    ("arguments", str_list_p("Launch arguments (imply a restart).")),
                    (
                        "environment",
                        with(
                            prop(json!("object"), "Environment variables for the new process (imply a restart)."),
                            "additionalProperties",
                            json!({"type": "string"}),
                        ),
                    ),
                ],
                &["app"],
            ),
        ),
        "ifa_apps" => ("List the apps installed on the phone.", schema(vec![], &[])),
        "ifa_dnd" => (
            "Turn Do Not Disturb on or off through Control Center, or report it.",
            schema(vec![("action", enum_p(&["on", "off", "status"], "What to do."))], &["action"]),
        ),
        "ifa_syslog" => (
            "Capture the phone's log in the background and read it back in pages.",
            schema(
                vec![
                    ("action", enum_p(&["start", "read", "stop", "status"], "What to do.")),
                    ("app", str_list_p("start: keep entries of these apps (bundle ids or names).")),
                    ("process", str_list_p("start: keep entries of these processes.")),
                    ("pid", int_p("start: ask the phone for this pid only.")),
                    ("level", enum_p(&["debug", "info", "notice", "error", "fault"], "start: lowest level kept.")),
                    ("buffer_entries", int_p("start: most entries kept (default 100000).")),
                    ("buffer_mb", int_p("start: most MB kept (default 64).")),
                    ("output", str_p("start: also write entries to this absolute JSON Lines path.")),
                    ("max_mb", int_p("start: rotate the file at this many MB (default 64).")),
                    ("after", int_p("read: only entries after this cursor.")),
                    ("grep", str_p("read/stop: only entries whose message matches this regex.")),
                    ("max", int_p("read/stop: most entries returned (default 50, at most 1000).")),
                ],
                &["action"],
            ),
        ),
        "ifa_screenshot" => (
            "Save a PNG of the screen to a file on this computer.",
            schema(vec![("path", str_p("Where to write the PNG (relative paths are made absolute)."))], &["path"]),
        ),
        "ifa_record" => (
            "Record the screen to an MP4 file.",
            schema(
                vec![
                    ("action", enum_p(&["start", "stop", "status"], "What to do.")),
                    ("path", str_p("start: absolute path of the MP4 (default: in ifa's state folder).")),
                    ("display", int_p("start: which display to record.")),
                ],
                &["action"],
            ),
        ),
        "ifa_record_script" => (
            "Watch a person use the phone and save what they did as a saved script for ifa_run.",
            schema(
                vec![
                    ("action", enum_p(&["start", "stop", "status"], "What to do.")),
                    ("name", str_p("The saved script's name (default: recorded-<time>).")),
                ],
                &["action"],
            ),
        ),
        "ifa_batch" => (
            "Run a list of steps in order and stop at the first failure.",
            schema(
                vec![
                    (
                        "steps",
                        with(
                            prop(json!("array"), "The steps, each an object with one kind key."),
                            "items",
                            json!({"type": "object"}),
                        ),
                    ),
                    ("check_ready", check_ready_p()),
                ],
                &["steps"],
            ),
        ),
        "ifa_script" => (
            "Run JavaScript against the phone; best for a known sequence of steps.",
            schema(
                vec![
                    ("code", str_p("The body of a function of `args`; `return` sets the outputs.")),
                    ("args", prop(json!("object"), "Values the script reads as `args`.")),
                    ("check_ready", check_ready_p()),
                ],
                &["code"],
            ),
        ),
        "ifa_run" => (
            "Run a saved script by name.",
            schema(
                vec![
                    ("name", str_p("The saved script's name (see ifa_scripts).")),
                    ("args", prop(json!("object"), "Values the script reads as `args`.")),
                    ("check_ready", check_ready_p()),
                ],
                &["name"],
            ),
        ),
        "ifa_scripts" => ("List the saved scripts that ifa_run can run.", schema(vec![], &[])),
        "ifa_doctor" => (
            "Check everything ifa needs on the phone and say what to fix.",
            schema(
                vec![
                    (
                        "no_touch_test",
                        bool_p("Skip the diagnostic check that scrolls the iPhone Settings app down and then back up."),
                    ),
                    ("fix_wifi", bool_p("Turn on the phone's Wi-Fi connection flags over USB first.")),
                ],
                &[],
            ),
        ),
        "ifa_ready" => (
            "Check, without touching the phone, that it is connected, unlocked, uncovered, charged enough and \
             answering accessibility; each row ok, fail or unknown.",
            schema(vec![], &[]),
        ),
        _ => return None,
    };
    Some(t)
}

/// The `check_ready` property of the tools that run a scenario.
fn check_ready_p() -> Value {
    bool_p(
        "Check the phone is ready first and send nothing if a check fails (phone_not_ready); \
         omit to follow the config, false to skip.",
    )
}

/// The `udid` property every phone tool takes.
fn udid_p() -> Value {
    str_p("The phone to use (a UDID from ifa_devices); omit for the server's default phone.")
}

/// Description and input schema of one tool as offered: a phone tool also
/// takes `udid`.
pub fn offered_tool(name: &str) -> Option<(&'static str, Value)> {
    let (d, mut s) = tool(name)?;
    if !crate::mcp::PHONELESS.contains(&name)
        && let Some(props) = s.get_mut("properties").and_then(Value::as_object_mut)
    {
        props.insert("udid".into(), udid_p());
    }
    Some((d, s))
}

/// `{name, description, inputSchema}` for each named tool.
pub fn listing(names: &[&str]) -> Vec<Value> {
    names
        .iter()
        .filter_map(|n| offered_tool(n).map(|(d, s)| json!({"name": n, "description": d, "inputSchema": s})))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn strip(v: &Value) -> Value {
        match v {
            Value::Object(m) => Value::Object(
                m.iter()
                    .filter(|(k, _)| !matches!(k.as_str(), "description" | "title"))
                    .map(|(k, v)| (k.clone(), strip(v)))
                    .collect(),
            ),
            Value::Array(a) => Value::Array(a.iter().map(strip).collect()),
            other => other.clone(),
        }
    }

    #[test]
    fn schemas_equal_the_acceptance_file() {
        let want: Value =
            serde_json::from_str(include_str!("../../spec/acceptance-data/mcp_tools_schema.json")).unwrap();
        let got = Value::Array(listing(crate::registry::TOOLS));
        assert_eq!(strip(&got), strip(&want));
        for t in listing(crate::registry::TOOLS) {
            assert!(!t["description"].as_str().unwrap().is_empty());
            assert_eq!(t["inputSchema"]["type"], "object");
        }
    }
}
