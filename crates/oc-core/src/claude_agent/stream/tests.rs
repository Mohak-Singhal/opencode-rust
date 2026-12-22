use super::*;

fn result(extra: Value) -> Value {
    let mut base = json!({ "type": "result", "subtype": "success", "is_error": false, "result": "", "num_turns": 1, "stop_reason": "end_turn", "usage": {} });
    for (k, v) in extra.as_object().unwrap() {
        base[k] = v.clone();
    }
    base
}

#[test]
fn login_text_points_at_the_cli() {
    let mut f = Failure::default();
    let error = f.check(&result(
        json!({ "is_error": true, "result": "Invalid API key · Please run /login" }),
    ));
    assert_eq!(
        error.as_deref(),
        Some("Invalid API key · Run `claude auth login` in a terminal")
    );
}

#[test]
fn server_errors_and_limits() {
    let mut f = Failure::default();
    assert_eq!(
        f.check(&result(
            json!({ "is_error": true, "api_error_status": 529 })
        ))
        .as_deref(),
        Some(
            "Anthropic is overloaded (529). Claude Code exhausted its retries. Try again shortly."
        )
    );
    let mut f = Failure::default();
    f.check(
        &json!({ "type": "rate_limit_event", "rate_limit_info": { "status": "rejected", "rateLimitType": "five_hour", "resetsAt": 1792213800 } }),
    );
    assert_eq!(
        f.check(&result(
            json!({ "is_error": true, "api_error_status": 429 })
        ))
        .as_deref(),
        Some(
            "Claude Code subscription limit reached (five hour). Resets at 2026-10-17T05:10:00.000Z."
        )
    );
    assert!(f.is_limited());
    assert!(f.retry_after_ms().is_some());
    assert_eq!(
        f.body().and_then(|b| serde_json::from_str::<Value>(b).ok()),
        Some(json!({ "status": "rejected", "rateLimitType": "five_hour", "resetsAt": 1792213800 }))
    );
    let mut f = Failure::default();
    f.check(&json!({ "type": "assistant", "parent_tool_use_id": null, "error": "billing_error", "message": {} }));
    assert_eq!(
        f.check(&result(
            json!({ "is_error": true, "result": "Credit balance is too low" })
        ))
        .as_deref(),
        Some("Credit balance is too low")
    );
    let mut f = Failure::default();
    assert_eq!(
        f.check(&result(json!({ "is_error": true }))).as_deref(),
        Some("Claude Code could not finish its reply")
    );
    let mut f = Failure::default();
    assert_eq!(
        f.check(&json!({ "type": "result", "subtype": "error_during_execution", "errors": ["a", "b"], "is_error": true })).as_deref(),
        Some("a\nb")
    );
    let mut f = Failure::default();
    assert!(f.check(&result(json!({ "result": "ok" }))).is_none());
}

#[test]
fn usage_takes_the_last_call_input_and_sums_output() {
    let mut u = Usage::default();
    u.update("a", &json!({ "input_tokens": 2, "cache_read_input_tokens": 10, "cache_creation_input_tokens": 5, "output_tokens": 20 }));
    u.update(
        "a",
        &json!({ "output_tokens": 30, "output_tokens_details": { "thinking_tokens": 4 } }),
    );
    u.update(
        "b",
        &json!({ "input_tokens": 3, "cache_read_input_tokens": 1, "output_tokens": 7 }),
    );
    u.result(&json!({ "input_tokens": 999 }));
    assert_eq!(
        u.snapshot(),
        json!({ "inputTokens": { "total": 4, "noCache": 3, "cacheRead": 1, "cacheWrite": 0 }, "outputTokens": { "total": 37, "reasoning": 4, "text": 33 } })
    );
}
