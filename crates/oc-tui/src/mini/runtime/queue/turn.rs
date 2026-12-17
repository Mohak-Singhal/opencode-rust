//! Per-turn request context: agent/model switching, prompt sending, and settling.

use super::*;

/// Request context for a turn.
#[derive(Clone)]
pub(super) struct TurnContext {
    pub(super) client: Client,
    pub(super) session_id: String,
    pub(super) agent: Option<String>,
    pub(super) model: Option<ModelSel>,
    pub(super) variant: Option<String>,
    pub(super) location: String,
    pub(super) tx: UnboundedSender<Msg>,
}

impl TurnContext {
    /// Switch agent/model when needed, then send the prompt or command (`admitPrompt`).
    pub(super) async fn send_prompt(
        &self,
        prompt: &RunPrompt,
        delivery: Delivery,
        queued: bool,
    ) -> Result<(), String> {
        let e = |e: anyhow::Error| err_text(&e);
        let command = prompt.command.clone();
        if command.is_none() || queued {
            if command.is_none()
                && let Some(a) = &self.agent
            {
                self.client
                    .switch_agent(&self.session_id, a)
                    .await
                    .map_err(e)?;
            }
            if command.is_none() {
                let selected = match &self.model {
                    Some(m) => Some(crate::api::types::ModelRef {
                        id: m.model_id.clone(),
                        provider_id: m.provider_id.clone(),
                        variant: self.variant.clone(),
                    }),
                    None if self.variant.is_some() => {
                        let session = self
                            .client
                            .session_get(&self.session_id)
                            .await
                            .ok()
                            .and_then(|s| s.model);
                        match session {
                            Some(m) => Some(crate::api::types::ModelRef {
                                variant: self.variant.clone(),
                                ..m
                            }),
                            None => self
                                .client
                                .default_model(Some(&self.location))
                                .await
                                .ok()
                                .flatten()
                                .map(|d| crate::api::types::ModelRef {
                                    id: d.id,
                                    provider_id: d.provider_id,
                                    variant: self.variant.clone(),
                                }),
                        }
                    }
                    None => None,
                };
                if self.variant.is_some() && selected.is_none() {
                    return Err("Cannot select a variant before selecting a model".into());
                }
                if let Some(m) = selected {
                    self.client
                        .switch_model(&self.session_id, &m)
                        .await
                        .map_err(e)?;
                }
            }
        }
        let files: Vec<Value> = prompt
            .parts
            .iter()
            .filter_map(|p| match p {
                PromptPart::File {
                    url,
                    filename,
                    description,
                    source,
                    ..
                } => {
                    let mut f = json!({ "uri": url });
                    if let Some(n) = filename {
                        f["name"] = json!(n);
                    }
                    if let Some(d) = description {
                        f["description"] = json!(d);
                    }
                    if let Some((_, r)) = source {
                        f["mention"] = json!({ "start": r.start, "end": r.end, "text": r.value });
                    }
                    Some(f)
                }
                _ => None,
            })
            .collect();
        let agents: Vec<Value> = prompt
            .parts
            .iter()
            .filter_map(|p| match p {
                PromptPart::Agent { name, source } => Some(match source {
                    Some(r) => json!({ "name": name, "mention": { "start": r.start, "end": r.end, "text": r.value } }),
                    None => json!({ "name": name }),
                }),
                _ => None,
            })
            .collect();
        let skills: Vec<Value> = prompt
            .parts
            .iter()
            .filter_map(|p| match p {
                PromptPart::Skill { id, source } => Some(match source {
                    Some(r) => json!({ "id": id, "mention": { "start": r.start, "end": r.end, "text": r.value } }),
                    None => json!({ "id": id }),
                }),
                _ => None,
            })
            .collect();
        let mut body = match &command {
            None => {
                json!({ "id": prompt.message_id, "text": prompt.text, "delivery": delivery.as_str() })
            }
            Some(c) => {
                json!({ "name": c.name, "text": c.arguments, "delivery": delivery.as_str() })
            }
        };
        if !files.is_empty() {
            body["files"] = json!(files);
        }
        if !agents.is_empty() {
            body["agents"] = json!(agents);
        }
        if !skills.is_empty() {
            body["skills"] = json!(skills);
        }
        match command {
            None => {
                let item = self
                    .client
                    .post_value(&format!("/api/session/{}/prompt", self.session_id), body)
                    .await
                    .map_err(e)?;
                if let Some(data) = item.get("data").filter(|d| d.is_object()) {
                    let _ = self.tx.send(Msg::Admitted(data.clone()));
                }
            }
            Some(_) => {
                self.client
                    .post_value(&format!("/api/session/{}/command", self.session_id), body)
                    .await
                    .map_err(e)?;
            }
        }
        Ok(())
    }

    /// `settleSession`: wait for the session to settle, then list projected messages (oldest first).
    pub(super) async fn settle(&self) -> Result<Vec<Value>, String> {
        loop {
            match self.client.wait(&self.session_id).await {
                Ok(()) => break,
                Err(e) => {
                    if e.downcast_ref::<crate::api::ApiError>().is_some() {
                        return Err(err_text(&e));
                    }
                    tokio::time::sleep(Duration::from_millis(250)).await;
                }
            }
        }
        let page = self
            .client
            .messages(&self.session_id, 200, None)
            .await
            .map_err(|e| err_text(&e))?;
        let mut m = page.data;
        m.reverse();
        Ok(m)
    }
}
