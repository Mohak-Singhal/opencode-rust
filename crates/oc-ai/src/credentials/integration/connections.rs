//! Connection and integration records: statuses, resolved connections and their keys.

use super::methods::Method;
use crate::credentials::Metadata;
use serde::{Deserialize, Serialize, Serializer};
use serde_json::{Map, Value, json};

/// `Connection.Status`: runtime problem reported for a connection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ConnectionStatus {
    /// Always `"needs_auth"`.
    pub status: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

impl ConnectionStatus {
    pub fn needs_auth(message: impl Into<String>, url: Option<String>) -> Self {
        Self {
            status: "needs_auth".into(),
            message: message.into(),
            url,
        }
    }
}

/// `Connection.Info`.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum ConnectionInfo {
    Credential {
        id: String,
        label: String,
        /// `"key" | "oauth" | "external"`.
        method: String,
        #[serde(default)]
        status: Option<ConnectionStatus>,
    },
    Env {
        name: String,
        #[serde(default)]
        status: Option<ConnectionStatus>,
    },
}

impl ConnectionInfo {
    /// Identity key: `"credential:<id>"` / `"env:<name>"`.
    pub fn key(&self) -> String {
        match self {
            Self::Credential { id, .. } => format!("credential:{id}"),
            Self::Env { name, .. } => format!("env:{name}"),
        }
    }

    pub(super) fn without_status(&self) -> Self {
        match self {
            Self::Credential {
                id, label, method, ..
            } => Self::Credential {
                id: id.clone(),
                label: label.clone(),
                method: method.clone(),
                status: None,
            },
            Self::Env { name, .. } => Self::Env {
                name: name.clone(),
                status: None,
            },
        }
    }

    pub fn to_json(&self) -> Value {
        let mut out = Map::new();
        let status = match self {
            Self::Credential {
                id,
                label,
                method,
                status,
            } => {
                out.insert("type".into(), json!("credential"));
                out.insert("id".into(), json!(id));
                out.insert("label".into(), json!(label));
                out.insert("method".into(), json!(method));
                status
            }
            Self::Env { name, status } => {
                out.insert("type".into(), json!("env"));
                out.insert("name".into(), json!(name));
                status
            }
        };
        if let Some(status) = status {
            out.insert(
                "status".into(),
                serde_json::to_value(status).unwrap_or(Value::Null),
            );
        }
        Value::Object(out)
    }
}

impl Serialize for ConnectionInfo {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_json().serialize(serializer)
    }
}

/// `IntegrationConnection.key(connection | undefined)`.
pub fn connection_key(connection: Option<&ConnectionInfo>) -> Option<String> {
    connection.map(ConnectionInfo::key)
}

/// `Integration.Ref`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IntegrationRef {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Metadata>,
}

/// `Integration.Info`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct IntegrationInfo {
    pub id: String,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub metadata: Option<Metadata>,
    pub methods: Vec<Method>,
    pub connections: Vec<ConnectionInfo>,
}
