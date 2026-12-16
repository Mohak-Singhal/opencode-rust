//! `ThinkingSignature` (`packages/core/src/session/thinking-signature.ts`): a route that rejected a thinking
//! block sent back with an empty signature keeps failing until the request stops sending one. One refusal teaches
//! the route, so every Session on it drops unsigned thinking from then on.

use parking_lot::Mutex;
use std::collections::HashSet;

use oc_ai::types::{Compatibility, LLMRequest, Role};

/// Per route, not per Session or Location: every Session on the route shares what one of them learned.
fn route_key(request: &LLMRequest) -> String {
    format!(
        "{}/{}/{}",
        request.model.provider,
        request.model.id,
        request.base_url()
    )
}

#[derive(Default)]
pub struct ThinkingSignature {
    rejected: Mutex<HashSet<String>>,
}

impl ThinkingSignature {
    pub fn new() -> Self {
        Self::default()
    }

    /// `apply`: requires thinking signatures on a route that rejected an empty one, unless the model's
    /// compatibility already decides.
    pub fn apply(&self, request: &mut LLMRequest) {
        if request
            .model
            .compatibility
            .as_ref()
            .and_then(|c| c.require_signature)
            .is_some()
        {
            return;
        }
        if !self.rejected.lock().contains(&route_key(request)) {
            return;
        }
        request.model.compatibility = Some(match &request.model.compatibility {
            Some(existing) => existing.merged(&Compatibility {
                require_signature: Some(true),
                ..Default::default()
            }),
            None => Compatibility {
                require_signature: Some(true),
                ..Default::default()
            },
        });
    }

    /// `reject`: records that this route rejected a thinking block sent back with an empty signature.
    pub fn reject(&self, request: &LLMRequest) {
        self.rejected.lock().insert(route_key(request));
    }

    /// `sendsEmptySignature`: the request replays a non-empty thinking block whose signature is empty. A route
    /// that has not decided its compatibility yet, and an explicitly empty signature, are what a retry can fix.
    pub fn sends_empty_signature(request: &LLMRequest) -> bool {
        if request
            .model
            .compatibility
            .as_ref()
            .and_then(|c| c.require_signature)
            .is_some()
        {
            return false;
        }
        let key = request
            .model
            .route
            .provider_metadata_key
            .clone()
            .unwrap_or_else(|| request.model.provider.clone());
        request.messages.iter().any(|message| {
            message.role == Role::Assistant
                && message.content.iter().any(|part| match part {
                    oc_ai::types::ContentPart::Reasoning(r) => {
                        !r.text.trim().is_empty()
                            && r.provider_metadata
                                .as_ref()
                                .and_then(|m| m.get(&key))
                                .and_then(|v| v.as_object())
                                .and_then(|o| o.get("signature"))
                                .and_then(|s| s.as_str())
                                .is_some_and(|s| s.is_empty())
                    }
                    _ => false,
                })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oc_ai::route::{Endpoint, Framing, Route};
    use oc_ai::types::{ContentPart, Message, ReasoningPart};

    fn request(base: &str) -> LLMRequest {
        let route = Route::new(
            "anthropic-messages",
            oc_ai::protocols::anthropic_messages::protocol(),
            Endpoint::new(Some(base), "/messages"),
            Framing::Sse,
        );
        let model = oc_ai::route::LanguageModel {
            temperature: None,
            top_p: None,
            top_k: None,
            id: "claude-sonnet-4".into(),
            provider: "anthropic".into(),
            route: std::sync::Arc::new(route),
            defaults: None,
            compatibility: None,
        };
        LLMRequest::new(model)
    }

    fn signed(mut req: LLMRequest, signature: &str) -> LLMRequest {
        let part = ReasoningPart {
            text: "thinking".into(),
            encrypted: None,
            cache: None,
            metadata: None,
            provider_metadata: Some(
                serde_json::from_value(
                    serde_json::json!({ "anthropic": { "signature": signature } }),
                )
                .unwrap(),
            ),
        };
        req.messages = vec![Message {
            id: None,
            role: Role::Assistant,
            content: vec![ContentPart::Reasoning(part)],
            metadata: None,
            provider_metadata: None,
            native: None,
            tools: None,
        }];
        req
    }

    /// A route nobody refused is left alone, and a refusal only marks the route it happened on.
    #[test]
    fn only_a_refused_route_requires_signatures() {
        let signatures = ThinkingSignature::new();
        let mut clean = request("https://api.anthropic.com/v1");
        signatures.apply(&mut clean);
        assert_eq!(clean.model.compatibility, None);

        signatures.reject(&request("https://api.anthropic.com/v1"));
        let mut refused = request("https://api.anthropic.com/v1");
        signatures.apply(&mut refused);
        assert_eq!(
            refused
                .model
                .compatibility
                .as_ref()
                .and_then(|c| c.require_signature),
            Some(true)
        );
        // Another base URL is another route.
        let mut other = request("https://proxy.example/v1");
        signatures.apply(&mut other);
        assert_eq!(other.model.compatibility, None);
    }

    /// A model whose compatibility already decides keeps its decision, on a refused route too.
    #[test]
    fn a_decided_compatibility_is_not_overridden() {
        let signatures = ThinkingSignature::new();
        signatures.reject(&request("https://api.anthropic.com/v1"));
        let mut decided = request("https://api.anthropic.com/v1");
        decided.model.compatibility = Some(oc_ai::types::Compatibility {
            require_signature: Some(false),
            ..Default::default()
        });
        signatures.apply(&mut decided);
        assert_eq!(
            decided
                .model
                .compatibility
                .as_ref()
                .and_then(|c| c.require_signature),
            Some(false)
        );
    }

    /// Only a non-empty thinking block whose signature is empty is what a retry can fix.
    #[test]
    fn only_a_non_empty_unsigned_thinking_block_is_replayed() {
        assert!(ThinkingSignature::sends_empty_signature(&signed(
            request("https://api.anthropic.com/v1"),
            ""
        )));
        assert!(!ThinkingSignature::sends_empty_signature(&signed(
            request("https://api.anthropic.com/v1"),
            "sig"
        )));
        let mut unknown = signed(request("https://api.anthropic.com/v1"), "");
        unknown.messages[0].content = vec![ContentPart::text("no thinking")];
        assert!(!ThinkingSignature::sends_empty_signature(&unknown));
        // A route that already decided to require signatures does not replay an empty one.
        let mut decided = signed(request("https://api.anthropic.com/v1"), "");
        decided.model.compatibility = Some(oc_ai::types::Compatibility {
            require_signature: Some(true),
            ..Default::default()
        });
        assert!(!ThinkingSignature::sends_empty_signature(&decided));
    }
}
