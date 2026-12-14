//! Shell, job, VCS, stats, worktree, project, PTY, and terminal endpoints, plus raw get/post and the event stream.

use super::types::{DataEnvelope, FileDiff, JobInfo, LocationEnvelope, ShellInfo, ShellOutput};
use super::{Client, urlencode};
use reqwest::Method;
use serde_json::{Value, json};

impl Client {
    pub async fn shell_output(
        &self,
        shell: &str,
        cursor: i64,
        dir: Option<&str>,
    ) -> anyhow::Result<ShellOutput> {
        let r = self
            .loc(
                self.request(Method::GET, &format!("/api/shell/{shell}/output")),
                dir,
            )
            .query(&[
                ("cursor", cursor.to_string()),
                ("limit", (1024 * 1024).to_string()),
            ]);
        let env: LocationEnvelope<ShellOutput> = self.json(r).await?;
        Ok(env.data)
    }

    pub async fn shell_list(&self, dir: Option<&str>) -> anyhow::Result<Vec<ShellInfo>> {
        self.list("/api/shell", dir).await
    }

    /// `experimental.job.list({ sessionID, descendants: true, status: "running" })`: the running jobs of a session
    /// tree.
    pub async fn job_list_running(&self, session: &str) -> anyhow::Result<Vec<JobInfo>> {
        let env: DataEnvelope<Vec<JobInfo>> = self
            .json(self.request(Method::GET, "/api/experimental/job").query(&[
                ("sessionID", session),
                ("status", "running"),
                ("descendants", "true"),
            ]))
            .await?;
        Ok(env.data)
    }

    /// `experimental.job.cancel({ id })`.
    pub async fn job_cancel(&self, id: &str) -> anyhow::Result<()> {
        self.empty(self.request(
            Method::POST,
            &format!("/api/experimental/job/{}/cancel", urlencode(id)),
        ))
        .await
    }

    pub async fn shell_remove(&self, shell: &str, dir: Option<&str>) -> anyhow::Result<()> {
        self.empty(self.loc(
            self.request(Method::DELETE, &format!("/api/shell/{shell}")),
            dir,
        ))
        .await
    }

    pub async fn vcs_base(&self, dir: Option<&str>) -> anyhow::Result<Option<Value>> {
        let env: LocationEnvelope<Option<Value>> = self
            .json(self.loc(self.request(Method::GET, "/api/vcs/base"), dir))
            .await?;
        Ok(env.data)
    }

    pub async fn vcs_diff(
        &self,
        mode: &str,
        base: Option<&str>,
        context: u32,
        dir: Option<&str>,
    ) -> anyhow::Result<Vec<FileDiff>> {
        let mut r = self
            .loc(self.request(Method::GET, "/api/vcs/diff"), dir)
            .query(&[("mode", mode), ("context", &context.to_string())]);
        if let Some(b) = base {
            r = r.query(&[("base", b)]);
        }
        let env: LocationEnvelope<Vec<FileDiff>> = self.json(r).await?;
        Ok(env.data)
    }

    pub async fn vcs_branches(
        &self,
        search: &str,
        limit: u32,
        dir: Option<&str>,
    ) -> anyhow::Result<Vec<String>> {
        let r = self
            .loc(self.request(Method::GET, "/api/vcs/branch"), dir)
            .query(&[("search", search), ("limit", &limit.to_string())]);
        let env: LocationEnvelope<Vec<String>> = self.json(r).await?;
        Ok(env.data)
    }

    pub async fn session_diff(&self, id: &str, context: u32) -> anyhow::Result<Vec<FileDiff>> {
        let env: DataEnvelope<Vec<FileDiff>> = self
            .json(
                self.request(Method::GET, &format!("/api/session/{id}/diff"))
                    .query(&[("context", context.to_string())]),
            )
            .await?;
        Ok(env.data)
    }

    pub async fn session_stats(&self, from: i64, timezone: &str) -> anyhow::Result<Value> {
        let env: DataEnvelope<Value> = self
            .json(
                self.request(Method::GET, "/api/experimental/session/stats")
                    .query(&[
                        ("from", from.to_string()),
                        ("timezone", timezone.to_string()),
                        ("tools", "none".to_string()),
                    ]),
            )
            .await?;
        Ok(env.data)
    }

    pub async fn worktrees(&self, project: &str) -> anyhow::Result<Vec<Value>> {
        self.json(
            self.request(Method::GET, "/api/worktree")
                .query(&[("projectID", project)]),
        )
        .await
    }

    pub async fn worktree_create(
        &self,
        project: &str,
        name: Option<&str>,
    ) -> anyhow::Result<Value> {
        let mut body = json!({ "projectID": project });
        if let Some(n) = name {
            body["name"] = json!(n);
        }
        self.json(self.request(Method::POST, "/api/worktree").json(&body))
            .await
    }

    pub async fn worktree_remove(
        &self,
        project: &str,
        directory: &str,
        force: bool,
    ) -> anyhow::Result<()> {
        self.empty(
            self.request(Method::DELETE, "/api/worktree")
                .json(&json!({ "projectID": project, "directory": directory, "force": force })),
        )
        .await
    }

    pub async fn worktree_refresh(&self, project: &str) -> anyhow::Result<()> {
        self.empty(
            self.request(Method::POST, "/api/worktree/refresh")
                .json(&json!({ "projectID": project })),
        )
        .await
    }

    pub async fn projects(&self) -> anyhow::Result<Vec<Value>> {
        let v: Value = self.json(self.request(Method::GET, "/api/project")).await?;
        Ok(match v {
            Value::Array(a) => a,
            other => other
                .get("data")
                .and_then(|d| d.as_array())
                .cloned()
                .unwrap_or_default(),
        })
    }

    pub async fn pair(&self) -> anyhow::Result<Value> {
        self.json(self.request(Method::POST, "/api/pair")).await
    }

    pub async fn pty_create(&self, body: Value, dir: Option<&str>) -> anyhow::Result<Value> {
        let env: LocationEnvelope<Value> = self
            .json(
                self.loc(self.request(Method::POST, "/api/pty"), dir)
                    .json(&body),
            )
            .await?;
        Ok(env.data)
    }

    pub async fn pty_update(&self, id: &str, body: Value, dir: Option<&str>) -> anyhow::Result<()> {
        self.send(
            self.loc(self.request(Method::PUT, &format!("/api/pty/{id}")), dir)
                .json(&body),
        )
        .await?;
        Ok(())
    }

    pub async fn pty_remove(&self, id: &str, dir: Option<&str>) -> anyhow::Result<()> {
        self.empty(self.loc(self.request(Method::DELETE, &format!("/api/pty/{id}")), dir))
            .await
    }

    pub async fn pty_ticket(&self, id: &str, dir: Option<&str>) -> anyhow::Result<String> {
        let env: LocationEnvelope<Value> = self
            .json(self.loc(
                self.request(Method::POST, &format!("/api/pty/{id}/connect-token")),
                dir,
            ))
            .await?;
        Ok(env
            .data
            .get("ticket")
            .and_then(|t| t.as_str())
            .unwrap_or_default()
            .to_string())
    }

    pub async fn terminals(&self, session: &str) -> anyhow::Result<Vec<Value>> {
        let env: DataEnvelope<Vec<Value>> = self
            .json(self.request(
                Method::GET,
                &format!("/api/experimental/session/{session}/terminal"),
            ))
            .await?;
        Ok(env.data)
    }

    pub async fn terminal_create(&self, session: &str, cwd: Option<&str>) -> anyhow::Result<Value> {
        let mut body = json!({ "args": [], "title": "Terminal", "env": {} });
        if let Some(c) = cwd {
            body["cwd"] = json!(c);
        }
        let env: DataEnvelope<Value> = self
            .json(
                self.request(
                    Method::POST,
                    &format!("/api/experimental/session/{session}/terminal"),
                )
                .json(&body),
            )
            .await?;
        Ok(env.data)
    }

    pub async fn terminal_remove(&self, pty: &str) -> anyhow::Result<()> {
        self.empty(self.request(
            Method::DELETE,
            &format!("/api/experimental/persistent-pty/{pty}"),
        ))
        .await
    }

    pub async fn terminal_snapshot(&self, pty: &str) -> anyhow::Result<Value> {
        let env: DataEnvelope<Value> = self
            .json(self.request(
                Method::GET,
                &format!("/api/experimental/persistent-pty/{pty}/snapshot"),
            ))
            .await?;
        Ok(env.data)
    }

    pub async fn terminal_ticket(&self, pty: &str) -> anyhow::Result<String> {
        let v: Value = self
            .json(
                self.request(
                    Method::POST,
                    &format!("/api/experimental/persistent-pty/{pty}/connect-token"),
                )
                .header("x-opencode-ticket", "1"),
            )
            .await?;
        let data = v.get("data").cloned().unwrap_or(v);
        Ok(data
            .get("ticket")
            .and_then(|t| t.as_str())
            .unwrap_or_default()
            .to_string())
    }

    /// WebSocket URL for a persistent PTY attachment.
    pub fn terminal_url(&self, pty: &str, ticket: &str, cursor: i64, attachment: &str) -> String {
        let base = self
            .base()
            .replacen("https://", "wss://", 1)
            .replacen("http://", "ws://", 1);
        format!(
            "{base}/api/experimental/persistent-pty/{}/connect?ticket={}&cursor={cursor}&attachment_id={}&takeover=true&input_protocol=1",
            urlencode(pty),
            urlencode(ticket),
            urlencode(attachment)
        )
    }

    /// Open the raw SSE response for `GET /api/event`.
    /// Untyped GET returning the JSON body (mini mode consumes raw payloads).
    pub async fn get_value(&self, path: &str, query: &[(&str, String)]) -> anyhow::Result<Value> {
        self.json(self.request(Method::GET, path).query(query))
            .await
    }

    /// Untyped POST of `body` returning the JSON body (`null` for an empty response).
    pub async fn post_value(&self, path: &str, body: Value) -> anyhow::Result<Value> {
        let resp = self
            .send(self.request(Method::POST, path).json(&body))
            .await?;
        let text = resp.text().await?;
        Ok(if text.trim().is_empty() {
            Value::Null
        } else {
            serde_json::from_str(&text)?
        })
    }

    pub async fn event_stream(&self) -> anyhow::Result<reqwest::Response> {
        let r = self
            .request(Method::GET, "/api/event")
            .header("accept", "text/event-stream");
        self.send(r).await
    }
}
