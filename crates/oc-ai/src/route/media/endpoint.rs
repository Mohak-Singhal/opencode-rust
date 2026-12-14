//! Media endpoints, route paths and deployment inputs.

use crate::error::AIError;
use crate::json::Object;
use crate::route::auth::Auth;
use crate::types::HttpOptions;
use indexmap::IndexMap;
use std::sync::Arc;

/// A route path: fixed, or computed from the request (the model id in Gemini's or Cloudflare's URL).
pub enum MediaPath<R> {
    Static(String),
    Dynamic(Arc<dyn Fn(&R) -> String + Send + Sync>),
}

impl<R> Clone for MediaPath<R> {
    fn clone(&self) -> Self {
        match self {
            Self::Static(s) => Self::Static(s.clone()),
            Self::Dynamic(f) => Self::Dynamic(f.clone()),
        }
    }
}

/// `Endpoint.Definition` for a media request type.
pub struct MediaEndpoint<R> {
    pub base_url: Option<String>,
    pub path: MediaPath<R>,
    pub query: IndexMap<String, String>,
}

impl<R> Clone for MediaEndpoint<R> {
    fn clone(&self) -> Self {
        Self {
            base_url: self.base_url.clone(),
            path: self.path.clone(),
            query: self.query.clone(),
        }
    }
}

impl<R> MediaEndpoint<R> {
    pub fn new(base_url: Option<&str>, path: &str) -> Self {
        Self {
            base_url: base_url.map(String::from),
            path: MediaPath::Static(path.into()),
            query: IndexMap::new(),
        }
    }
    pub fn dynamic(
        base_url: Option<&str>,
        path: impl Fn(&R) -> String + Send + Sync + 'static,
    ) -> Self {
        Self {
            base_url: base_url.map(String::from),
            path: MediaPath::Dynamic(Arc::new(path)),
            query: IndexMap::new(),
        }
    }
    /// `Endpoint.render`.
    pub fn render(&self, request: &R) -> Result<url::Url, AIError> {
        let base = self.base_url.as_deref().unwrap_or("").trim_end_matches('/');
        let path = match &self.path {
            MediaPath::Static(p) => p.clone(),
            MediaPath::Dynamic(f) => f(request),
        };
        let mut url = url::Url::parse(&format!("{base}{path}"))
            .map_err(|_| AIError::invalid_request(format!("Invalid URL: {base}{path}")))?;
        crate::route::set_query(&mut url, &self.query);
        Ok(url)
    }
}

/// Deployment inputs every media model factory accepts (`MediaRoute.ModelInput` minus the id).
#[derive(Clone)]
pub struct Deployment {
    pub auth: Arc<dyn Auth>,
    pub base_url: Option<String>,
    pub headers: Option<IndexMap<String, String>>,
    pub http: Option<HttpOptions>,
}

impl std::fmt::Debug for Deployment {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Deployment")
            .field("base_url", &self.base_url)
            .field("headers", &self.headers)
            .finish()
    }
}

impl Deployment {
    /// `MediaRoute.deployment(input, auth)`: `http` carries only the settings' `body` overlay.
    pub fn new(
        auth: Arc<dyn Auth>,
        base_url: Option<String>,
        headers: Option<IndexMap<String, String>>,
        body: Option<Object>,
    ) -> Self {
        Self {
            auth,
            base_url,
            headers,
            http: body.map(|b| HttpOptions {
                body: Some(b),
                ..Default::default()
            }),
        }
    }
}
