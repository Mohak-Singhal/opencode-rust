//! Unit tests for the `auth` command helpers.

use super::form::validate_text;
use super::login::login_choices;
use super::login::paste_loop;
use super::*;

#[test]
fn shared_form_checks_keep_cli_missing_values_and_messages() {
    let field = json!({"type":"string","minLength":2,"pattern":"["});
    assert_eq!(validate_text(&field, ""), None);
    assert_eq!(
        validate_text(&field, "a").as_deref(),
        Some("Must be at least 2 characters")
    );
    assert_eq!(
        validate_text(&field, "ab").as_deref(),
        Some("Invalid format")
    );
    let field = json!({"type":"integer","minimum":2});
    assert_eq!(
        validate_text(&field, "1.5").as_deref(),
        Some("Expected an integer")
    );
    assert_eq!(
        validate_text(&field, "1").as_deref(),
        Some("Must be at least 2")
    );
    let field = json!({"type":"string","minLength":2,"format":"uri"});
    assert_eq!(validate_text(&field, "mailto:user@example.com"), None);
    let field = json!({"type":"string","format":"date-time"});
    assert_eq!(validate_text(&field, "2026-12-06"), None);
}

#[test]
fn resolves_integrations_and_methods() {
    let list = vec![
        json!({"id": "openai", "name": "OpenAI"}),
        json!({"id": "a", "name": "Dup"}),
        json!({"id": "b", "name": "dup"}),
    ];
    assert_eq!(
        s(&resolve_integration(&list, "openai/").unwrap(), "id"),
        "openai"
    );
    assert_eq!(
        s(&resolve_integration(&list, "OPENAI").unwrap(), "id"),
        "openai"
    );
    assert_eq!(
        resolve_integration(&list, "dup").unwrap_err().to_string(),
        "Integration name \"dup\" is ambiguous: a, b"
    );
    assert_eq!(
        resolve_integration(&list, "x").unwrap_err().to_string(),
        "Integration not found: x"
    );
    let methods = vec![
        json!({"type": "oauth", "id": "o", "label": "Browser"}),
        json!({"type": "key"}),
    ];
    assert_eq!(s(&resolve_method(&methods, "KEY").unwrap(), "type"), "key");
    assert_eq!(
        resolve_method(&methods, "zz").unwrap_err().to_string(),
        "Authentication method not found: zz. Available: o, key"
    );
}

fn integration(id: &str, name: &str, extra: Value) -> Value {
    let mut v = json!({"id": id, "name": name, "methods": [{"type": "key"}], "connections": []});
    for (k, x) in extra.as_object().cloned().unwrap_or_default() {
        v[k] = x;
    }
    v
}

// `auth-login-choices.test.ts`
#[test]
fn groups_the_cli_choices_like_connect_while_keeping_stable_login_ids() {
    let choices = login_choices(&[
        integration("mistral", "Mistral", json!({})),
        integration("openai", "OpenAI", json!({})),
        integration("linear", "Linear", json!({"metadata": {"source": "mcp"}})),
        integration("github", "GitHub", json!({"metadata": {"source": "mcp"}})),
        integration("opencode", "OpenCode Console", json!({})),
        integration(
            "opencode-go",
            "OpenCode Go",
            json!({"connections": [{"type": "credential", "id": "go", "label": "Go", "method": "key"}]}),
        ),
        integration(
            "unused",
            "Unused",
            json!({"methods": [{"type": "env", "names": ["UNUSED_KEY"]}]}),
        ),
    ]);
    let got: Vec<(&str, &str, &str, bool)> = choices
        .iter()
        .map(|c| {
            (
                c.value.as_str(),
                c.label.as_str(),
                c.category.as_str(),
                c.connected,
            )
        })
        .collect();
    assert_eq!(
        got,
        [
            ("github", "GitHub", "MCP", false),
            ("linear", "Linear", "MCP", false),
            ("opencode-go", "OpenCode Go", "Popular", true),
            ("opencode", "OpenCode Console", "Popular", false),
            ("openai", "OpenAI", "Popular", false),
            ("mistral", "Mistral", "Services", false),
        ]
    );
}

#[test]
fn hides_opencode_go_until_a_go_key_is_saved() {
    let choices = login_choices(&[
        integration("opencode", "OpenCode Console", json!({})),
        integration(
            "opencode-go",
            "OpenCode Go",
            json!({"connections": [{"type": "env", "name": "OPENCODE_API_KEY"}]}),
        ),
    ]);
    assert_eq!(
        choices.iter().map(|c| c.value.as_str()).collect::<Vec<_>>(),
        ["opencode"]
    );
}

#[test]
fn pasted_redirects_are_asked_again_after_an_error() {
    let mut answers = vec![
        Some("http://localhost/cb?code=a".to_string()),
        Some("http://localhost/cb?code=b".to_string()),
    ]
    .into_iter();
    let (mut sent, mut logged) = (vec![], vec![]);
    paste_loop(
        || answers.next().flatten(),
        |code| {
            sent.push(code.to_string());
            if sent.len() == 1 {
                Err("Invalid redirect".into())
            } else {
                Ok(())
            }
        },
        |m| logged.push(m.to_string()),
    );
    assert_eq!(
        sent,
        ["http://localhost/cb?code=a", "http://localhost/cb?code=b"]
    );
    assert_eq!(logged, ["Invalid redirect"]);
    // An aborted prompt (the wait settled first) ends the loop without a request.
    let mut calls = 0;
    paste_loop(
        || None,
        |_| {
            calls += 1;
            Ok(())
        },
        |_| {},
    );
    assert_eq!(calls, 0);
}

#[test]
fn form_answers() {
    let fields = json!([{"key": "region", "type": "string"}, {"key": "n", "type": "integer", "when": [{"key": "region", "op": "eq", "value": "x"}]}]);
    let Ok(Some(a)) = answer_form(Some(&fields), &["region=x".into(), "n=3".into()]) else {
        panic!()
    };
    assert_eq!(a, json!({"region": "x", "n": 3}));
    let Err(Flow::Error(e)) = answer_form(Some(&fields), &["region=y".into(), "n=3".into()]) else {
        panic!()
    };
    assert_eq!(e.to_string(), "Form field is not active: n");
    let Err(Flow::Error(e)) = answer_form(Some(&fields), &["=3".into()]) else {
        panic!()
    };
    assert_eq!(e.to_string(), "Expected --answer key=value");
    let Err(Flow::Error(e)) = answer_form(Some(&fields), &["q=3".into()]) else {
        panic!()
    };
    assert_eq!(e.to_string(), "Unknown form field: q");
}
