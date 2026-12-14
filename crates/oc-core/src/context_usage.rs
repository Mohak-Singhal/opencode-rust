//! Session context usage (`core/src/session/context-usage.ts`): per-step provider-delta
//! occupancy buckets for a session's active epoch (`get`) and a wire-ordered raw index
//! of the same epoch (`raw`), behind the `experimental.session.contextUsage` /
//! `experimental.session.contextRaw` operations.
//!
//! Messages are projected from the stored JSON rows (parts folded in, media refs kept
//! and described from the blob table, exactly like upstream's
//! `decodeMessageRowsWithRefs`), and the wire shapes mirror
//! `session/runner/to-llm-message.ts`.

use std::collections::{HashMap, HashSet};

use rusqlite::OptionalExtension;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use oc_schema::types::ModelRef;
use oc_storage::Database;

pub use crate::context_usage_classify::{
    BucketID, GlobalPaths, bucket_for_source, classify_synthetic, classify_tool_call,
    estimate_tokens, is_global_agents_path, js_len, prompt_chars_per_token, route_system_update,
};

mod attribution;
mod loading;
mod wire;

use attribution::*;
pub use loading::{get, raw};
use wire::*;

#[derive(Debug)]
pub enum Error {
    /// `SessionErrors.NotFoundError`.
    NotFound(String),
    /// `SessionErrors.MessageDecodeError`.
    MessageDecode(String),
    Other(anyhow::Error),
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Error::NotFound(id) => write!(f, "Session not found: {id}"),
            Error::MessageDecode(id) => write!(f, "Failed to decode session message {id}"),
            Error::Other(e) => write!(f, "{e}"),
        }
    }
}

impl std::error::Error for Error {}

impl From<anyhow::Error> for Error {
    fn from(e: anyhow::Error) -> Self {
        Error::Other(e)
    }
}

pub type Result<T> = std::result::Result<T, Error>;

// ---------------------------------------------------------------------------------------------
// Output schema (`schema/src/session-context-usage.ts`)

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ItemRefKind {
    System,
    Tools,
    Instruction,
    Message,
    Part,
    Compaction,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ItemRef {
    pub kind: ItemRefKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source: Option<String>,
    #[serde(rename = "messageID", default, skip_serializing_if = "Option::is_none")]
    pub message_id: Option<String>,
    #[serde(rename = "partID", default, skip_serializing_if = "Option::is_none")]
    pub part_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub index: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(rename = "toolName", default, skip_serializing_if = "Option::is_none")]
    pub tool_name: Option<String>,
}

impl ItemRef {
    fn new(kind: ItemRefKind) -> Self {
        Self {
            kind,
            source: None,
            message_id: None,
            part_id: None,
            index: None,
            name: None,
            tool_name: None,
        }
    }
    fn system(source: &str) -> Self {
        Self {
            source: Some(source.to_string()),
            ..Self::new(ItemRefKind::System)
        }
    }
    fn instruction(source: &str, name: Option<String>) -> Self {
        Self {
            source: Some(source.to_string()),
            name,
            ..Self::new(ItemRefKind::Instruction)
        }
    }
    fn message(
        message_id: &str,
        index: Option<i64>,
        name: Option<String>,
        source: Option<String>,
    ) -> Self {
        Self {
            message_id: Some(message_id.to_string()),
            index,
            name,
            source,
            ..Self::new(ItemRefKind::Message)
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PromptPart {
    pub label: String,
    pub source: String,
    pub chars: i64,
    pub tokens: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PromptSource {
    Live,
    Estimated,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Prompt {
    pub source: PromptSource,
    pub system: Vec<PromptPart>,
    pub tools: Vec<PromptPart>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Window {
    pub measured: i64,
    pub limit: i64,
    #[serde(
        rename = "compactionTrigger",
        default,
        skip_serializing_if = "Option::is_none"
    )]
    pub compaction_trigger: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reserve: Option<i64>,
    #[serde(rename = "lastOutput")]
    pub last_output: i64,
    #[serde(rename = "lastReasoning")]
    pub last_reasoning: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelRef>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize, Deserialize)]
pub struct CacheTokens {
    pub input: i64,
    #[serde(rename = "cacheRead")]
    pub cache_read: i64,
    #[serde(rename = "cacheWrite")]
    pub cache_write: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Cache {
    pub last: CacheTokens,
    pub session: CacheTokens,
    pub misses: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct MediaDim {
    pub width: i64,
    pub height: i64,
    pub mime: String,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Media {
    pub count: i64,
    pub bytes: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dims: Option<Vec<MediaDim>>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BucketItem {
    pub id: String,
    pub label: String,
    pub tokens: i64,
    pub chars: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub r#ref: Option<ItemRef>,
    #[serde(rename = "inTok", default, skip_serializing_if = "Option::is_none")]
    pub in_tok: Option<i64>,
    #[serde(rename = "outTok", default, skip_serializing_if = "Option::is_none")]
    pub out_tok: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Bucket {
    pub id: BucketID,
    pub tokens: i64,
    pub count: i64,
    pub items: Vec<BucketItem>,
    #[serde(rename = "inTok", default, skip_serializing_if = "Option::is_none")]
    pub in_tok: Option<i64>,
    #[serde(rename = "outTok", default, skip_serializing_if = "Option::is_none")]
    pub out_tok: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Step {
    pub seq: i64,
    #[serde(rename = "messageID")]
    pub message_id: String,
    pub prompt: i64,
    pub input: i64,
    pub output: i64,
    pub reasoning: i64,
    #[serde(rename = "cacheRead")]
    pub cache_read: i64,
    #[serde(rename = "cacheWrite")]
    pub cache_write: i64,
    pub delta: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub primary: Option<BucketID>,
    pub label: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Info {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "throughSeq")]
    pub through_seq: i64,
    pub compacted: bool,
    #[serde(rename = "compactionCount")]
    pub compaction_count: i64,
    #[serde(rename = "estimatedTotal")]
    pub estimated_total: i64,
    pub window: Window,
    pub cache: Cache,
    pub media: Media,
    pub prompt: Prompt,
    pub buckets: Vec<Bucket>,
    pub steps: Vec<Step>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RawSlot {
    System,
    Tools,
    #[default]
    Messages,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RawRole {
    System,
    Tools,
    #[default]
    User,
    Assistant,
    Tool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RawPart {
    pub index: i64,
    pub slot: RawSlot,
    pub wire: String,
    pub role: RawRole,
    pub category: BucketID,
    pub title: String,
    pub chars: i64,
    pub tokens: i64,
    #[serde(rename = "offsetTokens")]
    pub offset_tokens: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub r#ref: Option<ItemRef>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub text: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct RawInfo {
    #[serde(rename = "sessionID")]
    pub session_id: String,
    #[serde(rename = "throughSeq")]
    pub through_seq: i64,
    pub source: PromptSource,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<ModelRef>,
    #[serde(rename = "measuredPrompt")]
    pub measured_prompt: i64,
    pub parts: Vec<RawPart>,
}

// ---------------------------------------------------------------------------------------------
// Inputs

#[derive(Debug, Clone)]
pub struct LiveTool {
    pub name: String,
    pub description: String,
    pub input_schema: Value,
}

/// The live selection (`SessionContext.select`): the agent, its rendered instructions and
/// tool definitions, as the mounted location would send them.
#[derive(Debug, Clone)]
pub struct LivePrompt {
    pub agent_id: String,
    pub agent_system: Option<String>,
    /// `Instructions.renderInitial` parts `(key, text)`.
    pub rendered: Vec<(String, String)>,
    pub tools: Vec<LiveTool>,
}

/// The catalog facts context usage reads (`Model.Service.get`).
#[derive(Debug, Clone)]
pub struct ModelLite {
    pub name: String,
    pub limit_context: i64,
    pub limit_input: Option<i64>,
}

pub type CatalogLookup<'a> = &'a dyn Fn(&ModelRef) -> Option<ModelLite>;

pub struct Input {
    pub session_id: String,
    pub top_items: Option<i64>,
    pub include_text: bool,
}

pub struct RawInput {
    pub session_id: String,
    pub include_prompt: bool,
}

// ---------------------------------------------------------------------------------------------
// Small helpers (context-usage.ts top-levels)

#[cfg(test)]
mod tests {
    use super::*;

    const T0: i64 = 1_700_000_000_000;
    const CLAUDE: &str = r#"{"id":"claude-sonnet-4","providerID":"anthropic"}"#;

    fn paths() -> GlobalPaths {
        GlobalPaths {
            home: "/home/dev".into(),
            config: "/home/dev/.config/opencode".into(),
        }
    }

    fn seed_session(db: &Database, id: &str) {
        db.with(|c| {
            c.execute(
                "INSERT OR IGNORE INTO project (id, worktree, time_created, time_updated, sandboxes) \
                 VALUES ('global', '/project', 0, 0, '[]')",
                [],
            )?;
            c.execute(
                "INSERT INTO session_v2 (id, project_id, slug, directory, version, model, time_created, time_updated) \
                 VALUES (?, 'global', ?, '/project', 'test', ?, 0, 0)",
                rusqlite::params![id, id, CLAUDE],
            )?;
            Ok(())
        })
        .unwrap();
    }

    fn insert_msg(db: &Database, sid: &str, seq: i64, id: &str, kind: &str, data: Value) {
        db.with(|c| {
            c.execute(
                "INSERT INTO session_message (id, session_id, type, seq, time_created, time_updated, data) \
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
                rusqlite::params![id, sid, kind, seq, T0 + seq, T0 + seq, data.to_string()],
            )?;
            Ok(())
        })
        .unwrap();
    }

    fn seed_blob(
        db: &Database,
        sid: &str,
        mid: &str,
        seq: i64,
        mime: &str,
        bytes: i64,
        dims: Option<(i64, i64)>,
    ) -> String {
        use sha2::Digest;
        let raw = format!("blob-{mime}-{bytes}-{seq}");
        let hash: String = sha2::Sha256::digest(raw.as_bytes())
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        db.with(|c| {
            c.execute(
                "INSERT OR IGNORE INTO blob (hash, mime, bytes, width, height, data, time_created) \
                 VALUES (?, ?, ?, ?, ?, ?, ?)",
                rusqlite::params![
                    hash,
                    mime,
                    bytes,
                    dims.map(|d| d.0),
                    dims.map(|d| d.1),
                    raw.as_bytes(),
                    T0
                ],
            )?;
            c.execute(
                "INSERT OR IGNORE INTO blob_ref (session_id, message_id, hash, seq) VALUES (?, ?, ?, ?)",
                rusqlite::params![sid, mid, hash, seq],
            )?;
            Ok(())
        })
        .unwrap();
        format!("media:{hash}")
    }

    fn bucket(info: &Info, id: BucketID) -> Option<&Bucket> {
        info.buckets.iter().find(|b| b.id == id)
    }

    /// Port of session-context-usage.test.ts "computes unscaled buckets, tool call+result
    /// merges, cache misses, topItems, and 1:1 ItemRef alignment".
    #[test]
    fn context_usage_computes_unscaled_buckets_merges_and_cache_misses() {
        let db = Database::memory().unwrap();
        seed_session(&db, "ses_slim_core");
        let inst_files = json!([
            {"path": "/home/dev/.config/opencode/AGENTS.md", "content": "Global rules: be concise."},
            {"path": "/project/AGENTS.md", "content": "Local rules: keep PRs small."},
        ]);
        db.with(|c| {
            c.execute(
                "INSERT INTO instruction_blob (hash, value) VALUES ('h-inst', ?)",
                [inst_files.to_string()],
            )?;
            c.execute(
                "INSERT INTO instruction_blob (hash, value) VALUES ('h-cm', ?)",
                [r#"{"catalog":"execute(code)"}"#],
            )?;
            c.execute(
                "INSERT INTO instruction_state (session_id, epoch_start, through_seq, initial_values, current_values) \
                 VALUES ('ses_slim_core', 1, 1, ?, ?)",
                rusqlite::params![
                    r#"{"core/instructions":"h-inst","core/codemode":"h-cm"}"#,
                    r#"{"core/instructions":"h-inst","core/codemode":"h-cm"}"#
                ],
            )?;
            Ok(())
        })
        .unwrap();
        insert_msg(
            &db,
            "ses_slim_core",
            1,
            "msg_u1",
            "user",
            json!({
                "text": "Run a quick inspection.",
                "skills": [
                    {"id": "sk_empty", "name": "empty"},
                    {"id": "sk_audit", "name": "audit", "text": "Always verify token math."},
                ],
                "time": {"created": T0},
            }),
        );
        insert_msg(
            &db,
            "ses_slim_core",
            2,
            "msg_sys1",
            "system",
            json!({
                "text": "<system-update>Catalog refreshed.</system-update>",
                "metadata": {"instructionSources": ["core/codemode", "core/skill-guidance"]},
                "time": {"created": T0 + 1},
            }),
        );
        let tool =
            |id: &str, name: &str, input: Value, content_text: String, metadata: Option<Value>| {
                let mut state = json!({
                    "status": "completed",
                    "input": input,
                    "content": [{"type": "text", "text": content_text}],
                });
                if let Some(m) = metadata {
                    state["metadata"] = m;
                }
                json!({
                    "type": "tool",
                    "id": id,
                    "name": name,
                    "state": state,
                    "time": {"created": T0 + 2, "ran": T0 + 3, "completed": T0 + 4},
                })
            };
        insert_msg(
            &db,
            "ses_slim_core",
            3,
            "msg_a1",
            "assistant",
            json!({
                "agent": "build",
                "model": {"id": "claude-sonnet-4", "providerID": "anthropic"},
                "finish": "tool-calls",
                "tokens": {"input": 200, "output": 120, "reasoning": 300, "cache": {"read": 800, "write": 100}},
                "content": [
                    {"type": "reasoning", "text": "", "native": {"signature": "enc_sig"}},
                    tool("call_cm1", "execute", json!({"code": "return await tools.custom.ping()"}), "pong ".repeat(40), Some(json!({"toolCalls": [{"tool": "custom.ping", "input": {}}]}))),
                    tool("call_r1", "read", json!({"path": "a.ts"}), "alpha ".repeat(30), None),
                    tool("call_r2", "read", json!({"path": "b.ts"}), "beta ".repeat(50), None),
                ],
                "time": {"created": T0 + 2, "completed": T0 + 5},
            }),
        );
        insert_msg(
            &db,
            "ses_slim_core",
            4,
            "msg_a2",
            "assistant",
            json!({
                "agent": "build",
                "model": {"id": "claude-sonnet-4", "providerID": "anthropic"},
                "finish": "stop",
                "tokens": {"input": 1600, "output": 90, "reasoning": 0, "cache": {"read": 200, "write": 200}},
                "content": [{"type": "text", "text": "All done!"}],
                "time": {"created": T0 + 6, "completed": T0 + 7},
            }),
        );

        let usage = get(
            &db,
            &paths(),
            Input {
                session_id: "ses_slim_core".into(),
                top_items: Some(1),
                include_text: false,
            },
            None,
            None,
            None,
        )
        .unwrap();
        let raw = raw(
            &db,
            &paths(),
            RawInput {
                session_id: "ses_slim_core".into(),
                include_prompt: true,
            },
            None,
            None,
        )
        .unwrap();

        assert_eq!(usage.prompt.source, PromptSource::Estimated);
        assert_eq!(usage.through_seq, 4);
        assert!(!usage.compacted);
        assert_eq!(usage.window.measured, 2000);
        assert_eq!(usage.window.limit, 0);
        assert_eq!(usage.window.last_output, 90);
        assert_eq!(
            usage.estimated_total,
            usage.buckets.iter().map(|b| b.tokens).sum::<i64>()
        );
        assert_eq!(usage.cache.misses, 1);
        assert_eq!(
            usage.cache.last,
            CacheTokens {
                input: 1600,
                cache_read: 200,
                cache_write: 200
            }
        );
        assert_eq!(
            usage.cache.session,
            CacheTokens {
                input: 1800,
                cache_read: 1000,
                cache_write: 300
            }
        );
        assert_eq!(usage.steps.len(), 2);
        assert_eq!(usage.steps[0].seq, 3);
        assert_eq!(usage.steps[1].delta, 900);

        assert!(bucket(&usage, BucketID::AgentsGlobal).is_some_and(|b| b.tokens > 0));
        assert!(bucket(&usage, BucketID::AgentsLocal).is_some_and(|b| b.tokens > 0));

        let reasoning_raw: i64 = raw
            .parts
            .iter()
            .filter(|p| p.category == BucketID::Reasoning)
            .map(|p| p.tokens)
            .sum();
        assert_eq!(reasoning_raw, 300);
        assert!(bucket(&usage, BucketID::Reasoning).is_some_and(|b| b.tokens > 300));

        let files = bucket(&usage, BucketID::Files).unwrap();
        assert_eq!(files.count, 2);
        assert_eq!(files.items.len(), 1);
        assert_eq!(files.items[0].label, "b.ts");

        let cm = bucket(&usage, BucketID::Codemode).unwrap();
        assert_eq!(cm.count, 1);
        assert!(cm.in_tok.unwrap_or(0) > 0 && cm.out_tok.unwrap_or(0) > 0);
        assert_eq!(cm.in_tok.unwrap() + cm.out_tok.unwrap(), cm.tokens);
        let cm_ref = cm.items[0].r#ref.clone().unwrap();
        assert_eq!(cm_ref.kind, ItemRefKind::Part);
        assert_eq!(cm_ref.message_id.as_deref(), Some("msg_a1"));
        assert_eq!(cm_ref.part_id.as_deref(), Some("call_cm1"));
        assert_eq!(cm_ref.tool_name.as_deref(), Some("execute"));
        assert_eq!(
            raw.parts
                .iter()
                .filter(|p| p
                    .r#ref
                    .as_ref()
                    .is_some_and(|r| r.part_id.as_deref() == Some("call_cm1")))
                .count(),
            2
        );

        assert!(raw.parts.iter().any(|p| {
            p.r#ref
                .as_ref()
                .is_some_and(|r| r.message_id.as_deref() == Some("msg_a2"))
        }));
        let mut off = 0i64;
        for p in &raw.parts {
            assert_eq!(p.offset_tokens, off);
            off += p.tokens;
        }
        for b in &usage.buckets {
            for it in &b.items {
                if let Some(r) = &it.r#ref {
                    assert!(
                        raw.parts.iter().any(|p| p.r#ref.as_ref() == Some(r)),
                        "bucket item ref {r:?} has a raw part"
                    );
                }
            }
        }
        let v = serde_json::to_value(&usage).unwrap();
        assert_eq!(v["sessionID"], "ses_slim_core");
        assert_eq!(v["throughSeq"], 4);
        assert_eq!(v["window"]["lastOutput"], 90);
    }

    /// Port of session-context-usage.test.ts "sizes zero-blob FileRef image/pdf/audio/video
    /// attachments and tool refs via estimateMedia" (adapted: no blob-hydration spy exists
    /// in Rust; the refs-kept path is what upstream's spy guards).
    #[test]
    fn context_usage_sizes_blob_ref_media_via_estimate_media() {
        let db = Database::memory().unwrap();
        seed_session(&db, "ses_slim_media");
        let img_uri = seed_blob(
            &db,
            "ses_slim_media",
            "msg_u1",
            1,
            "image/png",
            12_000,
            Some((800, 600)),
        );
        let aud_uri = seed_blob(
            &db,
            "ses_slim_media",
            "msg_u1",
            1,
            "audio/mpeg",
            65_000,
            None,
        );
        let vid_uri = seed_blob(
            &db,
            "ses_slim_media",
            "msg_a1",
            2,
            "video/mp4",
            1_500_000,
            None,
        );
        insert_msg(
            &db,
            "ses_slim_media",
            1,
            "msg_u1",
            "user",
            json!({
                "text": "Check media.",
                "files": [
                    {"mime": "application/octet-stream", "name": "skip.bin", "data": "eA==", "source": {"type": "inline"}},
                    {"mime": "image/png", "name": "shot.png", "uri": img_uri, "source": {"type": "inline"}},
                    {"mime": "audio/mpeg", "name": "clip.mp3", "uri": aud_uri, "source": {"type": "inline"}},
                ],
                "time": {"created": T0},
            }),
        );
        insert_msg(
            &db,
            "ses_slim_media",
            2,
            "msg_a1",
            "assistant",
            json!({
                "agent": "build",
                "model": {"id": "claude-sonnet-4", "providerID": "anthropic"},
                "finish": "tool-calls",
                "tokens": {"input": 500, "output": 40, "reasoning": 0, "cache": {"read": 0, "write": 0}},
                "content": [{
                    "type": "tool",
                    "id": "call_vid",
                    "name": "read",
                    "state": {
                        "status": "completed",
                        "input": {"path": "demo.mp4"},
                        "content": [{"type": "file", "mime": "video/mp4", "name": "demo.mp4", "uri": vid_uri}],
                    },
                    "time": {"created": T0 + 1, "ran": T0 + 2, "completed": T0 + 3},
                }],
                "time": {"created": T0 + 1, "completed": T0 + 4},
            }),
        );
        insert_msg(
            &db,
            "ses_slim_media",
            3,
            "msg_a2",
            "assistant",
            json!({
                "agent": "build",
                "model": {"id": "claude-sonnet-4", "providerID": "anthropic"},
                "finish": "stop",
                "tokens": {"input": 600, "output": 20, "reasoning": 0, "cache": {"read": 4000, "write": 0}},
                "content": [{"type": "text", "text": "Looks good."}],
                "time": {"created": T0 + 5, "completed": T0 + 6},
            }),
        );

        let usage = get(
            &db,
            &paths(),
            Input {
                session_id: "ses_slim_media".into(),
                top_items: None,
                include_text: false,
            },
            None,
            None,
            None,
        )
        .unwrap();
        let raw = raw(
            &db,
            &paths(),
            RawInput {
                session_id: "ses_slim_media".into(),
                include_prompt: false,
            },
            None,
            None,
        )
        .unwrap();
        let expected = estimate_media("image/png", ceil_div(12_000, 3) * 4)
            + estimate_media("audio/mpeg", ceil_div(65_000, 3) * 4)
            + estimate_media("video/mp4", ceil_div(1_500_000, 3) * 4);
        assert_eq!(usage.media.count, 3);
        assert_eq!(usage.media.bytes, 12_000 + 65_000 + 1_500_000);
        assert_eq!(
            usage.media.dims,
            Some(vec![MediaDim {
                width: 800,
                height: 600,
                mime: "image/png".into(),
            }])
        );
        assert_eq!(
            raw.parts
                .iter()
                .filter(|p| p.category == BucketID::Media)
                .map(|p| p.tokens)
                .sum::<i64>(),
            expected
        );
        assert!(bucket(&usage, BucketID::Media).is_some_and(|b| b.tokens > 0));
    }

    /// Port of session-context-usage.test.ts "respects compaction boundary, hydrates keepID
    /// recent text, and matches live prompt toolsJson length" (adapted: the live selection
    /// is supplied directly instead of through a mocked SessionContext service).
    #[test]
    fn context_usage_compaction_boundary_live_prompt_and_tools_text() {
        let db = Database::memory().unwrap();
        seed_session(&db, "ses_slim_live_comp");
        insert_msg(
            &db,
            "ses_slim_live_comp",
            1,
            "msg_old",
            "user",
            json!({"text": "Ancient pre-compaction message.", "time": {"created": T0}}),
        );
        insert_msg(
            &db,
            "ses_slim_live_comp",
            2,
            "msg_kept",
            "user",
            json!({"text": "Kept tail note for recent-context.", "time": {"created": T0 + 1}}),
        );
        insert_msg(
            &db,
            "ses_slim_live_comp",
            3,
            "msg_cmp",
            "compaction",
            json!({
                "status": "completed",
                "reason": "auto",
                "summary": "Earlier work completed.",
                "metadata": {"keepID": "msg_kept"},
                "time": {"created": T0 + 2},
            }),
        );
        insert_msg(
            &db,
            "ses_slim_live_comp",
            4,
            "msg_u2",
            "user",
            json!({"text": "Continue.", "time": {"created": T0 + 3}}),
        );

        let live = LivePrompt {
            agent_id: "build".into(),
            agent_system: None,
            rendered: vec![(
                "core/instructions".into(),
                "Instructions from: /home/dev/.config/opencode/AGENTS.md\nGlobal\n\nInstructions from: /project/AGENTS.md\nLocal".into(),
            )],
            tools: vec![
                LiveTool {
                    name: "execute".into(),
                    description: "Run JS".into(),
                    input_schema: json!({"type": "object"}),
                },
                LiveTool {
                    name: "skill".into(),
                    description: "Load skill".into(),
                    input_schema: json!({"type": "object"}),
                },
            ],
        };
        let usage = get(
            &db,
            &paths(),
            Input {
                session_id: "ses_slim_live_comp".into(),
                top_items: None,
                include_text: true,
            },
            Some(live.clone()),
            None,
            None,
        )
        .unwrap();
        let raw = raw(
            &db,
            &paths(),
            RawInput {
                session_id: "ses_slim_live_comp".into(),
                include_prompt: true,
            },
            Some(live),
            None,
        )
        .unwrap();

        assert!(usage.compacted);
        assert_eq!(usage.compaction_count, 1);
        assert_eq!(usage.prompt.source, PromptSource::Live);
        assert!(!raw.parts.iter().any(|p| {
            p.r#ref
                .as_ref()
                .is_some_and(|r| r.message_id.as_deref() == Some("msg_old"))
        }));
        let cmp_part = raw
            .parts
            .iter()
            .find(|p| {
                p.r#ref
                    .as_ref()
                    .is_some_and(|r| r.kind == ItemRefKind::Compaction)
            })
            .unwrap();
        assert_eq!(
            cmp_part.r#ref.as_ref().unwrap().message_id.as_deref(),
            Some("msg_cmp")
        );
        assert!(
            cmp_part.chars
                > ("Earlier work completed.".len() + "Kept tail note for recent-context.".len())
                    as i64,
            "checkpoint carries the kept recent text"
        );
        assert!(usage.buckets.iter().any(|b| b.id == BucketID::AgentsGlobal));
        assert!(usage.buckets.iter().any(|b| b.id == BucketID::AgentsLocal));
        let tools_part = raw.parts.iter().find(|p| p.slot == RawSlot::Tools).unwrap();
        assert_eq!(tools_part.r#ref.as_ref().unwrap().kind, ItemRefKind::Tools);
        assert_eq!(
            tools_part.chars,
            js_len(tools_part.text.as_ref().unwrap()) as i64
        );
    }

    /// Port of session-context-usage.test.ts "fails with Session.NotFoundError for unknown session".
    #[test]
    fn context_usage_unknown_session_is_not_found() {
        let db = Database::memory().unwrap();
        let err = get(
            &db,
            &paths(),
            Input {
                session_id: "ses_missing".into(),
                top_items: None,
                include_text: false,
            },
            None,
            None,
            None,
        )
        .unwrap_err();
        assert!(matches!(err, Error::NotFound(_)), "{err:?}");
    }

    /// Port of session-context-usage.test.ts "ignores zero-usage assistant steps and
    /// preserves original indices across deduplicated inline media".
    #[test]
    fn context_usage_zero_steps_and_deduped_media_indices() {
        let db = Database::memory().unwrap();
        seed_session(&db, "ses_slim_zero_dedupe");
        let dup_png = "iVBORw0KGgo=";
        let pdf_data = "JVBERi0xLjQK";
        let u1a = seed_blob(
            &db,
            "ses_slim_zero_dedupe",
            "msg_u1",
            1,
            "image/png",
            2048,
            Some((100, 100)),
        );
        let u1b = seed_blob(
            &db,
            "ses_slim_zero_dedupe",
            "msg_u1",
            1,
            "image/png",
            4096,
            Some((200, 200)),
        );
        let file = |mime: &str, name: &str, extra: Value| {
            let mut f = json!({
                "mime": mime,
                "name": name,
                "source": {"type": "inline"},
            });
            f.as_object_mut()
                .unwrap()
                .extend(extra.as_object().unwrap().clone());
            f
        };
        insert_msg(
            &db,
            "ses_slim_zero_dedupe",
            1,
            "msg_u1",
            "user",
            json!({
                "text": "compare @img.png @pasted.png",
                "files": [
                    file("image/png", "img.png", json!({"data": dup_png, "mention": {"text": "@img.png", "start": 8, "end": 16}})),
                    file("image/png", "img.png", json!({"data": dup_png, "mention": {"text": "@img.png", "start": 8, "end": 16}})),
                    file("image/bmp", "skip.bmp", json!({"data": dup_png})),
                    file("application/pdf", "spec.pdf", json!({"data": pdf_data})),
                    file("image/png", "pasted.png", json!({"uri": u1a, "mention": {"text": "@pasted.png", "start": 17, "end": 28}})),
                    file("image/png", "pasted.png", json!({"uri": u1b, "mention": {"text": "@pasted.png", "start": 17, "end": 28}})),
                ],
                "time": {"created": T0},
            }),
        );
        insert_msg(
            &db,
            "ses_slim_zero_dedupe",
            2,
            "msg_a1",
            "assistant",
            json!({
                "agent": "build",
                "model": {"id": "claude-sonnet-4", "providerID": "anthropic"},
                "finish": "tool-calls",
                "tokens": {"input": 5000, "output": 100, "reasoning": 400, "cache": {"read": 0, "write": 0}},
                "content": [
                    {"type": "reasoning", "text": ""},
                    {"type": "text", "text": "working"},
                ],
                "time": {"created": T0 + 1, "completed": T0 + 2},
            }),
        );
        insert_msg(
            &db,
            "ses_slim_zero_dedupe",
            3,
            "msg_a2",
            "assistant",
            json!({
                "agent": "build",
                "model": {"id": "claude-sonnet-4", "providerID": "anthropic"},
                "finish": "stop",
                "tokens": {"input": 0, "output": 0, "reasoning": 0, "cache": {"read": 0, "write": 0}},
                "content": [{"type": "text", "text": "done"}],
                "time": {"created": T0 + 3, "completed": T0 + 4},
            }),
        );

        let usage = get(
            &db,
            &paths(),
            Input {
                session_id: "ses_slim_zero_dedupe".into(),
                top_items: None,
                include_text: false,
            },
            None,
            None,
            None,
        )
        .unwrap();
        let raw = raw(
            &db,
            &paths(),
            RawInput {
                session_id: "ses_slim_zero_dedupe".into(),
                include_prompt: false,
            },
            None,
            None,
        )
        .unwrap();
        assert_eq!(usage.through_seq, 3);
        assert_eq!(usage.window.measured, 5000);
        assert_eq!(usage.steps.len(), 1);
        assert_eq!(usage.steps[0].seq, 2);

        let media_parts: Vec<(Option<i64>, String, Option<String>)> = raw
            .parts
            .iter()
            .filter(|p| p.category == BucketID::Media)
            .map(|p| {
                (
                    p.r#ref.as_ref().and_then(|r| r.index),
                    p.title.clone(),
                    p.meta.clone(),
                )
            })
            .collect();
        assert_eq!(
            media_parts,
            vec![
                (
                    Some(0),
                    "img.png".to_string(),
                    Some("image/png".to_string())
                ),
                (
                    Some(3),
                    "spec.pdf".to_string(),
                    Some("application/pdf".to_string())
                ),
                (
                    Some(4),
                    "pasted.png".to_string(),
                    Some("image/png".to_string())
                ),
                (
                    Some(5),
                    "pasted.png".to_string(),
                    Some("image/png".to_string())
                ),
            ]
        );
        assert_eq!(usage.media.count, 4);
    }
}
