//! Artifact providers: plugin-backed providers, the provider set, and the `create` tool description.

use std::cmp::Ordering;

use serde_json::{Map, Value, json};

use super::{DOMAIN, LOCAL, LOCAL_NAME, LOCAL_PROMPT};

// ---- providers ------------------------------------------------------------------------------

/// A registered provider: a native one (no handles: the local provider, or the OpenCode Console
/// plugin's `console` provider) or a plugin's (function handles).
#[derive(Debug, Clone, PartialEq)]
pub struct Provider {
    pub id: String,
    pub name: String,
    pub capabilities: Vec<String>,
    pub audiences: Vec<String>,
    pub default_audience: String,
    pub prompt: String,
    pub(super) handles: Option<Handles>,
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Handles {
    pub(super) destination: Option<String>,
    pub(super) create: String,
    pub(super) read: Option<String>,
    pub(super) update: String,
    pub(super) delete: String,
}

impl Provider {
    pub(super) fn local() -> Self {
        Provider {
            id: LOCAL.into(),
            name: LOCAL_NAME.into(),
            capabilities: vec!["static".into()],
            audiences: vec!["local".into()],
            default_audience: "local".into(),
            prompt: LOCAL_PROMPT.into(),
            handles: None,
        }
    }

    /// The OpenCode Console plugin's provider (`opencode-artifacts.ts`), offered with `prompt`.
    pub(super) fn console(prompt: String) -> Self {
        Provider {
            id: crate::console::artifacts::PROVIDER_ID.into(),
            name: crate::console::artifacts::NAME.into(),
            capabilities: vec!["static".into()],
            audiences: vec!["private".into()],
            default_audience: "private".into(),
            prompt,
            handles: None,
        }
    }

    /// Whether this is the native `local` provider.
    pub(super) fn is_local(&self) -> bool {
        self.handles.is_none() && self.id == LOCAL
    }

    /// Whether this is the native `console` provider.
    pub(super) fn is_console(&self) -> bool {
        self.handles.is_none() && self.id == crate::console::artifacts::PROVIDER_ID
    }

    pub(super) fn native_json(&self) -> Value {
        json!({
            "id": self.id,
            "name": self.name,
            "capabilities": self.capabilities,
            "audiences": self.audiences,
            "defaultAudience": self.default_audience,
            "prompt": self.prompt,
            "native": true
        })
    }

    pub(super) fn from_json(value: &Value) -> Option<Self> {
        let id = value.get("id")?.as_str()?.to_string();
        let name = value
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let strings = |key: &str| {
            value
                .get(key)
                .and_then(Value::as_array)
                .map(|a| {
                    a.iter()
                        .filter_map(|c| c.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default()
        };
        let capabilities: Vec<String> = strings("capabilities");
        let audiences: Vec<String> = strings("audiences");
        let default_audience = value
            .get("defaultAudience")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| audiences.first().cloned())
            .unwrap_or_else(|| "local".into());
        let prompt = value
            .get("prompt")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let handles = if value.get("native").and_then(Value::as_bool) == Some(true) {
            None
        } else {
            let handle = |k: &str| {
                value
                    .get(k)
                    .and_then(oc_plugin::protocol::function_handle)
                    .map(str::to_string)
            };
            Some(Handles {
                destination: handle("destination"),
                create: handle("create")?,
                read: handle("read"),
                update: handle("update")?,
                delete: handle("delete")?,
            })
        };
        Some(Provider {
            id,
            name,
            capabilities,
            audiences,
            default_audience,
            prompt,
            handles,
        })
    }
}

/// The provider registry of a location (`State<Data>`): providers in registration order, `local` first.
#[derive(Debug, Clone, PartialEq)]
pub struct Providers {
    pub list: Vec<Provider>,
    pub selection: Option<String>,
}

impl Default for Providers {
    fn default() -> Self {
        Providers {
            list: vec![Provider::local()],
            selection: None,
        }
    }
}

impl Providers {
    pub fn get(&self, id: &str) -> Option<&Provider> {
        self.list.iter().find(|p| p.id == id)
    }

    /// `activeDefaultID`: the selection while it names a provider, else `local`.
    pub fn default_id(&self) -> &str {
        match &self.selection {
            Some(s) if self.get(s).is_some() => s,
            _ => LOCAL,
        }
    }

    /// `snapshotProviders`: what `artifact.updated` compares, sorted by id.
    pub fn snapshot(&self) -> Value {
        let mut list: Vec<&Provider> = self.list.iter().collect();
        list.sort_by(|a, b| locale_compare(&a.id, &b.id));
        Value::Array(
            list.into_iter()
                .map(|p| {
                    let mut m = Map::new();
                    m.insert("id".into(), json!(p.id));
                    m.insert("name".into(), json!(p.name));
                    m.insert("capabilities".into(), json!(p.capabilities));
                    m.insert("audiences".into(), json!(p.audiences));
                    if let Some(s) = &self.selection {
                        m.insert("selection".into(), json!(s));
                    }
                    Value::Object(m)
                })
                .collect(),
        )
    }

    /// `prompts()`: the default provider and the others sorted by name.
    pub fn prompts(&self) -> (Provider, Vec<Provider>) {
        let default = self
            .get(self.default_id())
            .cloned()
            .unwrap_or_else(Provider::local);
        let mut others: Vec<Provider> = self
            .list
            .iter()
            .filter(|p| p.id != default.id)
            .cloned()
            .collect();
        others.sort_by(|a, b| locale_compare(&a.name, &b.name));
        (default, others)
    }
}

pub(super) fn locale_compare(a: &str, b: &str) -> Ordering {
    oc_schema::collate::locale_compare(a, b)
}

/// The providers of location `key`: the local one, the OpenCode Console plugin's `console` provider (the default)
/// while the Console offers it, then what plugin `artifact` transforms make of them.
pub async fn providers(plugins: &crate::plugins::Plugins, key: &str) -> Providers {
    let mut native = Providers::default();
    if plugins.builtin_enabled(key, crate::console::config::PLUGIN_ID)
        && let Some(prompt) = crate::console::artifacts::offered(key)
    {
        native.list.push(Provider::console(prompt));
        native.selection = Some(crate::console::artifacts::PROVIDER_ID.into());
    }
    if !plugins.transforms(key, DOMAIN) {
        return native;
    }
    let mut input =
        json!({ "providers": native.list.iter().map(Provider::native_json).collect::<Vec<_>>() });
    if let Some(selection) = &native.selection {
        input["selection"] = json!(selection);
    }
    let out = plugins.transform(key, DOMAIN, input).await;
    let mut list: Vec<Provider> = out
        .get("providers")
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
        .filter_map(Provider::from_json)
        .collect();
    let selection = out
        .get("selection")
        .and_then(Value::as_str)
        .map(str::to_string);
    if list.is_empty() {
        return Providers {
            selection,
            ..Providers::default()
        };
    }
    // This server's own provider is never replaced, whatever a transform claims.
    if !list.iter().any(|p| p.id == LOCAL) {
        list.insert(0, Provider::local());
    }
    Providers { list, selection }
}

/// The `create_description` of `artifact_create` (`renderCreateDescription`).
pub fn create_description(providers: &Providers) -> String {
    let (default, others) = providers.prompts();
    let describe = |p: &Provider| {
        format!(
            "{} [{}; {}]",
            p.id,
            p.capabilities.join(", "),
            p.audiences.join(", ")
        )
    };
    let mut lines = vec![
        "Publish a new artifact to the default artifact provider or a named override.".to_string(),
        format!(
            "Default provider ({}): {}",
            describe(&default),
            default.prompt
        ),
    ];
    if !others.is_empty() {
        let list: Vec<String> = others.iter().map(describe).collect();
        lines.push(format!(
            "Other active providers (pass provider to override): {}.",
            list.join(", ")
        ));
    }
    lines.push(
        "Without artifact.json, every file is served as is. With it, only the assets folder is public: {\"assets\": \"dist\", \"spa\": true, \"server\": \"server.js\", \"bindings\": [{\"name\": \"DB\", \"kind\": \"sqlite\" | \"kv\" | \"blob\", \"migrations\": [\"migrations\"]}], \"crons\": [{\"schedule\": \"0 * * * *\", \"path\": \"/tasks/hourly\"}]}. Every key is optional, but name assets, server, or both, and keep them, migrations and artifact.json apart. A provider refuses what its capabilities lack."
            .to_string(),
    );
    lines.join("\n")
}
