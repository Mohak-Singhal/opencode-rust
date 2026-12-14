//! Google Application Default Credentials as `providers/google-vertex-shared.ts` loads them:
//! `google-auth-library` 10.5.0 `GoogleAuth({ projectId, scopes: [cloud-platform] }).getClient()`
//! with upstream's `CloudSDKAuth` subclass (the well-known file honours `CLOUDSDK_CONFIG`), then
//! `getAccessToken()` per request.
//!
//! Discovery: `GOOGLE_APPLICATION_CREDENTIALS`, the well-known file
//! (`$CLOUDSDK_CONFIG/application_default_credentials.json`, else
//! `$HOME/.config/gcloud/application_default_credentials.json`), then the GCE metadata server
//! (`gcp-metadata` 8.1.4 detection: residency, `METADATA_SERVER_DETECTION`, `GCE_METADATA_HOST`).
//! Credential types: `authorized_user`, `service_account`, `impersonated_service_account`,
//! `external_account` (workload / workforce identity federation, see [`external`]) and
//! `external_account_authorized_user`. Tokens are cached and refreshed 5 minutes before expiry.
//! The client is loaded once per auth instance (a failed load stays failed, as upstream caches the
//! rejected promise); every failure is `MissingCredentialError("Google Application Default
//! Credentials")`.

pub mod external;

use crate::protocols::cloud_env::Env;
use crate::route::auth::{self, AuthFailure};
use crate::route::{Auth, Credential};
use base64::Engine;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

mod clients;
mod compute;
mod http;
mod impersonated;

pub(crate) use clients::Cached;
use clients::*;
pub use clients::{Client, ServiceAccount, UserRefresh, service_account_assertion};
pub use compute::Compute;
use compute::*;
use http::*;
pub(crate) use http::{Request, js_string, oauth_error, opt, opt_str, send};
use impersonated::*;
pub use impersonated::{ExternalAuthorizedUser, Impersonated};

pub const SCOPE: &str = "https://www.googleapis.com/auth/cloud-platform";
const SOURCE: &str = "Google Application Default Credentials";
/// `GOOGLE_TOKEN_URL` (gtoken) and `OAuth2Client` `oauth2TokenUrl`.
pub const OAUTH2_TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const DEFAULT_UNIVERSE: &str = "googleapis.com";
/// `DEFAULT_EAGER_REFRESH_THRESHOLD_MILLIS` / `EXPIRATION_TIME_OFFSET`.
const EAGER_REFRESH_MS: f64 = 5.0 * 60.0 * 1000.0;
const NO_ADC: &str = "Could not load the default credentials. Browse to https://cloud.google.com/docs/authentication/getting-started for more information.";
/// `process.version` of Bun 1.4.4.
pub(crate) const NODE_VERSION: &str = "26.3.0";
pub(crate) const LIBRARY_VERSION: &str = "10.5.0";

fn missing() -> AuthFailure {
    AuthFailure::missing(SOURCE)
}

pub(crate) fn now_ms() -> f64 {
    chrono::Utc::now().timestamp_millis() as f64
}

/// Fixed Google endpoints that tests point at local servers. Production uses the defaults.
#[derive(Clone, Debug, Default)]
pub struct Endpoints {
    /// `https://oauth2.googleapis.com/token`.
    pub oauth2_token: Option<String>,
    /// `https://iamcredentials.<universe>` for `impersonated_service_account`.
    pub iam_credentials: Option<String>,
    /// Trust for mTLS requests (certificate-sourced credentials); the process trust when unset.
    pub trust: Option<oc_util::http::Trust>,
}

impl Endpoints {
    fn oauth2_token(&self) -> String {
        self.oauth2_token
            .clone()
            .unwrap_or_else(|| OAUTH2_TOKEN_URL.into())
    }
}

/// What every client needs to make requests.
#[derive(Clone)]
pub struct Ctx {
    pub env: Env,
    pub endpoints: Endpoints,
    pub http: reqwest::Client,
}

impl Ctx {
    pub fn new(env: Env, endpoints: Endpoints) -> Ctx {
        Ctx {
            env,
            endpoints,
            http: oc_util::http::client(),
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Discovery
// ---------------------------------------------------------------------------------------------

/// `GoogleAuth.fromJSON`.
pub fn from_json(json: &Value, ctx: &Ctx) -> Result<Client, String> {
    match json.get("type").and_then(Value::as_str) {
        Some("authorized_user") => UserRefresh::from_json(json).map(Client::User),
        Some("impersonated_service_account") => {
            Impersonated::from_json(json, ctx).map(|c| Client::Impersonated(Box::new(c)))
        }
        Some("external_account") => {
            external::External::from_json(json, ctx).map(|c| Client::External(Box::new(c)))
        }
        Some("external_account_authorized_user") => Ok(Client::ExternalAuthorizedUser(
            ExternalAuthorizedUser::from_json(json),
        )),
        _ => ServiceAccount::from_json(json).map(Client::ServiceAccount),
    }
}

/// `_getApplicationCredentialsFromFilePath`.
fn from_file(path: &Path, ctx: &Ctx) -> Result<Client, String> {
    let real = oc_util::fs::canonicalize(path).map_err(|e| {
        format!(
            "The file at {} does not exist, or it is not a file. {e}",
            path.display()
        )
    })?;
    if !std::fs::symlink_metadata(&real).is_ok_and(|m| m.is_file()) {
        return Err(format!(
            "The file at {} does not exist, or it is not a file. ",
            real.display()
        ));
    }
    let text = std::fs::read_to_string(&real).map_err(|e| e.to_string())?;
    let json: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    from_json(&json, ctx)
}

/// The well-known ADC file of upstream's `CloudSDKAuth`: `$CLOUDSDK_CONFIG` (with `~` expanded) when
/// set, else `$HOME/.config/gcloud` (`%APPDATA%\gcloud` on Windows). `None` when the file is absent.
pub fn well_known_file(env: &Env) -> Option<PathBuf> {
    if let Some(config) = env.non_empty("CLOUDSDK_CONFIG") {
        let dir = if config == "~" {
            env.os_home()
        } else if let Some(rest) = config.strip_prefix("~/") {
            env.os_home().join(rest)
        } else {
            PathBuf::from(config)
        };
        let file = dir.join("application_default_credentials.json");
        return file.exists().then_some(file);
    }
    let base = if cfg!(windows) {
        PathBuf::from(env.non_empty("APPDATA")?)
    } else {
        PathBuf::from(env.non_empty("HOME")?).join(".config")
    };
    let file = base
        .join("gcloud")
        .join("application_default_credentials.json");
    file.exists().then_some(file)
}

/// Locate the ADC JSON file (`GOOGLE_APPLICATION_CREDENTIALS`, else the well-known file).
pub fn credentials_file() -> Option<PathBuf> {
    let env = Env::process();
    env.non_empty("GOOGLE_APPLICATION_CREDENTIALS")
        .or_else(|| env.non_empty("google_application_credentials"))
        .map(PathBuf::from)
        .or_else(|| well_known_file(&env))
}

/// `getApplicationDefaultAsync`.
pub async fn load(ctx: &Ctx) -> Result<Client, String> {
    let env = &ctx.env;
    if let Some(path) = env
        .non_empty("GOOGLE_APPLICATION_CREDENTIALS")
        .or_else(|| env.non_empty("google_application_credentials"))
    {
        return from_file(Path::new(&path), ctx)
            .map_err(|e| format!("Unable to read the credential file specified by the GOOGLE_APPLICATION_CREDENTIALS environment variable: {e}"));
    }
    if let Some(file) = well_known_file(env) {
        return from_file(&file, ctx);
    }
    if is_gce(ctx).await? {
        return Ok(Client::Compute(Compute {
            cached: Cached {
                access_token: None,
                expiry_date: Some(1.0),
            },
        }));
    }
    Err(NO_ADC.into())
}

/// The ADC auth of one route: the client is loaded on first use and kept (with its token cache).
pub struct Adc {
    ctx: Ctx,
    client: tokio::sync::Mutex<Option<Result<Client, String>>>,
}

impl Adc {
    pub fn new(env: Env, endpoints: Endpoints) -> Adc {
        Adc {
            ctx: Ctx::new(env, endpoints),
            client: tokio::sync::Mutex::new(None),
        }
    }

    /// `(await loadClient()).getAccessToken()`, empty tokens rejected.
    pub async fn token(&self) -> Result<String, String> {
        let mut guard = self.client.lock().await;
        if guard.is_none() {
            *guard = Some(load(&self.ctx).await);
        }
        match guard.as_mut().unwrap() {
            Ok(client) => {
                let token = client.access_token(&self.ctx).await?;
                if token.is_empty() {
                    Err("Google ADC returned an empty access token".into())
                } else {
                    Ok(token)
                }
            }
            Err(e) => Err(e.clone()),
        }
    }
}

/// `Authorization: Bearer <ADC token>`.
pub fn google_adc_auth(_project: Option<String>) -> Arc<dyn Auth> {
    let adc = Arc::new(Adc::new(Env::process(), Endpoints::default()));
    auth::bearer(Credential::dynamic(move || {
        let adc = adc.clone();
        Box::pin(async move {
            adc.token().await.map_err(|e| {
                tracing::debug!("google adc: {e}");
                missing()
            })
        })
    }))
}

#[cfg(test)]
mod rsa_ring_tests {
    use super::*;
    use base64::Engine;

    // Throwaway test keys generated for these tests only (not production credentials).
    const TEST_PKCS8_PEM: &str = r#"-----BEGIN PRIVATE KEY-----
MIIEvgIBADANBgkqhkiG9w0BAQEFAASCBKgwggSkAgEAAoIBAQDYt48jDVfZFILR
6OSYTa4JmeS3Kcsa2PK0AsmENKHPg4nuoeAaUb8LBnTqzmvPYc2PtKJUm+6U6AVw
ogjKA6RSKqKuQPDf7TdXycMTceqWQ2NIdpPV6AjUp+Djr2dvkxs6stfomiSBKbm3
aCeStTpd0QwJby38+H8+FUEBJ3tS8vP9KOIrlVlidVW5voA59lGYI2Da+ATRx72d
QOZLtAXNb9+NBADbwE3RJaWx3/4OB0hpEhgnEC5a+BpeZYM57sN4svUVg+aqe5SV
aBkkHRpmA8z3MZ8pvWnymRNWV/YLEucyoJhGpfcm5Ff6R5hkdLOu/eWZruhAsORp
A463ZvIDAgMBAAECggEAFDe7sMdz5JqXQcH6YYMNs3OZ9MR/YDfRHJ4N8rl+Rv+8
hHixkYMC0aJ+kdFEGYrERJ3TbxVFArtKlqFnNIF2ePvlRWBlmF5nBVebTVsZSX9r
6by2OgR1nnEy98rLWYtdxPIeVmLa+PnNi6C54GPr2AjCmLa4kZsVM9ODxvnJ9Yjs
6X/UOLAsxyLCC6LXck4KaS4LgxudoC2E3ZxsNvj2H6CbXZ9asz7Xwev/R13s9YGc
RrLLyH7XiS9HLePACW43EA5XaZo/fMUxo5i5qp0jX9AXEqL/zS8bUT4TIQrMXS27
3elf/chjnN7xNhpAH7byCDw7nolR/9B6BX5WOsI98QKBgQDv+MMFqmhpElaxWFV3
cryhX1mqz5kmJPSeJL2cFi4FdfQZPMHJgnIb/DaEJ+AsMs2mlZxi+XxBNOZd4w5p
FwdMZZJaoBJsgSswUBx9ZqCBSkXT31OZI1Zyc13AK9QboDmNczWWqY/X4i3IQceA
cfGvF911AOtY2DnFebhM05IktQKBgQDnMStA486q1fWPF+5j7O5KVxVilsERmVk7
+sMGZzeSnWCvMOiuqArS63iV4jaS0n35ky9CpfkV7hhrnySbzbpOsxmXXNZXSC+3
DwPfQ5uqvPfitCCUi+7cA9I2er4/E5Xk8TFP3TePg5SPAcwfO/4hLkU1cUgvecew
D6/tWSJm1wKBgDRQR7uhdZeKTunkduVOVv7a+YI6NYnSPp2HJuqzDx9Ton4p95kF
Xfjp17yhsMYR4TEypmARQVw5uwq2p/qS8Z1e+zPUd4+97PtgS4Wu7Miit2xD4Eaf
JIZYzhRJubi4CjPi7MjGeDw464Afju1aabShAD80jxnUMWvyaBIfgVmNAoGBALOq
x3V3VJ35Bwu8SlxHvevx/0GN7N7zcKCnQTbRsiNzwLaFaN6K41aE/kJk+YpioNn6
40iFWa0MStggZj/awoX0s9eooz5TcBlwRs8UaH5ouq/o0kT+9pLvOUdzXjQA0YWJ
V4w8W7hhRmtYtzwy0E0S+2AL+FBE8MXHey4WDiEjAoGBAK3pSKfBskxzytYga61e
AOsXwOhv42cK54R1DOTIVbzvABGa9wRGAGZHgGBJE7qPXW/Fai5zcZJaKpcBHmJl
wp+WNroNQ+YxSYNMZ0u7nL8qZwcjYcey1+fQ5RQ+nHovfcJR3+j/pfDMgaNRkVDU
zK1ENBOicIdMUXrqcA5JdSVv
-----END PRIVATE KEY-----"#;
    const TEST_PKCS1_PEM: &str = r#"-----BEGIN RSA PRIVATE KEY-----
MIIEpAIBAAKCAQEAlPJ9Pi4jKuV/CwnNoyFOLgH5YqH62ulYvirKP4fQOz6gbAnJ
BgU0+wzzAwFV6XfnPkk0Ekb7CTw9K5cSQgJqvIGpzLRInl8DjL+RGaWbQW7czgav
XtaWDVm38/dmqvDJ1FfQDM5KA1ktS7GPUXvIfb7IZpQNuHfKIwIN5lCO9P6r9T30
NogYcxJXgQY8IyqhzA+1c+21s6IhRlgPxOQzIwEr0OUgpzUh/77pvr2P1j/o/YQl
LWYcpoOnIuWGThbVoAEoc/12tsSweM5vSqEPkMraJSGAMv1ycGII0w2bu+gSfFID
WvYRq0RbnyGdFx7k1JIrelZP/0lf+qWgBtjBmwIDAQABAoIBABc9Eh9OcXwy3DRr
riLCgoEZG8CwxwO6nnblFDL/TJTBu6O/jxaaX16/8XZJkg7f/zsvjqk/W9FgDacs
ZdPYrrCEhmqCwkW7S0F9bfUTanq2Aks+rcPdNQIWOmYc9m67LLItlS86TD/jfPav
WE39QxWjW37toIpkXixCGMsTTIqaqF+eJGvfmVPdQWV6UObS4vb6w9I7rIua7VQg
Oj1NBO5gaDPKND4gc13ZCYHZxMg0HOMmy0WRsG1Y3w8UEODmjNZbUEjGX4FEzbTx
ag+gscebJx+gaMYf53FcYg9ibBXfvGHrMFcpfmB4pkajoiSRVU9f1P8oTaHRHatU
wwl4wWECgYEAyhp0HFYTOKC3DQH4vXZpWBUxc7+NADQlx7p04fiefDGH+mfEzfAg
xr9hVnHd7pTGRDRZNkA0j5m90ns2lkSEKx8y7dJjL9KlalbSd8qFLOJBFsYkN3zz
y7COJRqiJjt/0VOUIaNUK3a5YDutIguIkdaTsigs8b9j8G3Ydg0qpEsCgYEAvKsU
puEuncnUXKEo7O7OnN1OZqI9Iy06et5xx1WqyCiYf9h6rf2XKSVEB3K/REUu6C2M
NxkiR1jNOztFe/fcew+caj+xWo3JuWhvNeQJUragbZnWV4tiHeRpH2N7uJeruNFs
rmiLtAhaPe3ChoHMaA4qB0d2ovjmBkJ07O4X5fECgYADunMz5p6aJ9TYp5WoIRwW
ZOWxpfH68/tScO0hEg4SanOAuhNWXTytjfBEwPsAILx7m5+dsZeGoqZu0JkUMpVh
mkS9QGlWA4PLr2hYj2Lfjhj3S5Z1c5enxU0KADDHlcdo3CraaAHwf1MyJEewXhgZ
4KR+3+DcYNR+JfidTObhewKBgQCY6GL9eUVptpj5VdgwZr9nXOlcvyKjrtVVnZFD
R8f5HwWxn8aV2xA21bAUBUjE0PlaTQf149XnUy5KUhhXh6PWzOktJ1/bD00tilmP
qLhxo/fTvDl+jEXCCku0l9E+4xXW3Uyi8bJAAAD7bgYZM3tx3gDsE1wwa18qNZRE
LheKUQKBgQDDw8BUWJEHO7kzXMnpTnsRmk0RpVwqrjT58BSMY82dI587avf0N/PM
M/55yDJqqL0DezT1b6zGYyrz6MdWLdsrT4rhLebBADauhRKMty/RZlw14OZbRKVP
EqcDPBlaBtuzBRn2WdUrI7hcDBa3WmsXI1E2hAC3HZcLWfsEUrQ4pA==
-----END RSA PRIVATE KEY-----"#;
    const TEST_PKCS8_PUB_DER_B64: &str = "MIIBCgKCAQEA2LePIw1X2RSC0ejkmE2uCZnktynLGtjytALJhDShz4OJ7qHgGlG/CwZ06s5rz2HNj7SiVJvulOgFcKIIygOkUiqirkDw3+03V8nDE3HqlkNjSHaT1egI1Kfg469nb5MbOrLX6JokgSm5t2gnkrU6XdEMCW8t/Ph/PhVBASd7UvLz/SjiK5VZYnVVub6AOfZRmCNg2vgE0ce9nUDmS7QFzW/fjQQA28BN0SWlsd/+DgdIaRIYJxAuWvgaXmWDOe7DeLL1FYPmqnuUlWgZJB0aZgPM9zGfKb1p8pkTVlf2CxLnMqCYRqX3JuRX+keYZHSzrv3lma7oQLDkaQOOt2byAwIDAQAB";
    const TEST_PKCS1_PUB_DER_B64: &str = "MIIBCgKCAQEAlPJ9Pi4jKuV/CwnNoyFOLgH5YqH62ulYvirKP4fQOz6gbAnJBgU0+wzzAwFV6XfnPkk0Ekb7CTw9K5cSQgJqvIGpzLRInl8DjL+RGaWbQW7czgavXtaWDVm38/dmqvDJ1FfQDM5KA1ktS7GPUXvIfb7IZpQNuHfKIwIN5lCO9P6r9T30NogYcxJXgQY8IyqhzA+1c+21s6IhRlgPxOQzIwEr0OUgpzUh/77pvr2P1j/o/YQlLWYcpoOnIuWGThbVoAEoc/12tsSweM5vSqEPkMraJSGAMv1ycGII0w2bu+gSfFIDWvYRq0RbnyGdFx7k1JIrelZP/0lf+qWgBtjBmwIDAQAB";

    fn verify(pem: &str, pub_der_b64: &str) {
        let assertion =
            service_account_assertion("ci@test.example", pem, OAUTH2_TOKEN_URL, 1700000000)
                .expect("signing should succeed");
        let (input, signature) = assertion.rsplit_once(".").expect("assertion has signature");
        let sig = base64::engine::general_purpose::URL_SAFE_NO_PAD
            .decode(signature)
            .expect("signature is base64url");
        let pub_der = base64::engine::general_purpose::STANDARD
            .decode(pub_der_b64)
            .expect("pubkey fixture");
        ring::signature::UnparsedPublicKey::new(
            &ring::signature::RSA_PKCS1_2048_8192_SHA256,
            &pub_der,
        )
        .verify(input.as_bytes(), &sig)
        .expect("signature must verify with RS256");
    }

    #[test]
    fn sa_assertion_pkcs8_verifies() {
        verify(TEST_PKCS8_PEM, TEST_PKCS8_PUB_DER_B64);
    }

    #[test]
    fn sa_assertion_pkcs1_verifies() {
        verify(TEST_PKCS1_PEM, TEST_PKCS1_PUB_DER_B64);
    }
}
