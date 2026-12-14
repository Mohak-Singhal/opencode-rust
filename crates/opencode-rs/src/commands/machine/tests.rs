//! Unit tests for the `machine` commands.

use super::*;

fn urls(list: &[&str]) -> Vec<String> {
    list.iter().map(|s| s.to_string()).collect()
}

fn reach_urls(reach: &[Value]) -> Vec<String> {
    reach
        .iter()
        .map(|r| r["url"].as_str().unwrap().to_string())
        .collect()
}

#[test]
fn reach_puts_reachable_addresses_first_and_loopback_last_converting_to_websockets() {
    let reach = machine_reach(&urls(&[
        "http://127.0.0.1:4096",
        "http://localhost:4096",
        "http://10.0.0.8:4096",
        "https://example.com",
        "http://[::1]:4096",
        "https://example.com/",
        "https://gpu.example.com:8443",
    ]));
    assert!(reach.iter().all(|r| r["type"] == "url"));
    assert_eq!(
        reach_urls(&reach),
        [
            "ws://10.0.0.8:4096/api/experimental/machine/link",
            "wss://example.com/api/experimental/machine/link",
            "wss://gpu.example.com:8443/api/experimental/machine/link",
            "ws://127.0.0.1:4096/api/experimental/machine/link",
            "ws://localhost:4096/api/experimental/machine/link",
            "ws://[::1]:4096/api/experimental/machine/link",
        ]
    );
}

#[test]
fn url_replaces_the_server_urls_with_that_single_validated_address() {
    let parse = |v: &str| crate::cli::parse::parse_server_url(v);
    let override_url = parse("https://override.example.com:8443/").unwrap();
    assert_eq!(override_url, "https://override.example.com:8443");
    assert_eq!(
        reach_urls(&machine_reach(&[override_url])),
        ["wss://override.example.com:8443/api/experimental/machine/link"]
    );
    assert_eq!(
        reach_urls(&machine_reach(&urls(&[
            "http://127.0.0.1:4096",
            "https://example.com"
        ]))),
        [
            "wss://example.com/api/experimental/machine/link",
            "ws://127.0.0.1:4096/api/experimental/machine/link"
        ]
    );
    assert!(parse("ftp://example.com").is_err());
    assert!(parse("https://user:pass@example.com").is_err());
    assert!(parse("https://example.com?a=1").is_err());
}

fn add(reach: &[Value], tty: bool, expires: i64, now: i64) -> String {
    format_machine_add(&AddOutput {
        name: "gpu",
        join: "ocjoin_example",
        expires,
        reach,
        tty,
        now: Some(now),
    })
}

#[test]
fn add_prints_only_the_join_string_off_a_terminal_and_details_on_one() {
    let reach =
        [json!({ "type": "url", "url": "wss://example.com/api/experimental/machine/link" })];
    let now = chrono::TimeZone::with_ymd_and_hms(&chrono::Utc, 2026, 1, 1, 12, 0, 0)
        .unwrap()
        .timestamp_millis();
    let expires = now + 5 * 60_000;
    assert_eq!(
        add(&reach, false, expires, now),
        format!("ocjoin_example{EOL}")
    );
    let tty = add(&reach, true, expires, now);
    let lines: Vec<&str> = tty.trim_end().split(EOL).collect();
    assert_eq!(lines[0], "Machine: gpu");
    assert!(lines[1].contains("Expires in 5 minutes"), "{}", lines[1]);
    assert!(lines.contains(&"ocjoin_example"));
    assert!(lines.contains(&"  wss://example.com/api/experimental/machine/link"));
    assert!(lines.contains(&"Works from computers that can reach one of these addresses."));
}

#[test]
fn add_explains_the_invite_reach() {
    let cases = [
        (
            vec![
                json!({ "type": "url", "url": "ws://localhost:4096" }),
                json!({ "type": "iroh" }),
            ],
            "Works from any network.",
        ),
        (
            vec![json!({ "type": "url", "url": "wss://example.com" })],
            "Works from computers that can reach one of these addresses.",
        ),
        (
            ["localhost", "127.0.0.1", "[::1]"]
                .iter()
                .map(|h| json!({ "type": "url", "url": format!("ws://{h}:4096") }))
                .collect(),
            "Only works on this computer. Pass --url with an address other computers can reach.",
        ),
    ];
    for (reach, sentence) in cases {
        let output = add(&reach, true, 300_000, 0);
        assert!(
            output.contains(&format!("{sentence}{EOL}Addresses:{EOL}")),
            "{output}"
        );
        for entry in &reach {
            let shown = if is_iroh(entry) {
                "iroh".to_string()
            } else {
                entry["url"].as_str().unwrap().to_string()
            };
            assert!(output.contains(&format!("  {shown}{EOL}")), "{output}");
        }
        assert_eq!(
            add(&reach, false, 300_000, 0),
            format!("ocjoin_example{EOL}")
        );
    }
    assert!(add(&[], true, 300_000, 0).ends_with(&format!("Addresses:{EOL}  (none){EOL}")));
}

#[test]
fn expiry_rounds_minutes_and_shows_the_local_time() {
    use chrono::TimeZone;
    let expires = chrono::Local
        .with_ymd_and_hms(2026, 1, 1, 13, 5, 0)
        .unwrap()
        .timestamp_millis();
    assert_eq!(
        format_expiry(expires, expires - 5 * 60_000),
        "Expires in 5 minutes (at 01:05 PM)."
    );
    assert_eq!(
        format_expiry(expires, expires - 90_000),
        "Expires in 2 minutes (at 01:05 PM)."
    );
    assert_eq!(
        format_expiry(expires, expires - 60_000),
        "Expires in 1 minute (at 01:05 PM)."
    );
    assert_eq!(
        format_expiry(expires, expires - 29_000),
        "Expires in less than a minute (at 01:05 PM)."
    );
    assert_eq!(
        format_expiry(expires, expires + 1),
        "Expires in less than a minute (at 01:05 PM)."
    );
    let midnight = chrono::Local
        .with_ymd_and_hms(2026, 1, 1, 0, 7, 0)
        .unwrap()
        .timestamp_millis();
    assert_eq!(
        format_expiry(midnight, midnight),
        "Expires in less than a minute (at 12:07 AM)."
    );
}

#[test]
fn list_prints_the_connection() {
    let cases = [
        (json!({ "type": "websocket" }), "websocket"),
        (json!({ "type": "iroh" }), "iroh"),
        (
            json!({ "type": "iroh", "route": { "path": "direct", "rtt": 81.6 } }),
            "iroh direct 82ms",
        ),
        (
            json!({ "type": "iroh", "route": { "path": "relayed", "rtt": 123 } }),
            "iroh relayed 123ms",
        ),
        (
            json!({ "type": "iroh", "route": { "path": "direct", "rtt": 0 } }),
            "iroh direct 0ms",
        ),
    ];
    for (connection, label) in cases {
        let online = json!({
            "id": "gpu",
            "status": { "type": "online", "os": "linux", "arch": "x64", "connection": connection }
        });
        assert_eq!(
            format_machine_list(&[online]),
            format!("gpu  online  linux/x64  {label}")
        );
        let offline = json!({ "id": "gpu", "status": { "type": "offline" } });
        assert_eq!(format_machine_list(&[offline]), "gpu  offline");
    }
    // A worker version follows the platform.
    let versioned = json!({
        "id": "gpu",
        "status": { "type": "online", "os": "linux", "arch": "x64", "version": "0.2.0" }
    });
    assert_eq!(
        format_machine_list(&[versioned]),
        "gpu  online  linux/x64  v0.2.0"
    );
    // A worker that was refused says which side is older.
    let mismatched = json!({
        "id": "gpu",
        "status": { "type": "incompatible", "reason": { "type": "protocol-mismatch", "worker": 2, "server": 3 } }
    });
    assert_eq!(
        format_machine_list(&[mismatched]),
        "gpu  incompatible  worker speaks protocol 2, this server needs 3; update opencode-worker on that machine"
    );
    let newer = json!({
        "id": "gpu",
        "status": { "type": "incompatible", "reason": { "type": "protocol-mismatch", "worker": 4, "server": 3 } }
    });
    assert!(format_machine_list(&[newer]).ends_with("update OpenCode on this server"));
    let unreadable = json!({
        "id": "gpu",
        "status": { "type": "incompatible", "reason": { "type": "protocol-error" } }
    });
    assert!(format_machine_list(&[unreadable]).ends_with(
        "worker sent a first message this server can't read; update opencode-worker on that machine"
    ));
}

#[test]
fn list_formats_empty_and_populated_lists() {
    assert_eq!(format_machine_list(&[]), "No machines added.");
    assert_eq!(
        format_machine_list(&[
            json!({ "id": "gpu", "status": { "type": "online", "os": "linux", "arch": "x64" } }),
            json!({ "id": "laptop", "status": { "type": "offline" } }),
            json!({ "id": "worker", "status": { "type": "unpaired" } }),
        ]),
        [
            "gpu     online    linux/x64",
            "laptop  offline",
            "worker  unpaired"
        ]
        .join(EOL)
    );
    // The platform is always both parts, as 2.4.5 writes it.
    assert_eq!(
        format_machine_list(&[
            json!({ "id": "a", "status": { "type": "online", "os": "darwin", "arch": "arm64" } })
        ]),
        "a  online  darwin/arm64"
    );
    // An online status with no connection has no carrier.
    assert_eq!(
        format_machine_list(&[
            json!({ "id": "a", "status": { "type": "online", "os": "darwin", "arch": "arm64" } })
        ]),
        "a  online  darwin/arm64"
    );
}

fn body_error(body: Value, name: Option<&str>) -> String {
    let message = body["message"].as_str().unwrap_or_default().to_string();
    format_error_body(Some(&body), &message, name)
}

#[test]
fn update_formats_all_four_states_and_plural_boundaries() {
    let result = |state: &str, running: i64, forwards: i64| {
        json!({
            "machine": "gpu",
            "version": "0.2.0",
            "state": state,
            "runningProcesses": running,
            "activeForwards": forwards,
        })
    };
    assert_eq!(
        format_machine_update(&result("up-to-date", 0, 0)),
        "gpu already runs worker 0.2.0."
    );
    assert_eq!(
        format_machine_update(&result("downloading", 0, 0)),
        "gpu is downloading worker 0.2.0."
    );
    assert_eq!(
        format_machine_update(&result("restarting", 0, 0)),
        "gpu is restarting on worker 0.2.0."
    );
    assert_eq!(
        format_machine_update(&result("draining", 0, 0)),
        "gpu has worker 0.2.0 ready and restarts once 0 running commands and 0 port forwards finish."
    );
    assert_eq!(
        format_machine_update(&result("draining", 1, 1)),
        "gpu has worker 0.2.0 ready and restarts once 1 running command and 1 port forward finish."
    );
    assert_eq!(
        format_machine_update(&result("draining", 2, 3)),
        "gpu has worker 0.2.0 ready and restarts once 2 running commands and 3 port forwards finish."
    );
    assert_eq!(
        format_machine_update(&json!({ "state": "draining" })),
        " has worker  ready and restarts once 0 running commands and 0 port forwards finish."
    );
}

#[test]
fn update_errors_pass_server_refusals_through_and_format_the_rest() {
    let declared = |status: u16, body: Value| ClientError::Declared { status, body };
    let conflict = declared(
        409,
        json!({ "_tag": "ConflictError", "message": "gpu's worker did not update: boom" }),
    );
    assert_eq!(
        format_machine_update_error(&conflict, Some("gpu")),
        "gpu's worker did not update: boom"
    );
    let offline = declared(
        503,
        json!({ "_tag": "ServiceUnavailableError", "message": "gpu is offline" }),
    );
    assert_eq!(
        format_machine_update_error(&offline, Some("gpu")),
        "gpu is offline"
    );
    let version = declared(
        400,
        json!({ "_tag": "InvalidRequestError", "kind": "invalid_version", "message": "bad version" }),
    );
    assert_eq!(
        format_machine_update_error(&version, Some("gpu")),
        "bad version"
    );
    let missing = declared(
        404,
        json!({ "_tag": "MachineNotFoundError", "machine": "gpu", "message": "missing" }),
    );
    assert_eq!(
        format_machine_update_error(&missing, Some("gpu")),
        "No machine named \"gpu\"."
    );
}

#[test]
fn describe_now_names_the_version_or_status() {
    assert_eq!(describe_now(None), "");
    assert_eq!(
        describe_now(Some(&json!({ "type": "online", "version": "0.2.0" }))),
        "; it runs 0.2.0"
    );
    assert_eq!(
        describe_now(Some(&json!({ "type": "online" }))),
        "; it is online"
    );
    assert_eq!(
        describe_now(Some(&json!({ "type": "offline" }))),
        "; it is offline"
    );
}

#[test]
fn wait_pending_keeps_target_order_not_completion_order() {
    let pending = vec![
        (2, "tpu".to_string(), "0.2.0".to_string()),
        (0, "cpu".to_string(), "0.2.0".to_string()),
        (1, "gpu".to_string(), "0.2.0".to_string()),
    ];
    assert_eq!(
        in_target_order(pending),
        vec![
            ("cpu".to_string(), "0.2.0".to_string()),
            ("gpu".to_string(), "0.2.0".to_string()),
            ("tpu".to_string(), "0.2.0".to_string()),
        ]
    );
    assert!(in_target_order(Vec::new()).is_empty());
}

#[tokio::test]
async fn wait_times_out_after_the_polls_and_reports_the_last_status() {
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let result = wait_for_reconnect(
        || {
            let calls = calls.clone();
            async move {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Ok(vec![json!({
                    "id": "gpu",
                    "status": { "type": "online", "version": "0.1.0" }
                })])
            }
        },
        vec![("gpu".into(), "0.2.0".into())],
        Wait {
            interval: Duration::from_millis(1),
            attempts: 2,
        },
    )
    .await
    .unwrap();
    assert!(result);
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
}

#[tokio::test]
async fn wait_stops_when_every_machine_reconnects() {
    let result = wait_for_reconnect(
        || async {
            Ok(vec![json!({
                "id": "gpu",
                "status": { "type": "online", "version": "0.2.0" }
            })])
        },
        vec![("gpu".into(), "0.2.0".into())],
        Wait {
            interval: Duration::from_millis(1),
            attempts: 45,
        },
    )
    .await
    .unwrap();
    assert!(!result);
}

#[tokio::test]
async fn wait_fails_when_a_machine_comes_back_incompatible() {
    let result = wait_for_reconnect(
        || async {
            Ok(vec![json!({
                "id": "gpu",
                "status": {
                    "type": "incompatible",
                    "reason": { "type": "protocol-mismatch", "worker": 1, "server": 2 }
                }
            })])
        },
        vec![("gpu".into(), "0.2.0".into())],
        Wait {
            interval: Duration::from_millis(1),
            attempts: 45,
        },
    )
    .await
    .unwrap();
    assert!(result);
}

#[test]
fn errors_are_actionable() {
    let forbidden = body_error(
        json!({ "_tag": "ForbiddenError", "message": "disabled" }),
        None,
    );
    assert!(forbidden.contains("OPENCODE_FLAGS=machines"));
    assert!(forbidden.contains("experimental.machines: true"));
    assert_eq!(
        forbidden,
        "Machines are experimental and disabled on this server. Turn them on with OPENCODE_FLAGS=machines or experimental.machines: true in your config."
    );
    let invalid = body_error(
        json!({ "_tag": "InvalidRequestError", "kind": "invalid_name", "message": "bad" }),
        Some("Bad"),
    );
    assert_eq!(
        invalid,
        "\"Bad\" is not a valid machine name. Use lowercase letters, digits, and hyphens, starting with a letter, 2 to 63 characters, and not \"local\"."
    );
    assert!(
        body_error(
            json!({ "_tag": "InvalidRequestError", "kind": "invalid_name", "message": "bad" }),
            None
        )
        .starts_with("That name is not")
    );
    // Any other invalid request is the server's message.
    assert_eq!(
        body_error(
            json!({ "_tag": "InvalidRequestError", "kind": "Payload", "message": "Missing key" }),
            Some("x")
        ),
        "Missing key"
    );
    let conflict = body_error(
        json!({ "_tag": "ConflictError", "resource": "gpu", "message": "paired" }),
        Some("gpu"),
    );
    assert!(conflict.contains("--replace"));
    assert!(conflict.contains("stops being able to connect"));
    assert!(conflict.starts_with("Machine \"gpu\" is already paired."));
    assert!(
        body_error(
            json!({ "_tag": "ConflictError", "message": "paired" }),
            None
        )
        .starts_with("This machine is already paired.")
    );
    assert_eq!(
        body_error(
            json!({ "_tag": "MachineNotFoundError", "machine": "x", "message": "missing" }),
            Some("x")
        ),
        "No machine named \"x\"."
    );
    assert_eq!(
        body_error(
            json!({ "_tag": "MachineNotFoundError", "machine": "y", "message": "missing" }),
            None
        ),
        "No machine named \"y\"."
    );
    assert_eq!(
        format_machine_error(&Failure::Other("Could not reach server".into()), Some("x")),
        "Could not reach server"
    );
}
