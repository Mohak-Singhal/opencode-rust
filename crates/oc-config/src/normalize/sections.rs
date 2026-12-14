//! Per-key normalization passes: skills, MCP, compaction, policies, experimental, watcher,
//! formatter and LSP.

use serde_json::{Value, json};

use crate::decode::{non_negative_int, positive_int, record};
use crate::legacy;
use crate::schema::{
    Compaction, Experimental, Formatter, FormatterEntry, IdleTimeout, Lsp, LspEntry, McpServer,
    McpTimeout, Policy, Watcher,
};

use super::support::{
    canonical, decode_encoded, decode_encoded_with, decode_list, decode_map, decode_value, invalid,
    is_array, merge_maps, overlay, p, prefer, to_obj, unsupported_if_present, with,
};
use super::{
    Diagnostic, DiagnosticKind, Diags, MSG_ENABLED_ONLY_MCP, MSG_REMOVED_AUTOMATIONS, Obj,
    UNSUPPORTED_EXPERIMENTAL,
};

pub(super) fn normalize_skills(input: &Obj, encoded: &mut Obj, d: &mut Diags) {
    let Some(skills) = input.get("skills") else {
        return;
    };
    let string = |v: &Value, path: Vec<String>, d: &mut Diags| decode_encoded::<String>(v, path, d);
    if skills.is_array() {
        let list = decode_list(Some(skills), &p(&["skills"]), d, string);
        encoded.insert("skills".into(), Value::Array(list));
        return;
    }
    let Some(o) = record(skills) else {
        invalid(p(&["skills"]), d);
        return;
    };
    let mut list = decode_list(o.get("paths"), &p(&["skills", "paths"]), d, string);
    list.extend(decode_list(
        o.get("urls"),
        &p(&["skills", "urls"]),
        d,
        string,
    ));
    encoded.insert("skills".into(), Value::Array(list));
}

fn is_direct_legacy_mcp(value: &Value) -> bool {
    record(value).is_some_and(|o| {
        matches!(
            o.get("type").and_then(Value::as_str),
            Some("local") | Some("remote")
        )
    })
}

fn is_enabled_only_mcp(value: &Value) -> bool {
    record(value)
        .is_some_and(|o| !o.contains_key("type") && o.get("enabled").is_some_and(Value::is_boolean))
}

pub(super) fn normalize_mcp(input: &Obj, encoded: &mut Obj, d: &mut Diags) {
    let mut legacy_servers = Obj::new();
    let mut native_servers = Obj::new();
    let mut timeout = Obj::new();
    // V1 never applied this to connecting, unlike a per-server timeout.
    if let Some(Value::Object(experimental)) = input.get("experimental")
        && let Some(raw) = experimental.get("mcp_timeout")
        && let Some(value) =
            decode_encoded_with(positive_int, raw, p(&["experimental", "mcp_timeout"]), d)
    {
        timeout.insert("catalog".into(), value.clone());
        timeout.insert("execution".into(), value);
    }
    if let Some(mcp) = input.get("mcp") {
        match record(mcp) {
            None => invalid(p(&["mcp"]), d),
            Some(mcp) => {
                for (name, value) in mcp {
                    let path = p(&["mcp", name]);
                    if is_enabled_only_mcp(value) {
                        d.push(Diagnostic {
                            kind: DiagnosticKind::Unsupported,
                            path,
                            message: MSG_ENABLED_ONLY_MCP,
                        });
                        continue;
                    }
                    if name == "servers" && !is_direct_legacy_mcp(value) {
                        let value = &expand_server_timeouts(value);
                        for (key, server) in decode_map(Some(value), &path, d, |v, path, d| {
                            decode_encoded::<McpServer>(v, path, d)
                        }) {
                            native_servers.insert(key, server);
                        }
                        continue;
                    }
                    if name == "timeout" && !is_direct_legacy_mcp(value) {
                        let value = match value {
                            Value::Number(_) => legacy::migrate_mcp_timeout(value),
                            _ => value.clone(),
                        };
                        normalize_mcp_timeout(&value, &mut timeout, &path, d);
                        continue;
                    }
                    if let Some(server) = decode_value(legacy::decode_mcp, value, path, d) {
                        legacy_servers.insert(
                            name.clone(),
                            canonical::<McpServer>(legacy::migrate_mcp(&server)),
                        );
                    }
                }
            }
        }
    }
    let servers = merge_maps(legacy_servers, native_servers, &p(&["mcp", "servers"]), d);
    if servers.is_empty() && timeout.is_empty() {
        if let Some(Value::Object(m)) = input.get("mcp")
            && m.is_empty()
        {
            encoded.insert("mcp".into(), json!({}));
        }
        return;
    }
    let mut out = Obj::new();
    if !timeout.is_empty() {
        out.insert("timeout".into(), Value::Object(timeout));
    }
    if !servers.is_empty() {
        out.insert("servers".into(), Value::Object(servers));
    }
    encoded.insert("mcp".into(), Value::Object(out));
}

/// Native servers accept the V1 bare-number timeout so one V1-shaped field does not drop the whole server.
fn expand_server_timeouts(value: &Value) -> Value {
    let Some(servers) = record(value) else {
        return value.clone();
    };
    Value::Object(
        servers
            .iter()
            .map(|(name, server)| {
                let server = match record(server) {
                    Some(o) if o.get("timeout").is_some_and(Value::is_number) => {
                        let mut o = o.clone();
                        let timeout = legacy::migrate_mcp_timeout(&o["timeout"]);
                        o.insert("timeout".into(), timeout);
                        Value::Object(o)
                    }
                    _ => server.clone(),
                };
                (name.clone(), server)
            })
            .collect(),
    )
}

fn normalize_mcp_timeout(value: &Value, timeout: &mut Obj, path: &[String], d: &mut Diags) {
    let Some(o) = record(value) else {
        invalid(path.to_vec(), d);
        return;
    };
    let recognized: Vec<&str> = crate::schema::MCP_TIMEOUT_FIELDS
        .iter()
        .copied()
        .filter(|k| o.contains_key(*k))
        .collect();
    if !o.is_empty() && recognized.is_empty() {
        invalid(path.to_vec(), d);
        return;
    }
    for key in recognized {
        let leaf_path = with(path, key);
        let Some(leaf) = decode_encoded_with(positive_int, &o[key], leaf_path.clone(), d) else {
            continue;
        };
        overlay(timeout, key, leaf, leaf_path, d);
    }
    let _ = McpTimeout::default();
}

pub(super) fn normalize_compaction(input: &Obj, encoded: &mut Obj, d: &mut Diags) {
    let Some(compaction) = input.get("compaction") else {
        return;
    };
    let Some(c) = record(compaction) else {
        invalid(p(&["compaction"]), d);
        return;
    };
    unsupported_if_present(c, "tail_turns", p(&["compaction", "tail_turns"]), d);
    unsupported_if_present(c, "prune", p(&["compaction", "prune"]), d);
    let mut result = Obj::new();
    // 2.3.1: `background` decodes like `auto`, right after it.
    for key in ["auto", "background"] {
        if let Some(v) = c.get(key)
            && let Some(value) = decode_encoded::<bool>(v, p(&["compaction", key]), d)
        {
            result.insert(key.into(), value);
        }
    }
    let legacy_tokens = c.get("preserve_recent_tokens").and_then(|v| {
        decode_encoded_with(
            non_negative_int,
            v,
            p(&["compaction", "preserve_recent_tokens"]),
            d,
        )
    });
    let native_keep = c.get("keep").and_then(record);
    if c.contains_key("keep") && native_keep.is_none() {
        invalid(p(&["compaction", "keep"]), d);
    }
    let native_tokens = native_keep.and_then(|k| k.get("tokens")).and_then(|v| {
        decode_encoded_with(non_negative_int, v, p(&["compaction", "keep", "tokens"]), d)
    });
    if let Some(tokens) = prefer(
        legacy_tokens,
        native_tokens,
        p(&["compaction", "keep", "tokens"]),
        d,
    ) {
        result.insert("keep".into(), json!({ "tokens": tokens }));
    }
    let legacy_buffer = c
        .get("reserved")
        .and_then(|v| decode_encoded_with(non_negative_int, v, p(&["compaction", "reserved"]), d));
    let native_buffer = c.get("buffer").and_then(|v| {
        decode_encoded_with(
            crate::schema::CompactionBuffer::decode,
            v,
            p(&["compaction", "buffer"]),
            d,
        )
    });
    if let Some(buffer) = prefer(
        legacy_buffer,
        native_buffer,
        p(&["compaction", "buffer"]),
        d,
    ) {
        result.insert("buffer".into(), buffer);
    }
    if !result.is_empty() || c.is_empty() {
        encoded.insert("compaction".into(), Value::Object(result));
    }
    let _ = Compaction::default();
}

struct ProviderList {
    present: bool,
    non_empty: bool,
    values: Vec<String>,
}

fn decode_provider_list(input: &Obj, key: &str, d: &mut Diags) -> ProviderList {
    let Some(value) = input.get(key) else {
        return ProviderList {
            present: false,
            non_empty: false,
            values: vec![],
        };
    };
    let Some(items) = value.as_array() else {
        invalid(p(&[key]), d);
        return ProviderList {
            present: true,
            non_empty: true,
            values: vec![],
        };
    };
    ProviderList {
        present: true,
        non_empty: !items.is_empty(),
        values: decode_list(Some(value), &p(&[key]), d, |v, path, d| {
            decode_value(|v| v.as_str().map(str::to_string), v, path, d)
        }),
    }
}

// V1 provider lists and `experimental.policies` stay supported and merge into
// top-level `policies`; within a document, later sources win ties.
pub(super) fn normalize_policies(input: &Obj, encoded: &mut Obj, d: &mut Diags) {
    let mut generated: Vec<Value> = Vec::new();
    let enabled = decode_provider_list(input, "enabled_providers", d);
    if enabled.present && (!enabled.non_empty || !enabled.values.is_empty()) {
        generated.push(json!({ "action": "provider.use", "resource": "*", "effect": "deny" }));
        for resource in &enabled.values {
            generated.push(
                json!({ "action": "provider.use", "resource": legacy::provider_id(resource), "effect": "allow" }),
            );
        }
    }
    let disabled = decode_provider_list(input, "disabled_providers", d);
    for resource in &disabled.values {
        generated
            .push(json!({ "action": "provider.use", "resource": legacy::provider_id(resource), "effect": "deny" }));
    }
    let policy = |v: &Value, path: Vec<String>, d: &mut Diags| decode_encoded::<Policy>(v, path, d);
    let experimental = match input.get("experimental") {
        Some(Value::Object(e)) => decode_list(
            e.get("policies"),
            &p(&["experimental", "policies"]),
            d,
            policy,
        ),
        _ => vec![],
    };
    let native = decode_list(input.get("policies"), &p(&["policies"]), d, policy);
    let experimental_array =
        matches!(input.get("experimental"), Some(Value::Object(e)) if is_array(e.get("policies")));
    if !generated.is_empty()
        || !experimental.is_empty()
        || !native.is_empty()
        || is_array(input.get("policies"))
        || experimental_array
    {
        generated.extend(experimental);
        generated.extend(native);
        encoded.insert("policies".into(), Value::Array(generated));
    }
}

pub(super) fn normalize_experimental(input: &Obj, encoded: &mut Obj, d: &mut Diags) {
    let mut result = Obj::new();
    if let Some(experimental) = input.get("experimental") {
        match record(experimental) {
            None => invalid(p(&["experimental"]), d),
            Some(e) => {
                for key in UNSUPPORTED_EXPERIMENTAL {
                    unsupported_if_present(e, key, p(&["experimental", key]), d);
                }
                // 2.4.1 (#65296): the automations flag and its old name are gone; the top-level `automations` replaces
                // them, so their values are dropped with a warning.
                for key in ["automations", "schedules"] {
                    if e.contains_key(key) {
                        d.push(Diagnostic {
                            kind: DiagnosticKind::Removed,
                            path: p(&["experimental", key]),
                            message: MSG_REMOVED_AUTOMATIONS,
                        });
                    }
                }
                // 2.4.1: every `ConfigExperimental.Info` field in schema order (`policies` merges into top-level
                // `policies` in normalize_policies). `codemode_vm` is a deprecated, ignored key; the retired
                // `codemodeVm` alias and retired flags (`background_compaction`, `shell_timeout_background`) are
                // dropped without a word, including `mcp_events` (2.4.1 enables MCP Events by default).
                let booleans = ["portable_shell_scanner", "codemode_vm", "all_flags"]
                    .into_iter()
                    .chain(crate::flag::REGISTRY.iter().map(|(key, _)| *key));
                for key in booleans {
                    if let Some(v) = e.get(key)
                        && let Some(value) = decode_encoded::<bool>(v, p(&["experimental", key]), d)
                    {
                        result.insert(key.into(), value);
                    }
                }
                if let Some(v) = e.get("video_generate")
                    && let Some(value) = decode_encoded::<crate::schema::VideoGenerate>(
                        v,
                        p(&["experimental", "video_generate"]),
                        d,
                    )
                {
                    result.insert("video_generate".into(), value);
                }
                if let Some(v) = e.get("part_rows")
                    && let Some(value) =
                        decode_encoded::<bool>(v, p(&["experimental", "part_rows"]), d)
                {
                    result.insert("part_rows".into(), value);
                }
                if let Some(v) = e.get("image_generate")
                    && let Some(value) = decode_encoded::<crate::schema::ImageGenerate>(
                        v,
                        p(&["experimental", "image_generate"]),
                        d,
                    )
                {
                    result.insert("image_generate".into(), value);
                }
                if let Some(v) = e.get("subagent_depth")
                    && let Some(value) = decode_encoded_with(
                        non_negative_int,
                        v,
                        p(&["experimental", "subagent_depth"]),
                        d,
                    )
                {
                    result.insert("subagent_depth".into(), value);
                }
                if let Some(v) = e.get("location_idle_timeout")
                    && let Some(value) = decode_encoded::<IdleTimeout>(
                        v,
                        p(&["experimental", "location_idle_timeout"]),
                        d,
                    )
                {
                    result.insert("location_idle_timeout".into(), value);
                }
            }
        }
    }
    let empty_input = matches!(input.get("experimental"), Some(Value::Object(e)) if e.is_empty());
    if !result.is_empty() || empty_input {
        encoded.insert("experimental".into(), Value::Object(result));
    }
    let _ = Experimental::default();
}

pub(super) fn normalize_watcher(input: &Obj, encoded: &mut Obj, d: &mut Diags) {
    let Some(watcher) = input.get("watcher") else {
        return;
    };
    let Some(w) = record(watcher) else {
        invalid(p(&["watcher"]), d);
        return;
    };
    let ignore = decode_list(
        w.get("ignore"),
        &p(&["watcher", "ignore"]),
        d,
        decode_encoded::<String>,
    );
    let value = if !ignore.is_empty() || is_array(w.get("ignore")) {
        json!({ "ignore": ignore })
    } else {
        json!({})
    };
    encoded.insert("watcher".into(), value);
    let _ = Watcher::default();
}

pub(super) fn normalize_formatter(input: &Obj, encoded: &mut Obj, d: &mut Diags) {
    let Some(formatter) = input.get("formatter") else {
        return;
    };
    if formatter.is_boolean() {
        if let Some(v) = decode_encoded::<Formatter>(formatter, p(&["formatter"]), d) {
            encoded.insert("formatter".into(), v);
        }
        return;
    }
    let entries = decode_map(Some(formatter), &p(&["formatter"]), d, |v, path, d| {
        decode_encoded::<FormatterEntry>(v, path, d)
    });
    if let Some(o) = record(formatter)
        && (o.is_empty() || !entries.is_empty())
    {
        encoded.insert("formatter".into(), Value::Object(to_obj(entries)));
    }
}

pub(super) fn normalize_lsp(input: &Obj, encoded: &mut Obj, d: &mut Diags) {
    let Some(lsp) = input.get("lsp") else { return };
    if lsp.is_boolean() {
        if let Some(v) = decode_encoded::<Lsp>(lsp, p(&["lsp"]), d) {
            encoded.insert("lsp".into(), v);
        }
        return;
    }
    let entries = decode_map(Some(lsp), &p(&["lsp"]), d, |v, path, d| {
        decode_encoded::<LspEntry>(v, path, d)
    });
    if let Some(o) = record(lsp)
        && (o.is_empty() || !entries.is_empty())
    {
        encoded.insert("lsp".into(), Value::Object(to_obj(entries)));
    }
}
