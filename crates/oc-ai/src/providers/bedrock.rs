//! Amazon Bedrock packages: Converse credentials and the Mantle OpenAI-compatible routes.

use super::{Defaults, Result, Settings, model, responses_route, wrappers};
use crate::error::ProviderConfigurationError;
use crate::protocols::anthropic_messages as am;
use crate::protocols::bedrock_converse as bc;
use crate::protocols::open_responses as orp;
use crate::protocols::openai_chat as oc;
use crate::route::{EndpointPath, LanguageModel};
use crate::types::GenerationOptions;
use serde_json::Value;
use std::sync::Arc;

fn bedrock_credentials(value: Option<Value>) -> Option<bc::AwsCredentials> {
    let v = value?;
    Some(bc::AwsCredentials {
        region: v
            .get("region")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string(),
        access_key_id: v.get("accessKeyId").and_then(Value::as_str)?.to_string(),
        secret_access_key: v
            .get("secretAccessKey")
            .and_then(Value::as_str)?
            .to_string(),
        session_token: v
            .get("sessionToken")
            .and_then(Value::as_str)
            .map(String::from),
    })
}

pub(super) fn amazon_bedrock(model_id: &str, s: &mut Settings) -> Result<LanguageModel> {
    let api_key = s.string("apiKey");
    let mode = s.string("auth");
    let base = s.string("baseURL");
    let credentials_value = s.take("credentials");
    let credentials = bedrock_credentials(credentials_value.clone());
    let profile = s.string("profile");
    let region = s.string("region");
    let top_p = s.take("topP").and_then(|v| v.as_f64());
    let headers = s.headers();
    let body = s.body();
    // Every other setting is a provider option (thinking, effort, serviceTier, guardrail, ...).
    let po = std::mem::take(&mut s.rest);
    if mode.as_deref() == Some("bearer")
        && api_key.is_none()
        && std::env::var("AWS_BEARER_TOKEN_BEDROCK").is_err()
    {
        return Err(ProviderConfigurationError::new(
            "amazon-bedrock",
            "Amazon Bedrock bearer auth requires apiKey",
        ));
    }
    if mode.as_deref() == Some("sigv4") && api_key.is_some() {
        return Err(ProviderConfigurationError::new(
            "amazon-bedrock",
            "Amazon Bedrock SigV4 auth does not accept apiKey",
        ));
    }
    let cred_region = credentials_value
        .as_ref()
        .and_then(|c| c.get("region"))
        .and_then(Value::as_str)
        .map(String::from);
    let resolved_region = bc::resolve_region(region.as_deref(), cred_region.as_deref());
    let auth = bc::bedrock_auth(
        bc::BedrockAuthOptions {
            api_key,
            credentials,
            profile,
            mode,
            service: None,
            name: None,
        },
        &resolved_region,
    );
    let d = Defaults {
        headers,
        body,
        provider_options: po,
        generation: top_p.map(|p| GenerationOptions {
            top_p: Some(p),
            ..Default::default()
        }),
    };
    let route = d
        .apply(
            bc::route()
                .provider("amazon-bedrock")
                .metadata_key("bedrock"),
        )
        .base_url(Some(
            base.unwrap_or_else(|| bc::bedrock_base_url(&resolved_region)),
        ))
        .auth(auth);
    model(route, model_id)
}

pub(super) fn mantle(model_id: &str, s: &mut Settings, kind: &str) -> Result<LanguageModel> {
    let api_key = s.string("apiKey");
    let mode = s.string("auth");
    let base = s.string("baseURL");
    let credentials_value = s.take("credentials");
    let credentials = bedrock_credentials(credentials_value.clone());
    let profile = s.string("profile");
    let region = s.string("region");
    let top_p = s.take("topP").and_then(|v| v.as_f64());
    let headers = s.headers();
    let body = s.body();
    if mode.as_deref() == Some("bearer")
        && api_key.is_none()
        && std::env::var("AWS_BEARER_TOKEN_BEDROCK").is_err()
    {
        return Err(ProviderConfigurationError::new(
            "amazon-bedrock",
            "Amazon Bedrock Mantle bearer auth requires apiKey",
        ));
    }
    if mode.as_deref() == Some("sigv4") && api_key.is_some() {
        return Err(ProviderConfigurationError::new(
            "amazon-bedrock",
            "Amazon Bedrock Mantle SigV4 auth does not accept apiKey",
        ));
    }
    let cred_region = credentials_value
        .as_ref()
        .and_then(|c| c.get("region"))
        .and_then(Value::as_str)
        .map(String::from);
    let resolved_region = bc::resolve_region(region.as_deref(), cred_region.as_deref());
    let auth = bc::bedrock_auth(
        bc::BedrockAuthOptions {
            api_key,
            credentials,
            profile,
            mode,
            service: Some("bedrock-mantle".into()),
            name: Some("Bedrock Mantle".into()),
        },
        &resolved_region,
    );
    let d = Defaults {
        headers,
        body,
        provider_options: std::mem::take(&mut s.rest),
        generation: top_p.map(|p| GenerationOptions {
            top_p: Some(p),
            ..Default::default()
        }),
    };
    let v1 = format!("https://bedrock-mantle.{resolved_region}.api.aws/v1");
    match kind {
        "chat" => {
            let route = oc::route()
                .id("bedrock-mantle-chat")
                .provider("amazon-bedrock")
                .metadata_key("mantle")
                .base_url(Some(base.unwrap_or(v1)))
                .auth(auth);
            model(d.apply_openai(route, model_id), model_id)
        }
        "messages" => {
            let mut route = am::route()
                .id("bedrock-mantle-messages")
                .provider("amazon-bedrock")
                .metadata_key("mantle");
            route.protocol = Arc::new(wrappers::MantleMessages);
            route.endpoint.path = EndpointPath::Static(am::PATH.into());
            let route = route
                .base_url(Some(base.unwrap_or_else(|| {
                    format!("https://bedrock-mantle.{resolved_region}.api.aws/anthropic/v1")
                })))
                .auth(auth);
            model(d.apply(route), model_id)
        }
        _ => {
            let route = responses_route(
                "bedrock-mantle-responses",
                "amazon-bedrock",
                "mantle",
                None,
                orp::protocol(),
            )
            .with_provider_options(orp::default_options())
            .base_url(Some(base.unwrap_or(v1)))
            .auth(auth);
            model(d.apply_openai(route, model_id), model_id)
        }
    }
}
