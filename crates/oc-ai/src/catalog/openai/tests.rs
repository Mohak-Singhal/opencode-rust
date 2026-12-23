use super::*;

#[test]
fn persistent_reasoning_covers_astra_and_healthcare_models() {
    assert!(persistent_reasoning_model("gpt-6.3-astra"));
    assert!(persistent_reasoning_model("gpt-6.3-astra-healthcare"));
    assert!(!persistent_reasoning_model("gpt-6.3-astra-v2"));
    assert!(!persistent_reasoning_model("gpt-6.2-astra"));
}

#[test]
fn codex_eligibility() {
    for id in [
        "gpt-5.6-sol",
        "gpt-6-astra",
        "gpt-5.10",
        "gpt-6.1-sol",
        "gpt-7",
    ] {
        assert!(codex_eligible(id), "{id}");
    }
    for id in [
        "gpt-5.5",
        "gpt-5.3-codex-spark",
        "gpt-5.4",
        "gpt-5.6",
        "gpt-4.1",
        "gpt-5",
        "gpt-5.04-astra",
        "gpt-4.99",
        "o3",
    ] {
        assert!(!codex_eligible(id), "{id}");
    }
}

#[test]
fn caps() {
    assert_eq!(input_cap("gpt-5.5"), LEGACY_INPUT);
    assert_eq!(input_cap("gpt-6-luna"), LEGACY_INPUT);
    assert_eq!(input_cap("gpt-6.1-sol"), CURRENT_INPUT);
    assert_eq!(input_cap("gpt-7"), CURRENT_INPUT);
    assert_eq!(input_cap("o3"), CURRENT_INPUT);
    let full = Limit {
        context: 1_050_000,
        input: Some(922_000),
        output: 128_000,
    };
    assert_eq!(
        capped_limit("gpt-5.6-sol", &full),
        Some(Limit {
            context: 400_000,
            input: Some(272_000),
            output: 128_000
        })
    );
    let small = Limit {
        context: 400_000,
        input: Some(272_000),
        output: 128_000,
    };
    assert_eq!(capped_limit("gpt-6.2-mini", &small), None);
    let no_input = Limit {
        context: 300_000,
        input: None,
        output: 10_000,
    };
    assert_eq!(
        capped_limit("gpt-5.6", &no_input),
        Some(Limit {
            context: 282_000,
            input: Some(272_000),
            output: 10_000
        })
    );
}

#[test]
fn codex_request_hook() {
    let mut headers = IndexMap::new();
    assert_eq!(
        codex_model_request(Some("https://api.openai.com/v1"), &mut headers, "ses_a").as_deref(),
        Some(CODEX_BASE_URL)
    );
    assert_eq!(
        headers.get("originator").map(String::as_str),
        Some("opencode")
    );
    assert_eq!(headers.get("session-id").map(String::as_str), Some("ses_a"));
    assert_eq!(
        codex_model_request(
            Some("https://proxy.example/v1?region=us"),
            &mut IndexMap::new(),
            "ses_a"
        ),
        None
    );
    assert_eq!(
        codex_model_request(Some("not a url"), &mut IndexMap::new(), "ses_a"),
        None
    );
    assert_eq!(
        codex_model_request(None, &mut IndexMap::new(), "ses_a"),
        None
    );
}
