use super::*;
use serde_json::json;
use url::Url;

#[test]
fn published_resource_query_is_not_replaced_by_configured_query() {
    let identity = Url::parse("https://mcp.example/mcp?tenant=acme").unwrap();
    let published = select_resource_for(&identity, Some("https://mcp.example/mcp")).unwrap();
    assert_eq!(published.as_str(), "https://mcp.example/mcp");

    let identity = Url::parse("https://mcp.example/mcp").unwrap();
    let published = select_resource_for(
        &identity,
        Some("https://mcp.example/mcp?codemode=false&tenant=acme"),
    )
    .unwrap();
    assert_eq!(published.as_str(), "https://mcp.example/mcp?tenant=acme");

    let configured = Url::parse("https://mcp.example/mcp?codemode=true").unwrap();
    let published =
        select_resource_for(&configured, Some("https://mcp.example/mcp?codemode=false")).unwrap();
    assert_eq!(published.as_str(), "https://mcp.example/mcp?codemode=false");
}

#[test]
fn integration_ids() {
    let id = integration_id("srv", "https://x.test/mcp");
    assert!(id.starts_with("mcp_"));
    assert_eq!(id.len(), 20);
    assert_ne!(id, integration_id("srv2", "https://x.test/mcp"));
}

#[test]
fn credential_round_trip() {
    let tokens = Tokens {
        access_token: "a".into(),
        token_type: "Bearer".into(),
        expires_in: Some(3600.0),
        scope: Some("read".into()),
        refresh_token: Some("r".into()),
        id_token: None,
        issuer: Some("https://as.test".into()),
    };
    let mut client = Map::new();
    client.insert("client_id".into(), json!("cid"));
    let discovery = Discovery {
        authorization_server: "https://as.test/".into(),
        resource: "https://x.test/".into(),
    };
    let value = to_credential(
        "mcp_x",
        "https://x.test",
        &tokens,
        Some(&client),
        Some(&discovery),
    );
    let keys: Vec<_> = value.as_object().unwrap().keys().cloned().collect();
    assert_eq!(
        keys,
        vec![
            "type", "methodID", "access", "refresh", "expires", "metadata"
        ]
    );
    let meta_keys: Vec<_> = value["metadata"]
        .as_object()
        .unwrap()
        .keys()
        .cloned()
        .collect();
    assert_eq!(
        meta_keys,
        vec![
            "serverUrl",
            "tokenType",
            "scope",
            "issuer",
            "discovery",
            "client"
        ]
    );
    assert_eq!(discovery_from_credential(&value), Some(discovery));
    // A discovery without both fields is no discovery.
    assert_eq!(
        discovery_from_credential(
            &json!({"metadata": {"discovery": {"authorizationServer": "x"}}})
        ),
        None
    );
    assert!(value["expires"].as_u64().unwrap() > now_ms());
    let back = to_tokens(&value);
    assert_eq!(back.access_token, "a");
    assert_eq!(back.refresh_token.as_deref(), Some("r"));
    assert!(back.expires_in.unwrap() >= 3598.0);
    assert_eq!(client_from_credential(&value).unwrap()["client_id"], "cid");
    let non_expiring = to_credential(
        "m",
        "u",
        &Tokens {
            access_token: "x".into(),
            token_type: "bearer".into(),
            ..Default::default()
        },
        None,
        None,
    );
    assert_eq!(non_expiring["expires"], 0);
    assert_eq!(non_expiring["refresh"], "");
    let t = to_tokens(&non_expiring);
    assert!(t.expires_in.is_none() && t.refresh_token.is_none());
}

#[test]
fn pkce_and_scope() {
    let (verifier, challenge) = pkce();
    assert_eq!(verifier.len(), 43);
    assert_eq!(challenge.len(), 43);
    let mut cm = Map::new();
    cm.insert(
        "grant_types".into(),
        json!(["authorization_code", "refresh_token"]),
    );
    let meta = AuthServerMetadata(
        json!({"scopes_supported": ["offline_access"]})
            .as_object()
            .unwrap()
            .clone(),
    );
    assert_eq!(
        determine_scope(Some("a"), None, Some(&meta), &cm).as_deref(),
        Some("a offline_access")
    );
    assert_eq!(determine_scope(None, None, Some(&meta), &cm), None);
    assert_eq!(select_auth_method(&Map::new(), &[]), "none");
}

#[test]
fn authorization_url() {
    let mut client = Map::new();
    client.insert("client_id".into(), json!("cid"));
    let meta = AuthServerMetadata(
            json!({"issuer":"https://as.test","authorization_endpoint":"https://as.test/authorize?x=1","token_endpoint":"https://as.test/token","response_types_supported":["code"]})
                .as_object()
                .unwrap()
                .clone(),
        );
    let (url, _) = start_authorization(
        "https://as.test",
        Some(&meta),
        &client,
        "http://127.0.0.1:5555/callback",
        Some("a b"),
        Some("st"),
        &Url::parse("https://x.test/mcp").unwrap(),
    )
    .unwrap();
    let s = url.as_str();
    assert!(s.starts_with(
        "https://as.test/authorize?x=1&response_type=code&client_id=cid&code_challenge="
    ));
    assert!(s.contains("&code_challenge_method=S256&redirect_uri=http%3A%2F%2F127.0.0.1%3A5555%2Fcallback&state=st&scope=a+b&resource=https%3A%2F%2Fx.test%2Fmcp"));
}

struct FixedIdentity;

impl IdentityTokenSource for FixedIdentity {
    fn token<'a>(
        &'a self,
        identity: &'a str,
    ) -> std::pin::Pin<
        Box<dyn std::future::Future<Output = Result<String, IdentityTokenError>> + Send + 'a>,
    > {
        Box::pin(async move {
            if identity == "acme" {
                Ok("idp-token".into())
            } else {
                Err(IdentityTokenError {
                    message: "Sign in to Globex in /connect.".into(),
                    sign_in_required: true,
                })
            }
        })
    }

    fn display_name(&self, identity: &str) -> Option<String> {
        Some(match identity {
            "acme" => "Acme SSO".into(),
            other => other.into(),
        })
    }
}

#[tokio::test]
async fn identity_provider_sends_identity_token() {
    let config: crate::config::RemoteConfig = serde_json::from_value(json!({
        "url": "https://mcp.example/mcp",
        "identity": "acme"
    }))
    .unwrap();
    let source: std::sync::Arc<dyn IdentityTokenSource> = std::sync::Arc::new(FixedIdentity);
    let auth = connect_provider_with_identity(
        &config,
        None,
        None,
        Fetcher::new("srv"),
        Some(source),
        "srv".into(),
    );
    assert!(auth.handles_unauthorized());
    assert_eq!(auth.token().await.unwrap().as_deref(), Some("idp-token"));
    let headers = reqwest::header::HeaderMap::new();
    let refused = auth
        .on_unauthorized(&headers)
        .await
        .unwrap_err()
        .to_string();
    assert_eq!(
        refused,
        "MCP server \"srv\" refused the Acme SSO token. Sign in to Acme SSO again in /connect."
    );

    // Without a sign-in the identity token fails as needs-auth (Unauthorized), not a generic error.
    let config: crate::config::RemoteConfig = serde_json::from_value(json!({
        "url": "https://mcp.example/mcp",
        "identity": "globex"
    }))
    .unwrap();
    let source: std::sync::Arc<dyn IdentityTokenSource> = std::sync::Arc::new(FixedIdentity);
    let auth = connect_provider_with_identity(
        &config,
        None,
        None,
        Fetcher::new("srv"),
        Some(source),
        "srv".into(),
    );
    let error = auth.token().await.unwrap_err();
    assert!(matches!(error, McpError::Unauthorized(_)), "{error:?}");
    assert_eq!(error.to_string(), "Sign in to Globex in /connect.");
}
