//! Unit tests for `commands::stats`.

use super::*;

#[test]
fn numbers() {
    assert_eq!(format_number(18500.0), "18.5k");
    assert_eq!(format_number(1234.0), "1.2k");
    assert_eq!(format_number(999.4), "999");
    assert_eq!(format_number(2_000_000.0), "2m");
    assert_eq!(format_percent(32.258), "32.3%");
    assert_eq!(format_percent(3.0), "3.00%");
    assert_eq!(grouped(1234567), "1,234,567");
}

#[test]
fn empty_card() {
    let stats = json!({"sessions": 0, "prompts": 0, "steps": 0, "subagents": 0, "tokens": {}, "tools": {"mode": "summary", "totals": {}}});
    let o = Options {
        label: "2026 so far".into(),
        scope: "all projects".into(),
        models: false,
        tools: false,
        cost: false,
        limit: 5,
        color: false,
        width: 80,
    };
    assert_eq!(
        render(&stats, &o),
        [
            "opencode-rs stats · 2026 so far · all projects",
            "",
            "no activity in this range",
            "",
            "opencode.ai"
        ]
        .join(EOL)
    );
}
