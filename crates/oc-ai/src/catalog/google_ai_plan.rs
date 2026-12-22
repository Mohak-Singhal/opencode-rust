//! Google AI plan catalog transform (`plugin/provider/google-ai-plan.ts`
//! provider + model transforms, 2.5.1): the plan's models cloned from the
//! `google` provider onto `google-ai-plan` over the Interactions package,
//! with effort variants respelled and no cost (usage counts against the plan).
//! The hydrogen model becomes the default when no default is configured.

use serde_json::json;

use super::types::ProviderInfo;
use super::variant;
use super::{CatalogPlugin, ModelEditor, ProviderEditor};

pub const PROVIDER_ID: &str = "google-ai-plan";
pub const INTEGRATION_ID: &str = "google-ai-plan";
pub const PACKAGE: &str = "@opencode/ai/providers/google/interactions";
pub const NAME: &str = "Google AI Ultra plan";
const BASE_URL: &str = "https://generativelanguage.googleapis.com/v1beta";

/// The release models with Google's official names, in preference order
/// (Helium first, Google's recommended default, #73058/#73079).
const MODELS: [(&str, &str); 6] = [
    ("gemini-helium", "Gemini Helium"),
    ("gemini-4-hydrogen", "Gemini 4 Hydrogen"),
    ("gemini-4-neon", "Gemini 4 Neon"),
    ("gemini-4-carbon", "Gemini 4 Carbon"),
    ("gemini-3.5-flash-lite", "Gemini 3.5 Flash-Lite"),
    ("gemini-flash-lite-latest", "Gemini Flash-Lite Latest"),
];

/// The catalog plugin (`GoogleAIPlanPlugin` transforms).
pub struct GoogleAIPlan;

impl CatalogPlugin for GoogleAIPlan {
    fn providers(&mut self, editor: &mut ProviderEditor) {
        let Some(google) = editor.get("google").cloned() else {
            return;
        };
        let mut info = ProviderInfo::empty(PROVIDER_ID);
        info.name = NAME.into();
        info.integration_id = Some(INTEGRATION_ID.into());
        info.package = PACKAGE.into();
        // Google requires clients to allow requests on this endpoint up to 60 minutes.
        info.settings = Some(
            json!({
                "baseURL": BASE_URL,
                "headerTimeout": 3_600_000,
                "chunkTimeout": 3_600_000,
            })
            .as_object()
            .cloned()
            .unwrap_or_default(),
        );
        let mut models = Vec::new();
        for (id, display) in MODELS {
            let Some(model) = google.models.get(id) else {
                continue;
            };
            let mut model = model.clone();
            model.provider_id = PROVIDER_ID.into();
            model.name = display.to_string();
            model.package = Some(PACKAGE.into());
            // The catalog may have spelled the efforts for generateContent;
            // respell them for Interactions.
            let effort_values: Vec<String> = model
                .variants
                .iter()
                .map(|variant| variant.id.clone())
                .collect();
            let refs: Vec<&str> = effort_values.iter().map(String::as_str).collect();
            let mut probe = model.clone();
            probe.package = Some(PACKAGE.into());
            model.variants = variant::resolve(&probe, &[variant::Support::efforts(&refs)])
                .into_iter()
                .collect();
            // Show thinking with Google's default thinking level too.
            let mut settings = model.settings.clone().unwrap_or_default();
            settings.insert("thinkingSummaries".into(), json!("auto"));
            model.settings = Some(settings);
            // Usage counts against the plan.
            model.cost = vec![];
            models.push(model);
        }
        editor.add(info, models, None);
    }

    fn models(&mut self, editor: &mut ModelEditor) {
        // Google's recommended default for new sessions, unless configured (#73058/#73079).
        if editor.default_model().is_none() && editor.get(PROVIDER_ID, "gemini-helium").is_some() {
            editor.set_default(PROVIDER_ID, "gemini-helium");
        }
    }
}

/// The `retry` hook for transient 503/504s (google-ai-plan.ts): Google's
/// guidance is two retries on fixed delays (2s, then 4s); `attempt` is the
/// attempt about to run (2 is the first retry). Returns the decision value
/// when the hook applies, `None` to leave the policy decision alone.
pub fn transient_retry_decision(
    status: Option<u16>,
    attempt: u32,
    retry: bool,
) -> Option<serde_json::Value> {
    if !retry || !matches!(status, Some(503 | 504)) {
        return None;
    }
    if attempt > 3 {
        return Some(serde_json::json!({ "retry": false }));
    }
    let delay = 2000u64 * 2u64.pow(attempt.saturating_sub(2));
    Some(serde_json::json!({ "retry": true, "delay": delay }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::types::{Capabilities, Limit, ModelInfo, ModelStatus, ModelTime};
    use indexmap::IndexMap;

    fn google_model(id: &str, name: &str) -> ModelInfo {
        ModelInfo {
            id: id.into(),
            model_id: id.into(),
            provider_id: "google".into(),
            canonical: None,
            kind: None,
            family: None,
            name: name.into(),
            compatibility: None,
            package: Some("@opencode/ai/providers/google".into()),
            settings: None,
            headers: None,
            body: None,
            capabilities: Capabilities::default(),
            variants: vec![],
            experimental: None,
            time: ModelTime::default(),
            cost: vec![crate::catalog::types::Cost {
                tier: None,
                input: 1.0,
                output: 2.0,
                cache: Default::default(),
            }],
            status: ModelStatus::Active,
            enabled: true,
            limit: Limit::default(),
        }
    }

    #[test]
    fn quota_mapping_burst_monthly_unavailable_and_passthrough() {
        use indexmap::IndexMap;
        let headers: IndexMap<String, String> = IndexMap::new();
        // Per-minute burst: keep 429 + synthesized retry-after.
        let burst = quota_error_mapping(
            429,
            r#"{"error":{"message":"rate limit exceeded (limit: 60 tokens per minute)"}}"#,
            &headers,
        )
        .expect("burst maps");
        assert_eq!(burst.status, 429);
        assert!(burst.keep_headers);
        assert_eq!(burst.retry_after.as_deref(), Some("15"));
        assert!(burst.body.contains(BURST_COPY));

        // Monthly allowance with a RetryInfo reset.
        let monthly = quota_error_mapping(
            429,
            r#"{"error":{"message":"You reached your monthly allowance","details":[{"@type":"type.googleapis.com/google.rpc.RetryInfo","retryDelay":"19104s"}]}}"#,
            &headers,
        )
        .expect("monthly maps");
        assert_eq!(monthly.status, 402);
        assert!(!monthly.keep_headers);
        assert!(
            monthly.body.contains("monthly Google AI Ultra allowance"),
            "{}",
            monthly.body
        );
        assert!(
            monthly.body.contains("It resets in 5h 18m"),
            "{}",
            monthly.body
        );

        // Zero quota -> unavailable copy.
        let zero = quota_error_mapping(
            429,
            r#"{"error":{"message":"rate limit exceeded (limit: 0 tokens per month)"}}"#,
            &headers,
        )
        .expect("zero maps");
        assert!(
            zero.body
                .contains("isn't available on the Google AI Ultra plan"),
            "{}",
            zero.body
        );

        // Unrelated statuses and unrecognized 400s pass through untouched.
        assert!(quota_error_mapping(200, "{}", &headers).is_none());
        assert!(
            quota_error_mapping(400, r#"{"error":{"message":"bad request"}}"#, &headers).is_none()
        );
        assert!(quota_error_mapping(500, "{}", &headers).is_none());

        assert_eq!(
            rewrite_interactions_url(
                "https://generativelanguage.googleapis.com/v1beta/interactions?x=1"
            ),
            "https://generativelanguage.googleapis.com/v1beta/interactions:createPerUserQuota?x=1"
        );
        assert_eq!(
            rewrite_interactions_url("https://example.com/other"),
            "https://example.com/other"
        );
    }

    #[test]
    fn transient_retry_fixed_delays() {
        use serde_json::json;
        assert_eq!(
            transient_retry_decision(Some(503), 2, true),
            Some(json!({ "retry": true, "delay": 2000 }))
        );
        assert_eq!(
            transient_retry_decision(Some(504), 3, true),
            Some(json!({ "retry": true, "delay": 4000 }))
        );
        assert_eq!(
            transient_retry_decision(Some(503), 4, true),
            Some(json!({ "retry": false }))
        );
        assert_eq!(transient_retry_decision(Some(503), 2, false), None);
        assert_eq!(transient_retry_decision(Some(500), 2, true), None);
        assert_eq!(transient_retry_decision(None, 2, true), None);
    }

    #[test]
    fn transform_clones_google_models_with_plan_fields() {
        let mut editor = ProviderEditor::default();
        let mut google = ProviderInfo::empty("google");
        google.name = "Google".into();
        let flash = google_model("gemini-3.5-flash-lite", "Gemini 3.5 Flash-Lite (old name)");
        let hydrogen = google_model("gemini-4-hydrogen", "Gemini 4 Hydrogen (old name)");
        let carbon = google_model("gemini-4-carbon", "Gemini 4 Carbon (old name)");
        editor.add(google, vec![flash, hydrogen, carbon], None);
        GoogleAIPlan.providers(&mut editor);
        let record = editor.get(PROVIDER_ID).expect("plan provider added");
        assert_eq!(record.provider.name, NAME);
        assert_eq!(record.provider.package, PACKAGE);
        assert_eq!(
            record
                .provider
                .settings
                .as_ref()
                .and_then(|s| s.get("baseURL"))
                .and_then(|v| v.as_str()),
            Some(BASE_URL)
        );
        // Hydrogen first (preference order), then Neon/Carbon when present, then Flash-Lite.
        let ids: Vec<&str> = record.models.keys().map(String::as_str).collect();
        assert_eq!(
            ids,
            vec![
                "gemini-4-hydrogen",
                "gemini-4-carbon",
                "gemini-3.5-flash-lite"
            ]
        );
        assert_eq!(record.models["gemini-4-carbon"].name, "Gemini 4 Carbon");
        let hydrogen = &record.models["gemini-4-hydrogen"];
        assert_eq!(hydrogen.name, "Gemini 4 Hydrogen");
        assert_eq!(hydrogen.provider_id, PROVIDER_ID);
        assert!(hydrogen.cost.is_empty());
        assert_eq!(
            hydrogen
                .settings
                .as_ref()
                .and_then(|s| s.get("thinkingSummaries"))
                .and_then(|v| v.as_str()),
            Some("auto")
        );
        let _ = IndexMap::<String, ModelInfo>::new();
    }
}

// ---------------------------------------------------------------------------------------------
// Session hooks (google-ai-plan.ts `http.request` / `http.response`): the
// pure halves, applied by the host's PluginHttp for this provider. The
// `retry` hooks live in `transient_retry_decision` above (503/504) and the
// credentials forced-refresh (401, registry-wired in oc-core).

/// The burst-limit copy: a per-minute 429 keeps its headers so the retry
/// policy waits `Retry-After` and retries.
pub const BURST_COPY: &str = "Google is limiting requests right now. Retrying shortly.";
const UNAVAILABLE_COPY: &str = "This model or feature isn't available on the Google AI Ultra plan. Switch to another Gemini model or use a Gemini API key.";

/// `http.request`: the Google package sends the token as an API key; this
/// endpoint takes it as a bearer token and rejects keys. Returns the
/// rewritten URL (path `/interactions` → `/interactions:createPerUserQuota`).
pub fn rewrite_interactions_url(url: &str) -> String {
    match url::Url::parse(url) {
        Ok(mut parsed) => {
            if let Some(path) = parsed.path().strip_suffix("/interactions") {
                let next = format!("{path}/interactions:createPerUserQuota");
                parsed.set_path(&next);
            }
            parsed.to_string()
        }
        Err(_) => url.to_string(),
    }
}

/// What a mapped quota/error response becomes (upstream `http.response` hook).
#[derive(Debug, Clone, PartialEq)]
pub struct QuotaMapping {
    pub status: u16,
    pub body: String,
    /// Burst 429s keep their headers (plus a synthesized `retry-after` when
    /// absent); every other mapping drops them.
    pub keep_headers: bool,
    pub retry_after: Option<String>,
}

fn retry_after_secs(value: Option<&str>) -> f64 {
    let Some(value) = value else { return 0.0 };
    if let Ok(seconds) = value.trim().parse::<f64>()
        && seconds.is_finite()
    {
        return seconds;
    }
    chrono::DateTime::parse_from_rfc2822(value.trim())
        .map(|date| ((date.timestamp() - chrono::Utc::now().timestamp()) as f64).max(0.0))
        .unwrap_or(0.0)
}

fn retry_in(text: &str) -> f64 {
    use once_cell::sync::Lazy;
    use regex::Regex;
    static RE: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"(?i)^((?:\d+(?:\.\d+)?[hms])+)$|retry in ((?:\d+(?:\.\d+)?[hms])+)$")
            .expect("static regex")
    });
    // Upstream matches the whole trimmed retryDelay, or `retry in ...` inside a message.
    let trimmed = text.trim();
    let value = RE
        .captures(trimmed)
        .and_then(|caps| caps.get(1).or_else(|| caps.get(2)))
        .map(|m| m.as_str().to_string())
        .or_else(|| {
            // Message form: search for `retry in <duration>` anywhere.
            let lower = trimmed.to_lowercase();
            lower.find("retry in ").map(|at| {
                let rest = &lower[at + "retry in ".len()..];
                let end = rest
                    .char_indices()
                    .find(|(_, c)| !(c.is_ascii_digit() || matches!(c, '.' | 'h' | 'm' | 's')))
                    .map(|(i, _)| i)
                    .unwrap_or(rest.len());
                rest[..end].to_string()
            })
        });
    let Some(value) = value else { return 0.0 };
    let mut total = 0.0;
    let mut number = String::new();
    for c in value.chars() {
        match c {
            '0'..='9' | '.' => number.push(c),
            'h' | 'm' | 's' => {
                let unit = match c {
                    'h' => 3600.0,
                    'm' => 60.0,
                    _ => 1.0,
                };
                total += number.parse::<f64>().unwrap_or(0.0) * unit;
                number.clear();
            }
            _ => {}
        }
    }
    total
}

fn duration_text(seconds: f64) -> String {
    let total = ((seconds / 60.0).round() as i64).max(1);
    if total >= 1440 {
        format!("{}d {}h", total / 1440, (total % 1440) / 60)
    } else if total >= 60 {
        format!("{}h {}m", total / 60, total % 60)
    } else {
        format!("{total}m")
    }
}

fn describe_limit(
    message: &str,
    violations: &[(Option<String>, Option<String>)],
    wait: f64,
) -> String {
    use once_cell::sync::Lazy;
    use regex::Regex;
    static SANITIZED: Lazy<Regex> = Lazy::new(|| {
        Regex::new(r"rate limit exceeded(?: for model \S+)? \((?:limit: (\d+) )?(?:tokens|requests|usage|allowance) per (?:month|day)\)")
            .expect("static regex")
    });
    let allowance_id = |id: &str| {
        id.contains("Month")
            || id.contains("Per30Days")
            || id.contains("Week")
            || id.contains("PerDay")
    };
    let allowance = Regex::new(r"(?i)reached (?:your monthly|today's) .*?(?:allowance|limit)")
        .expect("static regex")
        .is_match(message);
    let sanitized_zero = SANITIZED
        .captures(message)
        .and_then(|caps| caps.get(1))
        .is_some_and(|limit| limit.as_str() == "0");
    let violation = violations
        .iter()
        .find(|(quota_id, _)| quota_id.as_deref().is_some_and(allowance_id))
        .or_else(|| violations.first());
    let upgrade_only = message.to_lowercase().contains("please upgrade your tier")
        && !message.to_lowercase().contains("please retry in")
        && wait <= 0.0;
    if sanitized_zero
        || (!allowance && (violation.and_then(|(_, v)| v.as_deref()) == Some("0") || upgrade_only))
    {
        return UNAVAILABLE_COPY.to_string();
    }
    if !allowance
        && !sanitized_zero
        && !violation
            .and_then(|(quota_id, _)| quota_id.as_deref())
            .is_some_and(allowance_id)
        && wait < 300.0
    {
        return BURST_COPY.to_string();
    }
    let reset = if wait >= 300.0 {
        format!(" It resets in {}.", duration_text(wait))
    } else {
        String::new()
    };
    format!(
        "You've reached your monthly Google AI Ultra allowance in third-party apps.{reset} Switch to a Gemini API key (https://aistudio.google.com/apikey) or wait for it to reset. Learn more: https://ai.dev/connect"
    )
}

fn describe(status: u16, message: &str, body: &str) -> Option<String> {
    if status == 400 {
        let lower = message.to_lowercase();
        if lower.contains("not supported for per-user quota")
            || lower.contains("isn't supported for this request")
            || lower.contains("aren't supported for this request")
        {
            return Some(UNAVAILABLE_COPY.to_string());
        }
        return (lower.contains("location is not supported")
            || lower.contains("not available in your current location"))
        .then(|| {
            "Gemini API access isn't available in your region. See https://ai.google.dev/gemini-api/docs/available-regions.".to_string()
        });
    }
    let lower_body = body.to_lowercase();
    if lower_body.contains("scope")
        || lower_body.contains("service_disabled")
        || lower_body.contains("serviceusage")
        || lower_body.contains("oauth client is not authorized")
    {
        return None;
    }
    Some(
        "Your Google account doesn't have an eligible Google AI Ultra plan. Upgrade to Google AI Ultra at https://ai.dev/ultra or use a Gemini API key."
            .to_string(),
    )
}

/// Maps a quota/error response body to its user-facing form, when the hook
/// applies (statuses 400/402/403/429 with a recognized Google error body).
pub fn quota_error_mapping(
    status: u16,
    body: &str,
    headers: &indexmap::IndexMap<String, String>,
) -> Option<QuotaMapping> {
    if !matches!(status, 400 | 402 | 403 | 429) {
        return None;
    }
    let parsed: serde_json::Value = serde_json::from_str(body).ok()?;
    let error = parsed.get("error")?;
    let message = error
        .get("message")
        .and_then(|m| m.as_str())
        .unwrap_or_default()
        .to_string();
    let details = error
        .get("details")
        .and_then(|d| d.as_array())
        .cloned()
        .unwrap_or_default();
    let mut violations: Vec<(Option<String>, Option<String>)> = Vec::new();
    let mut retry_delay = String::new();
    for detail in &details {
        let ty = detail
            .get("@type")
            .and_then(|v| v.as_str())
            .unwrap_or_default();
        if ty.ends_with("google.rpc.QuotaFailure")
            && let Some(list) = detail.get("violations").and_then(|v| v.as_array())
        {
            for violation in list {
                violations.push((
                    violation
                        .get("quotaId")
                        .and_then(|v| v.as_str())
                        .map(str::to_string),
                    violation.get("quotaValue").map(|v| match v {
                        serde_json::Value::String(s) => s.clone(),
                        serde_json::Value::Number(n) => n.to_string(),
                        _ => String::new(),
                    }),
                ));
            }
        }
        if ty.ends_with("google.rpc.RetryInfo") {
            retry_delay = detail
                .get("retryDelay")
                .and_then(|v| v.as_str())
                .unwrap_or_default()
                .to_string();
        }
    }
    let mut wait = retry_after_secs(headers.get("retry-after").map(String::as_str));
    if wait == 0.0 {
        wait = retry_in(&retry_delay);
    }
    if wait == 0.0 {
        wait = retry_in(&message);
    }
    let copy = if status == 429 {
        describe_limit(&message, &violations, wait)
    } else {
        describe(status, &message, body)?
    };
    let keep = copy == BURST_COPY;
    // Upstream: a burst 429 without Retry-After waits `Math.ceil(wait) || 15`.
    let retry_after = if keep && !headers.contains_key("retry-after") {
        let secs = wait.ceil() as i64;
        Some(if secs <= 0 {
            "15".to_string()
        } else {
            secs.to_string()
        })
    } else {
        None
    };
    Some(QuotaMapping {
        status: if keep { 429 } else { 402 },
        body: serde_json::json!({ "error": { "message": copy } }).to_string(),
        keep_headers: keep,
        retry_after,
    })
}
