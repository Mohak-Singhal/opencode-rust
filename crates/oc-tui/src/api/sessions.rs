//! Session endpoints: CRUD, prompts, revert, inbox, messages, permissions, forms, and export.

use super::types::{
    DataEnvelope, FormInfo, InboxItem, ModelRef, Page, PermissionRequest, Revert, SessionInfo,
};
use super::{CAPABILITIES_HEADER, Client, MEDIA_URI_CAPABILITY, urlencode};
use reqwest::Method;
use serde_json::{Value, json};

impl Client {
    pub async fn session_list(
        &self,
        query: &[(&str, String)],
    ) -> anyhow::Result<Page<SessionInfo>> {
        self.json(self.request(Method::GET, "/api/session").query(query))
            .await
    }

    pub async fn session_get(&self, id: &str) -> anyhow::Result<SessionInfo> {
        let env: DataEnvelope<SessionInfo> = self
            .json(self.request(Method::GET, &format!("/api/session/{id}")))
            .await?;
        Ok(env.data)
    }

    pub async fn session_active(&self) -> anyhow::Result<Value> {
        let env: DataEnvelope<Value> = self
            .json(self.request(Method::GET, "/api/session/active"))
            .await?;
        Ok(env.data)
    }

    pub async fn session_create(&self, body: Value) -> anyhow::Result<SessionInfo> {
        let env: DataEnvelope<SessionInfo> = self
            .json(self.request(Method::POST, "/api/session").json(&body))
            .await?;
        Ok(env.data)
    }

    pub async fn session_delete(&self, id: &str) -> anyhow::Result<()> {
        self.empty(self.request(Method::DELETE, &format!("/api/session/{id}")))
            .await
    }

    pub async fn session_update(&self, id: &str, body: Value) -> anyhow::Result<()> {
        self.empty(
            self.request(Method::PATCH, &format!("/api/session/{id}"))
                .json(&body),
        )
        .await
    }

    pub async fn session_fork(
        &self,
        id: &str,
        before: Option<&str>,
    ) -> anyhow::Result<SessionInfo> {
        let env: DataEnvelope<SessionInfo> = self
            .json(
                self.request(Method::POST, &format!("/api/session/{id}/fork"))
                    .json(&json!({ "before": before })),
            )
            .await?;
        Ok(env.data)
    }

    pub async fn switch_agent(&self, id: &str, agent: &str) -> anyhow::Result<()> {
        self.empty(
            self.request(Method::POST, &format!("/api/session/{id}/agent"))
                .json(&json!({ "agent": agent })),
        )
        .await
    }

    pub async fn switch_model(&self, id: &str, model: &ModelRef) -> anyhow::Result<()> {
        self.empty(
            self.request(Method::POST, &format!("/api/session/{id}/model"))
                .json(&json!({ "model": model })),
        )
        .await
    }

    pub async fn session_move(&self, id: &str, directory: &str) -> anyhow::Result<()> {
        self.empty(
            self.request(Method::POST, &format!("/api/session/{id}/move"))
                .json(&json!({ "directory": directory })),
        )
        .await
    }

    pub async fn prompt(&self, id: &str, body: Value) -> anyhow::Result<InboxItem> {
        let env: DataEnvelope<InboxItem> = self
            .json(
                self.request(Method::POST, &format!("/api/session/{id}/prompt"))
                    .json(&body),
            )
            .await?;
        Ok(env.data)
    }

    pub async fn command(&self, id: &str, body: Value) -> anyhow::Result<()> {
        self.empty(
            self.request(Method::POST, &format!("/api/session/{id}/command"))
                .json(&body),
        )
        .await
    }

    pub async fn synthetic(&self, id: &str, body: Value) -> anyhow::Result<()> {
        self.empty(
            self.request(Method::POST, &format!("/api/session/{id}/synthetic"))
                .json(&body),
        )
        .await
    }

    pub async fn shell(&self, id: &str, command: &str) -> anyhow::Result<()> {
        self.empty(
            self.request(Method::POST, &format!("/api/session/{id}/shell"))
                .json(&json!({ "command": command })),
        )
        .await
    }

    pub async fn compact(&self, id: &str, msg_id: &str) -> anyhow::Result<InboxItem> {
        let env: DataEnvelope<InboxItem> = self
            .json(
                self.request(Method::POST, &format!("/api/session/{id}/compact"))
                    .json(&json!({ "id": msg_id })),
            )
            .await?;
        Ok(env.data)
    }

    pub async fn wait(&self, id: &str) -> anyhow::Result<()> {
        self.empty(self.request(
            Method::POST,
            &format!("/api/experimental/session/{id}/wait"),
        ))
        .await
    }

    pub async fn revert_stage(&self, id: &str, message_id: &str) -> anyhow::Result<Revert> {
        let env: DataEnvelope<Revert> = self
            .json(
                self.request(Method::POST, &format!("/api/session/{id}/revert/stage"))
                    .json(&json!({ "messageID": message_id })),
            )
            .await?;
        Ok(env.data)
    }

    pub async fn revert_clear(&self, id: &str) -> anyhow::Result<()> {
        self.empty(self.request(Method::DELETE, &format!("/api/session/{id}/revert")))
            .await
    }

    pub async fn revert_commit(&self, id: &str) -> anyhow::Result<()> {
        self.empty(self.request(Method::POST, &format!("/api/session/{id}/revert/commit")))
            .await
    }

    /// `inbox` with `media:` refs (`withMediaRefs`): the transcript store's read.
    pub async fn inbox_refs(&self, id: &str) -> anyhow::Result<Vec<InboxItem>> {
        let r = self
            .request(Method::GET, &format!("/api/session/{id}/inbox"))
            .header(CAPABILITIES_HEADER, MEDIA_URI_CAPABILITY);
        let env: DataEnvelope<Vec<InboxItem>> = self.json(r).await?;
        Ok(env.data)
    }

    /// `experimental.media.get`: a stored media blob's bytes.
    pub async fn media_get(&self, hash: &str) -> anyhow::Result<Vec<u8>> {
        let resp = self
            .send(self.request(Method::GET, &format!("/api/experimental/media/{hash}")))
            .await?;
        Ok(resp.bytes().await?.to_vec())
    }

    pub async fn inbox(&self, id: &str) -> anyhow::Result<Vec<InboxItem>> {
        let env: DataEnvelope<Vec<InboxItem>> = self
            .json(self.request(Method::GET, &format!("/api/session/{id}/inbox")))
            .await?;
        Ok(env.data)
    }

    pub async fn inbox_cancel(&self, id: &str, inbox: &str) -> anyhow::Result<()> {
        self.empty(self.request(Method::DELETE, &format!("/api/session/{id}/inbox/{inbox}")))
            .await
    }

    pub async fn inbox_update(&self, id: &str, inbox: &str, delivery: &str) -> anyhow::Result<()> {
        self.empty(
            self.request(Method::PATCH, &format!("/api/session/{id}/inbox/{inbox}"))
                .json(&json!({ "delivery": delivery })),
        )
        .await
    }

    pub async fn generate(&self, id: &str, prompt: &str) -> anyhow::Result<String> {
        let env: DataEnvelope<Value> = self
            .json(
                self.request(Method::POST, &format!("/api/session/{id}/generate"))
                    .json(&json!({ "prompt": prompt })),
            )
            .await?;
        Ok(env
            .data
            .get("text")
            .and_then(|t| t.as_str())
            .unwrap_or_default()
            .to_string())
    }

    pub async fn interrupt(&self, id: &str, resume: bool) -> anyhow::Result<bool> {
        let v: Value = self
            .json(
                self.request(Method::POST, &format!("/api/session/{id}/interrupt"))
                    .query(&[("resume", if resume { "true" } else { "false" })]),
            )
            .await?;
        Ok(v.get("interrupted")
            .and_then(|v| v.as_bool())
            .unwrap_or(false))
    }

    pub async fn background(&self, id: &str) -> anyhow::Result<()> {
        self.empty(self.request(Method::POST, &format!("/api/session/{id}/background")))
            .await
    }

    pub async fn message_get(&self, id: &str, message: &str) -> anyhow::Result<Value> {
        let env: DataEnvelope<Value> = self
            .json(self.request(Method::GET, &format!("/api/session/{id}/message/{message}")))
            .await?;
        Ok(env.data)
    }

    /// `message_get` with `media:` refs (`withMediaRefs`): the transcript store's read.
    pub async fn message_get_refs(&self, id: &str, message: &str) -> anyhow::Result<Value> {
        let r = self
            .request(Method::GET, &format!("/api/session/{id}/message/{message}"))
            .header(CAPABILITIES_HEADER, MEDIA_URI_CAPABILITY);
        let env: DataEnvelope<Value> = self.json(r).await?;
        Ok(env.data)
    }

    /// `messages` with `media:` refs (`withMediaRefs`): the transcript store's read. Only the transcript store
    /// opts in; mini mode and other readers keep inline bytes.
    pub async fn messages_refs(
        &self,
        id: &str,
        limit: u32,
        cursor: Option<&str>,
    ) -> anyhow::Result<Page<Value>> {
        self.messages_with(id, limit, cursor, true).await
    }

    pub async fn messages(
        &self,
        id: &str,
        limit: u32,
        cursor: Option<&str>,
    ) -> anyhow::Result<Page<Value>> {
        self.messages_with(id, limit, cursor, false).await
    }

    async fn messages_with(
        &self,
        id: &str,
        limit: u32,
        cursor: Option<&str>,
        refs: bool,
    ) -> anyhow::Result<Page<Value>> {
        let mut r = self
            .request(Method::GET, &format!("/api/session/{id}/message"))
            .query(&[("limit", limit.to_string())]);
        if refs {
            r = r.header(CAPABILITIES_HEADER, MEDIA_URI_CAPABILITY);
        }
        r = match cursor {
            Some(c) => r.query(&[("cursor", c)]),
            None => r.query(&[("order", "desc")]),
        };
        self.json(r).await
    }

    pub async fn session_permissions(&self, id: &str) -> anyhow::Result<Vec<PermissionRequest>> {
        let env: DataEnvelope<Vec<PermissionRequest>> = self
            .json(self.request(Method::GET, &format!("/api/session/{id}/permission")))
            .await?;
        Ok(env.data)
    }

    pub async fn permission_reply(
        &self,
        session: &str,
        request: &str,
        decision: &str,
        message: Option<&str>,
    ) -> anyhow::Result<()> {
        let body = match message {
            Some(m) => json!({ "decision": decision, "message": m }),
            None => json!({ "decision": decision }),
        };
        self.empty(
            self.request(
                Method::POST,
                &format!("/api/session/{session}/permission/{request}/reply"),
            )
            .json(&body),
        )
        .await
    }

    pub async fn session_forms(&self, id: &str) -> anyhow::Result<Vec<FormInfo>> {
        let env: DataEnvelope<Vec<FormInfo>> = self
            .json(self.request(Method::GET, &format!("/api/session/{id}/form")))
            .await?;
        Ok(env.data)
    }

    pub async fn form_reply(
        &self,
        session: &str,
        form: &str,
        answer: Value,
        dir: Option<&str>,
    ) -> anyhow::Result<()> {
        let mut r = self
            .request(
                Method::POST,
                &format!("/api/session/{session}/form/{form}/reply"),
            )
            .json(&json!({ "answer": answer }));
        if session == "global"
            && let Some(d) = dir
        {
            r = r.header("x-opencode-directory", urlencode(d));
        }
        self.empty(r).await
    }

    pub async fn form_cancel(
        &self,
        session: &str,
        form: &str,
        dir: Option<&str>,
    ) -> anyhow::Result<()> {
        let mut r = self.request(
            Method::DELETE,
            &format!("/api/session/{session}/form/{form}"),
        );
        if session == "global"
            && let Some(d) = dir
        {
            r = r.header("x-opencode-directory", urlencode(d));
        }
        self.empty(r).await
    }

    pub async fn environment(&self, id: &str, variables: Value) -> anyhow::Result<()> {
        self.empty(
            self.request(Method::PUT, &format!("/api/session/{id}/environment"))
                .json(&json!({ "variables": variables })),
        )
        .await
    }

    pub async fn view(&self, id: &str, idle: i64) -> anyhow::Result<()> {
        self.empty(
            self.request(Method::POST, &format!("/api/session/{id}/view"))
                .json(&json!({ "idle": idle })),
        )
        .await
    }

    pub async fn export(&self, id: &str, sanitize: bool) -> anyhow::Result<Value> {
        let env: DataEnvelope<Value> = self
            .json(
                self.request(
                    Method::GET,
                    &format!("/api/experimental/session/{id}/export"),
                )
                .query(&[("sanitize", if sanitize { "true" } else { "false" })]),
            )
            .await?;
        Ok(env.data)
    }
}
