//! The X.509 certificate subject-token source and its mTLS client.

use crate::protocols::gemini::adc::{Ctx, js_string};
use base64::Engine;
use serde_json::Value;
use std::sync::Arc;

/// `CertificateSubjectTokenSupplier`.
pub(super) struct Certificate {
    config_path: String,
    trust_chain_path: Option<String>,
}

impl Certificate {
    pub(super) fn from_json(certificate: &Value) -> Result<Certificate, String> {
        let use_default = certificate
            .get("use_default_certificate_config")
            .is_some_and(crate::protocols::gemini::adc::truthy);
        let location = certificate
            .get("certificate_config_location")
            .filter(|v| crate::protocols::gemini::adc::truthy(v))
            .map(js_string);
        if !use_default && location.is_none() {
            return Err("Either `useDefaultCertificateConfig` must be true or a `certificateConfigLocation` must be provided.".into());
        }
        if use_default && location.is_some() {
            return Err("Both `useDefaultCertificateConfig` and `certificateConfigLocation` cannot be provided.".into());
        }
        Ok(Certificate {
            config_path: location.unwrap_or_default(),
            trust_chain_path: certificate
                .get("trust_chain_path")
                .filter(|v| crate::protocols::gemini::adc::truthy(v))
                .map(js_string),
        })
    }

    fn is_file(path: &str) -> bool {
        std::fs::symlink_metadata(path).is_ok_and(|m| m.is_file())
    }

    /// The certificate config path: the override, `GOOGLE_API_CERTIFICATE_CONFIG`, then gcloud's.
    fn resolve_config(&mut self, ctx: &Ctx) -> Result<String, String> {
        if !self.config_path.is_empty() {
            if Self::is_file(&self.config_path) {
                return Ok(self.config_path.clone());
            }
            return Err(format!(
                "Provided certificate config path is invalid: {}",
                self.config_path
            ));
        }
        if let Some(path) = ctx.env.non_empty("GOOGLE_API_CERTIFICATE_CONFIG") {
            if Self::is_file(&path) {
                return Ok(path);
            }
            return Err(format!(
                "Path from environment variable \"GOOGLE_API_CERTIFICATE_CONFIG\" is invalid: {path}"
            ));
        }
        let dir = match ctx.env.non_empty("CLOUDSDK_CONFIG") {
            Some(dir) => std::path::PathBuf::from(dir),
            None if cfg!(windows) => {
                std::path::PathBuf::from(ctx.env.var("APPDATA").unwrap_or_default()).join("gcloud")
            }
            None => std::path::PathBuf::from(ctx.env.var("HOME").unwrap_or_default())
                .join(".config")
                .join("gcloud"),
        };
        let well_known = dir
            .join("certificate_config.json")
            .to_string_lossy()
            .to_string();
        if Self::is_file(&well_known) {
            return Ok(well_known);
        }
        Err(format!(
            "Could not find certificate configuration file. Searched override path, the \"GOOGLE_API_CERTIFICATE_CONFIG\" env var, and the gcloud path ({well_known})."
        ))
    }

    /// The subject token (the certificate chain as base64 DER, JSON-encoded) and the mTLS client.
    pub(super) fn subject_token(&mut self, ctx: &Ctx) -> Result<(String, reqwest::Client), String> {
        use rustls::pki_types::pem::PemObject;
        use rustls::pki_types::{CertificateDer, PrivateKeyDer};
        self.config_path = self.resolve_config(ctx)?;
        let config_path = self.config_path.clone();
        let text = std::fs::read_to_string(&config_path)
            .map_err(|_| format!("Failed to read certificate config file at: {config_path}"))?;
        let config: Value = serde_json::from_str(&text)
            .map_err(|e| format!("Failed to parse certificate config from {config_path}: {e}"))?;
        let workload = config
            .get("cert_configs")
            .and_then(|c| c.get("workload"))
            .cloned()
            .unwrap_or(Value::Null);
        let (Some(cert_path), Some(key_path)) = (
            workload
                .get("cert_path")
                .filter(|v| crate::protocols::gemini::adc::truthy(v)),
            workload
                .get("key_path")
                .filter(|v| crate::protocols::gemini::adc::truthy(v)),
        ) else {
            return Err(format!(
                "Certificate config file ({config_path}) is missing required \"cert_path\" or \"key_path\" in the workload config."
            ));
        };
        let (cert_path, key_path) = (js_string(cert_path), js_string(key_path));
        let cert_pem = std::fs::read(&cert_path)
            .map_err(|e| format!("Failed to read certificate file at {cert_path}: {e}"))?;
        let leaf = CertificateDer::pem_slice_iter(&cert_pem)
            .next()
            .and_then(|c| c.ok())
            .ok_or_else(|| {
                format!("Failed to read certificate file at {cert_path}: invalid certificate")
            })?;
        let key_pem = std::fs::read(&key_path)
            .map_err(|e| format!("Failed to read private key file at {key_path}: {e}"))?;
        let key = PrivateKeyDer::from_pem_slice(&key_pem)
            .map_err(|e| format!("Failed to read private key file at {key_path}: {e}"))?;
        let chain: Vec<CertificateDer<'static>> = match &self.trust_chain_path {
            None => vec![leaf.clone()],
            Some(path) => {
                let pems = std::fs::read(path)
                    .map_err(|e| format!("Failed to process certificate chain from {path}: {e}"))?;
                let certs: Vec<CertificateDer<'static>> = CertificateDer::pem_slice_iter(&pems)
                    .filter_map(|c| c.ok())
                    .collect();
                match certs.iter().position(|c| c.as_ref() == leaf.as_ref()) {
                    None => std::iter::once(leaf.clone()).chain(certs).collect(),
                    Some(0) => certs,
                    Some(i) => {
                        return Err(format!(
                            "Leaf certificate exists in the trust chain but is not the first entry (found at index {i})."
                        ));
                    }
                }
            }
        };
        let token = serde_json::to_string(
            &chain
                .iter()
                .map(|c| base64::engine::general_purpose::STANDARD.encode(c.as_ref()))
                .collect::<Vec<_>>(),
        )
        .unwrap_or_default();
        let client = mtls_client(ctx, vec![leaf], key)?;
        Ok((token, client))
    }
}

#[derive(Debug)]
struct ClientCert(Arc<rustls::sign::CertifiedKey>);

impl rustls::client::ResolvesClientCert for ClientCert {
    fn resolve(
        &self,
        _hints: &[&[u8]],
        _schemes: &[rustls::SignatureScheme],
    ) -> Option<Arc<rustls::sign::CertifiedKey>> {
        Some(self.0.clone())
    }
    fn has_certs(&self) -> bool {
        true
    }
}

/// An HTTPS client presenting the workload certificate (`new https.Agent({ key, cert })`).
fn mtls_client(
    ctx: &Ctx,
    certs: Vec<rustls::pki_types::CertificateDer<'static>>,
    key: rustls::pki_types::PrivateKeyDer<'static>,
) -> Result<reqwest::Client, String> {
    let provider = rustls::crypto::ring::default_provider();
    let signing = provider
        .key_provider
        .load_private_key(key)
        .map_err(|e| e.to_string())?;
    let trust = ctx
        .endpoints
        .trust
        .clone()
        .unwrap_or_else(|| oc_util::http::Trust::global().clone());
    let mut config = trust.client_config(&[b"h2", b"http/1.1"]);
    config.client_auth_cert_resolver = Arc::new(ClientCert(Arc::new(
        rustls::sign::CertifiedKey::new(certs, signing),
    )));
    oc_util::http::client_builder()
        .use_preconfigured_tls(config)
        .build()
        .map_err(|e| e.to_string())
}
