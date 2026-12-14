//! Location, catalog, integration, credential, and filesystem endpoints.

use super::types::{
    AgentInfo, CommandInfo, FormInfo, FsEntry, LocationEnvelope, LocationInfo, McpServer,
    ModelInfo, PermissionRequest, ProviderInfo, ReferenceInfo, SkillInfo,
};
use super::{Client, urlencode};
use reqwest::Method;
use serde::de::DeserializeOwned;
use serde_json::Value;

impl Client {
    /// Read a file from the server's machine (`GET /api/fs/read/*`), used for remote file-backed media.
    pub async fn fs_read(&self, path: &str, directory: Option<&str>) -> anyhow::Result<Vec<u8>> {
        let path = urlencode(path);
        let request = self.loc(
            self.request(Method::GET, &format!("/api/fs/read/{path}")),
            directory,
        );
        let response = self.send(request).await?;
        Ok(response.bytes().await?.to_vec())
    }

    pub async fn location_get(&self, dir: Option<&str>) -> anyhow::Result<LocationInfo> {
        self.json(self.loc(self.request(Method::GET, "/api/location"), dir))
            .await
    }

    pub async fn location_reload(&self) -> anyhow::Result<()> {
        self.empty(self.request(Method::POST, "/api/location/reload"))
            .await
    }

    /// `experimental.migration.v1.status`.
    pub async fn migration_v1_status(&self) -> anyhow::Result<Value> {
        self.json(self.request(Method::GET, "/api/experimental/migration/v1"))
            .await
    }

    pub async fn info(&self) -> anyhow::Result<Value> {
        self.json(self.request(Method::GET, "/api/info")).await
    }

    // ---- catalogs ----------------------------------------------------------

    pub(super) async fn list<T: DeserializeOwned>(
        &self,
        path: &str,
        dir: Option<&str>,
    ) -> anyhow::Result<Vec<T>> {
        let env: LocationEnvelope<Vec<T>> = self
            .json(self.loc(self.request(Method::GET, path), dir))
            .await?;
        Ok(env.data)
    }

    /// `plugin.list`: the location's server plugins.
    pub async fn plugin_list(&self, dir: Option<&str>) -> anyhow::Result<Vec<Value>> {
        self.list("/api/plugin", dir).await
    }
    /// `plugin.check`: re-check package sources; the fresh inventory.
    pub async fn plugin_check(&self, dir: Option<&str>) -> anyhow::Result<Vec<Value>> {
        let env: LocationEnvelope<Vec<Value>> = self
            .json(
                self.loc(self.request(Method::POST, "/api/plugin/check"), dir)
                    .json(&serde_json::json!({})),
            )
            .await?;
        Ok(env.data)
    }
    /// `plugin.update`: update package plugins by target.
    pub async fn plugin_update(&self, targets: &[String], dir: Option<&str>) -> anyhow::Result<()> {
        self.empty(
            self.loc(self.request(Method::POST, "/api/plugin/update"), dir)
                .json(&serde_json::json!({ "targets": targets })),
        )
        .await
    }

    pub async fn agents(&self, dir: Option<&str>) -> anyhow::Result<Vec<AgentInfo>> {
        self.list("/api/agent", dir).await
    }
    pub async fn models(&self, dir: Option<&str>) -> anyhow::Result<Vec<ModelInfo>> {
        self.list("/api/model", dir).await
    }
    pub async fn default_model(&self, dir: Option<&str>) -> anyhow::Result<Option<ModelInfo>> {
        let env: LocationEnvelope<Option<ModelInfo>> = self
            .json(self.loc(self.request(Method::GET, "/api/model/default"), dir))
            .await?;
        Ok(env.data)
    }
    pub async fn providers(&self, dir: Option<&str>) -> anyhow::Result<Vec<ProviderInfo>> {
        self.list("/api/provider", dir).await
    }
    pub async fn commands(&self, dir: Option<&str>) -> anyhow::Result<Vec<CommandInfo>> {
        self.list("/api/command", dir).await
    }
    pub async fn skills(&self, dir: Option<&str>) -> anyhow::Result<Vec<SkillInfo>> {
        self.list("/api/skill", dir).await
    }
    pub async fn mcp(&self, dir: Option<&str>) -> anyhow::Result<Vec<McpServer>> {
        self.list("/api/mcp", dir).await
    }
    pub async fn references(&self, dir: Option<&str>) -> anyhow::Result<Vec<ReferenceInfo>> {
        self.list("/api/reference", dir).await
    }
    pub async fn integrations(&self, dir: Option<&str>) -> anyhow::Result<Vec<Value>> {
        self.list("/api/integration", dir).await
    }
    pub async fn permissions(&self, dir: Option<&str>) -> anyhow::Result<Vec<PermissionRequest>> {
        self.list("/api/permission/request", dir).await
    }
    pub async fn forms(&self, dir: Option<&str>) -> anyhow::Result<Vec<FormInfo>> {
        self.list("/api/form", dir).await
    }
    pub async fn vcs(&self, dir: Option<&str>) -> anyhow::Result<Value> {
        let env: LocationEnvelope<Value> = self
            .json(self.loc(self.request(Method::GET, "/api/vcs"), dir))
            .await?;
        Ok(env.data)
    }
    /// `experimental.usage.limits`: the OpenCode Console workspace limits, `None` when not signed in.
    pub async fn usage_limits(
        &self,
        dir: Option<&str>,
    ) -> anyhow::Result<Option<crate::util::usage_limits::Info>> {
        let env: LocationEnvelope<Option<crate::util::usage_limits::Info>> = self
            .json(self.loc(
                self.request(Method::GET, "/api/experimental/usage/limits"),
                dir,
            ))
            .await?;
        Ok(env.data)
    }
    /// `rpc.call`: a plugin RPC method; the reply's `output`.
    pub async fn rpc_call(
        &self,
        rpc: &str,
        method: &str,
        input: Value,
        dir: Option<&str>,
    ) -> anyhow::Result<Value> {
        let path = format!("/api/rpc/{}/{}", urlencode(rpc), urlencode(method));
        let mut r = self.request(Method::POST, &path);
        if let Some(d) = dir {
            r = r.query(&[("location[directory]", d)]);
        }
        let v: Value = self
            .json(r.json(&serde_json::json!({ "input": input })))
            .await?;
        Ok(v.get("output").cloned().unwrap_or(Value::Null))
    }

    /// `integration.oauth.connect`: start an OAuth attempt (`{attemptID, url, instructions, mode, time}`).
    pub async fn integration_oauth_connect(
        &self,
        integration: &str,
        method: &str,
        answer: Option<Value>,
        dir: Option<&str>,
    ) -> anyhow::Result<Value> {
        let path = format!("/api/integration/{}/connect/oauth", urlencode(integration));
        let mut body = serde_json::json!({ "methodID": method });
        if let Some(a) = answer {
            body["answer"] = a;
        }
        let env: LocationEnvelope<Value> = self
            .json(self.loc(self.request(Method::POST, &path), dir).json(&body))
            .await?;
        Ok(env.data)
    }
    /// `integration.oauth.status`: `{status: "pending" | "complete" | "failed" | "expired", ...}`.
    pub async fn integration_oauth_status(
        &self,
        integration: &str,
        attempt: &str,
        dir: Option<&str>,
    ) -> anyhow::Result<Value> {
        let path = format!(
            "/api/integration/{}/connect/oauth/{}",
            urlencode(integration),
            urlencode(attempt)
        );
        let env: LocationEnvelope<Value> = self
            .json(self.loc(self.request(Method::GET, &path), dir))
            .await?;
        Ok(env.data)
    }
    pub async fn integration_oauth_cancel(
        &self,
        integration: &str,
        attempt: &str,
        dir: Option<&str>,
    ) -> anyhow::Result<()> {
        let path = format!(
            "/api/integration/{}/connect/oauth/{}",
            urlencode(integration),
            urlencode(attempt)
        );
        self.empty(self.loc(self.request(Method::DELETE, &path), dir))
            .await
    }

    /// `integration.oauth.complete`: finish a `code` attempt with the pasted authorization code.
    pub async fn integration_oauth_complete(
        &self,
        integration: &str,
        attempt: &str,
        code: &str,
        dir: Option<&str>,
    ) -> anyhow::Result<()> {
        let path = format!(
            "/api/integration/{}/connect/oauth/{}/complete",
            urlencode(integration),
            urlencode(attempt)
        );
        self.empty(
            self.loc(self.request(Method::POST, &path), dir)
                .json(&serde_json::json!({ "code": code })),
        )
        .await
    }
    /// `integration.connect.key`: save an API key (with the method's form answer, if any).
    pub async fn integration_connect_key(
        &self,
        integration: &str,
        key: &str,
        answer: Option<Value>,
        dir: Option<&str>,
    ) -> anyhow::Result<()> {
        let path = format!("/api/integration/{}/connect/key", urlencode(integration));
        let mut body = serde_json::json!({ "key": key });
        if let Some(a) = answer {
            body["answer"] = a;
        }
        self.empty(self.loc(self.request(Method::POST, &path), dir).json(&body))
            .await
    }
    /// `integration.connect.external`: connect through an external credential source.
    pub async fn integration_connect_external(
        &self,
        integration: &str,
        method: &str,
        answer: Option<Value>,
        dir: Option<&str>,
    ) -> anyhow::Result<()> {
        let path = format!(
            "/api/integration/{}/connect/external",
            urlencode(integration)
        );
        let mut body = serde_json::json!({ "methodID": method });
        if let Some(a) = answer {
            body["answer"] = a;
        }
        self.empty(self.loc(self.request(Method::POST, &path), dir).json(&body))
            .await
    }
    /// `integration.command.connect`: run a login command (`{attemptID, time}`).
    pub async fn integration_command_connect(
        &self,
        integration: &str,
        method: &str,
        dir: Option<&str>,
    ) -> anyhow::Result<Value> {
        let path = format!(
            "/api/integration/{}/connect/command",
            urlencode(integration)
        );
        let env: LocationEnvelope<Value> = self
            .json(
                self.loc(self.request(Method::POST, &path), dir)
                    .json(&serde_json::json!({ "methodID": method })),
            )
            .await?;
        Ok(env.data)
    }
    /// `integration.command.status`: `{status: "pending", message?} | {status: "complete"} | {status: "failed", message} | {status: "expired"}`.
    pub async fn integration_command_status(
        &self,
        integration: &str,
        attempt: &str,
        dir: Option<&str>,
    ) -> anyhow::Result<Value> {
        let path = format!(
            "/api/integration/{}/connect/command/{}",
            urlencode(integration),
            urlencode(attempt)
        );
        let env: LocationEnvelope<Value> = self
            .json(self.loc(self.request(Method::GET, &path), dir))
            .await?;
        Ok(env.data)
    }
    pub async fn integration_command_cancel(
        &self,
        integration: &str,
        attempt: &str,
        dir: Option<&str>,
    ) -> anyhow::Result<()> {
        let path = format!(
            "/api/integration/{}/connect/command/{}",
            urlencode(integration),
            urlencode(attempt)
        );
        self.empty(self.loc(self.request(Method::DELETE, &path), dir))
            .await
    }
    /// `credential.activate`: make a saved credential its integration's active connection.
    pub async fn credential_activate(&self, credential: &str) -> anyhow::Result<()> {
        self.empty(self.request(
            Method::POST,
            &format!("/api/credential/{}/activate", urlencode(credential)),
        ))
        .await
    }
    /// `credential.update`: rename a saved credential.
    pub async fn credential_update(&self, credential: &str, label: &str) -> anyhow::Result<()> {
        self.empty(
            self.request(
                Method::PATCH,
                &format!("/api/credential/{}", urlencode(credential)),
            )
            .json(&serde_json::json!({ "label": label })),
        )
        .await
    }
    /// `credential.remove`.
    pub async fn credential_remove(&self, credential: &str) -> anyhow::Result<()> {
        self.empty(self.request(
            Method::DELETE,
            &format!("/api/credential/{}", urlencode(credential)),
        ))
        .await
    }

    pub async fn mcp_connect(
        &self,
        name: &str,
        connect: bool,
        dir: Option<&str>,
    ) -> anyhow::Result<()> {
        let action = if connect { "connect" } else { "disconnect" };
        let path = format!("/api/experimental/mcp/{}/{action}", urlencode(name));
        self.empty(self.loc(self.request(Method::POST, &path), dir))
            .await
    }

    // ---- filesystem --------------------------------------------------------

    pub async fn file_find(
        &self,
        query: &str,
        limit: u32,
        dir: Option<&str>,
    ) -> anyhow::Result<Vec<FsEntry>> {
        let r = self
            .loc(self.request(Method::GET, "/api/fs/find"), dir)
            .query(&[("query", query), ("limit", &limit.to_string())]);
        let env: LocationEnvelope<Vec<FsEntry>> = self.json(r).await?;
        Ok(env.data)
    }

    pub async fn file_list(
        &self,
        path: Option<&str>,
        dir: Option<&str>,
    ) -> anyhow::Result<(String, Vec<FsEntry>)> {
        let mut r = self.loc(self.request(Method::GET, "/api/fs/list"), dir);
        if let Some(p) = path {
            r = r.query(&[("path", p)]);
        }
        let env: LocationEnvelope<Vec<FsEntry>> = self.json(r).await?;
        Ok((
            env.location.map(|l| l.directory).unwrap_or_default(),
            env.data,
        ))
    }
}
