//! v1 → v2 normalization (`packages/core/src/config/normalize.ts`).
//!
//! Every document (v1, v2 or mixed) goes through [`normalize`]. Malformed recognized values are
//! skipped individually with a diagnostic; diagnostics never contain values.

use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::decode::{Decode, js_numbers};
use crate::legacy;
use crate::schema::{
    Agent, Command, Enterprise, Media, ModelSelection, Plugin, Provider, Reference, Share,
    ToolOutput, UpdatePolicy, Warming, WebSearch, Worktree,
};
use oc_schema::types::PermissionRule;

mod migrate;
mod sections;
mod support;

use migrate::{
    diagnose_agent_unsupported, diagnose_selection_map, migrate_permissions, migrate_providers,
    migrate_tools,
};
use sections::{
    normalize_compaction, normalize_experimental, normalize_formatter, normalize_lsp,
    normalize_mcp, normalize_policies, normalize_skills, normalize_watcher,
};
use support::{
    canonical, decode_encoded, decode_list, decode_map, decode_value, is_array, is_record,
    merge_map, merge_maps, overlay, p, prefer, to_obj, unsupported_if_present,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DiagnosticKind {
    Conflict,
    Invalid,
    /// 2.4.1: a setting that no longer exists, dropped with a pointer to its replacement (logged as a warning).
    Removed,
    Unsupported,
}

impl DiagnosticKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            DiagnosticKind::Conflict => "conflict",
            DiagnosticKind::Invalid => "invalid",
            DiagnosticKind::Removed => "removed",
            DiagnosticKind::Unsupported => "unsupported",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Diagnostic {
    pub kind: DiagnosticKind,
    pub path: Vec<String>,
    pub message: &'static str,
}

impl Diagnostic {
    /// Log path: `"$"` for the root, otherwise `$.a.b.c`.
    pub fn log_path(&self) -> String {
        if self.path.first().map(String::as_str) == Some("$") {
            "$".into()
        } else {
            format!("$.{}", self.path.join("."))
        }
    }
}

pub const MSG_ROOT: &str = "rejected configuration because its root is not an object";
pub const MSG_INVALID: &str = "skipped malformed recognized value";
pub const MSG_CONFLICT: &str = "retained native value over legacy value";
pub const MSG_UNSUPPORTED: &str = "omitted unsupported legacy setting";
pub const MSG_UNSUPPORTED_MODEL: &str = "omitted unsupported legacy model reference";
pub const MSG_UNSUPPORTED_VARIANT: &str = "omitted unsupported legacy model variant";
/// 2.4.1 (#65296): `experimental.automations` and `experimental.schedules` became the top-level `automations`.
pub const MSG_REMOVED_AUTOMATIONS: &str =
    "Use the top-level automations setting. Automations are enabled by default.";
pub const MSG_ENABLED_ONLY_MCP: &str = "omitted enabled-only legacy MCP entry";

/// Result of [`normalize`].
#[derive(Debug, Clone, PartialEq)]
pub enum NormalizeResult {
    Normalized {
        encoded: Value,
        diagnostics: Vec<Diagnostic>,
    },
    Rejected {
        diagnostics: Vec<Diagnostic>,
    },
}

impl NormalizeResult {
    pub fn diagnostics(&self) -> &[Diagnostic] {
        match self {
            NormalizeResult::Normalized { diagnostics, .. }
            | NormalizeResult::Rejected { diagnostics } => diagnostics,
        }
    }
    pub fn encoded(&self) -> Option<&Value> {
        match self {
            NormalizeResult::Normalized { encoded, .. } => Some(encoded),
            NormalizeResult::Rejected { .. } => None,
        }
    }
}

const UNSUPPORTED_TOP_LEVEL: &[&str] = &["logLevel", "server", "subagent_depth", "layout"];
const UNSUPPORTED_EXPERIMENTAL: &[&str] = &[
    "disable_paste_summary",
    "batch_tool",
    "openTelemetry",
    "primary_tools",
    "continue_loop_on_deny",
];
const UNSUPPORTED_PROVIDER: &[&str] = &["id", "whitelist", "blacklist"];
const UNSUPPORTED_MODEL: &[&str] = &[
    "release_date",
    "attachment",
    "reasoning",
    "temperature",
    "experimental",
];

type Diags = Vec<Diagnostic>;
type Obj = Map<String, Value>;

/// Normalize one parsed configuration document.
pub fn normalize(input: &Value) -> NormalizeResult {
    let Some(input) = input.as_object() else {
        return NormalizeResult::Rejected {
            diagnostics: vec![Diagnostic {
                kind: DiagnosticKind::Invalid,
                path: p(&["$"]),
                message: MSG_ROOT,
            }],
        };
    };
    let mut owned = Value::Object(input.clone());
    js_numbers(&mut owned);
    let input = owned.as_object().unwrap();

    let mut d: Diags = Vec::new();
    let mut encoded = Obj::new();
    for key in UNSUPPORTED_TOP_LEVEL {
        unsupported_if_present(input, key, p(&[key]), &mut d);
    }

    let legacy_snapshots = input
        .get("snapshot")
        .and_then(|v| decode_encoded::<bool>(v, p(&["snapshot"]), &mut d));
    let legacy_update = input.get("autoupdate").and_then(|v| {
        decode_value(
            |v| match v {
                Value::Bool(_) => Some(v.clone()),
                Value::String(s) if s == "notify" => Some(v.clone()),
                _ => None,
            },
            v,
            p(&["autoupdate"]),
            &mut d,
        )
    });
    let native_update = input
        .get("update")
        .and_then(|v| decode_encoded::<UpdatePolicy>(v, p(&["update"]), &mut d));
    let legacy_share = input
        .get("autoshare")
        .and_then(|v| decode_value(Value::as_bool, v, p(&["autoshare"]), &mut d))
        .and_then(|b| b.then(|| json!("auto")));
    let legacy_media = input
        .get("attachment")
        .and_then(|v| decode_encoded::<Media>(v, p(&["attachment"]), &mut d));
    if let Some(m) = legacy_media {
        encoded.insert("media".into(), m);
    }
    if let Some(s) = legacy_snapshots {
        encoded.insert("snapshots".into(), s);
    }
    let migrated_update = match &legacy_update {
        Some(Value::Bool(false)) => Some(json!("disable")),
        Some(Value::String(_)) => Some(json!("notify")),
        Some(Value::Bool(true)) => Some(json!("auto")),
        _ => None,
    };
    if let Some(update) = prefer(migrated_update, native_update, p(&["update"]), &mut d) {
        encoded.insert("update".into(), update);
    }
    if let Some(share) = legacy_share {
        encoded.insert("share".into(), share);
    }

    // references
    let legacy_refs = decode_map(
        input.get("reference"),
        &p(&["reference"]),
        &mut d,
        decode_encoded::<Reference>,
    );
    let native_refs = decode_map(
        input.get("references"),
        &p(&["references"]),
        &mut d,
        decode_encoded::<Reference>,
    );
    let present = is_record(input.get("reference")) || is_record(input.get("references"));
    merge_map(
        &mut encoded,
        "references",
        to_obj(legacy_refs),
        to_obj(native_refs),
        present,
        &mut d,
    );

    // commands
    let legacy_commands = decode_map(
        input.get("command"),
        &p(&["command"]),
        &mut d,
        |v, path, d| decode_value(legacy::decode_command, v, path, d),
    );
    diagnose_selection_map(input.get("command"), &p(&["command"]), &mut d);
    let migrated_commands: Vec<(String, Value)> = legacy_commands
        .into_iter()
        .map(|(k, c)| (k, canonical::<Command>(legacy::migrate_command(&c))))
        .collect();
    let native_commands = decode_map(
        input.get("commands"),
        &p(&["commands"]),
        &mut d,
        decode_encoded::<Command>,
    );
    let present = is_record(input.get("command")) || is_record(input.get("commands"));
    merge_map(
        &mut encoded,
        "commands",
        to_obj(migrated_commands),
        to_obj(native_commands),
        present,
        &mut d,
    );

    // agents
    let mut legacy_agents = to_obj(
        decode_map(input.get("agent"), &p(&["agent"]), &mut d, |v, path, d| {
            decode_value(legacy::decode_agent, v, path, d)
        })
        .into_iter()
        .map(|(k, a)| (k, canonical::<Agent>(legacy::migrate_agent(&a))))
        .collect(),
    );
    let legacy_small_model = input.get("small_model").and_then(|v| {
        decode_value(
            |v| v.as_str().map(str::to_string),
            v,
            p(&["small_model"]),
            &mut d,
        )
    });
    let migrated_small_model = legacy::model_selection(legacy_small_model.as_deref(), None);
    if legacy_small_model.as_deref().is_some_and(|s| !s.is_empty())
        && migrated_small_model.is_none()
    {
        d.push(Diagnostic {
            kind: DiagnosticKind::Unsupported,
            path: p(&["small_model"]),
            message: MSG_UNSUPPORTED_MODEL,
        });
    }
    if let Some(model) = &migrated_small_model {
        let mut title = Obj::new();
        title.insert("model".into(), model.clone());
        if let Some(Value::Object(existing)) = legacy_agents.get("title") {
            for (k, v) in existing {
                title.insert(k.clone(), v.clone());
            }
        }
        legacy_agents.insert("title".into(), Value::Object(title));
    }
    let mode_agents = to_obj(
        decode_map(input.get("mode"), &p(&["mode"]), &mut d, |v, path, d| {
            decode_value(legacy::decode_agent, v, path, d)
        })
        .into_iter()
        .map(|(k, mut a)| {
            a.mode = Some("primary".into());
            (k, canonical::<Agent>(legacy::migrate_agent(&a)))
        })
        .collect(),
    );
    let migrated_agents = merge_maps(legacy_agents, mode_agents, &p(&["agents"]), &mut d);
    let native_agents = decode_map(
        input.get("agents"),
        &p(&["agents"]),
        &mut d,
        decode_encoded::<Agent>,
    );
    diagnose_agent_unsupported(input.get("agent"), &p(&["agent"]), &mut d);
    diagnose_agent_unsupported(input.get("mode"), &p(&["mode"]), &mut d);
    let present = migrated_small_model.is_some()
        || is_record(input.get("agent"))
        || is_record(input.get("mode"))
        || is_record(input.get("agents"));
    merge_map(
        &mut encoded,
        "agents",
        migrated_agents,
        to_obj(native_agents),
        present,
        &mut d,
    );

    // providers
    let legacy_providers = migrate_providers(input.get("provider"), &mut d);
    let native_providers = decode_map(
        input.get("providers"),
        &p(&["providers"]),
        &mut d,
        decode_encoded::<Provider>,
    );
    let present = is_record(input.get("provider")) || is_record(input.get("providers"));
    merge_map(
        &mut encoded,
        "providers",
        legacy_providers,
        to_obj(native_providers),
        present,
        &mut d,
    );

    // permissions
    let tool_rules = migrate_tools(input.get("tools"), &mut d);
    let permission_rules = migrate_permissions(input.get("permission"), &mut d);
    let native_permissions = decode_list(
        input.get("permissions"),
        &p(&["permissions"]),
        &mut d,
        decode_encoded::<PermissionRule>,
    );
    let mut permissions = tool_rules;
    permissions.extend(permission_rules);
    permissions.extend(native_permissions);
    if !permissions.is_empty() || is_array(input.get("permissions")) {
        encoded.insert("permissions".into(), Value::Array(permissions));
    }

    // plugins
    let legacy_plugins = decode_list(
        input.get("plugin"),
        &p(&["plugin"]),
        &mut d,
        |v, path, d| decode_value(legacy::decode_plugin_spec, v, path, d),
    );
    let native_plugins = decode_list(
        input.get("plugins"),
        &p(&["plugins"]),
        &mut d,
        decode_encoded::<Plugin>,
    );
    if !legacy_plugins.is_empty()
        || !native_plugins.is_empty()
        || is_array(input.get("plugin"))
        || is_array(input.get("plugins"))
    {
        let mut plugins = legacy_plugins;
        plugins.extend(native_plugins);
        encoded.insert("plugins".into(), Value::Array(plugins));
    }

    normalize_skills(input, &mut encoded, &mut d);
    normalize_mcp(input, &mut encoded, &mut d);
    normalize_compaction(input, &mut encoded, &mut d);
    normalize_policies(input, &mut encoded, &mut d);
    normalize_experimental(input, &mut encoded, &mut d);
    normalize_watcher(input, &mut encoded, &mut d);
    normalize_formatter(input, &mut encoded, &mut d);
    normalize_lsp(input, &mut encoded, &mut d);

    if let Some(model) = input
        .get("model")
        .and_then(|v| decode_value(ModelSelection::decode, v, p(&["model"]), &mut d))
    {
        let model = ModelSelection {
            provider_id: legacy::provider_id(&model.provider_id),
            ..model
        };
        let mut out = Obj::new();
        // `{ ...model, providerID }` keeps the decoded key order.
        out.insert("providerID".into(), json!(model.provider_id));
        out.insert("model".into(), json!(model.model));
        if let Some(v) = &model.variant {
            out.insert("variant".into(), json!(v));
        }
        encoded.insert("model".into(), Value::Object(out));
    }

    type Atomic = fn(&Value, Vec<String>, &mut Diags) -> Option<Value>;
    let native_atomic: [(&str, Atomic); 14] = [
        ("$schema", |v, p, d| decode_encoded::<String>(v, p, d)),
        ("shell", |v, p, d| decode_encoded::<String>(v, p, d)),
        ("default_agent", |v, p, d| decode_encoded::<String>(v, p, d)),
        ("share", |v, p, d| decode_encoded::<Share>(v, p, d)),
        ("enterprise", |v, p, d| {
            decode_encoded::<Enterprise>(v, p, d)
        }),
        ("username", |v, p, d| decode_encoded::<String>(v, p, d)),
        ("timezone", |v, p, d| decode_encoded::<String>(v, p, d)),
        ("automations", |v, p, d| decode_encoded::<bool>(v, p, d)),
        ("snapshots", |v, p, d| decode_encoded::<bool>(v, p, d)),
        ("media", |v, p, d| decode_encoded::<Media>(v, p, d)),
        ("tool_output", |v, p, d| {
            decode_encoded::<ToolOutput>(v, p, d)
        }),
        ("websearch", |v, p, d| decode_encoded::<WebSearch>(v, p, d)),
        ("worktree", |v, p, d| decode_encoded::<Worktree>(v, p, d)),
        ("warming", |v, p, d| decode_encoded::<Warming>(v, p, d)),
    ];
    for (key, f) in native_atomic {
        let Some(raw) = input.get(key) else { continue };
        let Some(value) = f(raw, p(&[key]), &mut d) else {
            continue;
        };
        overlay(&mut encoded, key, value, p(&[key]), &mut d);
    }

    let instructions = decode_list(
        input.get("instructions"),
        &p(&["instructions"]),
        &mut d,
        decode_encoded::<String>,
    );
    if !instructions.is_empty() || is_array(input.get("instructions")) {
        encoded.insert("instructions".into(), Value::Array(instructions));
    }

    NormalizeResult::Normalized {
        encoded: Value::Object(encoded),
        diagnostics: d,
    }
}
