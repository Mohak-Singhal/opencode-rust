//! The GCE metadata-server client and `gcp-metadata` environment detection.

use super::clients::{Cached, tokens};
use super::http::{Request, form_encode, send};
use super::{Ctx, SCOPE};
use crate::protocols::cloud_env::Env;
use serde_json::Value;
use std::time::Duration;

/// `Compute`: the metadata server's default service account token.
pub struct Compute {
    pub(super) cached: Cached,
}

impl Compute {
    pub(super) async fn access_token(&mut self, ctx: &Ctx) -> Result<String, String> {
        if let Some(token) = self.cached.usable() {
            return Ok(token);
        }
        let query = form_encode(&[("scopes".into(), SCOPE.into())]);
        let url = format!(
            "{}/instance/service-accounts/default/token?{query}",
            metadata_base(&ctx.env)
        );
        let data = metadata_get(ctx, &url, Some(3))
            .await
            .map_err(|e| format!("Could not refresh access token: {e}"))?;
        self.cached = tokens(&data);
        self.cached
            .access_token
            .clone()
            .ok_or_else(|| "Could not refresh access token.".to_string())
    }
}

/// `getBaseUrl` of gcp-metadata: `GCE_METADATA_IP`, `GCE_METADATA_HOST`, else 169.254.169.254.
fn metadata_base(env: &Env) -> String {
    metadata_base_for(
        &env.non_empty("GCE_METADATA_IP")
            .or_else(|| env.non_empty("GCE_METADATA_HOST"))
            .unwrap_or_else(|| "http://169.254.169.254".into()),
    )
}

fn metadata_base_for(host: &str) -> String {
    let base = if host.starts_with("http://") || host.starts_with("https://") {
        host.to_string()
    } else {
        format!("http://{host}")
    };
    match url::Url::parse(&base).and_then(|u| u.join("/computeMetadata/v1")) {
        Ok(url) => url.to_string(),
        Err(_) => format!("{}/computeMetadata/v1", base.trim_end_matches('/')),
    }
}

/// `requestTimeout()`: none on GCP, else 3 s.
fn metadata_timeout(env: &Env) -> Option<Duration> {
    if gcp_residency(env) {
        None
    } else {
        Some(Duration::from_secs(3))
    }
}

/// `metadataAccessor`: `Metadata-Flavor: Google` both ways; the body as JSON when it parses.
async fn metadata_get(
    ctx: &Ctx,
    url: &str,
    no_response_retries: Option<u32>,
) -> Result<Value, String> {
    let mut request = Request::new(reqwest::Method::GET, url).header("metadata-flavor", "Google");
    request.no_response_retries = no_response_retries;
    request.timeout = metadata_timeout(&ctx.env);
    let response = send(&ctx.http, &request).await.map_err(|e| e.message)?;
    match response.headers.get("metadata-flavor").and_then(|v| v.to_str().ok()) {
        Some("Google") => Ok(response.data),
        Some(other) => Err(format!("Invalid response from metadata service: incorrect Metadata-Flavor header. Expected 'Google', got '{other}'")),
        None => Err("Invalid response from metadata service: incorrect Metadata-Flavor header. Expected 'Google', got no header".into()),
    }
}

/// `detectGCPResidency`: serverless variables, a Google BIOS, or a `42:01` MAC address.
fn gcp_residency(env: &Env) -> bool {
    if let Some(cached) = *env.state().gcp_residency.lock() {
        return cached;
    }
    let serverless = env.non_empty("CLOUD_RUN_JOB").is_some()
        || env.non_empty("FUNCTION_NAME").is_some()
        || env.non_empty("K_SERVICE").is_some();
    let residency = serverless || gce_linux() || gce_mac();
    *env.state().gcp_residency.lock() = Some(residency);
    residency
}

fn gce_linux() -> bool {
    cfg!(target_os = "linux")
        && std::fs::metadata("/sys/class/dmi/id/bios_date").is_ok()
        && std::fs::read_to_string("/sys/class/dmi/id/bios_vendor")
            .is_ok_and(|v| v.contains("Google"))
}

fn gce_mac() -> bool {
    let Ok(entries) = std::fs::read_dir("/sys/class/net") else {
        return false;
    };
    entries.flatten().any(|e| {
        std::fs::read_to_string(e.path().join("address"))
            .is_ok_and(|a| a.trim().starts_with("42:01"))
    })
}

/// `_checkIsGCE`: residency, else `isAvailable()` (cached).
pub(super) async fn is_gce(ctx: &Ctx) -> Result<bool, String> {
    if gcp_residency(&ctx.env) {
        return Ok(true);
    }
    if let Some(value) = ctx.env.non_empty("METADATA_SERVER_DETECTION") {
        match value.trim().to_lowercase().as_str() {
            "assume-present" => return Ok(true),
            "none" => return Ok(false),
            "bios-only" => return Ok(gcp_residency(&ctx.env)),
            "ping-only" => {}
            other => {
                return Err(format!(
                    "Unknown `METADATA_SERVER_DETECTION` env variable. Got `{other}`, but it should be `assume-present`, `none`, `bios-only`, `ping-only`, or unset"
                ));
            }
        }
    }
    let available = ctx
        .env
        .state()
        .gce_available
        .get_or_init(|| async {
            let explicit = ctx
                .env
                .non_empty("GCE_METADATA_IP")
                .or_else(|| ctx.env.non_empty("GCE_METADATA_HOST"))
                .is_some();
            let retries = ctx
                .env
                .non_empty("DETECT_GCP_RETRIES")
                .and_then(|v| v.parse::<u32>().ok())
                .unwrap_or(0);
            let primary = format!("{}/instance", metadata_base(&ctx.env));
            let ping = |url: String| async move {
                let mut request =
                    Request::new(reqwest::Method::GET, url).header("metadata-flavor", "Google");
                request.no_response_retries = Some(retries);
                request.timeout = metadata_timeout(&ctx.env);
                let response = send(&ctx.http, &request).await.ok()?;
                (response
                    .headers
                    .get("metadata-flavor")
                    .and_then(|v| v.to_str().ok())
                    == Some("Google"))
                .then_some(())
            };
            if explicit {
                ping(primary).await.is_some()
            } else {
                let secondary = format!(
                    "{}/instance",
                    metadata_base_for("http://metadata.google.internal.")
                );
                let a = Box::pin(ping(primary));
                let b = Box::pin(ping(secondary));
                // `Promise.any`: the first success wins.
                match futures::future::select(a, b).await {
                    futures::future::Either::Left((Some(()), _))
                    | futures::future::Either::Right((Some(()), _)) => true,
                    futures::future::Either::Left((None, other)) => other.await.is_some(),
                    futures::future::Either::Right((None, other)) => other.await.is_some(),
                }
            }
        })
        .await;
    Ok(*available)
}
