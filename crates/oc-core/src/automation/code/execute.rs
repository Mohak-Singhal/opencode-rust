//! Running a program once under the permissions authorized at creation.

use super::*;

/// `run`: runs the program once under the permissions authorized at creation, in `directory`. Plugin activation
/// counts toward the time cap.
pub async fn run(
    automations: &Automations,
    session: &SessionInfo,
    action: &Value,
    input: RunInput,
    directory: &str,
) -> Result<Outcome, AutomationError> {
    if !std::path::Path::new(directory).is_dir() {
        return Err(AutomationError::DirectoryNotFound(directory.to_string()));
    }
    match tokio::time::timeout(
        Duration::from_millis(TIMEOUT_MS),
        run_once(automations, session, action, input, directory),
    )
    .await
    {
        Ok(outcome) => outcome,
        Err(_) => Ok(Outcome::failed(format!("Timed out after {TIMEOUT_MS}ms"))),
    }
}

async fn run_once(
    automations: &Automations,
    session: &SessionInfo,
    action: &Value,
    input: RunInput,
    directory: &str,
) -> Result<Outcome, AutomationError> {
    let env = automations.env(session, directory).await?;
    let Some(agent) = env.agent.clone() else {
        return Ok(Outcome::failed(format!(
            "Agent not found: {}",
            env.agent_id
        )));
    };
    let Some(app) = automations.app() else {
        return Ok(Outcome::failed("Session runner is not available"));
    };
    let Some(engine) = automations.engine() else {
        return Ok(Outcome::failed("Session runner is not available"));
    };
    let code = action
        .get("code")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let scanned = match scan(code) {
        Ok(scanned) => scanned,
        Err(error) => return Ok(Outcome::failed(error)),
    };
    let paths = scanned.tools.clone();
    let resolved = match resolve_capabilities(&env, &scanned).await {
        Ok(actions) => actions,
        Err(error) if error.starts_with("Unknown Code Mode tool: ") => {
            return Ok(Outcome::Skipped { error });
        }
        Err(error) => return Ok(Outcome::failed(error)),
    };
    let mut actions = vec!["execute".to_string()];
    actions.extend(resolved);
    let rules = crate::permission::merge(&[
        &agent.permissions,
        session.permissions.as_deref().unwrap_or(&[]),
    ]);
    // Unattended rules come after the configured ones and the last match wins, so restate every scoped rule after
    // the grant: the approval stands in for the catch-all `*` only, and a scoped `ask` still needs a person.
    let unattended: Vec<PermissionRule> = actions
        .iter()
        .flat_map(|item| std::iter::once(allow(item, "*")).chain(scoped_rules(&rules, item)))
        .collect();

    // A deny added to config after creation still wins.
    let not_denied = crate::permission::unattended(unattended.clone(), async {
        for item in &actions {
            app.permissions
                .assert_not_denied(assert_input(
                    session,
                    &agent.id,
                    None,
                    item,
                    vec!["*".into()],
                    None,
                ))
                .await?;
        }
        Ok::<(), PermissionError>(())
    })
    .await;
    if let Err(error) = not_denied {
        return Ok(Outcome::failed(error.to_string()));
    }

    let mut bindings = Map::new();
    bindings.insert("state".into(), input.state.clone());
    bindings.insert("now".into(), json!(input.now));
    bindings.insert("runs".into(), json!(input.runs));
    bindings.insert(
        "args".into(),
        action.get("args").cloned().unwrap_or(Value::Null),
    );
    if let Some(event) = &input.event {
        bindings.insert("event".into(), event.clone());
    }
    let mut globals: Vec<(String, Value)> = bindings
        .iter()
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    globals.push(("input".into(), Value::Object(bindings)));
    let result = crate::permission::unattended(
        unattended,
        engine.run_check(
            &env,
            session,
            &agent.id,
            &input.message_id,
            Some(&input.automation_id),
            code,
            &paths,
            globals,
            &rules,
            code_limits(),
        ),
    )
    .await;
    let output = |logs: Option<&Vec<String>>| {
        logs.filter(|l| !l.is_empty())
            .map(|l| bounded_output(&l.join("\n")))
    };
    match result {
        ExecResult::Failure { error, logs, .. } => Ok(Outcome::Failed {
            error: error.message,
            output: output(logs.as_ref()),
        }),
        ExecResult::Success {
            value,
            logs,
            truncated,
            ..
        } => {
            let output = output(logs.as_ref());
            if let Some(error) = oversized_value_error(&value, truncated) {
                return Ok(Outcome::Failed { error, output });
            }
            match decode_result(&value) {
                Err(failure) => Ok(Outcome::Failed {
                    error: format!(
                        "An automation must return nothing or {{ state?, done?, send? }}: SchemaError({failure})"
                    ),
                    output,
                }),
                Ok((state, done, send)) => Ok(Outcome::Ok {
                    state,
                    done,
                    send,
                    output,
                }),
            }
        }
    }
}
