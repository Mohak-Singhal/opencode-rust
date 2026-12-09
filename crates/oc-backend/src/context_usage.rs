//! `experimental.session.contextUsage` / `experimental.session.contextRaw`
//! (`core/src/session/context-usage.ts` via `oc_core::context_usage`).
//!
//! These are inherent `Engine` methods: Rust allows only one `impl oc_server::Backend
//! for Engine`, which lives in `backend.rs` (owned by another leaf), so the trait
//! methods there delegate to these. The inventory check recognizes the overrides by
//! name here.

use oc_server::ApiError;
use oc_server::RequestContext;
use oc_server::generated::{
    ExperimentalSessionContextRawRequest, ExperimentalSessionContextUsageRequest,
    SessionContextUsageInfo, SessionContextUsageRawInfo,
};

use crate::engine::Engine;
use crate::util::conv;

fn map_err(e: oc_core::context_usage::Error) -> ApiError {
    match e {
        oc_core::context_usage::Error::NotFound(id) => ApiError::session_not_found(id),
        oc_core::context_usage::Error::MessageDecode(id) => {
            ApiError::unknown(format!("failed to decode session message {id}"))
        }
        oc_core::context_usage::Error::Other(e) => ApiError::defect(e.to_string()),
    }
}

/// `topItems` query: `NumberFromString` + int in 1..=50 (protocol query schema).
fn parse_top_items(raw: &Option<String>) -> Result<Option<i64>, ApiError> {
    let Some(raw) = raw else {
        return Ok(None);
    };
    let value: f64 = raw
        .parse()
        .map_err(|_| ApiError::invalid_request(format!("Invalid topItems: {raw}")))?;
    if !value.is_finite() || value.fract() != 0.0 || !(1.0..=50.0).contains(&value) {
        return Err(ApiError::invalid_request(format!(
            "topItems must be an integer between 1 and 50: {raw}"
        )));
    }
    Ok(Some(value as i64))
}

struct Prepared {
    live: Option<oc_core::context_usage::LivePrompt>,
    catalog: oc_ai::catalog::Catalog,
    buffer: Option<oc_config::schema::CompactionBuffer>,
}

impl Engine {
    /// The pieces upstream resolves from mounted services: the live prompt selection
    /// (only when the runner is mounted at this session's location), the model catalog
    /// lookup, and the configured compaction buffer.
    async fn context_usage_prepare(
        &self,
        ctx: &RequestContext,
        session_id: &str,
    ) -> Result<Prepared, ApiError> {
        let session = self.session(session_id)?;
        let loc = self.locations.get(&session.location.directory).await?;
        let catalog = self.catalog(&loc).await?;
        let buffer = oc_core::compaction::Settings::from_entries(&loc.location.entries).buffer;
        // `mounted` mirrors upstream's `loc.directory === directory` over canonical
        // AbsolutePaths: the request location may arrive via a symlinked spelling
        // (e.g. /var → /private/var on macOS) while the session's directory is the
        // fs-canonical form stored at creation, so compare canonicalized forms.
        let canonical = |directory: &str| {
            let normalized = oc_core::location::canonical_directory(directory);
            oc_util::fs::canonicalize(std::path::Path::new(&normalized))
                .map(|p| p.display().to_string())
                .unwrap_or(normalized)
        };
        let mounted = canonical(&ctx.location.directory) == canonical(&session.location.directory)
            && ctx.location.workspace_id == session.location.workspace_id;
        let live = match &self.runner {
            Some(runner) if mounted => {
                let attempt = async {
                    let sel = runner.select(session_id).await?;
                    // `prepareContext` parity: assembly reads the instruction state the
                    // drain prepares before load; without it `load` fails and the usage
                    // estimate silently disagrees with a live selection.
                    oc_core::instruction_state::prepare(&self.app.bus, &sel.sources, session_id)?;
                    let loaded = runner.load(sel).await?;
                    Ok::<_, anyhow::Error>(loaded)
                }
                .await;
                match attempt {
                    Ok(loaded) => {
                        let tools = runner
                            .estimate_tools(&loaded)
                            .into_iter()
                            .filter_map(|entry| match entry {
                                oc_ai::types::ToolEntry::Tool(def) => {
                                    Some(oc_core::context_usage::LiveTool {
                                        name: def.name,
                                        description: def.description,
                                        input_schema: serde_json::Value::Object(def.input_schema),
                                    })
                                }
                                oc_ai::types::ToolEntry::Namespace(_) => None,
                            })
                            .collect();
                        Some(oc_core::context_usage::LivePrompt {
                            agent_id: loaded.sel.agent.id.clone(),
                            agent_system: loaded.sel.agent.system.clone(),
                            rendered: loaded.rendered.clone(),
                            tools,
                        })
                    }
                    Err(e) => {
                        tracing::debug!(session_id, error = %e, "context usage: live selection failed; estimating");
                        None
                    }
                }
            }
            _ => None,
        };
        Ok(Prepared {
            live,
            catalog,
            buffer,
        })
    }

    fn context_usage_paths(&self) -> oc_core::context_usage_classify::GlobalPaths {
        oc_core::context_usage_classify::GlobalPaths {
            home: self.app.global.home.display().to_string(),
            config: self.app.global.config.display().to_string(),
        }
    }

    /// `GET /api/experimental/session/{sessionID}/context/usage`
    /// (`experimental.session.contextUsage`).
    pub async fn experimental_session_context_usage_inherent(
        &self,
        ctx: &RequestContext,
        req: ExperimentalSessionContextUsageRequest,
    ) -> Result<SessionContextUsageInfo, ApiError> {
        let top_items = parse_top_items(&req.top_items)?;
        let prepared = self.context_usage_prepare(ctx, &req.session_id).await?;
        let catalog = prepared.catalog.clone();
        let lookup = move |m: &oc_schema::types::ModelRef| {
            catalog
                .model(&m.provider_id, &m.id)
                .map(|info| oc_core::context_usage::ModelLite {
                    name: info.name.clone(),
                    limit_context: info.limit.context,
                    limit_input: info.limit.input,
                })
        };
        let db = self.app.db.clone();
        let paths = self.context_usage_paths();
        let session_id = req.session_id.clone();
        let buffer = prepared.buffer.clone();
        let info = tokio::task::spawn_blocking(move || {
            oc_core::context_usage::get(
                &db,
                &paths,
                oc_core::context_usage::Input {
                    session_id,
                    top_items,
                    include_text: req.include_text.unwrap_or(false),
                },
                prepared.live.clone(),
                Some(&lookup),
                buffer.as_ref(),
            )
        })
        .await
        .map_err(|e| ApiError::defect(e.to_string()))?
        .map_err(map_err)?;
        conv(info)
    }

    /// `GET /api/experimental/session/{sessionID}/context/raw`
    /// (`experimental.session.contextRaw`).
    pub async fn experimental_session_context_raw_inherent(
        &self,
        ctx: &RequestContext,
        req: ExperimentalSessionContextRawRequest,
    ) -> Result<SessionContextUsageRawInfo, ApiError> {
        let prepared = self.context_usage_prepare(ctx, &req.session_id).await?;
        let catalog = prepared.catalog.clone();
        let lookup = move |m: &oc_schema::types::ModelRef| {
            catalog
                .model(&m.provider_id, &m.id)
                .map(|info| oc_core::context_usage::ModelLite {
                    name: info.name.clone(),
                    limit_context: info.limit.context,
                    limit_input: info.limit.input,
                })
        };
        let db = self.app.db.clone();
        let paths = self.context_usage_paths();
        let session_id = req.session_id.clone();
        let info = tokio::task::spawn_blocking(move || {
            oc_core::context_usage::raw(
                &db,
                &paths,
                oc_core::context_usage::RawInput {
                    session_id,
                    include_prompt: req.include_prompt.unwrap_or(false),
                },
                prepared.live.clone(),
                Some(&lookup),
            )
        })
        .await
        .map_err(|e| ApiError::defect(e.to_string()))?
        .map_err(map_err)?;
        conv(info)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use oc_server::generated::SessionContextUsageBucketID;

    fn paths() -> oc_core::context_usage_classify::GlobalPaths {
        oc_core::context_usage_classify::GlobalPaths {
            home: "/home/dev".into(),
            config: "/home/dev/.config/opencode".into(),
        }
    }

    /// The core computation behind both endpoints on a seeded estimated-path session,
    /// and its conversion to the generated API types.
    #[test]
    fn context_usage_backend_core_shape_and_generated_conversion() {
        let db = oc_storage::Database::memory().unwrap();
        db.with(|c| {
            c.execute_batch(
                "INSERT INTO project (id, worktree, time_created, time_updated, sandboxes) \
                 VALUES ('global', '/project', 0, 0, '[]');
                 INSERT INTO session_v2 (id, project_id, slug, directory, version, model, time_created, time_updated) \
                 VALUES ('ses_backend', 'global', 'ses_backend', '/project', 'test', \
                 '{\"id\":\"claude-sonnet-4\",\"providerID\":\"anthropic\"}', 0, 0);
                 INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data) \
                 VALUES ('msg_u1', 'ses_backend', 'user', 1, 0, 0, \
                 '{\"text\":\"hello there\",\"time\":{\"created\":0}}');
                 INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data) \
                 VALUES ('msg_a1', 'ses_backend', 'assistant', 2, 0, 0, \
                 '{\"agent\":\"build\",\"model\":{\"id\":\"claude-sonnet-4\",\"providerID\":\"anthropic\"},\
                 \"finish\":\"stop\",\"tokens\":{\"input\":100,\"output\":10,\"reasoning\":0,\
                 \"cache\":{\"read\":50,\"write\":0}},\"content\":[{\"type\":\"text\",\"text\":\"done\"}],\
                 \"time\":{\"created\":0,\"completed\":1}}');",
            )?;
            Ok(())
        })
        .unwrap();
        let info = oc_core::context_usage::get(
            &db,
            &paths(),
            oc_core::context_usage::Input {
                session_id: "ses_backend".into(),
                top_items: None,
                include_text: false,
            },
            None,
            None,
            None,
        )
        .unwrap();
        let generated: SessionContextUsageInfo = conv(info).unwrap();
        assert_eq!(generated.session_id, "ses_backend");
        assert_eq!(generated.through_seq, 2);
        assert_eq!(generated.window.measured, 150);
        assert!(
            generated
                .buckets
                .iter()
                .any(|b| b.id == SessionContextUsageBucketID::Chat)
        );

        let raw = oc_core::context_usage::raw(
            &db,
            &paths(),
            oc_core::context_usage::RawInput {
                session_id: "ses_backend".into(),
                include_prompt: false,
            },
            None,
            None,
        )
        .unwrap();
        let generated_raw: SessionContextUsageRawInfo = conv(raw).unwrap();
        assert_eq!(generated_raw.measured_prompt, 150);
        assert!(generated_raw.parts.iter().any(|p| p.title == "done"));
    }

    #[test]
    fn context_usage_top_items_validation() {
        assert_eq!(parse_top_items(&None).unwrap(), None);
        assert_eq!(parse_top_items(&Some("12".into())).unwrap(), Some(12));
        assert_eq!(parse_top_items(&Some("1".into())).unwrap(), Some(1));
        assert_eq!(parse_top_items(&Some("50".into())).unwrap(), Some(50));
        for bad in ["0", "51", "-1", "1.5", "abc", ""] {
            assert!(parse_top_items(&Some(bad.into())).is_err(), "{bad}");
        }
    }
}
