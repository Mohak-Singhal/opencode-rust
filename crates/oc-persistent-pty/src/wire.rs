//! Protocol-9 wire types (`persistent-pty/daemon.ts:11-139`).

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// `Lifecycle`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
pub enum Lifecycle {
    Running,
    Exited {
        exit_code: Option<u64>,
        /// The signal's name (`SIGTERM`) when one ended a pipe process.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signal: Option<String>,
    },
    Failed {
        message: String,
    },
}

/// `mode` of a daemon process.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Pty,
    Pipe,
}

/// `PtyInfo`: what only a terminal has.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PtyInfo {
    pub title: String,
    /// The title a user gave the terminal; null when none.
    pub user_title: Option<String>,
    pub foreground_process: Option<String>,
    pub cols: u64,
    pub rows: u64,
}

/// `PipeInfo`: what only a pipe process has.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PipeInfo {
    pub output_path: String,
    pub output_lines: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub output_error: Option<String>,
    /// Opaque JSON object stored for the client (`Metadata`).
    pub metadata: Map<String, Value>,
}

/// `ProcessInfo`: a terminal or a pipe process.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessInfo {
    pub id: u64,
    pub mode: Mode,
    pub pid: Option<u64>,
    pub command: Vec<String>,
    pub cwd: String,
    pub group_id: String,
    pub lifecycle: Lifecycle,
    pub output_head: u64,
    pub output_tail: u64,
    /// Milliseconds since the Unix epoch.
    pub started_at: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exited_at: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pty: Option<PtyInfo>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pipe: Option<PipeInfo>,
}

/// `Registration` (`service.json`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Registration {
    pub instance_id: String,
    pub pid: u64,
    pub protocol: u64,
    pub socket: String,
    pub token: String,
    /// Additive daemon capabilities; protocol 9 needs none.
    pub features: Vec<String>,
}

/// Attachment role.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Role {
    Controller,
    Observer,
}

impl Role {
    pub fn as_str(self) -> &'static str {
        match self {
            Role::Controller => "controller",
            Role::Observer => "observer",
        }
    }
}

/// `WireResponse`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum WireResponse {
    Pong {
        instance_id: String,
        pid: u64,
        protocol: u64,
        features: Vec<String>,
    },
    Created {
        process: ProcessInfo,
    },
    Processes {
        processes: Vec<ProcessInfo>,
    },
    Process {
        process: ProcessInfo,
    },
    Ok,
    Owned,
    Handoff {
        ticket: String,
        expires_at: u64,
    },
    Snapshot {
        process: ProcessInfo,
        text: String,
        checkpoint_base64: String,
        cursor_x: u64,
        cursor_y: u64,
    },
    Rows {
        process: ProcessInfo,
        lines: Vec<String>,
        cursor_x: u64,
        cursor_y: u64,
    },
    Attached {
        process: ProcessInfo,
        role: Role,
        generation: u64,
        requested_offset: u64,
        available_offset: u64,
        end_offset: u64,
        truncated: bool,
        replay_base64: String,
    },
    Resized {
        cols: u64,
        rows: u64,
        generation: u64,
        checkpoint_base64: String,
    },
    Exited {
        exit_code: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        signal: Option<String>,
        final_offset: u64,
        /// Pipe processes only.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_lines: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output_error: Option<String>,
        exited_at: u64,
    },
    ControllerChanged {
        attachment_id: Option<String>,
        generation: u64,
    },
    TitleChanged {
        title: String,
    },
    ForegroundProcessChanged {
        process: Option<String>,
    },
    Error {
        message: String,
    },
}

/// The `exited` reply (`Exited`): how a pipe process (or terminal) ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Exited {
    pub exit_code: Option<u64>,
    pub signal: Option<String>,
    pub final_offset: u64,
    pub output_lines: Option<u64>,
    pub output_error: Option<String>,
    pub exited_at: u64,
}

impl WireResponse {
    /// The `type` discriminator.
    pub fn type_name(&self) -> &'static str {
        match self {
            WireResponse::Pong { .. } => "pong",
            WireResponse::Created { .. } => "created",
            WireResponse::Processes { .. } => "processes",
            WireResponse::Process { .. } => "process",
            WireResponse::Ok => "ok",
            WireResponse::Owned => "owned",
            WireResponse::Handoff { .. } => "handoff",
            WireResponse::Snapshot { .. } => "snapshot",
            WireResponse::Rows { .. } => "rows",
            WireResponse::Attached { .. } => "attached",
            WireResponse::Resized { .. } => "resized",
            WireResponse::Exited { .. } => "exited",
            WireResponse::ControllerChanged { .. } => "controller_changed",
            WireResponse::TitleChanged { .. } => "title_changed",
            WireResponse::ForegroundProcessChanged { .. } => "foreground_process_changed",
            WireResponse::Error { .. } => "error",
        }
    }

    /// `decode(payload)`: UTF-8 JSON → response.
    pub fn decode(payload: &[u8]) -> Result<Self, String> {
        serde_json::from_slice(payload).map_err(|e| e.to_string())
    }
}

/// Live subscription event (`StreamEvent`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StreamEvent {
    Output {
        start: u64,
        end: u64,
        data: Vec<u8>,
    },
    Resized {
        cols: u64,
        rows: u64,
        generation: u64,
        checkpoint: Vec<u8>,
    },
    Exited {
        exit_code: Option<u64>,
        final_offset: u64,
    },
    ControllerChanged {
        attachment_id: Option<String>,
        generation: u64,
    },
    TitleChanged {
        title: String,
    },
    ForegroundProcessChanged {
        process: Option<String>,
    },
}

impl StreamEvent {
    pub fn type_name(&self) -> &'static str {
        match self {
            StreamEvent::Output { .. } => "output",
            StreamEvent::Resized { .. } => "resized",
            StreamEvent::Exited { .. } => "exited",
            StreamEvent::ControllerChanged { .. } => "controller_changed",
            StreamEvent::TitleChanged { .. } => "title_changed",
            StreamEvent::ForegroundProcessChanged { .. } => "foreground_process_changed",
        }
    }

    /// The JSON text frame the `persistentPty.connect` WebSocket sends for this event
    /// (`server/src/handlers/persistent-pty.ts:136-145`): `JSON.stringify(event)` with
    /// undefined keys dropped, and `resized.checkpoint` as base64. `None` for `output`,
    /// which is sent as a raw binary frame.
    pub fn to_ws_json(&self) -> Option<serde_json::Value> {
        use base64::Engine;
        use serde_json::{Map, Value, json};
        Some(match self {
            StreamEvent::Output { .. } => return None,
            StreamEvent::Resized {
                cols,
                rows,
                generation,
                checkpoint,
            } => json!({
                "type": "resized",
                "cols": cols,
                "rows": rows,
                "generation": generation,
                "checkpoint": base64::engine::general_purpose::STANDARD.encode(checkpoint),
            }),
            StreamEvent::Exited {
                exit_code,
                final_offset,
            } => {
                let mut map = Map::new();
                map.insert("type".into(), "exited".into());
                if let Some(code) = exit_code {
                    map.insert("exitCode".into(), (*code).into());
                }
                map.insert("finalOffset".into(), (*final_offset).into());
                Value::Object(map)
            }
            StreamEvent::ControllerChanged {
                attachment_id,
                generation,
            } => {
                let mut map = Map::new();
                map.insert("type".into(), "controller_changed".into());
                if let Some(id) = attachment_id {
                    map.insert("attachmentID".into(), id.clone().into());
                }
                map.insert("generation".into(), (*generation).into());
                Value::Object(map)
            }
            StreamEvent::TitleChanged { title } => {
                json!({ "type": "title_changed", "title": title })
            }
            StreamEvent::ForegroundProcessChanged { process } => {
                json!({ "type": "foreground_process_changed", "process": process })
            }
        })
    }
}

/// Map a JSON subscription response to an event (`daemon.ts:599-624`). Response types that
/// are not stream events yield `None` and are ignored by the pump.
pub fn stream_event(response: WireResponse) -> Result<Option<StreamEvent>, String> {
    Ok(Some(match response {
        WireResponse::Resized {
            cols,
            rows,
            generation,
            checkpoint_base64,
        } => StreamEvent::Resized {
            cols,
            rows,
            generation,
            checkpoint: decode_base64(&checkpoint_base64),
        },
        WireResponse::ControllerChanged {
            attachment_id,
            generation,
        } => StreamEvent::ControllerChanged {
            attachment_id,
            generation,
        },
        WireResponse::TitleChanged { title } => StreamEvent::TitleChanged { title },
        WireResponse::ForegroundProcessChanged { process } => {
            StreamEvent::ForegroundProcessChanged { process }
        }
        WireResponse::Exited {
            exit_code,
            final_offset,
            ..
        } => StreamEvent::Exited {
            exit_code,
            final_offset,
        },
        _ => return Ok(None),
    }))
}

/// Node's `Buffer.from(s, "base64")`: lenient (ignores invalid characters and padding).
pub fn decode_base64(value: &str) -> Vec<u8> {
    use base64::Engine;
    let cleaned: String = value
        .chars()
        .filter_map(|c| match c {
            '-' => Some('+'),
            '_' => Some('/'),
            c if c.is_ascii_alphanumeric() || c == '+' || c == '/' => Some(c),
            _ => None,
        })
        .collect();
    // A single dangling sextet carries no full byte; drop it like Node does.
    let usable = if cleaned.len() % 4 == 1 {
        &cleaned[..cleaned.len() - 1]
    } else {
        &cleaned[..]
    };
    base64::engine::general_purpose::STANDARD_NO_PAD
        .decode(usable)
        .or_else(|_| {
            base64::engine::GeneralPurpose::new(
                &base64::alphabet::STANDARD,
                base64::engine::GeneralPurposeConfig::new()
                    .with_decode_allow_trailing_bits(true)
                    .with_decode_padding_mode(base64::engine::DecodePaddingMode::Indifferent),
            )
            .decode(usable)
        })
        .unwrap_or_default()
}

pub fn encode_base64(bytes: &[u8]) -> String {
    use base64::Engine;
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

#[cfg(test)]
mod tests;
