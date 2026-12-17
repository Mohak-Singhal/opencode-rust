//! Prompt composition types, re-exported by [`super`].

/// Mention source range in the prompt (`{start, end, value}`).
#[derive(Clone, Debug, PartialEq, Default)]
pub struct MentionRange {
    pub start: usize,
    pub end: usize,
    pub value: String,
}

#[derive(Clone, Debug, PartialEq)]
pub enum PromptPart {
    File {
        url: String,
        filename: Option<String>,
        mime: Option<String>,
        description: Option<String>,
        /// `source: {type: "file", path, text: {start, end, value}}`
        source: Option<(String, MentionRange)>,
    },
    Agent {
        name: String,
        source: Option<MentionRange>,
    },
    Skill {
        id: String,
        source: Option<MentionRange>,
    },
}

impl PromptPart {
    pub fn is_file(&self) -> bool {
        matches!(self, PromptPart::File { .. })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Delivery {
    Steer,
    Queue,
}

impl Delivery {
    pub fn as_str(self) -> &'static str {
        match self {
            Delivery::Steer => "steer",
            Delivery::Queue => "queue",
        }
    }
    pub fn parse(s: &str) -> Delivery {
        if s == "queue" {
            Delivery::Queue
        } else {
            Delivery::Steer
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct PromptCommand {
    pub name: String,
    pub arguments: String,
    pub source: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct RunPrompt {
    pub message_id: Option<String>,
    pub text: String,
    pub parts: Vec<PromptPart>,
    pub delivery: Option<Delivery>,
    pub shell: bool,
    pub command: Option<PromptCommand>,
}

impl RunPrompt {
    pub fn text(text: impl Into<String>) -> RunPrompt {
        RunPrompt {
            text: text.into(),
            ..Default::default()
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct QueuedPrompt {
    pub message_id: String,
    pub prompt: RunPrompt,
    pub delivery: Delivery,
    pub skills: Vec<(String, String)>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueuedPromptAction {
    Steer,
    Queue,
    Cancel,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct RunAgent {
    pub id: String,
    pub name: String,
    pub description: Option<String>,
    /// The agent's configured color (2.2.7), drawn in the footer unless `mono`.
    pub color: Option<String>,
    /// `subagent` | `primary` | `all`
    pub mode: String,
    pub hidden: bool,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct RunCommand {
    pub name: String,
    pub description: Option<String>,
    pub source: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct RunReference {
    pub name: String,
    pub path: String,
    pub description: Option<String>,
    /// `source.type` (`git` | `local`), `source.repository` / `source.path`.
    pub source_type: String,
    pub source_detail: String,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct RunProviderModel {
    pub name: Option<String>,
    pub cost_input: Option<f64>,
    pub context: Option<f64>,
    pub status: Option<String>,
    pub variants: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Default)]
pub struct RunProvider {
    pub id: String,
    pub name: String,
    pub models: indexmap::IndexMap<String, RunProviderModel>,
}

#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct ModelSel {
    pub provider_id: String,
    pub model_id: String,
}
