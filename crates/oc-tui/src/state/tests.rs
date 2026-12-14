//! Tests for the persistent TUI state files.

use super::*;

fn tmp(name: &str) -> PathBuf {
    let d = std::env::temp_dir().join(format!(
        "oc-tui-test-{}-{}",
        std::process::id(),
        crate::util::id_body(false)
    ));
    std::fs::create_dir_all(&d).unwrap();
    d.join(name)
}

fn p(text: &str) -> PromptInfo {
    PromptInfo {
        text: text.into(),
        ..PromptInfo::empty()
    }
}

/// JSONL rewrites (`write_lines`, used by history truncation and stash removal) go through
/// same-directory atomic rename, so a concurrent reader only ever sees a complete old or
/// new file — never a torn one. Deterministic: a barrier releases reader and writer
/// together, and every interleaving must satisfy the invariant.
#[test]
fn jsonl_rewrites_are_never_torn_for_concurrent_readers() {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Barrier};
    let path = tmp("prompt-history-atomic.jsonl");
    let entries: Vec<PromptInfo> = (0..MAX_HISTORY).map(|i| p(&format!("entry {i}"))).collect();
    write_lines(&path, &entries);
    let barrier = Arc::new(Barrier::new(2));
    let done = Arc::new(AtomicBool::new(false));
    let writer = {
        let path = path.clone();
        let barrier = barrier.clone();
        let done = done.clone();
        let entries = entries.clone();
        std::thread::spawn(move || {
            barrier.wait();
            for i in 0..100 {
                let mut rotated = entries.clone();
                rotated.rotate_left(i % entries.len());
                write_lines(&path, &rotated);
            }
            done.store(true, Ordering::Release);
        })
    };
    barrier.wait();
    let mut reads = 0;
    loop {
        let text = std::fs::read_to_string(&path).expect("history stays readable");
        let lines: Vec<&str> = text.lines().filter(|l| !l.is_empty()).collect();
        assert_eq!(
            lines.len(),
            MAX_HISTORY,
            "torn rewrite: {} lines",
            lines.len()
        );
        for line in &lines {
            let value: serde_json::Value =
                serde_json::from_str(line).expect("complete JSON per line");
            PromptInfo::parse(&value).expect("complete prompt entry per line");
        }
        reads += 1;
        if done.load(Ordering::Acquire) {
            break;
        }
    }
    writer.join().unwrap();
    assert!(reads > 0, "reader never ran");
    assert_eq!(History::load(path).entries.len(), MAX_HISTORY);
}

#[test]
fn history_navigation() {
    let path = tmp("prompt-history.jsonl");
    let mut h = History::load(path.clone());
    let none = PromptInfo::empty;
    h.append(p("one"));
    h.append(p("two"));
    h.append(p("two"));
    assert_eq!(h.entries.len(), 2);
    // 2.3.0: Up from the live prompt always works and keeps it as the draft.
    assert_eq!(h.step(-1, "typed", none).unwrap().text, "two");
    assert_eq!(h.step(-1, "two", none).unwrap().text, "one");
    assert!(h.step(-1, "one", none).is_none());
    // An edited entry does not move.
    assert!(h.step(1, "one edited", none).is_none());
    assert_eq!(h.step(1, "one", none).unwrap().text, "two");
    assert_eq!(h.step(1, "two", none).unwrap().text, "typed");
    assert!(h.step(1, "typed", none).is_none());
    let reloaded = History::load(path);
    assert_eq!(reloaded.entries.len(), 2);
}

/// `history-provider.test.tsx`.
#[test]
fn history_provider_cases() {
    let none = PromptInfo::empty;
    // "down rejects at the newest history item with an empty prompt"
    let mut h = History::default();
    h.append(p("previous"));
    assert!(h.step(1, "", none).is_none());
    assert_eq!(h.step(-1, "", none).unwrap().text, "previous");
    assert_eq!(h.step(1, "previous", none).unwrap().text, "");
    // "shares prompt history across sessions and the home composer"
    let mut h = History::default();
    for t in ["a-one", "b-one", "a-two"] {
        h.append(p(t));
    }
    assert_eq!(h.step(-1, "", none).unwrap().text, "a-two");
    assert_eq!(h.step(-1, "a-two", none).unwrap().text, "b-one");
    assert_eq!(h.step(-1, "b-one", none).unwrap().text, "a-one");
    // "reset clears browsing position and live draft, and move returns a deep copy"
    let mut h = History::default();
    let pasted = PastedText {
        text: "a\nb\nc".into(),
        source: PastedSource {
            start: 0.0,
            end: 17.0,
            text: "[Pasted ~3 lines]".into(),
        },
    };
    h.append(PromptInfo {
        text: "[Pasted ~3 lines] ".into(),
        pasted: vec![pasted.clone()],
        ..PromptInfo::default()
    });
    let mut recalled = h.step(-1, "unsent draft", none).unwrap();
    assert_eq!(recalled.text, "[Pasted ~3 lines] ");
    recalled.pasted[0].source.start = 99.0;
    recalled.pasted.push(PastedText {
        text: "extra".into(),
        source: PastedSource {
            start: 0.0,
            end: 5.0,
            text: "extra".into(),
        },
    });
    h.reset();
    assert!(h.step(1, "", none).is_none());
    let again = h.step(-1, "fresh draft", none).unwrap();
    assert_eq!(again.pasted, vec![pasted]);
    assert_eq!(
        h.step(1, "[Pasted ~3 lines] ", none).unwrap().text,
        "fresh draft"
    );
    // The draft keeps the prompt's mode and pastes, with the text as typed.
    let mut h = History::default();
    h.append(p("previous"));
    let live = || PromptInfo {
        text: "stale".into(),
        mode: Some("shell".into()),
        ..PromptInfo::empty()
    };
    h.step(-1, "echo pen", live).unwrap();
    let back = h.step(1, "previous", none).unwrap();
    assert_eq!(
        (back.text.as_str(), back.mode.as_deref()),
        ("echo pen", Some("shell"))
    );
}

#[test]
fn stash_and_models() {
    let mut s = Stash::load(tmp("prompt-stash.jsonl"));
    s.push(p("a"));
    s.push(p("b"));
    assert_eq!(s.pop().unwrap().text, "b");
    assert_eq!(Stash::load(s.path.clone().unwrap()).entries.len(), 1);
    let path = tmp("model.json");
    std::fs::write(&path, r#"{"keep": 1}"#).unwrap();
    let mut m = ModelPrefs::load(path.clone());
    for i in 0..12 {
        m.add_recent("p", &format!("m{i}"));
    }
    m.add_recent("p", "m5");
    assert_eq!(m.recent.len(), 10);
    assert_eq!(m.recent[0].model_id, "m5");
    let raw: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(raw["keep"], 1);
    assert_eq!(raw["recent"][0]["providerID"], "p");
    m.set_speed("p/gpt", Some("fast"));
    assert_eq!(m.speed("p/gpt").as_deref(), Some("fast"));
    let raw: Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
    assert_eq!(raw["speed"]["p/gpt"], "fast");
    m.set_speed("p/gpt", None);
    assert_eq!(m.speed("p/gpt"), None);
    assert_eq!(
        cycle_variant(None, &["default".into(), "low".into(), "high".into()]),
        Some("low".into())
    );
    assert_eq!(
        cycle_variant(Some("high"), &["low".into(), "high".into()]),
        None
    );
    let speeds = vec![
        crate::api::types::ModelSpeed {
            base: "gpt".into(),
            id: "slow".into(),
            faster: false,
        },
        crate::api::types::ModelSpeed {
            base: "gpt".into(),
            id: "fast".into(),
            faster: true,
        },
    ];
    assert_eq!(cycle_model_speed(None, &speeds).as_deref(), Some("fast"));
    assert_eq!(
        cycle_model_speed(Some("slow"), &speeds).as_deref(),
        Some("standard")
    );
    assert_eq!(
        cycle_model_speed(Some("standard"), &speeds).as_deref(),
        Some("fast")
    );
    assert_eq!(
        cycle_model_speed(Some("fast"), &speeds).as_deref(),
        Some("slow")
    );
}
