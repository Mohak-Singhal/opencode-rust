//! Prompt admission: `session.prompt` (plugin hook, attachment and skill preparation), synthetic
//! input, compaction and interrupt.

use indexmap::IndexMap;
use oc_core::inbox::{self, Scope};
use oc_core::session::{PromptInput, SessionError};
use oc_schema::event::Delivery;
use oc_schema::types::{FileAttachment, SkillAttachment};
use oc_server::{ApiError, generated as api};
use serde_json::{Value, json};

use crate::engine::Engine;
use crate::util::{conv, defect, defect_chain, from_json, is_lifecycle_conflict};

use super::{delivery, session_error};

impl Engine {
    /// Prompt preparation (`SessionPrompt.prepare`): attachments and skills.
    async fn prepare_prompt(
        &self,
        loc: &crate::locations::Loc,
        files: Option<Vec<api::PromptInputFileAttachment>>,
        skills: Option<Vec<api::PromptInputSkillAttachment>>,
    ) -> Result<(Option<Vec<FileAttachment>>, Option<Vec<SkillAttachment>>), ApiError> {
        let files = match files {
            Some(files) => {
                let inputs: Vec<oc_core::attachment::Input> = files
                    .into_iter()
                    .map(|f| -> Result<_, ApiError> {
                        Ok(oc_core::attachment::Input {
                            uri: f.uri,
                            source: f.source.map(conv).transpose()?,
                            name: f.name,
                            description: f.description,
                            mention: f.mention.map(conv).transpose()?,
                        })
                    })
                    .collect::<Result<_, _>>()?;
                // `Image.normalize` with the location's `media.image` limits (`ConfigImagePlugin`).
                let settings = oc_config::fold::media_image(&loc.location.entries);
                let limits = oc_tools::tool::ImageLimits {
                    auto_resize: settings.auto_resize,
                    max_width: settings.max_width.min(u32::MAX as u64) as u32,
                    max_height: settings.max_height.min(u32::MAX as u64) as u32,
                    max_base64_bytes: settings.max_base64_bytes,
                };
                let db = self.app.db.clone();
                let out = tokio::task::spawn_blocking(move || {
                    let normalize = |label: &str, data: &str, mime: &str| {
                        oc_tools::image::normalize(label, data, mime, &limits)
                            .map(|n| (n.content, n.mime))
                            .map_err(|e| e.to_string())
                    };
                    let blobs = |hash: &str| {
                        db.with(|c| oc_storage::stored::read_blob(c, hash))
                            .ok()
                            .flatten()
                    };
                    inputs
                        .iter()
                        .map(|i| {
                            oc_core::attachment::materialize_with(i, Some(&normalize), Some(&blobs))
                        })
                        .collect::<Result<Vec<_>, _>>()
                })
                .await
                .map_err(defect)?
                .map_err(|e| ApiError::invalid_request(e.message).with_field("files"))?;
                Some(out)
            }
            None => None,
        };
        let skills = match skills.filter(|s| !s.is_empty()) {
            Some(requested) => {
                let registry = self.skills(loc).await;
                let mut prepared: IndexMap<String, String> = IndexMap::new();
                let mut out = Vec::new();
                for attachment in requested {
                    let mention = attachment.mention.map(conv).transpose()?;
                    if let Some(name) = prepared.get(&attachment.id) {
                        out.push(SkillAttachment {
                            id: attachment.id.clone(),
                            name: name.clone(),
                            text: None,
                            mention,
                        });
                        continue;
                    }
                    let Some(skill) = registry.iter().find(|s| s.id == attachment.id) else {
                        return Err(ApiError::invalid_request(format!(
                            "Skill not found: {}",
                            attachment.id
                        ))
                        .with_field("skills"));
                    };
                    prepared.insert(skill.id.clone(), skill.name.clone());
                    let (id, name, path, content, extra) = (
                        skill.id.clone(),
                        skill.name.clone(),
                        skill.path.clone(),
                        skill.content.clone(),
                        skill.files.clone(),
                    );
                    let text = tokio::task::spawn_blocking(move || {
                        oc_core::discovery::skill_block(&id, &name, &path, &content, &extra)
                    })
                    .await
                    .map_err(defect)?;
                    out.push(SkillAttachment {
                        id: skill.id.clone(),
                        name: skill.name.clone(),
                        text: Some(text),
                        mention,
                    });
                }
                Some(out)
            }
            None => None,
        };
        Ok((files, skills))
    }

    pub async fn prompt(
        &self,
        id: &str,
        body: api::SessionPromptBody,
    ) -> Result<api::SessionInboxUser, ApiError> {
        let (_, loc) = self.session_scope(id).await?;
        // `SessionPrompt.prepare`: `Plugin.awaitActivation`, then the `session.prompt` hook before
        // attachments are materialised.
        self.app.plugins.await_activation(&loc.key).await;
        // The OpenCode Console plugin's hook: a person's prompt starts the session's watch wake count over.
        oc_core::console_watches::prompted(&loc.key, id);
        let mut body = body;
        if self.app.plugins.has_hook(&loc.key, "session.prompt", None) {
            let message_id = body.id.clone().unwrap_or_else(oc_schema::id::message);
            let mut prompt = json!({ "text": body.text });
            if let Some(f) = &body.files {
                prompt["files"] = serde_json::to_value(f).unwrap_or_default();
            }
            if let Some(a) = &body.agents {
                prompt["agents"] = serde_json::to_value(a).unwrap_or_default();
            }
            if let Some(sk) = &body.skills {
                prompt["skills"] = serde_json::to_value(sk).unwrap_or_default();
            }
            let mut event = json!({ "sessionID": id, "messageID": message_id, "prompt": prompt });
            if let Some(m) = &body.metadata {
                event["metadata"] = serde_json::to_value(m).unwrap_or_default();
            }
            event["delivery"] = body
                .delivery
                .as_ref()
                .map(|d| serde_json::to_value(d).unwrap_or_default())
                .unwrap_or(json!("steer"));
            let out = self
                .app
                .plugins
                .trigger(&loc.key, "session.prompt", event)
                .await
                .map_err(|e| defect(e.to_string()))?;
            let prompt = out.get("prompt").cloned().unwrap_or_default();
            body.id = Some(message_id);
            body.text = prompt
                .get("text")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            body.files = prompt
                .get("files")
                .cloned()
                .filter(|v| !v.is_null())
                .and_then(|v| serde_json::from_value(v).ok());
            body.agents = prompt
                .get("agents")
                .cloned()
                .filter(|v| !v.is_null())
                .and_then(|v| serde_json::from_value(v).ok());
            body.skills = prompt
                .get("skills")
                .cloned()
                .filter(|v| !v.is_null())
                .and_then(|v| serde_json::from_value(v).ok());
            body.metadata = out
                .get("metadata")
                .cloned()
                .filter(|v| !v.is_null())
                .and_then(|v| serde_json::from_value(v).ok());
            body.delivery = out
                .get("delivery")
                .cloned()
                .and_then(|v| serde_json::from_value(v).ok())
                .or(body.delivery);
        }
        let (files, skills) = self.prepare_prompt(&loc, body.files, body.skills).await?;
        let input = PromptInput {
            id: body.id.clone(),
            text: body.text,
            files,
            agents: body.agents.map(conv).transpose()?,
            skills,
            metadata: body.metadata.map(conv).transpose()?,
            delivery: delivery(body.delivery),
        };
        let admitted = self
            .app
            .sessions
            .prompt(id, input)
            .await
            .map_err(|e| match e {
                SessionError::Other(e) if is_lifecycle_conflict(&e) => {
                    let mid = body.id.clone().unwrap_or_default();
                    ApiError::conflict(
                        format!(
                            "Prompt message ID conflicts with an existing durable record: {mid}"
                        ),
                        Some(mid),
                    )
                }
                other => session_error(other),
            })?;
        if body.resume != Some(false) {
            self.wake(id, Scope::Input);
        }
        from_json(admitted)
    }

    pub async fn synthetic(
        &self,
        id: &str,
        body: api::SessionSyntheticBody,
    ) -> Result<api::SessionInboxSynthetic, ApiError> {
        // 2.2.7 (#60801): admitted without booting the session's location.
        self.session(id)?;
        let conflict = |mid: &str| {
            ApiError::conflict(
                format!("Synthetic input ID conflicts with an existing durable record: {mid}"),
                Some(mid.to_string()),
            )
        };
        // Outside any Location scope, so the admission's events carry no location.
        let metadata = body.metadata.map(conv).transpose()?;
        let admitted = oc_core::bus::without_location_async(self.app.sessions.synthetic(
            id,
            body.id.clone(),
            body.text,
            body.description,
            metadata,
            delivery(body.delivery),
        ))
        .await
        .map_err(|e| match e {
            SessionError::PromptConflict(mid) => conflict(&mid),
            SessionError::Other(e) if is_lifecycle_conflict(&e) => {
                conflict(body.id.as_deref().unwrap_or_default())
            }
            other => session_error(other),
        })?;
        if body.resume != Some(false) && self.session(id)?.revert.is_none() {
            self.wake(id, Scope::Input);
        }
        from_json(admitted)
    }

    pub async fn compact(
        &self,
        id: &str,
        body: api::SessionCompactBody,
    ) -> Result<api::SessionInboxCompaction, ApiError> {
        // 2.2.7 (#60801): admitted without booting the session's location.
        let session = self.session(id)?;
        self.app.sessions.commit_revert(&session).map_err(defect)?;
        let input_id = body.id.unwrap_or_else(oc_schema::id::message);
        let conflict = || {
            ApiError::conflict(
                format!(
                    "Compaction input ID conflicts with an existing durable record: {input_id}"
                ),
                Some(input_id.clone()),
            )
        };
        let existing = inbox::list(&self.app.bus, id)
            .map_err(defect)?
            .into_iter()
            .find(|r| r.id == input_id);
        let row = match existing {
            Some(r) if r.kind == "compaction" => r,
            Some(_) => return Err(conflict()),
            None => {
                let d = delivery(body.delivery).unwrap_or(Delivery::Steer);
                // Outside any Location scope, so the admission's events carry no location.
                oc_core::bus::without_location_async(inbox::admit(
                    &self.app.bus,
                    &self.app.sessions.locks,
                    id,
                    &input_id,
                    "compaction",
                    json!({}),
                    d,
                ))
                .await
                .map_err(|e| {
                    if is_lifecycle_conflict(&e) {
                        conflict()
                    } else {
                        defect_chain(e)
                    }
                })?;
                inbox::list(&self.app.bus, id)
                    .map_err(defect)?
                    .into_iter()
                    .find(|r| r.id == input_id)
                    .ok_or_else(|| defect("admitted compaction missing"))?
            }
        };
        self.wake(id, Scope::Input);
        from_json(row.to_api())
    }

    pub async fn interrupt(&self, id: &str, resume: bool) -> Result<bool, ApiError> {
        // Since 2.2 these session routes look up the session only: they work after its directory is deleted.
        self.session(id)?;
        let Some(c) = self.app.coordinator.get() else {
            return Ok(false);
        };
        let interrupted = c
            .interrupt(id, Some(oc_core::coordinator::Reason::User), false)
            .await;
        if !resume {
            return Ok(interrupted);
        }
        if let Some(next) =
            inbox::next_promotable(&self.app.bus, id, Scope::Input).map_err(defect)?
            && (next.delivery == Delivery::Steer
                || next.kind == "compaction"
                || next.kind == "move")
        {
            c.wake(id, Scope::Steer);
        }
        Ok(interrupted)
    }
}
