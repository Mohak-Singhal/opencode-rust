//! Asset references and token accounting shared by media protocols.

use super::protocol::invalid_request;
use crate::error::AIError;

/// `ProviderShared.mediaReference`: the one string a provider can address an asset by.
#[derive(Debug, Clone, PartialEq)]
pub enum MediaReference {
    DataUrl(String),
    Url(String),
    Ref(String),
}

impl MediaReference {
    pub fn value(&self) -> &str {
        match self {
            Self::DataUrl(v) | Self::Url(v) | Self::Ref(v) => v,
        }
    }
}

/// `ProviderShared.mediaReference(asset, provider, label)`.
pub fn media_reference(
    asset: &crate::media::MediaAsset,
    provider: Option<&str>,
    label: &str,
) -> Result<MediaReference, AIError> {
    use crate::media::MediaSource;
    if let Some(inline) = asset.inline() {
        return Ok(MediaReference::DataUrl(inline.data_url));
    }
    if let Some(url) = asset.url_value() {
        return Ok(MediaReference::Url(url.to_string()));
    }
    if let (
        Some(provider),
        MediaSource::Ref {
            provider: owner,
            id,
            ..
        },
    ) = (provider, &asset.source)
        && owner == provider
    {
        return Ok(MediaReference::Ref(id.clone()));
    }
    let accepted = provider
        .map(|p| format!(", and {p} references"))
        .unwrap_or_default();
    let got = match &asset.source {
        MediaSource::Ref { provider, id, .. } => format!("; got {provider}:{id}"),
        _ => String::new(),
    };
    Err(invalid_request(format!(
        "{label} accepts inline bytes, data URLs, http(s) URLs{accepted}{got}"
    )))
}

/// `ProviderShared.inlineRequired`.
pub fn inline_required(route: &str, asset: &crate::media::MediaAsset) -> AIError {
    invalid_request(format!(
        "{route} requires inline media (bytes or base64); {} sources must be materialized first",
        asset.source_type()
    ))
}

/// `ProviderShared.requireInlineMedia`.
pub fn require_inline(
    route: &str,
    asset: &crate::media::MediaAsset,
) -> Result<crate::media::Inline, AIError> {
    asset.inline().ok_or_else(|| inline_required(route, asset))
}

/// `ProviderShared.totalTokens`.
pub fn total_tokens(input: Option<f64>, output: Option<f64>, total: Option<f64>) -> Option<f64> {
    if total.is_some() {
        return total;
    }
    if input.is_none() && output.is_none() {
        return None;
    }
    Some(input.unwrap_or(0.0) + output.unwrap_or(0.0))
}
