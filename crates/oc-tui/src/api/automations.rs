//! Automation endpoints (`experimental.automation.*`): list/get/pause/resume/run/delete.

use super::types::DataEnvelope;
use super::{Client, urlencode};
use reqwest::Method;
use serde::{Deserialize, Serialize};
use serde_json::Value;

/// `Automation.Info` as the dialog needs it; `trigger`/`action` stay JSON
/// (their tagged shapes are read by the format helpers).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AutomationInfo {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub directory: String,
    #[serde(default)]
    pub trigger: Value,
    #[serde(default)]
    pub action: Value,
    #[serde(default)]
    pub tz: String,
    #[serde(default, rename = "status")]
    pub status: String,
    #[serde(default, rename = "nextDueAt")]
    pub next_due_at: Option<f64>,
    #[serde(default, rename = "runCount")]
    pub run_count: i64,
    #[serde(default, rename = "lastRunAt")]
    pub last_run_at: Option<f64>,
    #[serde(default, rename = "lastOutcome")]
    pub last_outcome: Option<String>,
    #[serde(default, rename = "lastOutput")]
    pub last_output: Option<String>,
    #[serde(default, rename = "sessionID")]
    pub session_id: Option<String>,
    #[serde(default)]
    pub expires: Option<f64>,
}

impl Client {
    pub async fn automation_list(&self, directory: &str) -> anyhow::Result<Vec<AutomationInfo>> {
        let env: DataEnvelope<Vec<AutomationInfo>> = self
            .json(
                self.request(Method::GET, "/api/experimental/automation")
                    .query(&[("directory", directory)]),
            )
            .await?;
        Ok(env.data)
    }

    pub async fn automation_get(&self, id: &str) -> anyhow::Result<AutomationInfo> {
        let env: DataEnvelope<AutomationInfo> = self
            .json(self.request(
                Method::GET,
                &format!("/api/experimental/automation/{}", urlencode(id)),
            ))
            .await?;
        Ok(env.data)
    }

    pub async fn automation_pause(&self, id: &str) -> anyhow::Result<AutomationInfo> {
        let env: DataEnvelope<AutomationInfo> = self
            .json(self.request(
                Method::POST,
                &format!("/api/experimental/automation/{}/pause", urlencode(id)),
            ))
            .await?;
        Ok(env.data)
    }

    pub async fn automation_resume(&self, id: &str) -> anyhow::Result<AutomationInfo> {
        let env: DataEnvelope<AutomationInfo> = self
            .json(self.request(
                Method::POST,
                &format!("/api/experimental/automation/{}/resume", urlencode(id)),
            ))
            .await?;
        Ok(env.data)
    }

    pub async fn automation_run(&self, id: &str) -> anyhow::Result<AutomationInfo> {
        let env: DataEnvelope<AutomationInfo> = self
            .json(self.request(
                Method::POST,
                &format!("/api/experimental/automation/{}/run", urlencode(id)),
            ))
            .await?;
        Ok(env.data)
    }

    pub async fn automation_delete(&self, id: &str) -> anyhow::Result<()> {
        self.empty(self.request(
            Method::DELETE,
            &format!("/api/experimental/automation/{}", urlencode(id)),
        ))
        .await
    }
}
