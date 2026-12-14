//! Unit tests for `permission`.

/// permission.test.ts (2.4.1, #64626): file rules match without case where file systems ignore it by default.
#[test]
fn matches_file_rules_without_case_where_file_systems_ignore_it() {
    let rule = |action: &str, resource: &str, effect: Effect| PermissionRule {
        action: action.into(),
        resource: resource.into(),
        effect,
    };
    let rules = vec![
        rule("*", "*", Effect::Allow),
        rule("edit", ".opencode/*", Effect::Ask),
        rule("read", "*.env", Effect::Deny),
        rule("shell", "git push*", Effect::Ask),
    ];
    let files = cfg!(any(target_os = "macos", windows));
    assert_eq!(
        evaluate("edit", ".OPENCODE/plugins/guard.ts", &rules).effect,
        if files { Effect::Ask } else { Effect::Allow }
    );
    assert_eq!(
        evaluate("read", "Secrets.ENV", &rules).effect,
        if files { Effect::Deny } else { Effect::Allow }
    );
    // Commands and other resources keep their case outside Windows.
    assert_eq!(
        evaluate("shell", "GIT PUSH origin dev", &rules).effect,
        if cfg!(windows) {
            Effect::Ask
        } else {
            Effect::Allow
        }
    );
    assert!(crate::wildcard::matches_case(
        ".OPENCODE/x",
        ".opencode/*",
        true
    ));
    assert_eq!(
        crate::wildcard::matches(".OPENCODE/x", ".opencode/*"),
        cfg!(windows)
    );
}
use super::*;

#[derive(Default)]
struct Ctx {
    saved: Mutex<Vec<PermissionRule>>,
    hooked: Arc<Mutex<Vec<Value>>>,
    replies: Mutex<Vec<(String, String)>>,
}

impl PermissionContext for Ctx {
    fn configured(&self, session_id: &str, _agent: Option<&str>) -> Option<Ruleset> {
        let effect = match session_id {
            "ses_deny" => Effect::Deny,
            "ses_allow" => Effect::Allow,
            _ => Effect::Ask,
        };
        (session_id != "ses_gone").then(|| {
            vec![PermissionRule {
                action: "*".into(),
                resource: "*".into(),
                effect,
            }]
        })
    }
    fn saved(&self, _session_id: &str) -> Vec<PermissionRule> {
        self.saved.lock().clone()
    }
    fn save(&self, _session_id: &str, action: &str, resources: &[String]) {
        self.saved
            .lock()
            .extend(resources.iter().map(|r| PermissionRule {
                action: action.into(),
                resource: r.clone(),
                effect: Effect::Allow,
            }));
    }
    fn publish(&self, kind: &str, data: Value) {
        if kind == "permission.replied" {
            self.replies.lock().push((
                data["requestID"].as_str().unwrap().into(),
                data["reply"].as_str().unwrap().into(),
            ));
        }
    }
    fn evaluate_hook(
        &self,
        _session_id: &str,
        mut event: Value,
    ) -> futures::future::BoxFuture<'static, Value> {
        let hooked = self.hooked.clone();
        Box::pin(async move {
            hooked.lock().push(event.clone());
            // A plugin keeps asking for `veto.env` even when a saved rule allows it.
            if event["resources"]
                .as_array()
                .is_some_and(|r| r.iter().any(|v| v == "veto.env"))
            {
                event["effect"] = "ask".into();
            }
            event
        })
    }
}

fn input(id: &str, session: &str, resource: &str, save: bool) -> AssertInput {
    let mut metadata = serde_json::Map::new();
    metadata.insert("file".into(), resource.into());
    AssertInput {
        id: Some(id.into()),
        session_id: session.into(),
        action: "read".into(),
        resources: vec![resource.into()],
        save: save.then(|| vec!["*".into()]),
        metadata: Some(metadata),
        source: None,
        agent: Some("build".into()),
    }
}

// permission.test.ts "shows a nested call's request on its parent's row until the scope closes" (2.3.1, #64324)
#[tokio::test]
async fn shows_a_nested_calls_request_on_its_parents_row_until_the_scope_closes() {
    let perms = Permissions::new(Arc::new(Ctx::default()));
    let source = Source {
        kind: "tool".into(),
        message_id: "msg_test".into(),
        id: "call_child_64324".into(),
    };
    let ask = |id: &str| {
        let mut asked = input(id, "ses_1", "a.txt", false);
        asked.source = Some(source.clone());
        perms.ask(asked)
    };
    {
        let _nested = nested("call_child_64324", "call_parent_64324");
        ask("per_nested").await;
    }
    ask("per_after").await;
    assert_eq!(
        perms.get("per_nested").unwrap().source,
        Some(Source {
            id: "call_parent_64324".into(),
            ..source.clone()
        })
    );
    assert_eq!(perms.get("per_after").unwrap().source, Some(source));
}

// permission.test.ts "rejects sibling requests in the same step and leaves another step's request pending" (2.3.1)
#[tokio::test]
async fn rejects_siblings_in_the_same_step_only() {
    let perms = Permissions::new(Arc::new(Ctx::default()));
    let ask = |call: &str, message: &str| {
        let mut asked = input(&format!("per_{call}"), "ses_1", "a.txt", false);
        asked.source = Some(Source {
            kind: "tool".into(),
            message_id: message.into(),
            id: format!("call_{call}"),
        });
        perms.ask(asked)
    };
    ask("first", "msg_one").await;
    ask("sibling", "msg_one").await;
    ask("other", "msg_two").await;
    perms.reply("per_first", Reply::Reject, None).await.unwrap();
    assert_eq!(
        perms.list().into_iter().map(|r| r.id).collect::<Vec<_>>(),
        ["per_other"]
    );
}

// permission.test.ts "checks for a deny without asking"
#[tokio::test]
async fn checks_for_a_deny_without_asking() {
    let ctx = Arc::new(Ctx::default());
    let perms = Permissions::new(ctx.clone());
    perms
        .assert_not_denied(input("per_a", "ses_1", "a.txt", false))
        .await
        .unwrap();
    assert!(perms.list().is_empty());
    let error = perms
        .assert_not_denied(input("per_b", "ses_deny", "a.txt", false))
        .await
        .unwrap_err();
    assert!(
        matches!(error, PermissionError::Blocked { ref permission, .. } if permission == "read")
    );
    assert!(perms.list().is_empty());
}

// permission.test.ts "reports whether a request is already allowed without asking" (#60689)
#[tokio::test]
async fn reports_whether_a_request_is_already_allowed_without_asking() {
    let ctx = Arc::new(Ctx::default());
    let perms = Permissions::new(ctx.clone());
    assert!(!perms.allows(input("per_a", "ses_1", "a.txt", false)).await);
    assert!(perms.list().is_empty());
    ctx.saved.lock().push(PermissionRule {
        action: "read".into(),
        resource: "*".into(),
        effect: Effect::Allow,
    });
    assert!(perms.allows(input("per_b", "ses_1", "a.txt", false)).await);
    // The evaluate hook still decides: here it keeps asking for `veto.env`.
    assert!(
        !perms
            .allows(input("per_c", "ses_1", "veto.env", false))
            .await
    );
    assert!(
        !perms
            .allows(input("per_d", "ses_deny", "a.txt", false))
            .await
    );
    assert!(
        !perms
            .allows(input("per_e", "ses_gone", "a.txt", false))
            .await
    );
    perms.close();
    assert!(!perms.allows(input("per_f", "ses_1", "a.txt", false)).await);
}

#[tokio::test]
async fn always_recheck_runs_the_evaluate_hook() {
    let ctx = Arc::new(Ctx::default());
    let perms = Arc::new(Permissions::new(ctx.clone()));
    let mut waits = vec![];
    for (id, session, resource, save) in [
        ("per_a", "ses_1", "a.env", true),
        ("per_b", "ses_2", "b.env", false),
        ("per_c", "ses_1", "veto.env", false),
        ("per_d", "ses_gone", "d.env", false),
    ] {
        if session == "ses_gone" {
            // A pending request whose session disappeared is skipped by the re-check.
            let request = Permissions::request(&input(id, session, resource, save));
            waits.push(perms.create(request, Some("build".into())));
            continue;
        }
        let p = perms.clone();
        let i = input(id, session, resource, save);
        let handle = tokio::spawn(async move { p.assert(i).await });
        tokio::task::yield_now().await;
        while !perms.list().iter().any(|r| r.id == id) {
            tokio::task::yield_now().await;
        }
        let (tx, rx) = oneshot::channel();
        tokio::spawn(async move {
            let _ = tx.send(handle.await.unwrap());
        });
        waits.push(rx);
    }
    ctx.hooked.lock().clear();
    perms.reply("per_a", Reply::Always, None).await.unwrap();
    let remaining: Vec<String> = perms.list().into_iter().map(|r| r.id).collect();
    assert_eq!(remaining, vec!["per_c", "per_d"]);
    assert_eq!(
        *ctx.replies.lock(),
        vec![
            ("per_a".into(), "always".into()),
            ("per_b".into(), "always".into())
        ]
    );
    // The hook saw the re-checked requests with their stored metadata (not the missing session's).
    let hooked = ctx.hooked.lock().clone();
    assert_eq!(hooked.len(), 2);
    assert_eq!(hooked[0]["resources"], serde_json::json!(["b.env"]));
    assert_eq!(hooked[0]["metadata"], serde_json::json!({"file": "b.env"}));
    assert_eq!(hooked[0]["effect"], "allow");
    assert_eq!(hooked[1]["resources"], serde_json::json!(["veto.env"]));
    let mut waits = waits.into_iter();
    assert!(waits.next().unwrap().await.unwrap().is_ok());
    assert!(waits.next().unwrap().await.unwrap().is_ok());
}

#[test]
#[should_panic(expected = "Duplicate pending permission ID")]
fn duplicate_permission_id_must_not_replace_pending_approval() {
    let perms = Permissions::new(Arc::new(Ctx::default()));
    let first = Permissions::request(&input("per_duplicate", "ses_1", "first.txt", false));
    let second = Permissions::request(&input("per_duplicate", "ses_1", "second.txt", false));
    let _first_waiter = perms.create(first, None);
    assert_eq!(
        perms.get("per_duplicate").unwrap().resources,
        vec!["first.txt"]
    );
    let _second_waiter = perms.create(second, None);
}

#[tokio::test]
async fn unattended_hook_downgrade_requires_fresh_explicit_allow() {
    let ctx = Arc::new(Ctx::default());
    let perms = Permissions::new(ctx);
    // The test hook changes `veto.env` from configured allow to ask.
    let previously_allowed = input("per_downgrade", "ses_allow", "veto.env", false);
    assert!(!unattended(vec![], perms.allows(previously_allowed.clone())).await);
    assert!(
        !unattended(
            vec![PermissionRule {
                action: "read".into(),
                resource: "*.txt".into(),
                effect: Effect::Allow
            }],
            perms.allows(previously_allowed.clone())
        )
        .await
    );
    let explicitly_allowed = vec![PermissionRule {
        action: "read".into(),
        resource: "veto.env".into(),
        effect: Effect::Allow,
    }];
    assert!(unattended(explicitly_allowed, perms.allows(previously_allowed)).await);
    // Pre-hook ask may be settled by an unattended allow; configured deny is never overridden.
    let allow = vec![PermissionRule {
        action: "read".into(),
        resource: "*".into(),
        effect: Effect::Allow,
    }];
    assert!(
        unattended(
            allow.clone(),
            perms.allows(input("per_ask", "ses_1", "file.txt", false))
        )
        .await
    );
    assert!(
        !unattended(
            allow,
            perms.allows(input("per_deny", "ses_deny", "file.txt", false))
        )
        .await
    );
}

// permission.test.ts "grants artifact_publish only through an allow that names it" (2.4.6)
#[tokio::test]
async fn artifact_publish_requires_a_named_allow() {
    let ctx = Arc::new(Ctx::default());
    let perms = Permissions::new(ctx.clone());
    let mut publish = input("per_pub", "ses_allow", "console:org_1:private", false);
    publish.action = "artifact_publish".into();
    // ses_allow's blanket `*/* allow` does not grant it: it asks.
    assert!(!perms.allows(publish.clone()).await);
    let mut read = input("per_read", "ses_allow", "src/index.ts", false);
    read.action = "read".into();
    assert!(perms.allows(read).await);
    // A saved allow naming the action grants it for matching destinations.
    ctx.saved.lock().push(PermissionRule {
        action: "artifact_publish".into(),
        resource: "console:*".into(),
        effect: Effect::Allow,
    });
    assert!(perms.allows(publish.clone()).await);
    let mut other = publish;
    other.resources = vec!["s3:bucket:public".into()];
    assert!(!perms.allows(other).await);
    // A blanket deny still wins over the named allow.
    let mut denied = input("per_denied", "ses_deny", "console:org_1:private", false);
    denied.action = "artifact_publish".into();
    assert!(!perms.allows(denied).await);
}
