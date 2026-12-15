use super::*;
use crate::api::types::{ErrorResponse, ModelCost, ModelLimit as Window};
use chrono::{Local, TimeZone};

const RESET: f64 = 1_793_491_200_000.0; // Date.UTC(2026, 10, 1)

fn budget(id: &str) -> Budget {
    Budget {
        id: id.into(),
        limit: 100.0,
        spent: 0.0,
        scope: "each".into(),
        per: "set".into(),
        coverage: "all".into(),
        resets_at: RESET,
        ..Default::default()
    }
}

fn info(budgets: Vec<Budget>) -> Info {
    Info {
        workspace: Workspace {
            id: "wrk_1".into(),
            name: Some("Acme".into()),
            usage_url: "https://opencode.ai/wrk_1/activity/overview".into(),
        },
        go: None,
        budgets,
    }
}

fn sol() -> ModelInfo {
    ModelInfo {
        id: "gpt-5.6-sol".into(),
        provider_id: "opencode".into(),
        cost: vec![ModelCost {
            input: 4.0,
            output: 0.0,
        }],
        limit: Window {
            context: 1_000_000.0,
            ..Default::default()
        },
        ..Default::default()
    }
}

fn served() -> ProviderInfo {
    ProviderInfo {
        id: "opencode".into(),
        integration_id: Some("opencode".into()),
        ..Default::default()
    }
}

fn bm(provider: &str, model: &str, name: &str, spent: Option<f64>) -> BudgetModel {
    BudgetModel {
        provider_id: provider.into(),
        model_id: model.into(),
        name: name.into(),
        spent,
    }
}

#[test]
fn the_limit_closest_to_running_out_sets_what_a_model_has_left() {
    let limits = info(vec![
        Budget {
            limit: 500.0,
            spent: 100.0,
            ..budget("all")
        },
        Budget {
            coverage: "models".into(),
            per: "model".into(),
            limit: 50.0,
            spent: 50.0,
            models: vec![
                bm("opencode", "gpt-5.6-sol", "GPT 5.6 Sol", Some(20.0)),
                bm("opencode", "claude-opus-5", "Claude Opus 5", Some(50.0)),
            ],
            ..budget("each")
        },
    ]);
    let u = model_usage(&limits, &sol(), Some(&served())).unwrap();
    assert_eq!((u.left, u.reached, u.resets_at), (30.0, false, RESET));
    assert_eq!(
        u.limits
            .iter()
            .map(|l| (l.budget.id.as_str(), l.spent))
            .collect::<Vec<_>>(),
        vec![("each", 20.0), ("all", 100.0)]
    );
    let opus = ModelInfo {
        id: "claude-opus-5".into(),
        ..sol()
    };
    let u = model_usage(&limits, &opus, Some(&served())).unwrap();
    assert_eq!((u.left, u.reached), (0.0, true));
    let go = ProviderInfo {
        id: "opencode-go".into(),
        integration_id: Some("opencode".into()),
        ..Default::default()
    };
    assert!(
        model_usage(
            &limits,
            &ModelInfo {
                provider_id: "opencode-go".into(),
                ..sol()
            },
            Some(&go)
        )
        .is_none()
    );
    let openai = ProviderInfo {
        id: "openai".into(),
        ..Default::default()
    };
    assert!(
        model_usage(
            &limits,
            &ModelInfo {
                provider_id: "openai".into(),
                ..sol()
            },
            Some(&openai)
        )
        .is_none()
    );
    let free = ModelInfo {
        cost: vec![ModelCost {
            input: 0.0,
            output: 0.0,
        }],
        ..sol()
    };
    assert!(model_usage(&limits, &free, Some(&served())).is_none());
}

#[test]
fn warns_by_how_many_full_requests_are_left_on_the_model() {
    let level = |spent: f64| {
        usage_level(
            &model_usage(
                &info(vec![Budget {
                    spent,
                    ..budget("all")
                }]),
                &sol(),
                Some(&served()),
            )
            .unwrap(),
            &sol(),
        )
    };
    assert_eq!(level(80.0), Level::Plenty);
    assert_eq!(level(90.0), Level::Low);
    assert_eq!(level(97.0), Level::Out);
    assert_eq!(level(100.0), Level::Reached);
}

#[test]
fn writes_dollars_and_resets_the_way_limits_read() {
    let v: Vec<String> = [6.0, 1.2, 0.004, 0.0, 1240.0]
        .into_iter()
        .map(format_dollars)
        .collect();
    assert_eq!(v, ["$6", "$1.20", "<$0.01", "$0", "$1,240"]);
    let local = |y, mo, d, h| {
        Local
            .with_ymd_and_hms(y, mo, d, h, 0, 0)
            .unwrap()
            .timestamp_millis()
    };
    let now = local(2026, 10, 24, 9);
    assert_eq!(
        format_reset_at(local(2026, 10, 24, 17) as f64, now),
        "5:00 PM today"
    );
    assert_eq!(format_reset_at(local(2026, 11, 1, 0) as f64, now), "Nov 1");
    assert_eq!(
        format_reset_at(local(2026, 10, 31, 19) as f64, now),
        "Oct 31, 7:00 PM"
    );
}

#[test]
fn says_who_spends_from_a_limit_and_which_models_it_pools() {
    assert_eq!(
        limit_scope(
            &Budget {
                coverage: "models".into(),
                vendors: vec!["OpenAI".into()],
                ..budget("a")
            },
            Some("Acme")
        ),
        "Only you · All OpenAI models"
    );
    assert_eq!(
        limit_scope(
            &Budget {
                scope: "combined".into(),
                shared: true,
                ..budget("b")
            },
            Some("Acme")
        ),
        "Everyone in Acme · All models"
    );
    assert_eq!(
        limit_scope(
            &Budget {
                scope: "combined".into(),
                coverage: "models".into(),
                input_price_at_least: Some(3.0),
                ..budget("c")
            },
            Some("Acme")
        ),
        "You and others · Models over $3 per 1M"
    );
    let picked = Budget {
        coverage: "models".into(),
        picked: true,
        models: ["A", "B", "C", "D"]
            .iter()
            .map(|n| bm("opencode", n, n, None))
            .collect(),
        ..budget("d")
    };
    assert_eq!(
        limit_scope(&picked, Some("Acme")),
        "Only you · A, B, C +1 more"
    );
    assert_eq!(
        limit_scope(
            &Budget {
                coverage: "models".into(),
                per: "model".into(),
                vendors: vec!["OpenAI".into()],
                ..budget("e")
            },
            Some("Acme")
        ),
        "Only you"
    );
    assert_eq!(
        limit_scope(
            &Budget {
                coverage: "models".into(),
                vendors: vec!["A".into(), "B".into(), "C".into()],
                input_price_at_least: Some(1.5),
                ..budget("f")
            },
            None
        ),
        "Only you · A, B, and C models over $1.50 per 1M"
    );
}

#[test]
fn reads_when_a_refused_requests_limit_resets_from_either_error_envelope() {
    let err = |body: String| SessionError {
        response: Some(ErrorResponse { body }),
        ..Default::default()
    };
    let at = "2026-11-01T00:00:00.000Z";
    let a = err(serde_json::json!({ "type": "error", "error": {}, "metadata": { "coverage": "all", "resetsAt": at } }).to_string());
    assert_eq!(refusal_reset(Some(&a)), Some(RESET));
    let b = err(serde_json::json!({ "error": { "code": 429, "details": [{ "reason": "BudgetLimitError", "metadata": { "coverage": "models", "resetsAt": at } }] } }).to_string());
    assert_eq!(refusal_reset(Some(&b)), Some(RESET));
    assert_eq!(refusal_reset(Some(&err("{}".into()))), None);
}

#[test]
fn go_limit_metadata() {
    let e = SessionError {
        response: Some(ErrorResponse {
            body: r#"{"metadata":{"limitName":"5 hour","workspace":"wrk_01ABC"}}"#.into(),
        }),
        ..Default::default()
    };
    assert_eq!(go_limit_name(Some(&e)).as_deref(), Some("5 hour"));
    assert_eq!(
        go_limit_link(Some(&e)),
        "https://opencode.ai/console/wrk_01ABC/go"
    );
    assert_eq!(go_limit_link(None), "https://opencode.ai/console");
    let r = SessionError {
        retry_after_ms: Some(1000.0),
        ..Default::default()
    };
    assert_eq!(retry_reset(Some(&r), 5), Some(1005.0));
    // 2.2.7: a monthly Go limit keeps its reset weeks out (up to 45 days).
    let r = SessionError {
        retry_after_ms: Some(25.0 * 86_400_000.0),
        ..Default::default()
    };
    assert_eq!(retry_reset(Some(&r), 5), Some(5.0 + 25.0 * 86_400_000.0));
    let r = SessionError {
        retry_after_ms: Some(60.0 * 86_400_000.0),
        ..Default::default()
    };
    assert_eq!(retry_reset(Some(&r), 5), None);
}

#[test]
fn go_limit_links_name_new_and_migrated_workspaces() {
    let body = |w: &str| SessionError {
        response: Some(ErrorResponse {
            body: serde_json::json!({ "metadata": { "workspace": w } }).to_string(),
        }),
        ..Default::default()
    };
    assert_eq!(
        go_limit_link(Some(&body("org_01JXYZ7Q2M"))),
        "https://opencode.ai/console/org_01JXYZ7Q2M/go"
    );
    assert_eq!(
        go_limit_link(Some(&body("wrk_legacy"))),
        "https://opencode.ai/console/wrk_legacy/go"
    );
    assert_eq!(
        go_limit_link(Some(&body("org_a-b"))),
        "https://opencode.ai/console/org_a-b/go"
    );
    assert_eq!(
        go_limit_link(Some(&body("acct_other"))),
        "https://opencode.ai/console"
    );
}
