//! Authorizing a program at creation under narrow unattended rules.

use super::*;

pub(super) fn allow(action: &str, resource: &str) -> PermissionRule {
    PermissionRule {
        action: action.into(),
        resource: resource.into(),
        effect: Effect::Allow,
    }
}

/// `scopedRules(rules, action)`: rules for `action` that name specific resources rather than `*`, in order.
pub(super) fn scoped_rules(rules: &[PermissionRule], action: &str) -> Vec<PermissionRule> {
    rules
        .iter()
        .filter(|r| r.resource != "*" && crate::wildcard::matches(action, &r.action))
        .cloned()
        .collect()
}

/// `resolveCapabilities(scanned)`: the permission each registered Code Mode tool the program calls asks for, then the
/// extension permissions, deduplicated. A tool is found by its registry ID (`path` with `.` as `_`), and must be a
/// Code Mode tool at exactly that path (`Tool.codeModeTools`).
pub(super) async fn resolve_capabilities(
    env: &crate::runner::CheckEnv,
    scanned: &Scanned,
) -> Result<Vec<String>, String> {
    let mut actions = Vec::new();
    if !scanned.tools.is_empty() {
        env.flush_mcp().await;
        let registered = env.registry.list();
        for path in &scanned.tools {
            let id = path.replace('.', "_");
            let Some((id, tool)) = registered.iter().find(|(registered, t)| {
                *registered == id
                    && t.options().codemode
                    && crate::codemode::qualified_name(t.as_ref()) == *path
            }) else {
                return Err(format!("Unknown Code Mode tool: {path}"));
            };
            actions.push(tool.options().permission.unwrap_or_else(|| id.clone()));
        }
    }
    actions.extend(scanned.actions.iter().cloned());
    Ok(dedupe(actions))
}

pub(super) fn assert_input(
    session: &SessionInfo,
    agent: &str,
    invocation: Option<&Invocation>,
    action: &str,
    resources: Vec<String>,
    metadata: Option<Map<String, Value>>,
) -> AssertInput {
    AssertInput {
        id: None,
        session_id: invocation
            .map(|i| i.session_id.clone())
            .unwrap_or_else(|| session.id.clone()),
        action: action.into(),
        resources,
        save: None,
        metadata,
        source: invocation.map(|i| i.source.clone()),
        agent: Some(
            invocation
                .map(|i| i.agent.clone())
                .unwrap_or_else(|| agent.to_string()),
        ),
    }
}

/// `authorize`: runs in the creating session's location while the user is present. Asks once for tool and extension
/// permissions (and for `execute` if none of those needed approval), without saving, so every run can be allowed
/// unattended.
pub async fn authorize(
    automations: &Automations,
    session: &SessionInfo,
    name: &str,
    trigger: &Value,
    action: &Value,
    invocation: Option<&Invocation>,
    directory: &str,
) -> Result<(), AutomationError> {
    let code = action
        .get("code")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let scanned = scan(code).map_err(AutomationError::Invalid)?;
    let env = automations.env(session, directory).await?;
    if let Some(invocation) = invocation
        && !matches_author(
            session,
            env.agent.as_ref().map(|a| a.id.as_str()),
            invocation,
        )
    {
        return Err(AutomationError::Invalid(
            "Create the automation with the session's current agent".into(),
        ));
    }
    let actions = resolve_capabilities(&env, &scanned)
        .await
        .map_err(AutomationError::Invalid)?;
    let app = automations.app().ok_or(AutomationError::Declined)?;
    let agent_rules = env
        .agent
        .as_ref()
        .map(|a| a.permissions.clone())
        .unwrap_or_default();
    let rules =
        crate::permission::merge(&[&agent_rules, session.permissions.as_deref().unwrap_or(&[])]);
    // A rule scoped to some resources (`vault:*: ask`) must prompt too, not only the catch-all `*`.
    let resources = |item: &str| -> Vec<String> {
        dedupe(
            std::iter::once("*".to_string()).chain(
                scoped_rules(&rules, item)
                    .into_iter()
                    .filter(|r| r.effect == Effect::Ask)
                    .map(|r| r.resource),
            ),
        )
    };
    let request = |item: &str, metadata: Option<Map<String, Value>>| {
        assert_input(
            session,
            &env.agent_id,
            invocation,
            item,
            resources(item),
            metadata,
        )
    };
    let mut all = vec!["execute".to_string()];
    all.extend(actions.iter().cloned());
    // Fail fast on any explicit deny before asking the user to approve earlier tools.
    for item in &all {
        app.permissions
            .assert_not_denied(request(item, None))
            .await
            .map_err(AutomationError::from_permission)?;
    }
    // A capability's approval also covers running the program; otherwise ask to run `execute` itself.
    let mut allowed = true;
    for item in &actions {
        allowed &= app.permissions.allows(request(item, None)).await;
    }
    let mut metadata = Map::new();
    metadata.insert("automation".into(), json!(name));
    metadata.insert("trigger".into(), trigger.clone());
    metadata.insert("unattended".into(), json!(true));
    metadata.insert("code".into(), json!(code));
    metadata.insert("tools".into(), json!(scanned.tools));
    for item in if allowed { &all } else { &actions } {
        // No `save`: "always" would save a project-wide allow, while runs are allowed through Unattended.
        app.permissions
            .assert(request(item, Some(metadata.clone())))
            .await
            .map_err(AutomationError::from_permission)?;
    }
    Ok(())
}
