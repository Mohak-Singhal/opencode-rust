//! Server URLs and security: base-URL validation, security requirements, and security schemes.

use std::collections::HashMap;

use serde_json::{Map, Value as Json};

use super::{Spec, as_array, is_record, non_empty_string, resolve};
use crate::data::js_ordered;
use crate::openapi::types::{ApiKeyLocation, Parsed, SecurityRequirement, SecurityScheme};

pub(super) fn has_template(url: &str) -> bool {
    let mut open = false;
    let mut content = false;
    for c in url.chars() {
        match c {
            '{' => {
                open = true;
                content = false;
            }
            '}' => {
                if open && content {
                    return true;
                }
                open = false;
            }
            _ => {
                if open {
                    content = true;
                }
            }
        }
    }
    false
}

pub(crate) fn spec_server_url(source: &Map<String, Json>) -> Parsed<String> {
    let server = as_array(source.get("servers"))
        .iter()
        .find_map(|s| s.as_object());
    let Some(url) = server.and_then(|s| non_empty_string(s.get("url"))) else {
        return Err("spec declares no servers; pass baseUrl".into());
    };
    if has_template(url) {
        return Err(format!(
            "server URL '{url}' is not an absolute URL; pass baseUrl"
        ));
    }
    validate_base_url(url)
}

pub(crate) fn validate_base_url(value: &str) -> Parsed<String> {
    let invalid = || format!("server URL '{value}' is not an absolute HTTP(S) URL");
    let lower = value.get(..8).unwrap_or(value).to_ascii_lowercase();
    if !(lower.starts_with("http://") || lower.starts_with("https://")) {
        return Err(invalid());
    }
    let Ok(url) = url::Url::parse(value) else {
        return Err(invalid());
    };
    if url.scheme() != "http" && url.scheme() != "https" {
        return Err(invalid());
    }
    if url.query().is_some_and(|q| !q.is_empty()) || url.fragment().is_some_and(|f| !f.is_empty()) {
        return Err(format!(
            "server URL '{value}' contains an unsupported query string or fragment"
        ));
    }
    Ok(value.to_string())
}

pub(crate) fn security_requirements(value: Option<&Json>) -> Parsed<Vec<SecurityRequirement>> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let Json::Array(items) = value else {
        return Err("security declaration is not an array".into());
    };
    let mut requirements = Vec::new();
    for item in items {
        let Json::Object(item) = item else {
            return Err("security requirement is not an object".into());
        };
        let mut requirement: SecurityRequirement = Vec::new();
        for (name, scopes) in item {
            let Json::Array(scopes) = scopes else {
                return Err("security requirement scopes are not string arrays".into());
            };
            let parsed: Vec<String> = scopes
                .iter()
                .filter_map(|s| s.as_str().map(String::from))
                .collect();
            if parsed.len() != scopes.len() {
                return Err("security requirement scopes are not string arrays".into());
            }
            requirement.push((name.clone(), parsed));
        }
        requirements.push(requirement);
    }
    Ok(requirements)
}

fn scheme<'s>(schemes: &'s [(String, SecurityScheme)], name: &str) -> Option<&'s SecurityScheme> {
    schemes.iter().find(|(n, _)| n == name).map(|(_, s)| s)
}

fn is_cookie_scheme(scheme: Option<&SecurityScheme>) -> bool {
    matches!(
        scheme,
        Some(SecurityScheme::ApiKey {
            location: ApiKeyLocation::Cookie,
            ..
        })
    )
}

pub(crate) fn operation_security_requirements(
    value: Option<&Json>,
    defaults: &Parsed<Vec<SecurityRequirement>>,
    schemes: &[(String, SecurityScheme)],
) -> Parsed<Vec<SecurityRequirement>> {
    let parsed = match value {
        None => defaults.clone()?,
        Some(_) => security_requirements(value)?,
    };
    let supported: Vec<SecurityRequirement> = parsed
        .iter()
        .filter(|requirement| {
            requirement.iter().all(|(name, _)| {
                let found = scheme(schemes, name);
                found.is_some() && !is_cookie_scheme(found)
            })
        })
        .cloned()
        .collect();
    if parsed.is_empty() || !supported.is_empty() {
        return Ok(supported);
    }
    let mut names: Vec<&str> = Vec::new();
    for requirement in &parsed {
        for (name, _) in requirement {
            if !names.contains(&name.as_str()) {
                names.push(name);
            }
        }
    }
    match names
        .iter()
        .find(|name| is_cookie_scheme(scheme(schemes, name)))
    {
        None => Err(format!(
            "security requirement references missing or malformed scheme: {}",
            names.join(", ")
        )),
        Some(cookie) => Err(format!("cookie authentication '{cookie}' is not supported")),
    }
}

pub(crate) fn security_schemes(spec: &Spec) -> Vec<(String, SecurityScheme)> {
    let components = is_record(spec.field("components"));
    let Some(declared) = components.and_then(|c| is_record(c.get("securitySchemes"))) else {
        return Vec::new();
    };
    // `Object.fromEntries`: JS property order.
    let mut out: Vec<(String, Json)> = Vec::new();
    let mut parsed: HashMap<String, SecurityScheme> = HashMap::new();
    for (name, value) in declared {
        let Some(resolved) = is_record(resolve(spec.document, Some(value))) else {
            continue;
        };
        let scheme = match non_empty_string(resolved.get("type")) {
            Some("apiKey") => {
                let carrier = non_empty_string(resolved.get("in"));
                let Some(parameter) = non_empty_string(resolved.get("name")) else {
                    continue;
                };
                let location = match carrier {
                    Some("header") => ApiKeyLocation::Header,
                    Some("query") => ApiKeyLocation::Query,
                    Some("cookie") => ApiKeyLocation::Cookie,
                    _ => continue,
                };
                SecurityScheme::ApiKey {
                    name: parameter.to_string(),
                    location,
                }
            }
            Some("http") => match non_empty_string(resolved.get("scheme")) {
                Some(scheme) => SecurityScheme::Http {
                    scheme: scheme.to_lowercase(),
                },
                None => continue,
            },
            Some("oauth2") => SecurityScheme::OAuth2,
            Some("openIdConnect") => SecurityScheme::OpenIdConnect,
            _ => continue,
        };
        out.push((name.clone(), Json::Null));
        parsed.insert(name.clone(), scheme);
    }
    js_ordered(out)
        .into_iter()
        .filter_map(|(name, _)| {
            let scheme = parsed.remove(&name)?;
            Some((name, scheme))
        })
        .collect()
}
