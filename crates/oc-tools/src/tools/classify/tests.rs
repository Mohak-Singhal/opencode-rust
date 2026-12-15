use super::*;
use crate::host::{ModelSummary, PermissionError, PermissionRequest, SessionSummary, ToolHost};
use crate::tool::ToolConfig;
use parking_lot::Mutex;
use std::sync::Arc;
use tokio_util::sync::CancellationToken;

#[derive(Default)]
struct Fake {
    models: Vec<ModelSummary>,
    session_model: Option<ModelRef>,
    request: Mutex<Option<Value>>,
    result: Value,
}

#[async_trait]
impl ToolHost for Fake {
    async fn ask_permission(&self, _request: PermissionRequest) -> Result<(), PermissionError> {
        Ok(())
    }

    async fn session_get(&self, session_id: &str) -> Result<SessionSummary, String> {
        Ok(SessionSummary {
            id: session_id.into(),
            parent_id: None,
            agent: Some("build".into()),
            model: self.session_model.clone(),
            directory: "/workspace".into(),
        })
    }
    async fn models_list(&self, types: &[String]) -> Result<Vec<ModelSummary>, String> {
        assert_eq!(types, &["decision"]);
        Ok(self.models.clone())
    }
    async fn generate_decisions(&self, request: Value) -> Result<Value, String> {
        *self.request.lock() = Some(request);
        Ok(self.result.clone())
    }
}

fn model(provider: &str, id: &str) -> ModelSummary {
    ModelSummary {
        provider_id: provider.into(),
        id: id.into(),
        name: id.into(),
        family: None,
        released: 0.0,
        variants: vec![],
        cost: json!([]),
        status: "active".into(),
        input: vec!["text".into()],
    }
}

fn context(host: Arc<Fake>) -> ToolContext {
    let directory = std::env::temp_dir().join("oc-classify-test");
    ToolContext {
        automation_id: None,
        session_id: "ses_classify".into(),
        message_id: "msg_classify".into(),
        call_id: "call_classify".into(),
        agent: "build".into(),
        directory: directory.clone(),
        worktree: directory,
        project_id: "project".into(),
        workspace_id: None,
        global: Arc::new(oc_util::Global::resolve()),
        cancel: CancellationToken::new(),
        stop: Default::default(),
        progress: Arc::new(|_| {}),
        config: Arc::new(ToolConfig::default()),
        host,
        codemode: true,
    }
}

fn fixture() -> Arc<Fake> {
    Arc::new(Fake {
        models: vec![
            model("openai", "decision-small"),
            model("google", "decision-fast"),
        ],
        session_model: Some(ModelRef {
            provider_id: "google".into(),
            id: "chat-model".into(),
            variant: None,
        }),
        request: Mutex::new(None),
        result: json!({
            "answers": [
                {"name":"is_bug","type":"predicate","probability":0.91},
                {"name":"route","type":"choice","choice":"billing","confidence":0.88,"probabilities":[{"value":"billing","probability":0.88},{"value":"ui","probability":0.12}]},
                {"name":"severity","type":"score","score":"high","confidence":0.72,"probabilities":[{"label":"high","probability":0.72},{"label":"medium","probability":0.28}]}
            ],
            "cost":0.001,
            "tokens":{"input":10,"output":4}
        }),
    })
}

#[test]
fn definition_is_a_root_codemode_tool() {
    let tool = ClassifyTool;
    assert_eq!(tool.name(), "classify");
    assert!(tool.options().codemode);
    assert!(tool.options().namespace.is_none());
    let definition = tool.definition(&DefinitionContext::default());
    assert_eq!(definition.name, "classify");
    assert_eq!(
        definition.input_schema["required"],
        json!(["input", "questions"])
    );
}

#[tokio::test]
async fn chooses_the_current_provider_and_returns_structured_answers() {
    let host = fixture();
    let tool = ClassifyTool;
    let result = tool
        .execute(
            json!({
                "input":"A customer says they were charged twice.",
                "questions":[
                    {"type":"predicate","name":"is_bug","instructions":"The text describes a product defect."},
                    {"type":"choice","name":"route","instructions":"Choose the support team.","choices":[{"value":1},{"value":true}]},
                    {"type":"score","name":"severity","instructions":"Rate severity.","levels":[{"label":"low"},{"label":"high"}]}
                ]
            }),
            context(host.clone()),
        )
        .await
        .unwrap();
    let request = host.request.lock().clone().unwrap();
    assert_eq!(request["model"]["providerID"], "google");
    assert_eq!(request["model"]["id"], "decision-fast");
    assert_eq!(
        request["input"][0],
        json!({"type":"text","text":"A customer says they were charged twice."})
    );
    assert_eq!(request["questions"][1]["choices"][0]["value"], "1");
    assert_eq!(request["questions"][1]["choices"][1]["value"], true);
    assert_eq!(
        result.output.as_ref().unwrap()["is_bug"]["probability"],
        0.91
    );
    assert_eq!(
        result.output.as_ref().unwrap()["route"]["choice"],
        "billing"
    );
    assert_eq!(
        result.metadata.as_ref().unwrap()["model"],
        "google/decision-fast"
    );
    assert_eq!(result.metadata.as_ref().unwrap()["cost"], 0.001);
    assert!(result.text_content().contains("is_bug: true 0.91"));
    assert!(result.text_content().contains("route: billing 0.88"));
}

fn cause_message(error: &ToolError) -> &str {
    match error.cause.as_ref() {
        Some(ErrorCause::Error(message)) => message,
        _ => "",
    }
}

#[tokio::test]
async fn explicit_models_must_be_available_decision_models() {
    let host = fixture();
    let error = ClassifyTool
        .execute(
            json!({"input":"x","questions":[{"type":"predicate","name":"q","instructions":"Is it true?"}],"model":"openai/not-a-decision-model"}),
            context(host),
        )
        .await
        .unwrap_err();
    assert!(cause_message(&error).contains("not an available decision model"));
}

#[tokio::test]
async fn duplicate_question_names_are_rejected_before_generation() {
    let host = fixture();
    let error = ClassifyTool
        .execute(
            json!({"input":"x","questions":[{"type":"predicate","name":"same","instructions":"A"},{"type":"predicate","name":"same","instructions":"B"}]}),
            context(host.clone()),
        )
        .await
        .unwrap_err();
    assert!(cause_message(&error).contains("unique"));
    assert!(host.request.lock().is_none());
}
