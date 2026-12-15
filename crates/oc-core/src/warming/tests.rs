use super::*;
use oc_config::schema::{Duration as ConfigDuration, WarmingInfo};
use serde_json::json;

fn cache(value: Value) -> serde_json::Map<String, Value> {
    value.as_object().cloned().unwrap()
}

#[test]
fn parses_cache_ttls() {
    assert_eq!(parse_ttl(Some("5m")), Some(300_000.0));
    assert_eq!(parse_ttl(Some("1h")), Some(3_600_000.0));
    assert_eq!(parse_ttl(Some("30s")), Some(30_000.0));
    assert_eq!(parse_ttl(Some("250ms")), Some(250.0));
    assert_eq!(parse_ttl(Some("1d")), Some(86_400_000.0));
    assert_eq!(parse_ttl(Some("5 minutes")), None);
    assert_eq!(parse_ttl(None), None);
}

#[test]
fn decides_like_upstream() {
    let on = Configured::Enabled(true);
    let settings = |interval: f64, ttl: f64| Settings {
        prompt: DEFAULT_PROMPT.into(),
        interval,
        duration: DEFAULT_DURATION_MS,
        ttl,
    };
    assert_eq!(decide(None, None, "m"), Decision::Off);
    assert_eq!(
        decide(None, Some(&Configured::Enabled(false)), "m"),
        Decision::Off
    );
    assert_eq!(
        decide(None, Some(&on), "m"),
        Decision::Warm(settings(240_000.0, 300_000.0))
    );
    assert_eq!(
        decide(Some(&cache(json!({"ttl": "5m"}))), Some(&on), "m"),
        Decision::Warm(settings(270_000.0, 300_000.0))
    );
    assert_eq!(
        decide(Some(&cache(json!({"ttl": "1h"}))), Some(&on), "m"),
        Decision::CacheOutlivesWindow
    );
    // A model's `false` wins over the top level, its `true` turns warming on without one.
    assert_eq!(
        decide(Some(&cache(json!({"warming": false}))), Some(&on), "m"),
        Decision::Off
    );
    assert_eq!(
        decide(Some(&cache(json!({"warming": true}))), None, "m"),
        Decision::Warm(settings(240_000.0, 300_000.0))
    );
    // An invalid model setting falls back to the top level.
    assert_eq!(
        decide(
            Some(&cache(json!({"warming": {"interval": "soon"}}))),
            None,
            "m"
        ),
        Decision::Off
    );
    assert_eq!(
        decide(
            Some(&cache(json!({"warming": {"interval": "soon"}}))),
            Some(&on),
            "m"
        ),
        Decision::Warm(settings(240_000.0, 300_000.0))
    );
    // The model's timing overlays the top level's; the prompt comes from the top level.
    let global = Configured::Settings(WarmingInfo {
        prompt: Some("Reply pong".into()),
        interval: Some(WarmingInterval::Duration(ConfigDuration::minutes(2.0))),
        duration: None,
    });
    let decided = decide(
        Some(&cache(json!({"warming": {"duration": "1 hour"}}))),
        Some(&global),
        "m",
    );
    assert_eq!(
        decided,
        Decision::Warm(Settings {
            prompt: "Reply pong".into(),
            interval: 120_000.0,
            duration: 3_600_000.0,
            ttl: 300_000.0
        })
    );
    // An explicit interval longer than five minutes implies a cache lasting that long.
    let decided = decide(
        Some(&cache(json!({"warming": {"interval": "10 minutes"}}))),
        Some(&on),
        "m",
    );
    assert_eq!(decided, Decision::Warm(settings(600_000.0, 600_000.0)));
    // An explicit interval as long as the window is rejected, even with "1h" caches.
    let decided = decide(
        Some(&cache(
            json!({"ttl": "1h", "warming": {"interval": "30 minutes"}}),
        )),
        Some(&on),
        "m",
    );
    assert_eq!(
        decided,
        Decision::InvalidInterval {
            interval: 1_800_000.0,
            duration: 1_800_000.0
        }
    );
    let decided = decide(
        Some(&cache(json!({"warming": {"interval": "0 millis"}}))),
        Some(&on),
        "m",
    );
    assert_eq!(
        decided,
        Decision::InvalidInterval {
            interval: 0.0,
            duration: 1_800_000.0
        }
    );
    // An "auto" interval with an infinite window is invalid, not outlived.
    let decided = decide(
        Some(&cache(json!({"warming": {"duration": "Infinity"}}))),
        Some(&on),
        "m",
    );
    assert!(
        matches!(decided, Decision::InvalidInterval { interval, duration } if interval == 240_000.0 && duration.is_infinite()),
        "{decided:?}"
    );
}

#[test]
fn reads_the_last_user_text() {
    use oc_ai::types::{ContentPart, Message, Role};
    assert_eq!(
        last_text(&[Message::user_text("a"), Message::user_text("b")]),
        Some("b")
    );
    assert_eq!(
        last_text(&[Message::new(
            Role::User,
            vec![ContentPart::text("a"), ContentPart::text("b")]
        )]),
        None
    );
    assert_eq!(
        last_text(&[Message::assistant(vec![ContentPart::text("a")])]),
        None
    );
    assert_eq!(last_text(&[]), None);
}
