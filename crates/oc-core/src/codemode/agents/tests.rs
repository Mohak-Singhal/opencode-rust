use super::*;
use oc_tools::host::{CodeModeWorkerAskRequest, CodeModeWorkerJob};
use serde_json::json;
use std::sync::atomic::AtomicUsize;
static NEXT_MOCK_WORKER: AtomicUsize = AtomicUsize::new(0);
static NEXT_MOCK_CALL: AtomicUsize = AtomicUsize::new(0);

#[derive(Default)]
struct MockHost {
    agent_calls: AtomicUsize,
    llm_calls: AtomicUsize,
    worker_starts: AtomicUsize,
    worker_asks: AtomicUsize,
    worker_stops: AtomicUsize,
    worker_closes: AtomicUsize,
    worker_id: parking_lot::Mutex<String>,
    response: parking_lot::Mutex<Value>,
}

#[async_trait::async_trait]
impl oc_tools::ToolHost for MockHost {
    async fn ask_permission(
        &self,
        _: oc_tools::host::PermissionRequest,
    ) -> Result<(), oc_tools::host::PermissionError> {
        Ok(())
    }
    async fn code_mode_agent(
        &self,
        _: CodeModeAgentRequest,
        _: tokio_util::sync::CancellationToken,
    ) -> Result<Value, String> {
        self.agent_calls.fetch_add(1, Ordering::Relaxed);
        Ok(self.response.lock().clone())
    }
    async fn code_mode_llm(
        &self,
        _: CodeModeAgentRequest,
        _: tokio_util::sync::CancellationToken,
    ) -> Result<Value, String> {
        self.llm_calls.fetch_add(1, Ordering::Relaxed);
        Ok(self.response.lock().clone())
    }

    async fn code_mode_worker_start(
        &self,
        _: CodeModeWorkerStartRequest,
        _: tokio_util::sync::CancellationToken,
    ) -> Result<String, String> {
        self.worker_starts.fetch_add(1, Ordering::Relaxed);
        let id = format!(
            "ses_worker_{}",
            NEXT_MOCK_WORKER.fetch_add(1, Ordering::Relaxed)
        );
        *self.worker_id.lock() = id.clone();
        open_worker(&id);
        Ok(id)
    }

    async fn code_mode_worker_ask(
        &self,
        _: CodeModeWorkerAskRequest,
        _: tokio_util::sync::CancellationToken,
    ) -> Result<Value, String> {
        self.worker_asks.fetch_add(1, Ordering::Relaxed);
        Ok(self.response.lock().clone())
    }

    async fn code_mode_worker_jobs(&self, _: &str) -> Result<Vec<CodeModeWorkerJob>, String> {
        Ok(Vec::new())
    }

    async fn code_mode_worker_stop(&self, _: &str) -> Result<(), String> {
        self.worker_stops.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    async fn code_mode_worker_close(&self, child_id: &str) -> Result<(), String> {
        self.worker_closes.fetch_add(1, Ordering::Relaxed);
        close_worker(child_id);
        Ok(())
    }
}

fn context(host: Arc<dyn oc_tools::ToolHost>, enabled: bool) -> ToolContext {
    ToolContext {
        automation_id: None,
        session_id: "ses_test_parent".into(),
        message_id: "msg_test".into(),
        call_id: format!(
            "call_test_{}",
            NEXT_MOCK_CALL.fetch_add(1, Ordering::Relaxed)
        ),
        agent: "build".into(),
        directory: std::env::temp_dir(),
        worktree: std::env::temp_dir(),
        project_id: "project_test".into(),
        workspace_id: None,
        global: Arc::new(oc_util::Global::resolve()),
        cancel: tokio_util::sync::CancellationToken::new(),
        stop: Default::default(),
        progress: Arc::new(|_| {}),
        config: Arc::new(oc_tools::tool::ToolConfig {
            codemode_agents: enabled,
            ..Default::default()
        }),
        host,
        codemode: true,
    }
}

fn runtime(extension: Option<Arc<dyn Extension>>) -> oc_codemode::codemode::CodeMode {
    oc_codemode::codemode::CodeMode::new(
        Vec::new(),
        Arc::new(oc_codemode::host::NoTools),
        extension.into_iter().collect(),
        Default::default(),
    )
    .unwrap()
}

fn result_value(result: oc_codemode::codemode::ExecResult) -> Value {
    match result {
        oc_codemode::codemode::ExecResult::Success { value, .. } => value,
        other => panic!("expected success, got {other:?}"),
    }
}

#[tokio::test]
async fn globals_are_absent_until_enabled_and_route_to_host_services() {
    assert_eq!(
        result_value(runtime(None).execute("return typeof llm").await),
        json!("undefined")
    );
    let host = Arc::new(MockHost {
        response: parking_lot::Mutex::new(json!("model answer")),
        ..Default::default()
    });
    let ext = extension(context(host.clone(), true));
    let mode = runtime(Some(ext));
    assert_eq!(
        result_value(mode.execute("return await llm('classify this')").await),
        json!("model answer")
    );
    assert_eq!(
        result_value(mode.execute("return await agent('inspect this')").await),
        json!("model answer")
    );
    assert_eq!(host.llm_calls.load(Ordering::Relaxed), 1);
    assert_eq!(host.agent_calls.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn callable_global_can_expose_a_dotted_async_function() {
    let start = oc_codemode::host::host_fn_async("start", 0, |_| {
        HostCall::Ready(Ok(HostValue::String("worker-1".into())))
    });
    let agent = with_function_properties(
        oc_codemode::host::host_fn("agent", 0, |_| HostCall::Ready(Ok(HostValue::Null))),
        vec![("start".into(), start)],
    );
    let extension = Arc::new(GlobalsExtension {
        name: "agents".into(),
        modules: vec![],
        globals: vec![("agent".into(), agent)],
    });
    assert_eq!(
        result_value(
            runtime(Some(extension))
                .execute("return await agent.start()")
                .await
        ),
        json!("worker-1")
    );
}

#[tokio::test]
async fn worker_handle_supports_repeated_asks_jobs_stop_and_close() {
    let host = Arc::new(MockHost {
        response: parking_lot::Mutex::new(json!("answer")),
        ..Default::default()
    });
    let mode = runtime(Some(extension(context(host.clone(), true))));
    let result = result_value(mode.execute("const worker = await agent.start({label: 'worker'}); const first = await worker.ask('first'); const second = await worker.ask('second'); const jobs = await worker.jobs(); await worker.stop(); await worker.close(); let closed; try { await worker.ask('after close') } catch (error) { closed = error.message } return [worker.id, first, second, jobs.length, closed]").await);
    let expected_id = host.worker_id.lock().clone();
    assert_eq!(
        result,
        json!([
            expected_id,
            "answer",
            "answer",
            0,
            format!("Worker {} is closed.", expected_id)
        ])
    );
    assert_eq!(host.worker_starts.load(Ordering::Relaxed), 1);
    assert_eq!(host.worker_asks.load(Ordering::Relaxed), 2);
    assert_eq!(host.worker_stops.load(Ordering::Relaxed), 1);
    assert_eq!(host.worker_closes.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn planned_handoff_keeps_workers_alive_until_restart_cleanup() {
    let host = Arc::new(MockHost::default());
    let ctx = context(host.clone(), true);
    let call_id = ctx.call_id.clone();
    let mode = runtime(Some(extension(ctx)));
    let result = result_value(
        mode.execute("const worker = await agent.start(); return worker.id")
            .await,
    );
    let worker_id = result.as_str().expect("worker id").to_string();
    suspend_call_workers(&call_id);
    close_call_workers(&call_id).await;
    assert_eq!(host.worker_closes.load(Ordering::Relaxed), 0);
    assert!(
        worker_is_open(&worker_id),
        "handoff must not close the durable child early"
    );

    // The next process applies the orphan-worker policy after it cannot rebind a process-local handle.
    <MockHost as oc_tools::ToolHost>::code_mode_worker_close(&host, &worker_id)
        .await
        .unwrap();
    close_worker(&worker_id);
    assert_eq!(host.worker_closes.load(Ordering::Relaxed), 1);
}

#[tokio::test]
async fn execute_scope_closes_workers_that_were_not_explicitly_closed() {
    let host = Arc::new(MockHost::default());
    let ctx = context(host.clone(), true);
    let call_id = ctx.call_id.clone();
    let mode = runtime(Some(extension(ctx)));
    let result = result_value(
        mode.execute("const worker = await agent.start(); return worker.id")
            .await,
    );
    assert_eq!(result, json!(host.worker_id.lock().clone()));
    close_call_workers(&call_id).await;
    assert_eq!(host.worker_closes.load(Ordering::Relaxed), 1);
    assert!(!worker_is_open(&host.worker_id.lock()));
}

#[tokio::test]
async fn structured_results_are_checked_against_draft_2020_12_schema() {
    let host = Arc::new(MockHost {
        response: parking_lot::Mutex::new(json!({"ok":true})),
        ..Default::default()
    });
    let mode = runtime(Some(extension(context(host.clone(), true))));
    let schema = "{type:'object',properties:{ok:{type:'boolean'}},required:['ok'],additionalProperties:false}";
    assert_eq!(
        result_value(
            mode.execute(&format!("return await llm('check', {{schema:{schema}}})"))
                .await
        ),
        json!({"ok":true})
    );
    *host.response.lock() = json!({"ok":"yes"});
    let error = result_value(
        mode.execute(&format!(
            "try {{ await llm('check', {{schema:{schema}}}) }} catch (e) {{ return e.message }}"
        ))
        .await,
    );
    assert!(error.as_str().unwrap().contains("boolean"));
}

#[tokio::test]
async fn structured_output_tool_is_child_schema_bound_and_unwraps_root_values() {
    let original = json!({"type":"array","items":{"type":"integer"}});
    let marker = marker("ses_child", Some(&original));
    assert_eq!(marker["childID"], "ses_child");
    assert_eq!(marker["wrapped"], true);
    let root_schema = marker["schema"].clone();
    let host = Arc::new(MockHost::default());
    let ctx = context(host, true);
    let tool = structured_output_tool(root_schema);
    let definition = tool.definition(&DefinitionContext::default());
    assert_eq!(definition.name, OUTPUT_TOOL);
    assert!(!tool.options().codemode);
    let valid = tool
        .execute(json!({"value":[1,2]}), ctx.clone())
        .await
        .unwrap();
    assert_eq!(valid.output, Some(json!({"value":[1,2]})));
    assert!(tool.execute(json!({"value":["bad"]}), ctx).await.is_err());

    let tool_message: oc_schema::Message = serde_json::from_value(json!({
        "type":"assistant", "id":"msg_child", "time":{"created":1,"completed":2},
        "agent":"general", "model":{"providerID":"test","id":"model"},
        "content":[{"type":"tool","id":"call_out","name":"structured_output","state":{"status":"completed","input":{"value":[1,2]},"content":[{"type":"text","text":"Result recorded"}]},"time":{"created":1,"completed":2}}]
    })).unwrap();
    assert_eq!(
        structured_result(&[(1, tool_message)], &original),
        Some(json!([1, 2]))
    );
}
#[test]
fn validates_schema_objects_arrays_and_required_keys() {
    let schema = json!({"type":"object","properties":{"items":{"type":"array","items":{"type":"string"}}},"required":["items"],"additionalProperties":false});
    assert!(structured(json!({"items":["a"]}), &schema).is_ok());
    assert!(structured(json!({"items":[1]}), &schema).is_err());
    assert!(structured(json!({}), &schema).is_err());
    assert!(structured(json!({"items":[],"other":true}), &schema).is_err());
}

#[test]
fn validates_nested_patterns_and_schema_usage_is_run_scoped() {
    let schema = json!({
        "type":"object", "properties":{"code":{"type":"string","pattern":"^[A-Z]{2}[0-9]+$"}},
        "required":["code"], "additionalProperties":false
    });
    assert!(structured(json!({"code":"AB42"}), &schema).is_ok());
    assert!(structured(json!({"code":"bad"}), &schema).is_err());
    let gate = Gate::new(1, 2);
    assert!(gate.start("llm").is_ok());
    assert!(gate.start("llm").is_ok());
    assert!(gate.start("llm").is_err());
    assert_eq!(Gate::new(1, 1).started.load(Ordering::Relaxed), 0);
}

#[test]
fn rejects_unknown_options_and_invalid_retry_count() {
    assert!(
        parse(
            "agent",
            &[
                HostValue::String("work".into()),
                HostValue::Object(vec![("unknown".into(), HostValue::Bool(true))])
            ]
        )
        .is_err()
    );
    assert!(
        parse(
            "llm",
            &[
                HostValue::String("work".into()),
                HostValue::Object(vec![("retries".into(), HostValue::Number(4.0))])
            ]
        )
        .is_err()
    );
    assert!(parse("llm", &[HostValue::String(" \n".into())]).is_err());
}

#[cfg(test)]
mod validator_cache_tests {
    use super::super::*;
    use serde_json::json;

    #[test]
    fn identical_schema_reuses_validator_and_changed_definitions_do_not() {
        let first = json!({"type":"object","properties":{"value":{"$ref":"#/$defs/Value"}},"$defs":{"Value":{"type":"string"}}});
        let second = json!({"type":"object","properties":{"value":{"$ref":"#/$defs/Value"}},"$defs":{"Value":{"type":"integer"}}});
        let a = compile_schema(&first).unwrap();
        assert!(Arc::ptr_eq(&a, &compile_schema(&first).unwrap()));
        let b = compile_schema(&second).unwrap();
        assert!(!Arc::ptr_eq(&a, &b));
        assert!(a.is_valid(&json!({"value":"text"})));
        assert!(!b.is_valid(&json!({"value":"text"})));
        assert!(b.is_valid(&json!({"value":42})));
    }
}

mod instruction_tests {
    use super::super::*;
    use crate::instructions::{Read, Source};

    fn read(source: &Source) -> Value {
        match &source.read {
            Read::Value(value) => value.clone(),
            _ => panic!("expected guide value"),
        }
    }

    #[test]
    fn permission_limited_guide_keeps_llm_and_announces_agent_removal() {
        let full = instruction_source(true, true);
        let limited = instruction_source(true, false);
        let full_value = read(&full);
        let limited_value = read(&limited);

        let full_text = (full.initial)(&full_value).unwrap();
        let limited_text = (limited.initial)(&limited_value).unwrap();
        assert!(full_text.contains("agent()"));
        assert!(limited_text.contains("llm()"));
        assert!(!limited_text.contains("agent()"));
        let changed = (limited.changed)(&full_value, &limited_value).unwrap();
        assert!(changed.starts_with(
        "agent() and agent.start() are no longer available in Code Mode scripts; llm() still is."
    ));
        assert!(changed.contains("## llm() in Code Mode"));
        assert_eq!(
            (limited.removed)(&limited_value).as_deref(),
            Some("agent(), agent.start() and llm() are no longer available in Code Mode scripts.")
        );
    }
}
