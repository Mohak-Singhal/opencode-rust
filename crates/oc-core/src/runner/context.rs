//! `context.select` / `context.load` and model requests: instruction sources, tool definitions, and request shaping.

use std::sync::Arc;

use oc_ai::LLMRequest;
use oc_ai::types::{
    ContentPart, GenerationOptions, HttpOptions, Message as LlmMessage, ToolChoice, ToolDefinition,
    ToolEntry,
};
use oc_schema::event::SessionEvent;
use oc_schema::types::{Effect, ModelRef, SessionError, SessionInfo};
use oc_tools::tool::DefinitionContext;
use rusqlite::OptionalExtension;

use super::{
    Engine, Loaded, Selected, agent_model, agent_not_found, flag_enabled_full_and_repl,
    full_codemode, history_for_runner, model_hidden_tools, request_cache, request_tool,
};
use crate::instructions;
use crate::instructions::Source;
use crate::location::Location;
use crate::permission::evaluate;
use crate::retry::MAX_STEPS_PROMPT;

impl Engine {
    /// `context.select`
    pub async fn select(&self, session_id: &str) -> anyhow::Result<Selected> {
        let session = self.app.sessions.get(session_id)?;
        let location = self.location(&session.location.directory).await?;
        self.app.plugins.await_activation(&location.key).await;
        let agents = self
            .app
            .plugins
            .agents(&location, &self.app.global.home)
            .await;
        *self.app.agents.write() = agents.clone();
        let agent_id = session.agent.clone();
        let agent = agents
            .select(agent_id.as_deref())
            .cloned()
            .ok_or_else(|| agent_not_found(agent_id.as_deref().unwrap_or("build")))?;
        let mut permissions = crate::permission::merge(&[
            &agent.permissions,
            session.permissions.as_deref().unwrap_or(&[]),
        ]);
        let structured_schema = session
            .metadata
            .as_ref()
            .and_then(|metadata| metadata.get(crate::codemode_agents::METADATA_KEY))
            .filter(|marker| {
                marker.get("childID").and_then(serde_json::Value::as_str) == Some(session_id)
            })
            .filter(|marker| {
                marker
                    .get("structured")
                    .and_then(serde_json::Value::as_bool)
                    == Some(true)
            })
            .and_then(|marker| marker.get("schema").cloned());
        if structured_schema.is_some()
            && oc_config::flag::enabled(&location.entries, "codemode_agents")
        {
            permissions.push(oc_schema::types::PermissionRule {
                action: crate::codemode_agents::OUTPUT_TOOL.into(),
                resource: "*".into(),
                effect: Effect::Allow,
            });
        }
        let mcp = self.mcp(&location).await;
        // `mcpTools.flush`: give servers still connecting up to 2 s from when they began, then list what is connected.
        mcp.flush().await;
        let listed_mcp_skills = mcp.skills().await;
        let (registered_mcp_skills, mcp_skill_entries) =
            crate::mcp_skills::register(&listed_mcp_skills);
        let skill_servers: std::collections::HashSet<String> = mcp_skill_entries
            .values()
            .map(|skill| skill.server.clone())
            .collect();
        let registry = self
            .artifact_registry(&location, self.base_registry(&location, &mcp).await)
            .await;
        let mut registry = self.post_registry(
            &location.key,
            self.app.plugins.tools(&location.key, registry).await,
        );
        if let Some(schema) = structured_schema
            && oc_config::flag::enabled(&location.entries, "codemode_agents")
        {
            let _ = registry.add(crate::codemode_agents::structured_output_tool(schema));
        }
        let snapshot = registry.snapshot(&permissions);
        let mut skills = self
            .app
            .plugins
            .skills(&location, &self.app.global, &self.app.version)
            .await;
        for skill in registered_mcp_skills {
            crate::skills::add(&mut skills, skill);
        }
        let policy = crate::policy::statements(&location.entries);
        skills.retain(|skill| crate::policy::skill_allowed(&policy, &skill.id));
        let mut sources = self.sources(&session, &location, &permissions, &skills)?;
        // Last: agent instructions change on agent switches, preserving the cacheable prefix above them.
        sources.push(instructions::agent_source(&agent));
        // MCP guidance comes first ("most to least shared").
        let mcp_instructions: Vec<_> = mcp
            .instructions()
            .into_iter()
            .filter(|i| !skill_servers.contains(&i.0))
            .collect();
        let summaries = instructions::mcp_summaries(mcp_instructions, &mcp.tools(), &permissions);
        sources.insert(0, instructions::mcp_source(summaries));
        let references = self
            .app
            .plugins
            .references(&location, &self.app.global)
            .await;
        sources.insert(1, crate::reference::source(&references));
        // CodeMode catalog is the most shared source.
        sources.insert(0, crate::codemode::instruction_source(&snapshot));
        sources.insert(
            1,
            crate::codemode_agents::instruction_source(
                oc_config::flag::enabled(&location.entries, "codemode_agents"),
                !crate::permission::PermissionPolicy::from_rules(&permissions)
                    .is_action_denied("subagent"),
            ),
        );
        Ok(Selected {
            session,
            location,
            agents,
            agent,
            permissions,
            snapshot,
            sources: Arc::new(sources),
            skills,
            mcp_skill_entries: Arc::new(parking_lot::RwLock::new(mcp_skill_entries)),
            mcp,
        })
    }

    pub(super) fn sources(
        &self,
        session: &SessionInfo,
        location: &Location,
        permissions: &[oc_schema::types::PermissionRule],
        all_skills: &[oc_config::sources::Skill],
    ) -> anyhow::Result<Vec<Source>> {
        let g = &self.app.global;
        let skills: Vec<instructions::SkillSummary> = all_skills
            .iter()
            .filter(|s| evaluate("skill", &s.id, permissions).effect != Effect::Deny)
            .filter(|s| s.autoinvoke != Some(false))
            .filter_map(|s| {
                Some(instructions::SkillSummary {
                    id: s.id.clone(),
                    name: s.name.clone(),
                    description: s.description.clone()?,
                })
            })
            .collect();
        let configured = crate::discovery::configured_sources(&location.entries);
        let remote = location.remote_instructions.lock().clone();
        // The OpenCode Console plugin's workspace instructions (a provider plugin, so its files come before the
        // instruction config plugin's), while the location holds the Console document unchanged.
        let console = crate::console_config::snapshot(&location.key);
        let console = if self
            .app
            .plugins
            .builtin_enabled(&location.key, crate::console_config::PLUGIN_ID)
            && console.allowed(&location.entries)
        {
            console.instruction_files()
        } else {
            vec![]
        };
        let discovery = if self
            .app
            .plugins
            .builtin_enabled(&location.key, "opencode.config.instruction")
        {
            crate::discovery::discover(&crate::discovery::DiscoveryInput {
                directory: std::path::Path::new(&session.location.directory),
                project_directory: &location.project.canonical,
                home: &g.home,
                global_config: &g.config,
                project: oc_config::discovery::Options::from_env().project != Some(false),
                global: true,
                claude: oc_config::discovery::instructions_claude(),
                instructions: &configured,
                remote: &remote,
            })
        } else {
            Some(vec![])
        };
        let discovery = discovery.map(|files| console.into_iter().chain(files).collect());
        let stored_cwd = if oc_config::flag::enabled(&location.entries, "machines") {
            self.app.db.session_cwd_get(&session.id)?
        } else {
            None
        };
        let cwd = stored_cwd.as_ref().map(|cwd| {
            let remote = cwd.environment.id != "local";
            instructions::CwdDescription {
                path: if remote {
                    format!("{}:{}", cwd.environment.id, cwd.absolute)
                } else {
                    cwd.absolute.clone()
                },
                machine: remote.then(|| cwd.environment.id.clone()),
            }
        });
        let had_cwd_instructions = self.app.db.with(|c| {
            let raw: Option<String> = c
                .query_row(
                    "SELECT current_values FROM instruction_state WHERE session_id = ?",
                    [&session.id],
                    |r| r.get(0),
                )
                .optional()?;
            Ok::<_, rusqlite::Error>(
                raw.and_then(|raw| serde_json::from_str::<serde_json::Value>(&raw).ok())
                    .and_then(|v| {
                        v.as_object()
                            .map(|o| o.contains_key("core/cwd-instructions"))
                    })
                    .unwrap_or(false),
            )
        })?;
        let machine_names = oc_config::flag::enabled(&location.entries, "machines").then(|| {
            self.app
                .machines
                .list()
                .into_iter()
                .map(|m| m.id)
                .collect::<Vec<_>>()
        });
        let mut list = vec![
            instructions::skill_source(skills),
            instructions::machine_source_for(machine_names),
            instructions::discovery_source(discovery),
            instructions::date_source(),
            instructions::environment_source_with_cwd(
                &session.location.directory,
                &location.project.canonical.display().to_string(),
                matches!(location.project.vcs, Some(crate::project::Vcs::Git { .. })),
                &g.tmp.display().to_string(),
                cwd.as_ref(),
            ),
            instructions::env_secrets_source({
                let mut effective: std::collections::BTreeMap<String, String> =
                    std::collections::BTreeMap::new();
                if oc_config::flag::enabled(&location.entries, "env_secrets")
                    && let Ok(rows) =
                        crate::env_secret::list(&self.app.db, None, Some(&location.project.id))
                {
                    for row in rows.iter().filter(|r| r.scope == "global") {
                        effective.insert(row.name.clone(), row.scope.clone());
                    }
                    for row in rows.iter().filter(|r| r.scope == "project") {
                        effective.insert(row.name.clone(), row.scope.clone());
                    }
                }
                effective.into_iter().collect()
            }),
            instructions::cwd_instructions_source(
                cwd.as_ref(),
                std::path::Path::new(&session.location.directory),
                &location.project.canonical,
                oc_config::discovery::Options::from_env().project != Some(false),
                oc_config::discovery::instructions_claude(),
                had_cwd_instructions,
            ),
        ];
        let entries: Vec<(String, Option<String>)> = self.app.db.with(|c| {
            let mut s = c.prepare(
                "SELECT key, value FROM instruction_entry WHERE session_id = ? ORDER BY key",
            )?;

            s.query_map([&session.id], |r| Ok((r.get(0)?, r.get(1)?)))?
                .collect()
        })?;
        for (key, value) in entries {
            list.push(instructions::entry_source(
                &key,
                value.and_then(|v| serde_json::from_str(&v).ok()),
            ));
        }
        Ok(list)
    }

    /// `context.load`
    pub async fn load(&self, sel: Selected) -> anyhow::Result<Loaded> {
        self.load_for(sel, crate::plugin_request::Kind::Primary)
            .await
    }

    /// `context.load` with the model resolved for a request of `kind` (`resolveModel(session, {kind, agent})`).
    pub async fn load_for(
        &self,
        sel: Selected,
        kind: crate::plugin_request::Kind,
    ) -> anyhow::Result<Loaded> {
        let catalog = self
            .models
            .catalog_at(&sel.location.entries, Some(&sel.location.key))
            .await?;
        let config_model = oc_config::fold::model(&sel.location.entries).map(|m| ModelRef {
            id: m.model.clone(),
            provider_id: m.provider_id.clone(),
            variant: m.variant.clone(),
        });
        // A session without a model of its own stays on the model its last step ran on, before the server default
        // (upstream `store.lastModel` in `runner/model.ts`).
        let ran = self
            .app
            .db
            .with(|c| crate::session::Sessions::last_model(c, &sel.session.id))?;
        let session_model = sel
            .session
            .model
            .clone()
            .or_else(|| agent_model(&catalog, &sel.agent))
            .or(ran);
        let resolved = self
            .models
            .resolve_for_session(
                Some(&sel.location.key),
                &catalog,
                &sel.session.id,
                session_model.as_ref(),
                config_model.as_ref(),
                kind,
                &sel.agent.id,
            )
            .await
            .map_err(|e| {
                crate::errors::StepFailed(SessionError::new("provider.no-route", e.to_string()))
            })?;
        let mut messages =
            history_for_runner(&self.app.bus, &sel.session.id, &resolved.model_ref())?;
        // Empty-REPL notice (upstream runner/llm.ts:260-270): when history says a
        // REPL should exist but the persisted snapshot is gone/mismatched, tell
        // the model once (synthetic repl-reset) and reload the context.
        let repl_armed = flag_enabled_full_and_repl(&sel.location.entries);
        if repl_armed
            && crate::codemode::codemode_repl::needs_empty_notice(&messages)
            && self.repl.is_empty(
                &sel.session.id,
                &crate::codemode::codemode_repl::mode_key(oc_config::flag::enabled(
                    &sel.location.entries,
                    "codemode_agents",
                )),
            )
        {
            let mut meta = oc_schema::types::Metadata::new();
            meta.insert(
                "notice".into(),
                serde_json::Value::String(crate::codemode::codemode_repl::NOTICE_KIND.into()),
            );
            self.app.bus.commit_one(SessionEvent::Synthetic {
                session_id: sel.session.id.clone(),
                text: crate::codemode::codemode_repl::EMPTY_NOTICE.into(),
                description: Some("Code Mode REPL reset".into()),
                metadata: Some(meta),
            })?;
            messages = history_for_runner(&self.app.bus, &sel.session.id, &resolved.model_ref())?;
        }
        let rendered =
            crate::instruction_state::initial_keyed(&self.app.bus, &sel.session.id, &sel.sources)?;
        let initial = crate::instructions::join(&rendered);
        let websearch_disabled = self.websearch_disabled(&sel).await;
        let mut sel = sel;
        // `modelTools` (`tool/model-policy.ts`, 2.4.1): the tools the session's model doesn't get leave the request's
        // snapshot, so they are neither offered, counted nor run.
        let hidden = model_hidden_tools(&resolved.model, websearch_disabled);
        sel.snapshot
            .direct
            .retain(|(name, _)| !hidden.contains(&name.as_str()));
        sel.snapshot
            .codemode
            .retain(|(name, _)| !hidden.contains(&name.as_str()));
        Ok(Loaded {
            sel,
            resolved,
            messages,
            initial,
            rendered,
            websearch_disabled,
        })
    }

    /// `opencode.tool.websearch`'s hook: `websearch.default()` fails with `WebSearch.Disabled`, or there are no
    /// providers (policy can remove every one, and the model shouldn't be offered a tool that can't search).
    pub(super) async fn websearch_disabled(&self, sel: &Selected) -> bool {
        let Some(websearch) = self.app.plugins.websearch_for(&sel.location.key) else {
            return false;
        };
        if let Some(selection) = crate::plugins::config_websearch_selection(&sel.location.entries) {
            websearch.set_config_selection(Some(selection));
        }
        matches!(
            websearch.default_provider().await,
            Err(oc_tools::websearch::WebSearchError::Disabled)
        ) || websearch.providers().await.is_empty()
    }

    pub(super) async fn prepare_context(&self, session_id: &str) -> anyhow::Result<Selected> {
        let sel = self.select(session_id).await?;
        crate::instruction_state::prepare(&self.app.bus, &sel.sources, session_id)?;
        Ok(sel)
    }

    pub(super) fn definition_context(&self, loaded: &Loaded) -> DefinitionContext {
        let subagents: Vec<oc_tools::tool::SubagentSummary> = loaded
            .sel
            .agents
            .items
            .values()
            .filter(|a| a.mode != crate::agent::Mode::Primary && !a.hidden)
            .filter(|a| {
                evaluate("subagent", &a.id, &loaded.sel.agent.permissions).effect != Effect::Deny
            })
            .map(|a| oc_tools::tool::SubagentSummary {
                id: a.id.clone(),
                description: a.description.clone(),
            })
            .collect();
        DefinitionContext {
            model_id: Some(loaded.resolved.model.id.clone()),
            api_model_id: Some(loaded.resolved.model.model_id.clone()),
            // The shell tool always describes the compatible shell (core/src/tool/plugin/shell.ts context
            // hook: `description(ShellSelect.name(compatibleShell))`), not only a configured one.
            shell: Some(oc_tools::shell::select::resolve(
                oc_tools::shell::select::Priority::Compat,
                oc_config::fold::shell(&loaded.sel.location.entries),
                Some(&self.app.global.bin),
            )),
            subagents: Some(subagents),
            websearch_disabled: loaded.websearch_disabled,
        }
    }

    /// The tool definitions `estimatePrompt` counts: the snapshot's (`context.tools.definitions`, which the model's
    /// tool policy already narrowed: the `patch` / `edit` + `write` choice and an unavailable web search), as
    /// registered, before the session hooks that describe them for a request (the shell's name, the subagent list),
    /// then `execute`.
    pub fn estimate_tools(&self, loaded: &Loaded) -> Vec<ToolEntry> {
        let snapshot = &loaded.sel.snapshot;
        // Snapshot-basis definitions (upstream `sel.tools.definitions`): built at
        // select time with the shell resolved, but without the per-request subagent
        // list or model id the wire request adds.
        let mut ctx = self.definition_context(loaded);
        ctx.subagents = None;
        ctx.model_id = None;
        ctx.api_model_id = None;
        snapshot
            .definitions(
                &ctx,
                crate::codemode::execute_definition_for(
                    snapshot,
                    full_codemode(&loaded.sel.location.entries),
                    flag_enabled_full_and_repl(&loaded.sel.location.entries),
                ),
            )
            .into_iter()
            .map(|d| {
                ToolEntry::Tool(Box::new(ToolDefinition::new(
                    d.name,
                    d.description,
                    d.input_schema,
                )))
            })
            .collect()
    }

    /// Build the primary request (`baseTranscript` + `request.primary`).
    pub fn request(&self, loaded: &Loaded, step_limit: bool) -> (LLMRequest, Vec<String>) {
        let ctx = self.definition_context(loaded);
        let defs = loaded.sel.snapshot.definitions(
            &ctx,
            crate::codemode::execute_definition_for(
                &loaded.sel.snapshot,
                full_codemode(&loaded.sel.location.entries),
                flag_enabled_full_and_repl(&loaded.sel.location.entries),
            ),
        );
        let names: Vec<String> = defs.iter().map(|d| d.name.clone()).collect();
        let name_refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let model = &loaded.resolved;
        let model_ref = model.model_ref();
        let system = crate::prompt::system_parts(
            loaded.sel.agent.system.as_deref(),
            &name_refs,
            &crate::prompt::ModelIdentity::of(&model.model),
            &loaded.initial,
        );
        let key = model
            .language_model
            .route
            .provider_metadata_key
            .clone()
            .unwrap_or_else(|| model.language_model.provider.clone());
        let mut messages =
            crate::lower::to_request_messages(&loaded.messages, &model_ref, Some(&key));
        if step_limit {
            messages.push(LlmMessage::assistant(vec![ContentPart::text(
                MAX_STEPS_PROMPT,
            )]));
        }
        let mut req = LLMRequest::new(model.language_model.clone());
        // A route that already refused an unsigned thinking block requires signatures from now on.
        self.signatures.apply(&mut req);
        req.system = crate::prompt::system_request(system, &loaded.initial, &loaded.rendered);
        req.messages = messages;
        let freeform = model.capabilities().freeform.clone().unwrap_or_default();
        req.tools = defs
            .into_iter()
            .map(|d| ToolEntry::Tool(Box::new(request_tool(d, &freeform))))
            .collect();
        if step_limit {
            req.tool_choice = Some(ToolChoice::parse("none"));
        }
        let estimate = crate::compaction::estimate_prompt(loaded, &self.estimate_tools(loaded));
        let max = crate::prompt::output_limit(
            model.output_limit().max(0) as u64,
            model.context_limit().max(0) as u64,
            Some(estimate),
            crate::prompt::WINDOW_HEADROOM,
        );
        req.generation = Some(GenerationOptions {
            max_tokens: Some(max as f64),
            ..Default::default()
        });
        self.session_http(&loaded.sel.session, &mut req);
        req.cache = request_cache(model);
        (req, names)
    }

    /// The per-session request headers and prompt cache key every model request of a session carries
    /// (`SessionModelRequest.prepare`: primary, compaction, title and generate requests alike).
    pub(crate) fn session_http(&self, s: &SessionInfo, req: &mut LLMRequest) {
        let affinity = s
            .parent_id
            .clone()
            .or_else(|| s.fork.as_ref().map(|f| f.session_id.clone()))
            .unwrap_or_else(|| s.id.clone());
        let mut headers = indexmap::IndexMap::new();
        headers.insert("x-opencode-session-id".into(), s.id.clone());
        if let Some(p) = &s.parent_id {
            headers.insert("x-opencode-parent-session-id".into(), p.clone());
        }
        headers.insert("x-session-affinity".into(), affinity.clone());
        headers.insert("X-Session-Id".into(), affinity.clone());
        if let Some(p) = &s.parent_id {
            headers.insert("x-parent-session-id".into(), p.clone());
        }
        // `App.useragent`: opencode/<channel>/<version>/<app name> (core/src/app.ts).
        headers.insert(
            "User-Agent".into(),
            format!(
                "opencode/{}/{}/{}",
                oc_util::version::CHANNEL,
                self.app.version,
                oc_util::version::ARTIFACT
            ),
        );
        headers.insert("x-opencode-project".into(), s.project_id.clone());
        headers.insert("x-opencode-session".into(), affinity.clone());
        headers.insert(
            "x-opencode-client".into(),
            oc_util::version::ARTIFACT.into(),
        );
        req.http = Some(HttpOptions {
            headers: Some(headers),
            ..Default::default()
        });
        static SESSION_AFFINITY: std::sync::LazyLock<regex::Regex> =
            std::sync::LazyLock::new(|| {
                regex::Regex::new(r"^ses_[0-9a-f]{64}$").expect("session affinity regex")
            });
        req.prompt_cache_key = Some(if SESSION_AFFINITY.is_match(&affinity) {
            affinity[4..].to_string()
        } else {
            affinity
        });
    }

    /// Runs the `session.context` (and `session.model.request`) plugin hooks on a primary request.
    pub async fn shape_primary(
        &self,
        loaded: &Loaded,
        req: &mut LLMRequest,
    ) -> anyhow::Result<crate::plugin_request::Shaped> {
        let s = &loaded.sel.session;
        crate::plugin_request::shape(
            &self.app.plugins,
            &loaded.sel.location.key,
            crate::plugin_request::Kind::Primary,
            &s.id,
            &loaded.sel.agent.id,
            &loaded.resolved.model_ref(),
            req,
            None,
            loaded.sel.agent.system.as_deref(),
        )
        .await
        .map_err(|e| anyhow::anyhow!("{e}"))
    }
}
