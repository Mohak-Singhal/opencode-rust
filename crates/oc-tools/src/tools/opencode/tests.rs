use super::*;

fn model(p: &str, id: &str, family: Option<&str>, released: f64) -> ModelSummary {
    ModelSummary {
        provider_id: p.into(),
        id: id.into(),
        name: id.to_uppercase(),
        family: family.map(String::from),
        released,
        variants: vec![],
        cost: json!([]),
        status: "active".into(),
        input: vec![],
    }
}

#[test]
fn definitions_and_names() {
    let tools = tools();
    let names: Vec<String> = tools
        .iter()
        .map(|t| t.definition(&DefinitionContext::default()).name)
        .collect();
    // v2.6.3 alignment (f731ca0): SessionCreate was inserted at the front.
    // Order: create, rename, move, worktree_create, worktree_list,
    // worktree_remove (the only "edit"-permission tool), models (unpinned).
    assert_eq!(names[0], "opencode_session_create");
    assert_eq!(tools[5].options().permission.as_deref(), Some("edit"));
    assert!(tools[2].options().pinned);
    assert!(!tools[6].options().pinned);
}

#[test]
fn model_tool_schema_includes_video_models() {
    let tool = OpenCodeTool {
        kind: Kind2::Models,
    };
    let schema = tool.definition(&DefinitionContext::default()).input_schema;
    assert_eq!(
        schema["properties"]["type"]["enum"],
        json!(["chat", "image", "video", "decision"])
    );
    assert!(
        schema["properties"]["type"]["description"]
            .as_str()
            .unwrap()
            .contains("\"decision\": a classifier that answers questions with probabilities")
    );
}

#[test]
fn worktree_create_trims() {
    let tool = OpenCodeTool {
        kind: Kind2::WorktreeCreate,
    };
    let issues = tool.validate(&json!({"name": "  "}));
    assert_eq!(
        issues[0].message,
        "Expected a value with a length of at least 1"
    );
    assert!(tool.validate(&json!({"name": " a "})).is_empty());
}

#[test]
fn models_listing() {
    let models = vec![
        model("openai", "gpt-5", Some("gpt"), 3.0),
        model("openai", "gpt-4", Some("gpt"), 1.0),
        model("anthropic", "claude", Some("claude"), 2.0),
        model("zed", "z1", None, 0.0),
    ];
    let names = vec![("openai".to_string(), "OpenAI".to_string())];
    let out = models_page(
        models.clone(),
        &names,
        Some("openai"),
        None,
        None,
        false,
        0,
        20,
    );
    assert_eq!(out["total"], json!(3));
    assert_eq!(out["providers"][0]["id"], json!("openai"));
    assert_eq!(out["providers"][0]["name"], json!("OpenAI"));
    assert_eq!(
        out["providers"][0]["models"][0]["id"],
        json!("openai/gpt-5")
    );
    assert_eq!(out["providers"][1]["id"], json!("anthropic"));
    assert_eq!(out["next"], Value::Null);
    let out = models_page(
        models.clone(),
        &names,
        None,
        Some("GPT"),
        Some("openai"),
        true,
        0,
        1,
    );
    assert_eq!(out["total"], json!(2));
    assert_eq!(out["next"], json!(1));
}

// "groups available models by provider with paging" (tool-opencode.test.ts).
#[test]
fn models_groups_by_provider_with_paging() {
    let named = |p: &str, id: &str, name: &str, family: Option<&str>, released: f64| ModelSummary {
        name: name.into(),
        ..model(p, id, family, released)
    };
    let mut alpha = named("test", "alpha", "Alpha", None, 300.0);
    alpha.variants = vec!["fast".into()];
    alpha.status = "beta".into();
    let models = vec![
        alpha,
        named("other", "beta", "Beta", None, 200.0),
        named("other", "gamma", "Gamma Flash", Some("gamma"), 100.0),
        // Same family and release day as gamma, like a free and a paid offering of one model.
        named(
            "other",
            "gamma-free",
            "Gamma Flash Free",
            Some("gamma"),
            100.0,
        ),
        named("other", "gamma-old", "Gamma Flash Old", Some("gamma"), 50.0),
    ];
    let names = vec![("other".to_string(), "Other Provider".to_string())];
    let run =
        |query: Option<&str>, provider: Option<&str>, all: bool, offset: usize, limit: usize| {
            models_page(
                models.clone(),
                &names,
                Some("test"),
                query,
                provider,
                all,
                offset,
                limit,
            )
        };
    let ids = |out: &Value| -> Vec<Vec<String>> {
        out["providers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| {
                p["models"]
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|m| m["id"].as_str().unwrap().to_string())
                    .collect()
            })
            .collect()
    };
    let out = run(None, None, false, 0, 20);
    assert_eq!(out["total"], json!(4));
    assert_eq!(out["providers"][0]["name"], json!("test"));
    assert_eq!(out["providers"][1]["name"], json!("Other Provider"));
    assert_eq!(
        ids(&out),
        vec![
            vec!["test/alpha"],
            vec!["other/beta", "other/gamma", "other/gamma-free"]
        ]
    );
    assert_eq!(out["next"], Value::Null);
    let out = run(None, None, false, 0, 2);
    assert_eq!(
        (ids(&out), out["total"].clone(), out["next"].clone()),
        (
            vec![
                vec!["test/alpha".to_string()],
                vec!["other/beta".to_string()]
            ],
            json!(4),
            json!(2)
        )
    );
    let out = run(None, None, false, 2, 2);
    assert_eq!(
        (ids(&out), out["next"].clone()),
        (
            vec![vec![
                "other/gamma".to_string(),
                "other/gamma-free".to_string()
            ]],
            Value::Null
        )
    );
    assert_eq!(
        run(None, Some("other provider"), false, 0, 20)["total"],
        json!(3)
    );
    assert_eq!(run(None, Some("test"), false, 0, 20)["total"], json!(1));
    // Every word of the query must appear somewhere in the reference or display name, ignoring case.
    let out = run(Some("GAMMA"), None, false, 0, 20);
    assert_eq!(
        (ids(&out), out["total"].clone()),
        (
            vec![vec![
                "other/gamma".to_string(),
                "other/gamma-free".to_string(),
                "other/gamma-old".to_string()
            ]],
            json!(3)
        )
    );
    assert_eq!(run(Some("test/"), None, false, 0, 20)["total"], json!(1));
    assert_eq!(
        run(Some("other flash"), None, false, 0, 20)["total"],
        json!(3)
    );
    assert_eq!(
        run(Some("gamma beta"), None, false, 0, 20),
        json!({"providers": [], "total": 0, "next": null})
    );
    // Browsing hides older versions of a family unless `all` is set; same-day siblings stay. Searches list every match.
    let out = run(None, None, true, 0, 20);
    assert_eq!(out["total"], json!(5));
    assert_eq!(
        ids(&out)[1],
        vec![
            "other/beta",
            "other/gamma",
            "other/gamma-free",
            "other/gamma-old"
        ]
    );
    let out = run(Some("old"), None, false, 0, 20);
    assert_eq!(ids(&out), vec![vec!["other/gamma-old"]]);
    assert_eq!(
        run(Some("alpha"), Some("other"), false, 0, 20),
        json!({"providers": [], "total": 0, "next": null})
    );
}

#[test]
fn remove_messages() {
    assert_eq!(
        remove_failure("/w", &WorktreeRemoveError::ForceRequired),
        "Unable to remove worktree /w: it has modified or untracked files."
    );
    assert_eq!(
        remove_failure("/w", &WorktreeRemoveError::Other("x".into())),
        "Unable to remove worktree /w."
    );
}
