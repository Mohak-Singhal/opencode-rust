//! Image entrypoints of the OpenAI-style, gateway and simple native provider packages.

use super::image_platforms::{alibaba, cloudflare_workers, google, meta, vertex};
use super::{Result, bearer, key_disabled, options, standard, take_rest};
use crate::error::ProviderConfigurationError;
use crate::image::{self, ImageModel, ImageRequest};
use crate::json::Object;
use crate::providers::{PREFIX, Settings};
use crate::route::auth::{self, Credential};
use crate::route::media::Deployment;
use crate::types::HttpOptions;
use indexmap::IndexMap;
use once_cell::sync::Lazy;
use regex::Regex;
use serde_json::{Value, json};

/// Build an image model for a native `.../images` entrypoint. Entrypoints that are not image packages fail
/// with `None`: the resolver reports them as unsupported for this type.
pub fn image_model(package: &str, model_id: &str, settings: &Object) -> Option<Result<ImageModel>> {
    let name = package.strip_prefix(PREFIX)?;
    let mut s = Settings::new(settings);
    Some(match name {
        "openai/images" => openai(model_id, &mut s),
        "azure/images" => azure(model_id, &mut s),
        "openai-compatible/images" => openai_compatible(model_id, &mut s),
        "openrouter/images" => openrouter(model_id, &mut s),
        "vercel-ai-gateway/images" => vercel(model_id, &mut s),
        "digitalocean/images" => digitalocean(model_id, &mut s),
        "google/images" => google(model_id, &mut s),
        "google-vertex/images" => vertex(model_id, &mut s),
        "xai/images" => simple(model_id, &mut s, &["XAI_API_KEY"], image::xai::model),
        "zai/images" => simple(model_id, &mut s, &["ZAI_API_KEY"], image::zai::model),
        "minimax/images" => simple(
            model_id,
            &mut s,
            &["MINIMAX_API_KEY"],
            image::minimax::model,
        ),
        "deepinfra/images" => deepinfra(model_id, &mut s),
        "meta/images" => meta(model_id, &mut s),
        "alibaba/images" => alibaba(model_id, &mut s),
        "cloudflare-workers-ai/images" => cloudflare_workers(model_id, &mut s),
        _ => return None,
    })
}

fn simple(
    model_id: &str,
    s: &mut Settings,
    env: &[&str],
    build: fn(&str, &Deployment, Option<Object>) -> ImageModel,
) -> Result<ImageModel> {
    let deployment = standard(s, env, None);
    let po = options(std::mem::replace(s, Settings::new(&Object::new())));
    Ok(build(model_id, &deployment, po))
}

fn openai(model_id: &str, s: &mut Settings) -> Result<ImageModel> {
    let keyless = key_disabled(s);
    let api_key = s.string("apiKey");
    let base = s.string("baseURL");
    let given = s.headers();
    let body = s.body();
    let organization = s.string("organization");
    let project = s.string("project");
    let query = query_params(s.take("queryParams"));
    let mut headers = IndexMap::new();
    if let Some(o) = organization {
        headers.insert("OpenAI-Organization".to_string(), o);
    }
    if let Some(p) = project {
        headers.insert("OpenAI-Project".to_string(), p);
    }
    for (k, v) in given.unwrap_or_default() {
        headers.insert(k, v);
    }
    let headers = if headers.is_empty() {
        None
    } else {
        Some(headers)
    };
    let auth = if keyless {
        auth::none()
    } else {
        bearer(api_key, &["OPENAI_API_KEY"])
    };
    let mut deployment = Deployment::new(auth, base, headers, body);
    deployment.http = HttpOptions::merge(&[
        deployment.http.as_ref(),
        query
            .map(|q| HttpOptions {
                query: Some(q),
                ..Default::default()
            })
            .as_ref(),
    ]);
    // The ChatGPT backend (ChatGPT sign-in) rejects multipart image edits with "Unsupported content type".
    let image_input = deployment
        .base_url
        .as_deref()
        .filter(|b| b.starts_with("https://chatgpt.com/"))
        .map(|_| image::openai::ImageInput::JsonEdits);
    Ok(image::openai::model(
        model_id,
        &deployment,
        None,
        Some(take_rest(s)),
        None,
        image_input,
    ))
}

fn query_params(value: Option<Value>) -> Option<IndexMap<String, String>> {
    value.and_then(|q| {
        q.as_object().map(|o| {
            o.iter()
                .filter_map(|(k, v)| v.as_str().map(|v| (k.clone(), v.to_string())))
                .collect()
        })
    })
}

fn azure(model_id: &str, s: &mut Settings) -> Result<ImageModel> {
    let keyless = key_disabled(s);
    let api_key = s.string("apiKey");
    let api_version = s.string("apiVersion");
    let base = s.string("baseURL");
    let body = s.body();
    let headers = s.headers();
    let query = query_params(s.take("queryParams"));
    let resource = s.string("resourceName");
    let deployment_urls = s
        .take("useDeploymentBasedUrls")
        .is_some_and(|v| crate::json::truthy(&v));
    if base.is_none() && resource.is_none() {
        return Err(ProviderConfigurationError::new(
            "azure",
            "Azure requires resourceName or baseURL",
        ));
    }
    // `endpoint(input, modelID)`.
    let root = base.clone().unwrap_or_else(|| {
        format!(
            "https://{}.openai.azure.com/openai",
            resource.clone().unwrap_or_default().trim()
        )
    });
    let root = root.trim_end_matches('/').to_string();
    let mut full_query = IndexMap::new();
    full_query.insert(
        "api-version".to_string(),
        api_version.unwrap_or_else(|| "v1".into()),
    );
    for (k, v) in query.clone().unwrap_or_default() {
        full_query.insert(k, v);
    }
    let (target_base, target_query) = if deployment_urls {
        (format!("{root}/deployments/{model_id}"), Some(full_query))
    } else if base.as_deref().is_some_and(|b| {
        !url::Url::parse(b)
            .ok()
            .and_then(|u| u.host_str().map(|h| h.ends_with(".openai.azure.com")))
            .unwrap_or(false)
    }) {
        (root, query)
    } else {
        (format!("{root}/v1"), Some(full_query))
    };
    let credential =
        Credential::optional(api_key, "apiKey").or_else(Credential::env("AZURE_OPENAI_API_KEY"));
    let key = if keyless {
        auth::none()
    } else {
        auth::header("api-key", credential)
    };
    let auth = auth::and_then(auth::remove("authorization"), key);
    let mut deployment = Deployment::new(auth, Some(target_base), headers, body);
    deployment.http = HttpOptions::merge(&[
        deployment.http.as_ref(),
        target_query
            .map(|q| HttpOptions {
                query: Some(q),
                ..Default::default()
            })
            .as_ref(),
    ]);
    Ok(image::openai::model(
        model_id,
        &deployment,
        Some("azure"),
        Some(take_rest(s)),
        None,
        None,
    ))
}

static GPT_IMAGE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"gpt-image|chatgpt-image").expect("constant regex pattern is valid"));

fn openai_compatible(model_id: &str, s: &mut Settings) -> Result<ImageModel> {
    let api_key = s.string("apiKey");
    let base = s.string("baseURL");
    let body = s.body();
    let headers = s.headers();
    let provider = s
        .string("provider")
        .unwrap_or_else(|| "openai-compatible".into());
    let deployment = Deployment::new(bearer(api_key, &[]), base, headers, body);
    // Many compatible hosts default to hosted URLs. GPT Image models always return bytes and reject the field; a
    // proxy serving one under another name can drop the default with `response_format: null`.
    let defaults = (!GPT_IMAGE.is_match(model_id)).then(|| {
        json!({ "response_format": "b64_json" })
            .as_object()
            .cloned()
            .expect("json! object literal")
    });
    let rest = take_rest(s);
    let po = crate::json::merge_records(&[defaults.as_ref(), Some(&rest)]);
    Ok(image::openai::model(
        model_id,
        &deployment,
        Some(&provider),
        po,
        None,
        None,
    ))
}

/// `deepinfra` image API: OpenAI Images at `<base>/openai` (custom base URLs gain the suffix, as the
/// language route does), with DeepInfra's single `image` multipart field instead of `image[]`.
fn deepinfra(model_id: &str, s: &mut Settings) -> Result<ImageModel> {
    let api_key = s.string("apiKey");
    let given = s.string("baseURL");
    let base = Some(match given {
        Some(raw) => {
            let root = raw.trim_end_matches('/').to_string();
            if root.ends_with("/openai") {
                root
            } else {
                format!("{root}/openai")
            }
        }
        None => "https://api.deepinfra.com/v1/openai".into(),
    });
    let headers = s.headers();
    let body = s.body();
    let deployment = Deployment::new(bearer(api_key, &["DEEPINFRA_API_KEY"]), base, headers, body);
    Ok(image::openai::model_with_image_field(
        model_id,
        &deployment,
        Some("deepinfra"),
        Some(take_rest(s)),
        None,
        None,
        image::openai::IMAGE_FIELD_SINGLE,
    ))
}

const IMAGE_RESOLUTIONS: &[&str] = &["512", "768", "1K", "1.5K", "2K", "4K"];

/// OpenRouter's sizing: an aspect ratio and a resolution tier; values OpenRouter doesn't list are left out.
fn openrouter_sizing(request: &ImageRequest) -> Option<Object> {
    let resolution = request.resolution.as_ref().map(|r| {
        let upper = r.to_uppercase();
        match upper.as_str() {
            "0.5K" => "512".to_string(),
            "0.75K" => "768".to_string(),
            _ => upper,
        }
    });
    let mut out = Object::new();
    if let Some(a) = &request.aspect {
        out.insert("aspect_ratio".into(), json!(a));
    }
    if let Some(r) = resolution.filter(|r| IMAGE_RESOLUTIONS.contains(&r.as_str())) {
        out.insert("resolution".into(), json!(r));
    }
    Some(out)
}

fn openrouter(model_id: &str, s: &mut Settings) -> Result<ImageModel> {
    let deployment = standard(
        s,
        &["OPENROUTER_API_KEY"],
        Some("https://openrouter.ai/api/v1"),
    );
    let po = take_rest(s);
    Ok(image::openai::model(
        model_id,
        &deployment,
        Some("openrouter"),
        Some(po),
        Some(openrouter_sizing),
        Some(image::openai::ImageInput::References),
    ))
}

static GROK: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^(spacexai|xai)/").expect("constant regex pattern is valid"));

/// The gateway passes `size` through to most image models, but Grok ignores it and renders 1024x1024; it only
/// reads sizing from `providerOptions.xai`.
fn vercel_sizing(request: &ImageRequest) -> Option<Object> {
    if !GROK.is_match(&request.model.id) {
        return image::openai::pixel_size(request);
    }
    if request.aspect.is_none() && request.resolution.is_none() {
        return None;
    }
    let mut xai = Object::new();
    if let Some(a) = &request.aspect {
        xai.insert("aspect_ratio".into(), json!(a));
    }
    if let Some(r) = image::xai::resolution(request) {
        xai.insert("resolution".into(), json!(r));
    }
    Some(
        json!({ "providerOptions": { "xai": xai } })
            .as_object()
            .cloned()
            .expect("json! object literal"),
    )
}

fn vercel(model_id: &str, s: &mut Settings) -> Result<ImageModel> {
    let deployment = standard(
        s,
        &["AI_GATEWAY_API_KEY", "VERCEL_OIDC_TOKEN"],
        Some("https://ai-gateway.vercel.sh/v1"),
    );
    let po = take_rest(s);
    Ok(image::openai::model(
        model_id,
        &deployment,
        Some("vercel-ai-gateway"),
        Some(po),
        Some(vercel_sizing),
        None,
    ))
}

fn digitalocean(model_id: &str, s: &mut Settings) -> Result<ImageModel> {
    let deployment = standard(
        s,
        &[
            "DIGITALOCEAN_ACCESS_TOKEN",
            "DIGITALOCEAN_API_KEY",
            "DO_INFERENCE_API_KEY",
        ],
        Some("https://inference.do-ai.run/v1"),
    );
    let po = take_rest(s);
    Ok(image::openai::model(
        model_id,
        &deployment,
        Some("digitalocean"),
        Some(po),
        None,
        None,
    ))
}
