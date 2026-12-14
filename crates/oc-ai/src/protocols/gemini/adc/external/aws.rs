//! The AWS subject-token source (`AwsClient`): a SigV4-signed `GetCallerIdentity` request.

use crate::protocols::bedrock_converse::sigv4::encode_uri_component;
use crate::protocols::gemini::adc::{Ctx, Request, js_string, opt, send};
use hmac::{Hmac, Mac};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

/// `AwsClient` with `DefaultAwsSecurityCredentialsSupplier`.
pub(super) struct Aws {
    region_url: Option<String>,
    url: Option<String>,
    imdsv2_url: Option<String>,
    verification_url: String,
    /// The region, read once (`awsRequestSigner` is created on the first exchange).
    region: Option<String>,
}

impl Aws {
    pub(super) fn from_json(json: &Value) -> Result<Aws, String> {
        let source = opt(json, "credential_source")
            .cloned()
            .unwrap_or(Value::Null);
        let environment_id = opt(&source, "environment_id")
            .map(js_string)
            .unwrap_or_default();
        let verification_url = opt(&source, "regional_cred_verification_url")
            .map(js_string)
            .filter(|s| !s.is_empty());
        let caps = regex::Regex::new(r"^(aws)(\d+)$")
            .expect("constant regex pattern is valid")
            .captures(&environment_id)
            .map(|c| c[2].to_string());
        let (Some(version), Some(verification_url)) = (caps, verification_url) else {
            return Err("No valid AWS \"credential_source\" provided".into());
        };
        if version.parse::<u64>().ok() != Some(1) {
            return Err(format!(
                "aws version \"{version}\" is not supported in the current build."
            ));
        }
        Ok(Aws {
            region_url: opt(&source, "region_url")
                .map(js_string)
                .filter(|s| !s.is_empty()),
            url: opt(&source, "url").map(js_string).filter(|s| !s.is_empty()),
            imdsv2_url: opt(&source, "imdsv2_session_token_url")
                .map(js_string)
                .filter(|s| !s.is_empty()),
            verification_url,
            region: None,
        })
    }

    async fn session_token(&self, ctx: &Ctx) -> Result<String, String> {
        let url = self.imdsv2_url.clone().unwrap_or_default();
        let request = Request::new(reqwest::Method::PUT, url)
            .header("x-aws-ec2-metadata-token-ttl-seconds", "300");
        Ok(js_string(
            &send(&ctx.http, &request).await.map_err(|e| e.message)?.data,
        ))
    }

    /// `getAwsRegion`: `AWS_REGION` / `AWS_DEFAULT_REGION`, else the region URL minus its last
    /// character (the availability zone letter).
    async fn region(&self, ctx: &Ctx) -> Result<String, String> {
        if let Some(region) = ctx
            .env
            .non_empty("AWS_REGION")
            .or_else(|| ctx.env.non_empty("AWS_DEFAULT_REGION"))
        {
            return Ok(region);
        }
        let mut request = Request::new(reqwest::Method::GET, String::new());
        if self.imdsv2_url.is_some() {
            request = request.header("x-aws-ec2-metadata-token", self.session_token(ctx).await?);
        }
        let Some(url) = &self.region_url else {
            return Err("Unable to determine AWS region due to missing \"options.credential_source.region_url\"".into());
        };
        request.url = url.clone();
        let data = js_string(&send(&ctx.http, &request).await.map_err(|e| e.message)?.data);
        let mut chars: Vec<char> = data.chars().collect();
        chars.pop();
        Ok(chars.into_iter().collect())
    }

    /// `getAwsSecurityCredentials`: the environment, else the metadata role's credentials.
    async fn credentials(&self, ctx: &Ctx) -> Result<(String, String, Option<String>), String> {
        if let (Some(id), Some(secret)) = (
            ctx.env.non_empty("AWS_ACCESS_KEY_ID"),
            ctx.env.non_empty("AWS_SECRET_ACCESS_KEY"),
        ) {
            return Ok((id, secret, ctx.env.var("AWS_SESSION_TOKEN")));
        }
        let mut headers = Vec::new();
        if self.imdsv2_url.is_some() {
            headers.push(("x-aws-ec2-metadata-token", self.session_token(ctx).await?));
        }
        let Some(url) = &self.url else {
            return Err("Unable to determine AWS role name due to missing \"options.credential_source.url\"".into());
        };
        let with_headers = |mut request: Request| {
            for (k, v) in &headers {
                request = request.header(k, v.clone());
            }
            request
        };
        let role = js_string(
            &send(
                &ctx.http,
                &with_headers(Request::new(reqwest::Method::GET, url.clone())),
            )
            .await
            .map_err(|e| e.message)?
            .data,
        );
        let creds = send(
            &ctx.http,
            &with_headers(Request::new(reqwest::Method::GET, format!("{url}/{role}"))),
        )
        .await
        .map_err(|e| e.message)?
        .data;
        let field = |k: &str| creds.get(k).filter(|v| !v.is_null()).map(js_string);
        Ok((
            field("AccessKeyId").unwrap_or_else(|| "undefined".into()),
            field("SecretAccessKey").unwrap_or_else(|| "undefined".into()),
            field("Token"),
        ))
    }

    /// `AwsClient.retrieveSubjectToken`: the serialized signed `GetCallerIdentity` request.
    pub(super) async fn subject_token(
        &mut self,
        ctx: &Ctx,
        audience: &str,
    ) -> Result<String, String> {
        if self.region.is_none() {
            self.region = Some(self.region(ctx).await?);
        }
        let region = self.region.clone().unwrap_or_default();
        let url = self.verification_url.replace("{region}", &region);
        let (access_key_id, secret, token) = self.credentials(ctx).await?;
        let signed = sign_get_caller_identity(
            &url,
            &region,
            &access_key_id,
            &secret,
            token.as_deref().filter(|t| !t.is_empty()),
            chrono::Utc::now(),
        )?;
        let mut headers: Vec<(String, String)> = signed;
        headers.push(("x-goog-cloud-target-resource".into(), audience.to_string()));
        // `Headers` iterate in name order.
        headers.sort_by(|a, b| a.0.cmp(&b.0));
        let request = json!({
            "url": url,
            "method": "POST",
            "headers": headers.iter().map(|(k, v)| json!({"key": k, "value": v})).collect::<Vec<_>>(),
        });
        Ok(encode_uri_component(&request.to_string()))
    }
}

/// `AwsRequestSigner.getRequestOptions` for a body-less POST: `x-amz-date`, `authorization`,
/// `host` and (with a session token) `x-amz-security-token`.
pub(super) fn sign_get_caller_identity(
    url: &str,
    region: &str,
    access_key_id: &str,
    secret: &str,
    token: Option<&str>,
    now: chrono::DateTime<chrono::Utc>,
) -> Result<Vec<(String, String)>, String> {
    let parsed = url::Url::parse(url).map_err(|e| e.to_string())?;
    let host = match parsed.port() {
        Some(port) => format!("{}:{port}", parsed.host_str().unwrap_or_default()),
        None => parsed.host_str().unwrap_or_default().to_string(),
    };
    let service = host.split('.').next().unwrap_or_default().to_string();
    let amz_date = now.format("%Y%m%dT%H%M%SZ").to_string();
    let date = &amz_date[..8];
    let mut signed: Vec<(&str, String)> =
        vec![("host", host.clone()), ("x-amz-date", amz_date.clone())];
    if let Some(token) = token {
        signed.push(("x-amz-security-token", token.to_string()));
    }
    signed.sort_by(|a, b| a.0.cmp(b.0));
    let canonical_headers: String = signed.iter().map(|(k, v)| format!("{k}:{v}\n")).collect();
    let signed_headers = signed.iter().map(|(k, _)| *k).collect::<Vec<_>>().join(";");
    let payload_hash = hex::encode(Sha256::digest(b""));
    let canonical_request = format!(
        "POST\n{}\n{}\n{canonical_headers}\n{signed_headers}\n{payload_hash}",
        parsed.path(),
        parsed.query().unwrap_or_default()
    );
    let scope = format!("{date}/{region}/{service}/aws4_request");
    let string_to_sign = format!(
        "AWS4-HMAC-SHA256\n{amz_date}\n{scope}\n{}",
        hex::encode(Sha256::digest(canonical_request.as_bytes()))
    );
    let hmac = |key: &[u8], data: &str| {
        let mut mac = Hmac::<Sha256>::new_from_slice(key).expect("hmac key");
        mac.update(data.as_bytes());
        mac.finalize().into_bytes().to_vec()
    };
    let k = hmac(format!("AWS4{secret}").as_bytes(), date);
    let k = hmac(&k, region);
    let k = hmac(&k, &service);
    let k = hmac(&k, "aws4_request");
    let signature = hex::encode(hmac(&k, &string_to_sign));
    let mut out = vec![
        ("x-amz-date".to_string(), amz_date),
        (
            "authorization".to_string(),
            format!(
                "AWS4-HMAC-SHA256 Credential={access_key_id}/{scope}, SignedHeaders={signed_headers}, Signature={signature}"
            ),
        ),
        ("host".to_string(), host),
    ];
    if let Some(token) = token {
        out.push(("x-amz-security-token".to_string(), token.to_string()));
    }
    Ok(out)
}
