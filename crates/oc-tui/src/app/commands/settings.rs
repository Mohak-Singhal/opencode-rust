//! The settings table (`dialog-config.tsx`): every configurable row with its values and labels.

use serde_json::{Value, json};

/// One settings row (`dialog-config.tsx`): (category, title, path, values, labels, default).
pub type SettingsRow = (
    &'static str,
    &'static str,
    &'static str,
    Vec<Value>,
    Vec<&'static str>,
    Value,
);

pub fn settings() -> Vec<SettingsRow> {
    let onoff = || (vec![json!(false), json!(true)], vec!["off", "on"]);
    let mut v = Vec::new();
    v.push((
        "Appearance",
        "Theme",
        "theme.name",
        vec![],
        vec![],
        json!("opencode"),
    ));
    v.push((
        "Appearance",
        "Color mode",
        "theme.mode",
        vec![json!("system"), json!("dark"), json!("light")],
        vec![],
        json!("system"),
    ));
    let (a, b) = onoff();
    v.push(("Appearance", "Animations", "animations", a, b, json!(false)));
    v.push((
        "Session",
        "Sidebar",
        "session.sidebar",
        vec![json!("hide"), json!("auto")],
        vec![],
        json!("auto"),
    ));
    let (a, b) = onoff();
    v.push((
        "Session",
        "Scrollbar",
        "session.scrollbar",
        a,
        b,
        json!(false),
    ));
    // 2.2.7: whether sending a prompt jumps to the latest message.
    v.push((
        "Session",
        "Scroll on send",
        "session.submit_scroll",
        vec![json!("bottom"), json!("keep")],
        vec!["jump to latest", "keep position"],
        json!("bottom"),
    ));
    v.push((
        "Session",
        "Thinking",
        "session.thinking",
        vec![json!("hide"), json!("show")],
        vec![],
        json!("hide"),
    ));
    v.push((
        "Session",
        "Markdown",
        "session.markdown",
        vec![json!("source"), json!("rendered")],
        vec![],
        json!("rendered"),
    ));
    v.push((
        "Session",
        "Tool grouping",
        "session.grouping",
        vec![json!("none"), json!("auto")],
        vec![],
        json!("auto"),
    ));
    v.push((
        "Session",
        "Verbosity",
        "session.verbosity",
        vec![json!("low"), json!("medium"), json!("high")],
        vec![],
        json!("low"),
    ));
    let (a, b) = onoff();
    v.push((
        "Session",
        "Transcript images",
        "session.image_preview",
        a,
        b,
        json!(false),
    ));
    let (a, b) = onoff();
    v.push(("Session", "TPS", "session.tps", a, b, json!(true)));
    let (a, b) = onoff();
    v.push((
        "Session",
        "Footer cost",
        "session.footer_cost",
        a,
        b,
        json!(false),
    ));
    v.push((
        "Session",
        "New session location",
        "session.new_location",
        vec![json!("launch"), json!("inherit")],
        vec!["launch directory", "active session"],
        json!("launch"),
    ));
    v.push((
        "Session",
        "Permissions",
        "session.permissions",
        vec![json!("prompt"), json!("autoaccept")],
        vec!["prompt", "auto accept"],
        json!("prompt"),
    ));
    v.push((
        "Tabs",
        "Mode",
        "tabs.mode",
        vec![json!("off"), json!("on"), json!("auto")],
        vec![],
        json!("auto"),
    ));
    v.push((
        "Tabs",
        "Scope",
        "tabs.scope",
        vec![json!("cwd"), json!("global")],
        vec!["current directory", "global"],
        json!("cwd"),
    ));
    v.push((
        "Tabs",
        "Layout",
        "tabs.layout",
        vec![json!("horizontal"), json!("vertical")],
        vec![],
        json!("horizontal"),
    ));
    v.push((
        "Tabs",
        "Indicators",
        "tabs.indicators",
        vec![json!("status"), json!("numbers")],
        vec!["status icons", "always show numbers"],
        json!("status"),
    ));
    v.push((
        "Diffs",
        "Layout",
        "diffs.view",
        vec![json!("auto"), json!("split"), json!("unified")],
        vec![],
        json!("auto"),
    ));
    v.push((
        "Diffs",
        "Wrapping",
        "diffs.wrap",
        vec![json!("none"), json!("word")],
        vec![],
        json!("word"),
    ));
    let (a, b) = onoff();
    v.push(("Diffs", "File tree", "diffs.tree", a, b, json!(true)));
    let (a, b) = onoff();
    v.push(("Diffs", "Single patch", "diffs.single", a, b, json!(false)));
    v.push((
        "Input",
        "Scroll speed",
        "scroll.speed",
        vec![],
        vec![],
        json!(3),
    ));
    let (a, b) = onoff();
    v.push((
        "Input",
        "Acceleration",
        "scroll.acceleration",
        a,
        b,
        json!(false),
    ));
    let (a, b) = onoff();
    v.push(("Input", "Mouse", "mouse", a, b, json!(true)));
    let (a, b) = onoff();
    v.push((
        "Input",
        "Editor context",
        "prompt.editor",
        a,
        b,
        json!(true),
    ));
    v.push((
        "Input",
        "Large pastes",
        "prompt.paste",
        vec![json!("compact"), json!("full")],
        vec![],
        json!("compact"),
    ));
    let (a, b) = onoff();
    v.push((
        "Input",
        "Image previews",
        "prompt.image_preview",
        a,
        b,
        json!(false),
    ));
    let (a, b) = onoff();
    v.push(("Input", "Shortcut hints", "prompt.hints", a, b, json!(true)));
    v.push((
        "Input",
        "Leader timeout",
        "leader.timeout",
        vec![],
        vec![],
        json!(2000),
    ));
    let (a, b) = onoff();
    v.push((
        "Alerts",
        "Notifications",
        "attention.notifications",
        a,
        b,
        json!(false),
    ));
    let (a, b) = onoff();
    v.push(("Alerts", "Sounds", "attention.sound", a, b, json!(false)));
    v.push((
        "Alerts",
        "Volume",
        "attention.volume",
        vec![],
        vec![],
        json!(0.4),
    ));
    let (a, b) = onoff();
    v.push((
        "Alerts",
        "Release highlights",
        "highlights",
        a,
        b,
        json!(true),
    ));
    let (a, b) = onoff();
    v.push((
        "Terminal",
        "Window title",
        "terminal.title",
        a,
        b,
        json!(true),
    ));
    v.push((
        "Terminal",
        "Copy behavior",
        "terminal.copy",
        vec![json!("manual"), json!("select")],
        vec![],
        json!(if cfg!(windows) { "manual" } else { "select" }),
    ));
    let (a, b) = onoff();
    v.push((
        "Debug",
        "Developer tools",
        "debug.devtools",
        a,
        b,
        json!(false),
    ));
    v
}
