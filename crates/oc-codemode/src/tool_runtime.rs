//! The tool tree, discovery (`search`), call admission, hooks, and limits. Port of `tool-runtime.ts`.

use std::cell::{Cell, RefCell};
use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value as Json, json};

use crate::data::{from_json, quote};
use crate::host::HostValue;
use crate::host::{CallResult, Host, ToolCallError, ToolInvocation};
use crate::interp::extensions::Crossed;
use futures::future::LocalBoxFuture;

use crate::ast::Loc;
use crate::interp::errors::{DiagnosticKind, JsResult, Thrown, locate, tool_runtime_error};
use crate::interp::runner::Resolving;
use crate::interp::{Rt, Site};
use crate::tool_schema::{
    StringParameter, ToolSchema, input_properties, is_empty_input, is_identifier_segment,
    output_typescript, schema_to_typescript, string_parameter,
};
use crate::value::Value;

mod calls;
mod prepared;
mod ranking;

use calls::decode_search_input;
pub use calls::{SEARCH_SUGGESTION, host_to_json, run_search, start_tool};
use prepared::canonical_segments;
use ranking::{WordIndex, split_words};

/// One schema-described tool exposed to programs as `tools.<path>`.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub struct ToolDef {
    /// Dotted path; dots create namespaces (`"github.issues.list"`).
    pub path: String,
    pub description: String,
    pub input: ToolSchema,
    /// The tool's input is one required string field that programs pass directly, as in `tools.patch("...")`.
    /// The object form still works, and the executor receives the object either way.
    pub freeform: bool,
    /// `None` renders `Promise<void>` and the program receives `undefined`.
    pub output: Option<ToolSchema>,
    /// Whether the call may be re-run after a suspend/resume (upstream
    /// `Tool.idempotent`): only such calls can be in flight at suspend time.
    #[serde(default)]
    pub idempotent: bool,
}

impl ToolDef {
    pub fn new(path: impl Into<String>, description: impl Into<String>, input: Json) -> ToolDef {
        ToolDef {
            path: path.into(),
            description: description.into(),
            input: ToolSchema::Json(input),
            freeform: false,
            output: None,
            idempotent: false,
        }
    }
    pub fn with_freeform(mut self, freeform: bool) -> ToolDef {
        self.freeform = freeform;
        self
    }
    /// `stringParameter(tool)`: the string field a freeform tool takes directly.
    pub fn string_parameter(&self) -> Option<StringParameter> {
        if self.freeform {
            string_parameter(&self.input)
        } else {
            None
        }
    }
    pub fn with_idempotent(mut self, idempotent: bool) -> ToolDef {
        self.idempotent = idempotent;
        self
    }

    pub fn with_output(mut self, output: Json) -> ToolDef {
        self.output = Some(ToolSchema::Json(output));
        self
    }
}

/// An entry of the tool tree, in declaration order.
#[derive(Clone, Debug, serde::Serialize, serde::Deserialize)]
pub enum ToolEntry {
    Tool(Box<ToolDef>),
    /// Namespace metadata (descriptions participate in search for every descendant tool).
    Namespace {
        path: String,
        description: Option<String>,
    },
}

/// The structured description of one visible tool.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolDescription {
    pub path: String,
    pub description: String,
    pub signature: String,
}

#[derive(Default)]
struct Node {
    tool: Option<Arc<ToolDef>>,
    namespace: Option<Option<String>>,
    children: Vec<(String, Node)>,
}

impl Node {
    fn child(&mut self, name: &str) -> &mut Node {
        if let Some(i) = self.children.iter().position(|(n, _)| n == name) {
            return &mut self.children[i].1;
        }
        self.children.push((name.to_string(), Node::default()));
        &mut self.children.last_mut().unwrap().1
    }
    fn get(&self, name: &str) -> Option<&Node> {
        self.children
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, n)| n)
    }
}

pub struct SearchEntry {
    pub description: ToolDescription,
    /// Position in the full search index, for scoring through the word index.
    pub position: usize,
    /// The tool's searchable texts by field, in [`FIELD_WEIGHTS`] order.
    texts: [Vec<String>; 5],
    /// Words in the tool's own name (the last path segment).
    name_length: usize,
}

/// Tools indexed once per runtime, with discovery materialized on demand.
pub struct Prepared {
    root: Node,
    index: OnceLock<Vec<SearchEntry>>,
    words: OnceLock<WordIndex>,
    exact: OnceLock<ExactLookup>,
}

/// Direct path/expression lookup for exact `search` queries. Kept beside the lazily built search index so repeated
/// exact lookups do not scan every catalog entry.
#[derive(Default)]
struct ExactLookup {
    paths: HashMap<String, usize>,
    expressions: HashMap<String, usize>,
}

/// UTF-16 code-unit comparison (`compareText`).
pub fn compare_text(a: &str, b: &str) -> std::cmp::Ordering {
    a.encode_utf16().cmp(b.encode_utf16())
}

/// How a program reads `key` from `base` (upstream `member`): `base.key`, or `base["key"]` for a key that isn't an
/// ASCII identifier.
pub fn member(base: &str, key: &str) -> String {
    let mut chars = key.chars();
    let identifier = matches!(chars.next(), Some(c) if c.is_ascii_alphabetic() || c == '_' || c == '$')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '$');
    if identifier {
        format!("{base}.{key}")
    } else {
        format!("{base}[{}]", quote(key))
    }
}

pub fn tool_expression(path: &str) -> String {
    let mut out = String::from("tools");
    for segment in path.split('.') {
        if is_identifier_segment(segment) {
            out.push('.');
            out.push_str(segment);
        } else {
            out.push('[');
            out.push_str(&quote(segment));
            out.push(']');
        }
    }
    out
}

/// Exact callable signature of the built-in `search` function, for host-owned instructions (a query string or the
/// options object since 2.3.1, #64347).
pub const SEARCH_SIGNATURE: &str = "search(query: string | {\n  query?: string,\n  namespace?: string,\n  /** @integer @exclusiveMinimum 0 */\n  limit?: number,\n  /** @integer @minimum 0 */\n  offset?: number,\n}): {\n  items: Array<{\n      path: string,\n      description: string,\n      signature: string,\n    }>,\n  /** @integer @minimum 0 */\n  remaining: number,\n  next: {\n      /** @integer @minimum 0 */\n      offset: number,\n    } | null,\n}";

pub fn signature_of(def: &ToolDef) -> String {
    let input = if let Some(parameter) = def.string_parameter() {
        parameter.signature
    } else if is_empty_input(&def.input) {
        "()".to_string()
    } else {
        format!("({})", schema_to_typescript(&def.input, true))
    };
    format!(
        "{}{}: Promise<{}>",
        tool_expression(&def.path),
        input,
        output_typescript(def.output.as_ref(), true)
    )
}

/// The tool bridge of one execution.
pub struct ToolRuntime {
    pub prepared: Arc<Prepared>,
    pub host: Arc<dyn Host>,
    pub max_tool_calls: Option<usize>,
    pub calls: RefCell<Vec<String>>,
    next_id: Cell<u64>,
}

impl ToolRuntime {
    pub fn new(
        prepared: Arc<Prepared>,
        host: Arc<dyn Host>,
        max_tool_calls: Option<usize>,
    ) -> ToolRuntime {
        ToolRuntime {
            prepared,
            host,
            max_tool_calls,
            calls: RefCell::new(Vec::new()),
            next_id: Cell::new(0),
        }
    }

    pub fn keys(&self, path: &[std::rc::Rc<str>]) -> JsResult<Vec<String>> {
        self.prepared.namespace_keys(path)
    }

    /// A call id unique across all executions of the process (hooks correlate `before`/`after` by it).
    pub fn next_call_id(&self) -> u64 {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        self.next_id.set(self.next_id.get() + 1);
        NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
    }

    fn record_call(&self, name: &str) -> JsResult<()> {
        if let Some(max) = self.max_tool_calls
            && self.calls.borrow().len() >= max
        {
            return Err(tool_runtime_error(
                DiagnosticKind::ToolCallLimitExceeded,
                format!("Execution exceeded its tool-call limit of {max}."),
                Vec::new(),
            ));
        }
        self.calls.borrow_mut().push(name.to_string());
        Ok(())
    }
}

pub enum ToolTarget {
    Search,
    Path(Vec<String>),
}
