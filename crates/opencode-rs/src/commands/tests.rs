//! Unit tests for the shared command handlers.

use super::api::interpolate;
use super::debug::{heap_join, posix_join, posix_normalize};
use super::pair::{Consent, ConsentPrompt, remote_consent};
use super::service_cmd::{disable_remote, js_number};
use super::*;
use crate::service::ServiceConfig;

#[test]
fn interpolates_like_api_ts() {
    let mut p = indexmap::IndexMap::new();
    p.insert("sessionID".to_string(), "ses/a".to_string());
    p.insert("workspace".to_string(), "work".to_string());
    assert_eq!(
        interpolate("/api/session/{sessionID}", &p).unwrap(),
        "/api/session/ses%2Fa?workspace=work"
    );
    assert!(
        interpolate("/x/{missing}", &p)
            .unwrap_err()
            .to_string()
            .contains("Missing path parameter: missing")
    );
}

#[test]
fn heap_dump_paths() {
    assert_eq!(posix_normalize("/a/b/../c/./d/"), "/a/c/d");
    assert_eq!(
        posix_join("/tmp/dumps/", "x.heapsnapshot"),
        "/tmp/dumps/x.heapsnapshot"
    );
    assert_eq!(posix_join("/tmp//dumps", "x"), "/tmp/dumps/x");
    assert_eq!(
        heap_join("/var/log/opencode/x.heapsnapshot", "/tmp/d"),
        "/tmp/d/x.heapsnapshot"
    );
    assert_eq!(
        heap_join("C:\\logs\\x.heapsnapshot", "D:/dumps/"),
        "D:\\dumps\\x.heapsnapshot"
    );
}

#[test]
fn js_numbers() {
    assert_eq!(js_number(" 80 "), Some(80.0));
    assert_eq!(js_number("1e3"), Some(1000.0));
    assert_eq!(js_number("abc"), None);
}

// `pair-remote-consent.test.ts`

fn temp_global(dir: &std::path::Path) -> Global {
    Global {
        home: dir.join("home"),
        data: dir.join("data"),
        cache: dir.join("cache"),
        config: dir.join("config"),
        state: dir.join("state"),
        tmp: dir.join("tmp"),
        bin: dir.join("bin"),
        log: dir.join("log"),
        repos: dir.join("repos"),
    }
}

/// Records whether the user was asked so tests can assert the prompt was skipped.
struct Terminal {
    interactive: bool,
    answer: Option<bool>,
    asked: std::cell::Cell<usize>,
}

impl Terminal {
    fn new(interactive: bool, answer: Option<bool>) -> Terminal {
        Terminal {
            interactive,
            answer,
            asked: std::cell::Cell::new(0),
        }
    }
}

impl ConsentPrompt for Terminal {
    fn interactive(&self) -> bool {
        self.interactive
    }
    fn confirm(&self) -> Result<bool, crate::ui::Cancelled> {
        self.asked.set(self.asked.get() + 1);
        self.answer.ok_or(crate::ui::Cancelled)
    }
}

fn consent(config: &ServiceConfig, yes: bool, terminal: &Terminal) -> Consent {
    remote_consent(config, &config.read(), yes, terminal).unwrap()
}

fn saved(config: &ServiceConfig) -> Value {
    serde_json::to_value(config.read()).unwrap()
}

#[test]
fn first_enable_asks_before_remote_access_is_enabled_and_remembers_acceptance() {
    let dir = tempfile::tempdir().unwrap();
    let config = ServiceConfig::new(&temp_global(dir.path()));
    let accepting = Terminal::new(true, Some(true));
    assert_eq!(consent(&config, false, &accepting), Consent::Accepted);
    assert_eq!(accepting.asked.get(), 1);
    assert_eq!(saved(&config), serde_json::json!({"remoteAccepted": true}));

    let again = Terminal::new(true, Some(false));
    assert_eq!(consent(&config, false, &again), Consent::Accepted);
    assert_eq!(again.asked.get(), 0);
}

#[test]
fn declining_enables_nothing_and_asks_again_next_time() {
    let dir = tempfile::tempdir().unwrap();
    let config = ServiceConfig::new(&temp_global(dir.path()));
    let declining = Terminal::new(true, Some(false));
    assert_eq!(consent(&config, false, &declining), Consent::Refused(0));
    assert_eq!(declining.asked.get(), 1);
    assert_eq!(saved(&config), serde_json::json!({}));

    let cancelling = Terminal::new(true, None);
    assert_eq!(consent(&config, false, &cancelling), Consent::Refused(130));
    assert_eq!(saved(&config), serde_json::json!({}));
}

#[test]
fn already_enabled_or_previously_enabled_remote_access_does_not_ask() {
    let dir = tempfile::tempdir().unwrap();
    let config = ServiceConfig::new(&temp_global(dir.path()));
    config.remote().unwrap();
    let enabled = Terminal::new(false, None);
    assert_eq!(consent(&config, false, &enabled), Consent::Accepted);
    assert_eq!(enabled.asked.get(), 0);

    // Turning remote access off forgets the address but not that it was enabled.
    let mut info = config.read();
    disable_remote(&mut info);
    config.write(&info).unwrap();
    assert_eq!(saved(&config), serde_json::json!({"remoteAccepted": true}));
    let disabled = Terminal::new(false, None);
    assert_eq!(consent(&config, false, &disabled), Consent::Accepted);
    assert_eq!(disabled.asked.get(), 0);
}

#[test]
fn remote_route_is_random_stable_and_a_valid_tunnel_route() {
    let dir = tempfile::tempdir().unwrap();
    let config = ServiceConfig::new(&temp_global(dir.path()));
    let route = config.remote().unwrap();
    assert!(
        route.len() == 16
            && route
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)),
        "{route}"
    );
    // The tunnel client rejects invalid route names, which would keep the service from ever attaching.
    let routes = [(route.clone(), "127.0.0.1:4096".to_string())];
    assert!(oc_tunnel::names::validate_routes(routes.iter().map(|(a, b)| (a, b))).is_ok());
    assert_eq!(
        saved(&config),
        serde_json::json!({"remote": {"route": route}})
    );
    assert_eq!(config.remote().unwrap(), route);
    let mut info = config.read();
    disable_remote(&mut info);
    config.write(&info).unwrap();
    assert_ne!(config.remote().unwrap(), route);
}

#[test]
fn without_a_terminal_first_enable_fails_unless_yes_accepts() {
    let dir = tempfile::tempdir().unwrap();
    let config = ServiceConfig::new(&temp_global(dir.path()));
    let headless = Terminal::new(false, None);
    assert_eq!(consent(&config, false, &headless), Consent::Refused(1));
    assert_eq!(headless.asked.get(), 0);
    assert_eq!(saved(&config), serde_json::json!({}));

    assert_eq!(consent(&config, true, &headless), Consent::Accepted);
    assert_eq!(headless.asked.get(), 0);
    assert_eq!(saved(&config), serde_json::json!({"remoteAccepted": true}));
}
