//! Stream → durable events (`core/session/runner/publish-llm-event.ts`).

use std::sync::Arc;
use std::time::Duration;

use futures::future::{BoxFuture, FutureExt, Shared};
use indexmap::IndexMap;
use parking_lot::Mutex;
use serde_json::{Map, Value, json};

use oc_ai::{LLMEvent, ToolResultValue};
use oc_schema::event::SessionEvent;
use oc_schema::types::{FinishReason, Metadata, ModelRef, SessionError, TokenUsage, ToolContent};

use crate::bus::Bus;

mod fragments;
mod stream;
mod tools;

const DELTA_BATCH: Duration = Duration::from_millis(100);

#[derive(Debug, Clone)]
pub struct Settlement {
    pub finish: FinishReason,
    pub raw_finish: Option<String>,
    pub native: Option<Metadata>,
    pub tokens: TokenUsage,
    /// What the endpoint reported it charged (`Usage.cost`).
    pub cost: Option<f64>,
}

#[derive(Debug, Clone)]
pub struct StepRecord {
    pub output_started: bool,
    pub provider_failed: bool,
    pub failure: Option<SessionError>,
    pub finish: Option<Settlement>,
    pub needs_continuation: bool,
}

struct ToolSt {
    name: String,
    called: bool,
    settled: bool,
    provider_executed: bool,
    progress: Option<Metadata>,
    /// A bounded excerpt of the streamed arguments, for recovery errors.
    input: Option<InputExcerpt>,
    /// The parser rejected the arguments; the call fails at the next flush.
    malformed: bool,
}

const INPUT_EXCERPT_LIMIT: usize = 2048;

/// `InputExcerpt`: the first `INPUT_EXCERPT_LIMIT` UTF-16 units of the arguments and their full length.
struct InputExcerpt {
    text: String,
    length: usize,
}

fn input_excerpt(value: &str) -> InputExcerpt {
    let units: Vec<u16> = value.encode_utf16().collect();
    let text = if units.len() <= INPUT_EXCERPT_LIMIT {
        value.to_string()
    } else {
        String::from_utf16_lossy(&units[..INPUT_EXCERPT_LIMIT])
    };
    InputExcerpt {
        text,
        length: units.len(),
    }
}

#[derive(Clone, Copy)]
enum InputFailure {
    Malformed,
    Length,
    Incomplete,
}

/// `inputFailure`: the error for a tool call whose arguments were not executed, with an excerpt of them.
fn input_failure(input: Option<&InputExcerpt>, reason: InputFailure) -> SessionError {
    let (kind, message) = match reason {
        InputFailure::Malformed => (
            "tool.input-json",
            "The tool input could not be parsed as JSON, so the call was not executed. Reissue the call with valid JSON arguments.",
        ),
        InputFailure::Length => (
            "tool.input-incomplete",
            "The tool call was not executed because the output token limit (stop reason: length) was reached before you could complete the arguments. Break large payloads into smaller tool calls and reissue the call with complete arguments.",
        ),
        InputFailure::Incomplete => (
            "tool.input-incomplete",
            "Tool call arguments were not completed and were not executed. Reissue the call with complete arguments.",
        ),
    };
    let Some(input) = input.filter(|i| i.length > 0) else {
        return SessionError::new(kind, message);
    };
    let shown = input.text.encode_utf16().count();
    let truncated = if input.length > shown {
        "\n[truncated]"
    } else {
        ""
    };
    SessionError::new(
        kind,
        format!(
            "{message}\n\nInput excerpt (first {shown} of {} characters):\n{}{truncated}",
            input.length, input.text
        ),
    )
}

struct Fragment {
    ordinal: u32,
    values: String,
    pending: String,
    timer: bool,
    native: Option<Metadata>,
}

#[derive(Default)]
struct Frags {
    chunks: IndexMap<String, Fragment>,
    next: u32,
}

#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Text,
    Reasoning,
    ToolInput,
}

#[derive(Default)]
struct Inner {
    tools: IndexMap<String, ToolSt>,
    step_started: bool,
    first_token: bool,
    provider_failed: bool,
    output_started: bool,
    failure: Option<SessionError>,
    settlement: Option<Settlement>,
    text: Frags,
    reasoning: Frags,
    tool_input: Frags,
}

impl Inner {
    fn frags(&mut self, k: Kind) -> &mut Frags {
        match k {
            Kind::Text => &mut self.text,
            Kind::Reasoning => &mut self.reasoning,
            Kind::ToolInput => &mut self.tool_input,
        }
    }
}

pub struct Input {
    pub session_id: String,
    pub agent: String,
    pub model: ModelRef,
    pub provider_metadata_key: String,
    pub started: u64,
    pub assistant_message_id: String,
    pub pending_snapshot: Option<BoxFuture<'static, Option<String>>>,
}

pub struct Publisher {
    bus: Bus,
    session_id: String,
    agent: String,
    model: ModelRef,
    key: String,
    started: u64,
    pub assistant_message_id: String,
    snapshot: Option<Shared<BoxFuture<'static, Option<String>>>>,
    inner: Mutex<Inner>,
}

fn die(msg: String) -> anyhow::Error {
    anyhow::anyhow!(msg)
}

fn stringify(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

fn as_record(v: &Value) -> Metadata {
    match v {
        Value::Object(m) => m.clone(),
        other => {
            let mut m = Map::new();
            m.insert("value".into(), other.clone());
            m
        }
    }
}

fn merge(a: Option<Metadata>, b: Option<Metadata>) -> Option<Metadata> {
    match (a, b) {
        (None, b) => b,
        (a, None) => a,
        (Some(mut a), Some(b)) => {
            a.extend(b);
            Some(a)
        }
    }
}

/// `contentFilterError(summary, reason)`
pub fn content_filter_error(
    summary: &str,
    category: Option<&str>,
    explanation: Option<&str>,
) -> SessionError {
    let head = match category {
        Some(c) => format!("{summary} ({c})"),
        None => summary.to_string(),
    };
    let message = [Some(head), explanation.map(str::to_string)]
        .into_iter()
        .flatten()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(": ");
    SessionError::new("provider.content-filter", message)
}

/// `SessionUsage.tokens`
pub fn tokens(usage: Option<&oc_ai::Usage>) -> TokenUsage {
    let Some(u) = usage else {
        return TokenUsage::default();
    };
    TokenUsage {
        input: u.non_cached_input_tokens.unwrap_or(0),
        output: u.visible_output_tokens(),
        reasoning: u.reasoning_tokens.unwrap_or(0),
        cache: oc_schema::types::CacheUsage {
            read: u.cache_read_input_tokens.unwrap_or(0),
            write: u.cache_write_input_tokens.unwrap_or(0),
        },
    }
}

impl Publisher {
    pub fn new(bus: Bus, input: Input) -> Arc<Publisher> {
        Arc::new(Publisher {
            bus,
            session_id: input.session_id,
            agent: input.agent,
            model: input.model,
            key: input.provider_metadata_key,
            started: input.started,
            assistant_message_id: input.assistant_message_id,
            snapshot: input.pending_snapshot.map(|f| f.shared()),
            inner: Mutex::new(Inner::default()),
        })
    }

    fn native(&self, meta: &Option<oc_ai::types::ProviderMetadata>) -> Option<Metadata> {
        meta.as_ref()
            .and_then(|m| m.get(&self.key))
            .and_then(Value::as_object)
            .cloned()
    }

    fn commit(&self, e: SessionEvent) -> anyhow::Result<()> {
        self.bus.commit_one(e)?;
        Ok(())
    }

    pub fn has_started(&self) -> bool {
        self.inner.lock().step_started
    }

    pub fn has_provider_error(&self) -> bool {
        self.inner.lock().provider_failed
    }

    pub async fn start_assistant(&self) -> anyhow::Result<String> {
        if self.inner.lock().step_started {
            return Ok(self.assistant_message_id.clone());
        }
        let snapshot = match &self.snapshot {
            Some(s) => s.clone().await,
            None => None,
        };
        {
            let mut g = self.inner.lock();
            if g.step_started {
                return Ok(self.assistant_message_id.clone());
            }
            g.step_started = true;
        }
        self.commit(SessionEvent::StepStarted {
            session_id: self.session_id.clone(),
            assistant_message_id: self.assistant_message_id.clone(),
            agent: self.agent.clone(),
            model: self.model.clone(),
            snapshot,
            started: self.started,
        })?;
        Ok(self.assistant_message_id.clone())
    }

    pub async fn streamed(&self) -> anyhow::Result<()> {
        let id = self.start_assistant().await?;
        self.commit(SessionEvent::StepStreamed {
            session_id: self.session_id.clone(),
            assistant_message_id: id,
        })
    }

    fn current_id(&self) -> anyhow::Result<String> {
        if self.inner.lock().step_started {
            Ok(self.assistant_message_id.clone())
        } else {
            Err(die("Tool event before assistant step start".into()))
        }
    }
}
