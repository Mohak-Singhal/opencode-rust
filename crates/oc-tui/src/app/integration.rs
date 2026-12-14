//! `/connect` (`component/dialog-integration.tsx`, `use-connected.tsx`): the integration list, the
//! account manager (switch, rename, delete), method choice, the sign-in forms, API keys, browser and
//! device OAuth, pasted authorization codes, external credential sources and login commands.
//!
//! Upstream chains these steps as promises around `dialog.replace`; here each step is a dialog with
//! purpose `integration` whose `data.flow` names a [`Live`] entry. A step whose dialog leaves the
//! stack (closed, cleared or replaced by anything else) is cleaned up like upstream's `onCleanup`:
//! a form stops, an unsettled sign-in attempt is cancelled.

use super::{App, Toast};
use crate::ui::choice::ChoiceField;
use crate::ui::dialog::{
    Action, Body, DIALOG_INSET, Dialog, Footer, FooterItem, Opt, Outcome, PromptDialog, Select,
    Size, TextDialog,
};
use crate::ui::form;
use crate::ui::text::{SLine, Seg, Wrap, fg, seg, wrap};
use crate::util::locale;
use serde_json::{Map, Value, json};

mod accounts;
mod forms;
mod login;
mod oauth;
mod onboarding;
mod plumbing;

/// `INTEGRATION_PRIORITY`: the "Popular" integrations, in this order.
const PRIORITY: [&str; 6] = [
    "opencode",
    "opencode-go",
    "openai",
    "github-copilot",
    "anthropic",
    "google",
];
/// Device-flow codes such as "R283-GOUEO"; when present they are copied instead of the URL.
const OAUTH_CODE: &str = r"[A-Z0-9]{4}-[A-Z0-9]{4,5}";
const PURPOSE: &str = "integration";

fn priority(id: &str) -> usize {
    PRIORITY.iter().position(|p| *p == id).unwrap_or(99)
}

fn s<'a>(v: &'a Value, k: &str) -> &'a str {
    v.get(k).and_then(|x| x.as_str()).unwrap_or("")
}

fn is_mcp(i: &Value) -> bool {
    i.pointer("/metadata/source").and_then(|x| x.as_str()) == Some("mcp")
}

fn arr(v: &Value, k: &str) -> Vec<Value> {
    v.get(k)
        .and_then(|x| x.as_array())
        .cloned()
        .unwrap_or_default()
}

/// `integrationOptions`: the popular integrations first, then by name and ID. OpenCode Go connects through OpenCode,
/// so it is only listed for people who already saved a Go key (2.4.1, #65466).
pub fn integration_options(list: &[Value]) -> Vec<Value> {
    let mut out: Vec<Value> = list
        .iter()
        .filter(|i| s(i, "id") != "opencode-go" || !credential_connections(i).is_empty())
        .cloned()
        .collect();
    out.sort_by(|a, b| {
        priority(s(a, "id"))
            .cmp(&priority(s(b, "id")))
            .then(locale::compare(s(a, "name"), s(b, "name")))
            .then(locale::compare(s(a, "id"), s(b, "id")))
    });
    out
}

/// The `DialogIntegration` list: the MCP dialog signs its servers in through `only` (`integrationID`);
/// the connect menu leaves MCP integrations to it.
pub fn listed_integrations(list: &[Value], only: Option<&str>) -> Vec<Value> {
    integration_options(list)
        .into_iter()
        .filter(|i| match only {
            None => !is_mcp(i),
            Some(o) => s(i, "id") == o,
        })
        .collect()
}

/// `connectMethods`: every method but environment discovery, API keys last.
pub fn connect_methods(i: &Value) -> Vec<Value> {
    let mut out: Vec<Value> = arr(i, "methods")
        .into_iter()
        .filter(|m| s(m, "type") != "env")
        .collect();
    out.sort_by_key(|m| s(m, "type") == "key");
    out
}

/// `credentialConnections`: the saved (removable) connections.
pub fn credential_connections(i: &Value) -> Vec<Value> {
    arr(i, "connections")
        .into_iter()
        .filter(|c| s(c, "type") == "credential")
        .collect()
}

/// `connectionSummary`: a count keeps several long labels from squeezing the name off the row.
pub fn connection_summary(i: &Value) -> String {
    let connections = arr(i, "connections");
    if connections.len() > 1 {
        return format!("{} connections", connections.len());
    }
    match connections.first() {
        None => String::new(),
        Some(c) if s(c, "type") == "credential" => s(c, "label").to_string(),
        Some(c) => format!("${}", s(c, "name")),
    }
}

/// `hasConnectedProvider`: any stored or detected connection (a credential or an environment variable), or a listed
/// provider with models beyond the keyless OpenCode catalog, such as one declared only in config (2.4.1, #65793).
pub fn has_connected_provider(
    integrations: &[Value],
    providers: &[crate::api::types::ProviderInfo],
    models: &[crate::api::types::ModelInfo],
) -> bool {
    if integrations
        .iter()
        .any(|i| !arr(i, "connections").is_empty())
    {
        return true;
    }
    models.iter().any(|m| {
        m.provider_id != "opencode"
            && m.status != "deprecated"
            && providers.iter().any(|p| p.id == m.provider_id)
    })
}

fn status_of(c: &Value) -> Option<&Value> {
    c.get("status").filter(|x| !x.is_null())
}

/// `active(field, answer)`: a `when` condition needs its key answered.
fn active(f: &Value, answer: &Map<String, Value>) -> bool {
    if form::kind(f) == "external" {
        return true;
    }
    let Some(when) = f.get("when").and_then(|w| w.as_array()) else {
        return true;
    };
    when.iter().all(|w| {
        let Some(value) = answer.get(s(w, "key")) else {
            return false;
        };
        let target = w.get("value").cloned().unwrap_or(Value::Null);
        let hit = match value.as_array() {
            Some(items) => {
                let text = match &target {
                    Value::String(t) => t.clone(),
                    other => other.to_string(),
                };
                items.iter().any(|x| x.as_str() == Some(text.as_str()))
            }
            None => *value == target,
        };
        if s(w, "op") == "eq" { hit } else { !hit }
    })
}

/// JS `String(value)`.
fn js_string(v: &Value) -> String {
    match v {
        Value::String(s) => s.clone(),
        Value::Number(n) => n
            .as_f64()
            .map(locale::js_number)
            .unwrap_or_else(|| n.to_string()),
        other => other.to_string(),
    }
}

/// JS `Number(text)` for a trimmed input: empty is 0, anything unparsable is NaN (`None`).
fn js_number(text: &str) -> Option<f64> {
    if text.is_empty() {
        return Some(0.0);
    }
    match text {
        "Infinity" | "+Infinity" => return Some(f64::INFINITY),
        "-Infinity" => return Some(f64::NEG_INFINITY),
        _ => {}
    }
    if text
        .chars()
        .any(|c| c.is_ascii_alphabetic() && c != 'e' && c != 'E')
    {
        return None;
    }
    text.parse::<f64>().ok()
}

/// The paste prompt's status line (`OAuthAuto` with `paste: true`).
pub const PASTE_WAITING: &str = "Waiting for authorization… Press enter to open the link. If the browser can't reach this machine, paste the URL it was redirected to.";

/// Where a finished connection leads.
#[derive(Clone, Debug, Default)]
pub struct Ctx {
    pub dir: String,
    /// `onConnected` opens the model list for the new provider.
    pub then_models: bool,
    /// `onConnected` of an MCP server's sign-in (2.2.7): back to `/mcp` with this server selected.
    pub mcp_server: Option<String>,
}

#[derive(Clone, Debug)]
enum After {
    Key,
    External,
    OAuth,
}

#[derive(Clone, Debug)]
enum FieldState {
    Plain,
    Multi(Vec<String>),
    /// The multiselect's "Type your own answer" prompt.
    MultiCustom(Vec<String>),
    External(bool),
}

#[derive(Clone, Debug)]
struct FormRun {
    title: String,
    fields: Vec<Value>,
    index: usize,
    answer: Map<String, Value>,
    integration: Value,
    method: Value,
    after: After,
    state: FieldState,
}

#[derive(Clone, Debug)]
enum Step {
    List {
        only: Option<String>,
        auto: bool,
    },
    Manage {
        integration: Value,
        methods: Vec<Value>,
        deleting: Option<String>,
        selected: Option<String>,
    },
    Methods,
    Rename {
        integration: Value,
        methods: Vec<Value>,
        credential: String,
    },
    Form(Box<FormRun>),
    Key {
        integration: Value,
        answer: Option<Value>,
    },
    Waiting,
    OAuthAuto {
        integration: Value,
        attempt: Value,
        settled: bool,
    },
    OAuthCode {
        integration: Value,
        attempt: Value,
        settled: bool,
    },
    CommandStarting,
    CommandPending {
        integration: Value,
        attempt: Value,
        settled: bool,
    },
}

#[derive(Clone, Debug)]
struct Live {
    token: u64,
    ctx: Ctx,
    step: Step,
}

/// The live integration dialogs.
#[derive(Clone, Debug, Default)]
pub struct Flows {
    live: Vec<Live>,
    next: u64,
}

impl App {
    // ---- entry points --------------------------------------------------------

    /// `DialogIntegration`: `/connect`, the model list's "Connect an integration" (both continue to
    /// the model list), the prompt's "Connect an integration to send prompts", and an MCP server that
    /// needs a sign-in (`integrationID` with `autoConnect`).
    pub fn open_integrations(&mut self, then_models: bool, only: Option<String>, auto: bool) {
        self.open_integrations_ctx(
            Ctx {
                dir: self.location_dir(),
                then_models,
                mcp_server: None,
            },
            only,
            auto,
        );
    }

    fn open_integrations_ctx(&mut self, ctx: Ctx, only: Option<String>, auto: bool) {
        let sel = self.integration_list_select(&ctx, only.as_deref());
        self.integration_show(
            ctx.clone(),
            Step::List {
                only: only.clone(),
                auto,
            },
            Dialog::select(PURPOSE, sel, Size::Medium),
        );
        if auto {
            self.integration_auto_connect();
        }
    }

    /// `DialogMcp`: a server that needs a sign-in through an integration enters its sign-in.
    pub fn mcp_sign_in(&mut self, name: &str) -> bool {
        let server = self
            .loc()
            .and_then(|l| l.mcp.clone())
            .unwrap_or_default()
            .into_iter()
            .find(|s| s.name == name);
        let Some(id) = server
            .filter(|s| s.status.status == "needs_auth")
            .and_then(|s| s.integration_id)
        else {
            return false;
        };
        // `dialog.replace`: the sign-in takes the MCP dialog's place, and comes back to it once connected.
        self.dialogs.retain(|d| d.purpose != "mcp");
        self.open_integrations_ctx(
            Ctx {
                dir: self.location_dir(),
                then_models: false,
                mcp_server: Some(name.to_string()),
            },
            Some(id),
            true,
        );
        true
    }

    fn integrations_at(&self, dir: &str) -> Vec<Value> {
        self.store
            .locations
            .get(dir)
            .and_then(|l| l.integrations.clone())
            .unwrap_or_default()
    }

    fn integration_current(&self, ctx: &Ctx, fallback: &Value) -> Value {
        let id = s(fallback, "id");
        self.integrations_at(&ctx.dir)
            .into_iter()
            .find(|i| s(i, "id") == id)
            .unwrap_or_else(|| fallback.clone())
    }

    // ---- flow plumbing ---------------------------------------------------------
}

/// Characters OpenTUI's word wrap may break after (besides spaces).
const BREAK_AFTER: &str = ".,;:!?-/\\()[]{}";

/// OpenTUI's word wrap at `w` cells: lines break at spaces (which hang) and after [`BREAK_AFTER`]; a
/// word that does not fit moves to the next line and is broken by characters when it is still too long.
pub fn wrap_opentui(text: &str, w: usize) -> Vec<String> {
    let w = w.max(1);
    let mut out = Vec::new();
    for paragraph in text.split('\n') {
        // Words end after a break character or before spaces; runs of spaces are their own tokens.
        let mut tokens: Vec<(bool, String)> = Vec::new();
        for g in locale::graphemes(paragraph) {
            let space = g == " ";
            let open = match tokens.last() {
                Some((s, t)) => {
                    *s == space && (space || !t.ends_with(|c: char| BREAK_AFTER.contains(c)))
                }
                None => false,
            };
            if open {
                tokens.last_mut().unwrap().1.push_str(g);
            } else {
                tokens.push((space, g.to_string()));
            }
        }
        let mut line = String::new();
        for (space, tok) in tokens {
            let tw = locale::width(&tok);
            let used = locale::width(&line);
            if space {
                if used + tw <= w {
                    line.push_str(&tok);
                } else {
                    out.push(std::mem::take(&mut line).trim_end().to_string());
                }
                continue;
            }
            if used + tw <= w {
                line.push_str(&tok);
                continue;
            }
            if !line.trim_end().is_empty() {
                out.push(line.trim_end().to_string());
            }
            line.clear();
            for g in locale::graphemes(&tok) {
                if locale::width(&line) + locale::width(g) > w && !line.is_empty() {
                    out.push(std::mem::take(&mut line));
                }
                line.push_str(g);
            }
        }
        out.push(line.trim_end().to_string());
    }
    out
}

fn wrapped(text: &str, w: usize, style: ratatui::style::Style) -> Vec<SLine> {
    wrap_opentui(text, w)
        .into_iter()
        .map(|l| SLine::new(vec![Seg::new(l, style)]))
        .collect()
}

/// `plugin.<id>.<key>` storage of the `opencode.sidebar.footer` built-in.
const ONBOARDING: &str = "plugin.opencode.sidebar.footer.getting-started";

/// The content width of a dialog of `size` on a terminal `cols` wide.
fn dialog_inner(cols: u16, size: Size) -> usize {
    (size.width().min(cols.saturating_sub(2)).max(10) as usize)
        .saturating_sub(DIALOG_INSET * 2)
        .max(1)
}

/// `openUrl` (`@opencode/util/open`): only http(s) links, through the platform opener.
pub fn open_url(input: &str) -> Result<(), String> {
    let url = reqwest::Url::parse(input)
        .ok()
        .filter(|u| u.scheme() == "http" || u.scheme() == "https");
    let Some(url) = url else {
        return Err(format!(
            "Only http and https links can be opened in the browser: {input}"
        ));
    };
    if cfg!(test) {
        return Ok(());
    }
    let cmd = if cfg!(target_os = "macos") {
        "open"
    } else if cfg!(windows) {
        "explorer"
    } else {
        "xdg-open"
    };
    std::process::Command::new(cmd)
        .arg(url.as_str())
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map(|_| ())
        .map_err(|e| e.to_string())
}
