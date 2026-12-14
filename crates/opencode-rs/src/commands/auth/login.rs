//! `auth login` (`handlers/auth/login.ts`): the integration picker, command and OAuth login flows,
//! and the OAuth flow `mcp auth` shares.

use std::time::Duration;

use oc_util::Global;
use serde_json::{Value, json};

use super::form::answer_form;
use super::{
    Flow, arr, connect_methods, connections, handle_prompt_errors, load_integrations,
    require_interactive, resolve_integration, resolve_method, s,
};
use crate::cli::parse::Input;
use crate::client::{Client, Req};
use crate::commands::{cwd, server_args};
use crate::{connection, ui};

const PRIORITY: &[&str] = &[
    "opencode-go",
    "opencode",
    "openai",
    "github-copilot",
    "anthropic",
    "google",
];

fn priority(id: &str) -> usize {
    PRIORITY
        .iter()
        .position(|p| *p == id)
        .unwrap_or(PRIORITY.len())
}

/// `loginChoices`: OpenCode Go connects through OpenCode, so it is only offered to people who already saved a Go key.
pub fn login_choices(integrations: &[Value]) -> Vec<ui::IntegrationChoice> {
    let mut list: Vec<&Value> = integrations
        .iter()
        .filter(|i| !connect_methods(i).is_empty())
        .filter(|i| s(i, "id") != "opencode-go" || !connections(i, "credential").is_empty())
        .collect();
    let mcp = |i: &Value| i.pointer("/metadata/source").and_then(Value::as_str) == Some("mcp");
    list.sort_by(|a, b| {
        (mcp(b) as i32)
            .cmp(&(mcp(a) as i32))
            .then(priority(s(a, "id")).cmp(&priority(s(b, "id"))))
            .then(crate::term::locale_cmp(s(a, "name"), s(b, "name")))
            .then(crate::term::locale_cmp(s(a, "id"), s(b, "id")))
    });
    list.iter()
        .map(|i| {
            let category = if mcp(i) {
                "MCP"
            } else if PRIORITY.contains(&s(i, "id")) {
                "Popular"
            } else {
                "Services"
            };
            ui::IntegrationChoice {
                value: s(i, "id").into(),
                label: s(i, "name").into(),
                category: category.into(),
                connected: !arr(i, "connections").is_empty(),
                hint: None,
            }
        })
        .collect()
}

pub async fn login(global: &Global, input: &Input) -> anyhow::Result<i32> {
    Ok(handle_prompt_errors(login_flow(
        global,
        input.str("target"),
        input.str("method"),
        input.list("answer"),
        server_args(input),
    ))
    .await)
}

/// `auth login` with explicit arguments (also used by `acp --login`).
pub async fn login_flow(
    global: &Global,
    target: Option<String>,
    method: Option<String>,
    answers: Vec<String>,
    server: connection::Args<'_>,
) -> Result<(), Flow> {
    if target.is_none() {
        require_interactive(
            "Pass an integration ID or name when running without an interactive terminal",
        )?;
    }
    ui::intro("Connect an integration");
    let server = connection::resolve(global, server).await?;
    let client = server.client();
    let dir = cwd();
    if let Some(t) = &target
        && let Ok(u) = url::Url::parse(t)
        && matches!(u.scheme(), "http" | "https")
    {
        let sp = ui::Spinner::start("Discovering authentication provider...");
        match client
            .call(
                "experimental.integration.wellknown.add",
                Req::new().body(json!({"url": t, "location": {"directory": dir}})),
            )
            .await
        {
            Ok(_) => sp.stop("Authentication provider discovered", 0),
            Err(e) => {
                sp.stop("Discovery failed", 1);
                return Err(e.into());
            }
        }
    }
    let integrations = load_integrations(&client).await?;
    let integration = match &target {
        Some(t) => resolve_integration(&integrations, t)?,
        None => {
            let choices = login_choices(&integrations);
            if choices.is_empty() {
                return Err(Flow::Error(anyhow::anyhow!(
                    "No authentication integrations are available"
                )));
            }
            let id = ui::select_integration(choices, "integration")?;
            resolve_integration(&integrations, &id)?
        }
    };
    let name = s(&integration, "name").to_string();
    let methods = connect_methods(&integration);
    if methods.is_empty() {
        return Err(Flow::Error(anyhow::anyhow!(
            "{name} has no interactive login methods"
        )));
    }
    let method = match method {
        Some(m) => resolve_method(&methods, &m)?,
        None if methods.len() == 1 => methods[0].clone(),
        None => {
            require_interactive("Pass --method when running without an interactive terminal")?;
            let choices: Vec<ui::Choice> = methods
                .iter()
                .map(|m| {
                    if s(m, "type") == "key" {
                        ui::Choice {
                            value: "key".into(),
                            label: m
                                .get("label")
                                .and_then(Value::as_str)
                                .unwrap_or("API key")
                                .into(),
                            hint: None,
                        }
                    } else {
                        ui::Choice {
                            value: s(m, "id").into(),
                            label: s(m, "label").into(),
                            hint: None,
                        }
                    }
                })
                .collect();
            let id = ui::select("Select login method", &choices, None)?;
            resolve_method(&methods, &id)?
        }
    };
    let form = if s(&method, "type") == "command" {
        None
    } else {
        method.get("form")
    };
    let answer = answer_form(form, &answers)?;
    let id = s(&integration, "id").to_string();
    match s(&method, "type") {
        "key" => {
            require_interactive("API key input requires an interactive terminal")?;
            let prompt = method
                .get("label")
                .and_then(Value::as_str)
                .map(String::from)
                .unwrap_or_else(|| format!("Enter your {name} API key"));
            let key = ui::password(&prompt, &ui::required)?;
            let sp = ui::Spinner::start("Saving credential...");
            let mut body = json!({"key": key, "location": {"directory": dir}});
            if let Some(a) = &answer {
                body["answer"] = a.clone();
            }
            match client
                .call(
                    "integration.connect.key",
                    Req::new().path("integrationID", &id).body(body),
                )
                .await
            {
                Ok(_) => sp.stop(&format!("Connected to {name}"), 0),
                Err(e) => {
                    sp.stop("Authentication failed", 1);
                    return Err(e.into());
                }
            }
        }
        "external" => {
            let sp = ui::Spinner::start("Saving credential...");
            let mut body = json!({"methodID": s(&method, "id"), "location": {"directory": dir}});
            if let Some(a) = &answer {
                body["answer"] = a.clone();
            }
            match client
                .call(
                    "integration.connect.external",
                    Req::new().path("integrationID", &id).body(body),
                )
                .await
            {
                Ok(_) => sp.stop(&format!("Connected to {name}"), 0),
                Err(e) => {
                    sp.stop("Authentication failed", 1);
                    return Err(e.into());
                }
            }
        }
        "command" => command_login(&client, &integration, &method).await?,
        _ => oauth_login(&client, &integration, &method, answer, None).await?,
    }
    ui::outro("Done");
    Ok(())
}

async fn command_login(client: &Client, integration: &Value, method: &Value) -> Result<(), Flow> {
    let (id, name, dir) = (
        s(integration, "id").to_string(),
        s(integration, "name").to_string(),
        cwd(),
    );
    let sp = ui::Spinner::start("Starting authentication command...");
    let started = match client
        .call(
            "integration.command.connect",
            Req::new()
                .path("integrationID", &id)
                .body(json!({"methodID": s(method, "id"), "location": {"directory": dir}})),
        )
        .await
    {
        Ok(v) => v,
        Err(e) => {
            sp.stop("Authentication failed", 1);
            return Err(e.into());
        }
    };
    let attempt = started
        .pointer("/data/attemptID")
        .and_then(Value::as_str)
        .unwrap_or("")
        .to_string();
    sp.stop("Authentication command started", 0);
    ui::log::step("Waiting for authentication command...");
    let mut printed = 0usize;
    let result = loop {
        let status = client
            .call(
                "integration.command.status",
                Req::new()
                    .path("integrationID", &id)
                    .path("attemptID", &attempt)
                    .location(&dir),
            )
            .await;
        let status = match status {
            Ok(s) => s.get("data").cloned().unwrap_or(Value::Null),
            Err(e) => break Err(Flow::from(e)),
        };
        if s(&status, "status") != "pending" {
            break match s(&status, "status") {
                "complete" => {
                    ui::log::success(&format!("Connected to {name}"));
                    Ok(())
                }
                "failed" => Err(Flow::Error(anyhow::anyhow!("{}", s(&status, "message")))),
                _ => Err(Flow::Error(anyhow::anyhow!("Authentication expired"))),
            };
        }
        let message = s(&status, "message");
        if let Some(end) = message.rfind('\n').map(|i| i + 1)
            && end > printed
        {
            let output = message[printed..end].trim();
            printed = end;
            if !output.is_empty() {
                ui::log::message(output);
            }
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    let _ = client
        .call(
            "integration.command.cancel",
            Req::new()
                .path("integrationID", &id)
                .path("attemptID", &attempt)
                .location(&dir)
                .timeout(Duration::from_secs(5)),
        )
        .await;
    result
}

/// `oauthLogin` (also used by `mcp auth`).
pub async fn oauth_login(
    client: &Client,
    integration: &Value,
    method: &Value,
    answer: Option<Value>,
    label: Option<String>,
) -> Result<(), Flow> {
    let (id, name, dir) = (
        s(integration, "id").to_string(),
        s(integration, "name").to_string(),
        cwd(),
    );
    let sp = ui::Spinner::start("Starting authorization...");
    let mut body = json!({"methodID": s(method, "id"), "location": {"directory": dir}});
    if let Some(a) = answer {
        body["answer"] = a;
    }
    if let Some(l) = label {
        body["label"] = Value::String(l);
    }
    let started = match client
        .call(
            "integration.oauth.connect",
            Req::new().path("integrationID", &id).body(body),
        )
        .await
    {
        Ok(v) => v.get("data").cloned().unwrap_or(Value::Null),
        Err(e) => {
            sp.stop("Authentication failed", 1);
            return Err(e.into());
        }
    };
    let attempt = s(&started, "attemptID").to_string();
    // The finalizer that cancels the attempt also runs when the command is interrupted.
    let cancel = CancelAttempt {
        client: client.clone(),
        integration: id.clone(),
        attempt: attempt.clone(),
        directory: dir.clone(),
        armed: true,
    };
    sp.stop("Authorization started", 0);
    ui::log::info(s(&started, "instructions"));
    ui::log::info(s(&started, "url"));
    if ui::interactive() {
        ui::open_url(s(&started, "url"));
    }
    let result = async {
        if s(&started, "mode") == "code" {
            require_interactive(
                "This login requires an interactive terminal to enter the authorization code",
            )?;
            let code = ui::text(
                "Paste the authorization code",
                ui::TextOptions::default(),
                &ui::required,
            )?;
            let sp = ui::Spinner::start("Completing authorization...");
            return match client
                .call(
                    "integration.oauth.complete",
                    Req::new()
                        .path("integrationID", &id)
                        .path("attemptID", &attempt)
                        .body(json!({"code": code, "location": {"directory": dir}})),
                )
                .await
            {
                Ok(_) => {
                    sp.stop(&format!("Connected to {name}"), 0);
                    Ok(())
                }
                Err(e) => {
                    sp.stop("Authentication failed", 1);
                    Err(Flow::from(e))
                }
            };
        }
        ui::log::step("Waiting for authorization...");
        // `waitForOAuth`: the attempt's status once it is no longer pending.
        let wait = async {
            loop {
                let status = client
                    .call(
                        "integration.oauth.status",
                        Req::new()
                            .path("integrationID", &id)
                            .path("attemptID", &attempt)
                            .location(&dir),
                    )
                    .await?;
                let status = status.get("data").cloned().unwrap_or(Value::Null);
                if s(&status, "status") != "pending" {
                    return Ok::<Value, Flow>(status);
                }
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
        };
        let status = if started.get("paste") == Some(&Value::Bool(true)) && ui::interactive() {
            // The pasted redirect URL races the wait; the attempt still settles through its status.
            ui::clear_abort();
            let paste = tokio::task::spawn_blocking({
                let (client, id, attempt, dir) =
                    (client.clone(), id.clone(), attempt.clone(), dir.clone());
                let handle = tokio::runtime::Handle::current();
                move || paste_redirect(&handle, &client, &id, &attempt, &dir)
            });
            let status = wait.await;
            ui::abort_prompt();
            let _ = paste.await;
            ui::clear_abort();
            status?
        } else {
            wait.await?
        };
        match s(&status, "status") {
            "complete" => {
                ui::log::success(&format!("Connected to {name}"));
                Ok(())
            }
            "failed" => Err(Flow::Error(anyhow::anyhow!("{}", s(&status, "message")))),
            _ => Err(Flow::Error(anyhow::anyhow!("Authorization expired"))),
        }
    }
    .await;
    cancel.run().await;
    result
}

/// `pasteRedirect`: hands the redirect URL to the attempt; a rejected paste asks again. Ends when the prompt is
/// aborted (the wait finished first) or cancelled.
fn paste_redirect(
    handle: &tokio::runtime::Handle,
    client: &Client,
    id: &str,
    attempt: &str,
    dir: &str,
) {
    paste_loop(
        || {
            ui::text(
                "If the browser can't reach this machine, paste the URL it was redirected to",
                ui::TextOptions::default(),
                &ui::required,
            )
            .ok()
        },
        |code| {
            let req = Req::new()
                .path("integrationID", id)
                .path("attemptID", attempt)
                .body(json!({"code": code, "location": {"directory": dir}}));
            handle
                .block_on(client.call("integration.oauth.complete", req))
                .map(|_| ())
                .map_err(|e| e.to_string())
        },
        ui::log::error,
    )
}

/// The loop of `pasteRedirect`: ask, hand the answer over, and on an error log it and ask again; ends once a paste
/// is accepted or the prompt ends without an answer.
pub(super) fn paste_loop(
    mut ask: impl FnMut() -> Option<String>,
    mut complete: impl FnMut(&str) -> Result<(), String>,
    mut log: impl FnMut(&str),
) {
    while let Some(code) = ask() {
        match complete(&code) {
            Ok(()) => return,
            Err(e) => log(&e),
        }
    }
}

/// The finalizer of an OAuth attempt: `integration.oauth.cancel` (5 s), also when the command is interrupted.
struct CancelAttempt {
    pub(super) client: Client,
    integration: String,
    attempt: String,
    directory: String,
    armed: bool,
}

impl CancelAttempt {
    async fn request(client: Client, integration: String, attempt: String, directory: String) {
        let req = Req::new()
            .path("integrationID", &integration)
            .path("attemptID", &attempt)
            .location(&directory)
            .timeout(Duration::from_secs(5));
        let _ = client.call("integration.oauth.cancel", req).await;
    }

    async fn run(mut self) {
        self.armed = false;
        Self::request(
            self.client.clone(),
            self.integration.clone(),
            self.attempt.clone(),
            self.directory.clone(),
        )
        .await;
    }
}

impl Drop for CancelAttempt {
    fn drop(&mut self) {
        if self.armed {
            crate::signals::defer(Self::request(
                self.client.clone(),
                self.integration.clone(),
                self.attempt.clone(),
                self.directory.clone(),
            ));
        }
    }
}
