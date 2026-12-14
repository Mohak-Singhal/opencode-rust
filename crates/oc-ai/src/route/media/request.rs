//! Preparing and submitting media calls: URL and query rendering, headers and auth.

use super::Query;
use super::body::{MediaBody, boundary};
use super::endpoint::MediaEndpoint;
use super::executor::execute;
use super::protocol::MediaResponse;
use crate::error::AIError;
use crate::json::encode;
use crate::route::Headers;
use crate::route::auth::{self, Auth, AuthInput};
use crate::types::HttpOptions;
use indexmap::IndexMap;
use serde_json::Value;

fn with_query(url: &mut url::Url, query: Option<&Query>) {
    let Some(query) = query else { return };
    if query.is_empty() {
        return;
    }
    let mut pairs: Vec<(String, String)> = url
        .query_pairs()
        .map(|(k, v)| (k.into_owned(), v.into_owned()))
        .collect();
    for (key, values) in query {
        pairs.retain(|(k, _)| k != key);
        for value in values {
            pairs.push((key.clone(), value.clone()));
        }
    }
    let encoded: String = url::form_urlencoded::Serializer::new(String::new())
        .extend_pairs(pairs.iter())
        .finish();
    url.set_query(Some(&encoded));
}

fn string_query(query: Option<&IndexMap<String, String>>) -> Option<Query> {
    query.map(|q| {
        q.iter()
            .map(|(k, v)| (k.clone(), vec![v.clone()]))
            .collect()
    })
}

/// A prepared media call, as the route hands it to the executor.
#[derive(Debug, Clone)]
pub struct MediaCall {
    pub method: String,
    pub url: String,
    pub headers: Headers,
    pub body: Option<(Vec<u8>, Option<String>)>,
    /// The client certificate of a submit to the model's host (never of polls or downloads).
    pub tls: Option<crate::types::ClientTls>,
    /// Header, chunk and whole-request limits (`RequestExecutor.withTimeout`); unset phases use the defaults.
    pub timeouts: crate::route::transport::Timeouts,
}

/// `makeTransport(...).submit`: POST the protocol body to the rendered endpoint with the merged HTTP options.
pub async fn submit<R>(
    client: &reqwest::Client,
    endpoint: &MediaEndpoint<R>,
    auth: &dyn Auth,
    http: Option<&HttpOptions>,
    request: &R,
    body: &MediaBody,
) -> Result<MediaResponse, AIError> {
    let call = prepare(endpoint, auth, http, request, body).await?;
    execute(client, &call).await
}

/// URL, headers and auth for a submit (no I/O beyond the auth hook).
pub async fn prepare<R>(
    endpoint: &MediaEndpoint<R>,
    auth: &dyn Auth,
    http: Option<&HttpOptions>,
    request: &R,
    body: &MediaBody,
) -> Result<MediaCall, AIError> {
    let mut url = endpoint.render(request)?;
    with_query(&mut url, body.query());
    with_query(
        &mut url,
        string_query(http.and_then(|h| h.query.as_ref())).as_ref(),
    );
    let headers: Headers = http
        .and_then(|h| h.headers.as_ref())
        .map(crate::route::normalize_headers)
        .unwrap_or_default();
    let (text, headers, encoded) = match body {
        MediaBody::Json { value, .. } => {
            let text = encode(&Value::Object(value.clone()));
            (
                text.clone(),
                headers,
                Some((text.into_bytes(), Some("application/json".to_string()))),
            )
        }
        MediaBody::Binary {
            value,
            content_type,
            ..
        } => (
            format!("[{content_type}]"),
            headers,
            Some((value.clone(), Some(content_type.clone()))),
        ),
        MediaBody::Multipart(form) => {
            // The HTTP client sets the multipart boundary; a caller-supplied content-type would corrupt it.
            let mut headers = headers;
            headers.shift_remove("content-type");
            let boundary = boundary();
            (
                "[multipart/form-data]".to_string(),
                headers,
                Some((
                    form.encode(&boundary),
                    Some(format!("multipart/form-data; boundary={boundary}")),
                )),
            )
        }
    };
    let url = url.to_string();
    let mut headers = auth::apply(
        auth,
        AuthInput {
            method: "POST",
            url: &url,
            body: &text,
            headers,
        },
    )
    .await?;
    if let Some((_, Some(content_type))) = &encoded {
        headers.insert("content-type".into(), content_type.clone());
    }
    Ok(MediaCall {
        method: "POST".into(),
        url,
        headers,
        body: encoded.map(|(b, _)| (b, None)),
        tls: http.and_then(|h| h.tls.clone()),
        timeouts: crate::route::transport::Timeouts::from_http(http),
    })
}
