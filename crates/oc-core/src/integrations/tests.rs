use super::*;
use oc_ai::credentials::{MemoryCredentialStore, MemoryKv};

fn methods(integrations: &Integrations, id: &str) -> Value {
    Value::Array(
        integrations
            .methods(id)
            .iter()
            .map(Method::to_json)
            .collect(),
    )
}

/// Expected values are upstream's `GET /api/integration` entries for an empty home and environment.
#[tokio::test]
async fn matches_upstream_registrations() {
    let integrations = Integrations::new(Arc::new(MemoryCredentialStore::default()));
    // What the models.dev plugin registers first.
    for (id, names) in [
        (
            "amazon-bedrock",
            vec![
                "AWS_ACCESS_KEY_ID",
                "AWS_SECRET_ACCESS_KEY",
                "AWS_REGION",
                "AWS_BEARER_TOKEN_BEDROCK",
            ],
        ),
        ("github-copilot", vec!["GITHUB_TOKEN"]),
        ("openai", vec!["OPENAI_API_KEY"]),
    ] {
        integrations.register_method(
            id,
            Method::Key {
                label: None,
                form: None,
            },
        );
        integrations.register_method(
            id,
            Method::Env {
                names: names.into_iter().map(String::from).collect(),
            },
        );
    }
    let home = std::env::temp_dir().join(format!("oc-integrations-test-{}", std::process::id()));
    let environment = Environment {
        env: Arc::new(|_: &str| None),
        home: home.clone(),
        settings: HashMap::new(),
        azure_cli: false,
        flow_ctx: FlowContext::new("opencode/latest/test/opencode"),
        litellm_enabled: false,
        bifrost_enabled: true,
        portkey_enabled: true,
    };
    register(&integrations, &environment);
    register_oauth(
        &integrations,
        OAuthDeps {
            ctx: FlowContext::new("opencode/latest/test/opencode"),
            env: Arc::new(|_: &str| None),
            chatgpt_storage: Arc::new(MemoryKv::default()),
            google_storage: Arc::new(MemoryKv::default()),
            chatgpt_client_id: oc_ai::credentials::flows::chatgpt::no_saved_client_id(),
        },
    );
    // A second catalog build replays the data registrations after the models.dev ones.
    integrations.register_method(
        "github-copilot",
        Method::Key {
            label: None,
            form: None,
        },
    );
    integrations.register_method(
        "openai",
        Method::Key {
            label: None,
            form: None,
        },
    );
    register(&integrations, &environment);

    let opencode = integrations.get("opencode").await.unwrap().unwrap();
    assert_eq!(opencode.name, "OpenCode");
    assert!(opencode.methods.iter().any(|method| {
        matches!(method, Method::Oauth { label, .. } if label == "OpenCode account")
    }));

    assert_eq!(
        methods(&integrations, "github-copilot"),
        json!([
            {"type": "env", "names": ["COPILOT_GITHUB_TOKEN"]},
            {"id": "device", "type": "oauth", "label": "Login with GitHub Copilot", "form": [
                {"key": "deploymentType", "options": [
                    {"description": "Public", "label": "GitHub.com", "value": "github.com"},
                    {"description": "Data residency or self-hosted", "label": "GitHub Enterprise", "value": "enterprise"}
                ], "required": true, "title": "Select GitHub deployment type", "type": "string"},
                {"key": "enterpriseUrl", "placeholder": "company.ghe.com or https://company.ghe.com", "required": true,
                 "title": "Enter your GitHub Enterprise URL or domain", "type": "string",
                 "when": [{"key": "deploymentType", "op": "eq", "value": "enterprise"}]}
            ]}
        ])
    );
    assert_eq!(
        methods(&integrations, "openai"),
        json!([
            {"type": "key"},
            {"type": "env", "names": ["OPENAI_API_KEY"]},
            {"id": "chatgpt-token-sharing", "type": "oauth", "label": "Sign in with ChatGPT"},
            {"id": "chatgpt-browser", "type": "oauth", "label": "Codex browser (legacy)"},
            {"id": "chatgpt-headless", "type": "oauth", "label": "Codex device code (legacy)"}
        ])
    );
    assert_eq!(
        methods(&integrations, "amazon-bedrock"),
        json!([
            {"type": "key", "label": "Bedrock API key"},
            {"type": "env", "names": ["AWS_BEARER_TOKEN_BEDROCK"]},
            {"id": "aws-profile", "type": "external", "label": "AWS profile (SSO or named profile)", "form": [
                {"custom": true, "description": "No profiles found in your AWS configuration.", "key": "profile",
                 "minLength": 1, "options": [], "pattern": "\\S", "placeholder": "Profile name", "required": true,
                 "title": "AWS profile", "type": "string"}
            ]}
        ])
    );
    assert_eq!(
        methods(&integrations, "exa"),
        json!([{"type": "key"}, {"type": "env", "names": ["EXA_API_KEY"]}])
    );
}

#[test]
fn litellm_registration_shapes() {
    let integrations = Integrations::new(Arc::new(MemoryCredentialStore::default()));
    let home = std::env::temp_dir().join(format!("oc-integrations-litellm-{}", std::process::id()));
    let base_form = json!([{
        "key": "baseURL",
        "pattern": "^https?://\\S+$",
        "placeholder": "e.g. http://localhost:4000",
        "required": true,
        "title": "LiteLLM proxy URL",
        "type": "string"
    }]);
    let environment = Environment {
        env: Arc::new(|_: &str| None),
        home: home.clone(),
        settings: HashMap::new(),
        azure_cli: false,
        flow_ctx: FlowContext::new("opencode/latest/test/opencode"),
        litellm_enabled: true,
        bifrost_enabled: true,
        portkey_enabled: true,
    };
    register(&integrations, &environment);
    assert_eq!(
        methods(&integrations, "litellm"),
        json!([
            {"id": "browser", "type": "oauth", "label": "Sign in with LiteLLM", "form": base_form},
            {"type": "key", "label": "LiteLLM API key", "form": base_form},
            {"type": "env", "names": ["LITELLM_API_KEY", "LITELLM_PROXY_API_KEY"]}
        ])
    );
    // A preset baseURL in provider settings suppresses both forms.
    let mut settings = HashMap::new();
    let mut litellm_settings = serde_json::Map::new();
    litellm_settings.insert("baseURL".into(), json!("http://localhost:4000/v1"));
    settings.insert("litellm".into(), litellm_settings);
    let environment = Environment {
        settings,
        ..environment
    };
    register(&integrations, &environment);
    assert_eq!(
        methods(&integrations, "litellm"),
        json!([
            {"id": "browser", "type": "oauth", "label": "Sign in with LiteLLM"},
            {"type": "key", "label": "LiteLLM API key"},
            {"type": "env", "names": ["LITELLM_API_KEY", "LITELLM_PROXY_API_KEY"]}
        ])
    );
    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn aws_profiles_from_files() {
    let home = std::env::temp_dir().join(format!("oc-integrations-aws-{}", std::process::id()));
    std::fs::create_dir_all(home.join(".aws")).unwrap();
    std::fs::write(
        home.join(".aws/config"),
        "[default]\n[profile work]\n[sso-session x]\n",
    )
    .unwrap();
    std::fs::write(home.join(".aws/credentials"), "[personal]\n[default]\n").unwrap();
    let environment = Environment {
        env: Arc::new(|_: &str| None),
        home: home.clone(),
        settings: HashMap::new(),
        azure_cli: false,
        flow_ctx: FlowContext::new("opencode/latest/test/opencode"),
        litellm_enabled: false,
        bifrost_enabled: true,
        portkey_enabled: true,
    };
    assert_eq!(
        aws_profiles(&environment),
        vec!["default", "personal", "work"]
    );
    let _ = std::fs::remove_dir_all(home);
}

#[test]
fn bifrost_and_portkey_registration_shapes() {
    let integrations = Integrations::new(Arc::new(MemoryCredentialStore::default()));
    let environment = Environment {
        env: Arc::new(|_: &str| None),
        home: std::env::temp_dir().join(format!("oc-integrations-gw-{}", std::process::id())),
        settings: HashMap::new(),
        azure_cli: false,
        flow_ctx: FlowContext::new("opencode/latest/test/opencode"),
        litellm_enabled: false,
        bifrost_enabled: true,
        portkey_enabled: true,
    };
    register_bifrost(&integrations, &environment);
    register_portkey(&integrations, &environment);
    assert_eq!(
        methods(&integrations, "bifrost"),
        json!([
            {
                "type": "key",
                "label": "Bifrost virtual key",
                "form": [{
                    "type": "string",
                    "key": "baseURL",
                    "title": "Bifrost gateway URL",
                    "placeholder": "e.g. http://localhost:8080",
                    "pattern": "^https?://\\S+$",
                    "required": true
                }]
            },
            {"type": "env", "names": ["BIFROST_API_KEY"]}
        ])
    );
    assert_eq!(
        methods(&integrations, "portkey"),
        json!([
            {
                "type": "key",
                "label": "Portkey API key",
                "form": [{
                    "type": "string",
                    "key": "baseURL",
                    "title": "Gateway URL, for a self-hosted Portkey gateway",
                    "placeholder": "https://api.portkey.ai/v1",
                    "pattern": "^https?://\\S+$"
                }]
            },
            {"type": "env", "names": ["PORTKEY_API_KEY"]}
        ])
    );

    let preset_integrations = Integrations::new(Arc::new(MemoryCredentialStore::default()));
    let preset_env = Environment {
        env: Arc::new(|k: &str| match k {
            "BIFROST_BASE_URL" => Some("http://localhost:8080".into()),
            "PORTKEY_BASE_URL" => Some("https://gw.example.com/v1".into()),
            _ => None,
        }),
        home: std::env::temp_dir()
            .join(format!("oc-integrations-gw-preset-{}", std::process::id())),
        settings: HashMap::new(),
        azure_cli: false,
        flow_ctx: FlowContext::new("opencode/latest/test/opencode"),
        litellm_enabled: false,
        bifrost_enabled: true,
        portkey_enabled: true,
    };
    register_bifrost(&preset_integrations, &preset_env);
    register_portkey(&preset_integrations, &preset_env);
    assert_eq!(
        methods(&preset_integrations, "bifrost"),
        json!([
            {"type": "key", "label": "Bifrost virtual key"},
            {"type": "env", "names": ["BIFROST_API_KEY"]}
        ])
    );
    assert_eq!(
        methods(&preset_integrations, "portkey"),
        json!([
            {"type": "key", "label": "Portkey API key"},
            {"type": "env", "names": ["PORTKEY_API_KEY"]}
        ])
    );
}
