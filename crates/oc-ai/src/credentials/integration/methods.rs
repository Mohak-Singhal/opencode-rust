//! Integration methods (`Integration.Method`) and the OAuth method summaries they expose.

use serde::{Deserialize, Serialize, Serializer};
use serde_json::{Map, Value, json};

/// `Integration.Method` (tagged by `type`). Forms are raw `Form.Field` JSON.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(tag = "type", rename_all = "lowercase")]
pub enum Method {
    Oauth {
        id: String,
        label: String,
        #[serde(default)]
        form: Option<Vec<Value>>,
    },
    Command {
        id: String,
        label: String,
        command: Vec<String>,
    },
    Key {
        #[serde(default)]
        label: Option<String>,
        #[serde(default)]
        form: Option<Vec<Value>>,
    },
    External {
        id: String,
        label: String,
        #[serde(default)]
        form: Option<Vec<Value>>,
    },
    Env {
        names: Vec<String>,
    },
}

impl Method {
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Oauth { .. } => "oauth",
            Self::Command { .. } => "command",
            Self::Key { .. } => "key",
            Self::External { .. } => "external",
            Self::Env { .. } => "env",
        }
    }

    pub fn id(&self) -> Option<&str> {
        match self {
            Self::Oauth { id, .. } | Self::Command { id, .. } | Self::External { id, .. } => {
                Some(id)
            }
            _ => None,
        }
    }

    /// Methods are keyed by `type` (+ `id` for oauth/command/external); re-registering replaces.
    pub fn same_slot(&self, other: &Method) -> bool {
        self.kind() == other.kind() && self.id() == other.id()
    }

    pub fn form(&self) -> Option<&[Value]> {
        match self {
            Self::Oauth { form, .. } | Self::Key { form, .. } | Self::External { form, .. } => {
                form.as_deref()
            }
            _ => None,
        }
    }

    /// Wire JSON with upstream key order.
    pub fn to_json(&self) -> Value {
        let mut out = Map::new();
        match self {
            Self::Oauth { id, label, form } | Self::External { id, label, form } => {
                out.insert("id".into(), json!(id));
                out.insert("type".into(), json!(self.kind()));
                out.insert("label".into(), json!(label));
                if let Some(form) = form {
                    out.insert("form".into(), Value::Array(form.clone()));
                }
            }
            Self::Command { id, label, command } => {
                out.insert("id".into(), json!(id));
                out.insert("type".into(), json!("command"));
                out.insert("label".into(), json!(label));
                out.insert("command".into(), json!(command));
            }
            Self::Key { label, form } => {
                out.insert("type".into(), json!("key"));
                if let Some(label) = label {
                    out.insert("label".into(), json!(label));
                }
                if let Some(form) = form {
                    out.insert("form".into(), Value::Array(form.clone()));
                }
            }
            Self::Env { names } => {
                out.insert("type".into(), json!("env"));
                out.insert("names".into(), json!(names));
            }
        }
        Value::Object(out)
    }
}

impl Serialize for Method {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.to_json().serialize(serializer)
    }
}

/// Static description of an OAuth method (`Integration.OAuthMethod`).
#[derive(Debug, Clone, PartialEq)]
pub struct OAuthMethodInfo {
    pub id: String,
    pub label: String,
    pub form: Option<Vec<Value>>,
}

impl OAuthMethodInfo {
    pub fn new(id: impl Into<String>, label: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            label: label.into(),
            form: None,
        }
    }
    pub fn with_form(mut self, form: Vec<Value>) -> Self {
        self.form = Some(form);
        self
    }
    pub fn method(&self) -> Method {
        Method::Oauth {
            id: self.id.clone(),
            label: self.label.clone(),
            form: self.form.clone(),
        }
    }
}
