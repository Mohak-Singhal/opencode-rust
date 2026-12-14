//! The v2.4.6 `classify` Code Mode tool. It is registered only while a decision model is available.

use std::collections::HashSet;

use async_trait::async_trait;
use oc_schema::ModelRef;
use serde_json::{Map, Value, json};

use crate::tool::{
    DefinitionContext, ErrorCause, Tool, ToolContext, ToolDefinition, ToolError, ToolOptions,
    ToolResult,
};

pub const NAME: &str = "classify";
pub const PLUGIN: &str = "opencode.tool.classify";
pub const DESCRIPTION: &str = "A fast classifier: labels content, answers yes/no and rates on a scale, with probabilities instead of text. It can't reason or write.\nUse it instead of judging items yourself to label, filter or rate many of them, or for a calibrated yes/no.\n\"predicate\": how likely a statement is true. \"choice\": one value from a fixed set. \"score\": ordered levels, lowest first.\nSplit vague judgments into small checkable ones and combine them in code: instead of \"Is this review negative?\", ask \"The reviewer asks for a refund.\", \"The reviewer mentions a defect.\" and score their tone.\nAsk every question about one input in one call; run inputs in parallel.";

pub struct ClassifyTool;

fn failure(message: impl Into<String>) -> ToolError {
    ToolError::with_cause("Unable to classify", ErrorCause::Error(message.into()))
}

fn part(value: &Value) -> bool {
    match value.get("type").and_then(Value::as_str) {
        Some("text") => value.get("text").is_some_and(Value::is_string),
        Some("json") => value.get("value").is_some(),
        _ => false,
    }
}

fn input_parts(input: &Value) -> Result<Vec<Value>, ToolError> {
    match input {
        Value::String(text) => Ok(vec![json!({"type":"text","text":text})]),
        Value::Array(parts) => {
            if parts.is_empty() {
                return Err(failure("Input parts must not be empty."));
            }
            if parts.iter().any(|item| !part(item)) {
                return Err(failure(
                    "Input arrays must contain { type: \"text\", text } or { type: \"json\", value } parts.",
                ));
            }
            Ok(parts.clone())
        }
        Value::Object(_) if part(input) => Ok(vec![input.clone()]),
        Value::Object(_) => Ok(vec![json!({"type":"json","value":input})]),
        _ => Err(failure(
            "Input must be text, an array of parts, or a JSON object.",
        )),
    }
}

fn questions(input: &Value) -> Result<Vec<Value>, ToolError> {
    let Some(items) = input.as_array() else {
        return Err(failure("Questions must be an array."));
    };
    if items.is_empty() {
        return Err(failure("Questions must not be empty."));
    }
    let mut names = HashSet::new();
    let mut output = Vec::with_capacity(items.len());
    for (index, item) in items.iter().enumerate() {
        let Some(object) = item.as_object() else {
            return Err(failure(format!(
                "Question {} must be an object.",
                index + 1
            )));
        };
        let Some(name) = object.get("name").and_then(Value::as_str) else {
            return Err(failure(format!(
                "Question {} needs a string name.",
                index + 1
            )));
        };
        if !names.insert(name.to_string()) {
            return Err(failure(format!("Question names must be unique: {name}")));
        }
        let Some(kind) = object.get("type").and_then(Value::as_str) else {
            return Err(failure(format!("Question {name} needs a type.")));
        };
        let Some(instructions) = object.get("instructions").and_then(Value::as_str) else {
            return Err(failure(format!(
                "Question {name} needs string instructions."
            )));
        };
        let mut normalized = Map::new();
        normalized.insert("type".into(), json!(kind));
        normalized.insert("name".into(), json!(name));
        normalized.insert("instructions".into(), json!(instructions));
        match kind {
            "predicate" => {
                if let Some(criteria) = object.get("criteria") {
                    let Some(criteria) = criteria.as_object() else {
                        return Err(failure(format!(
                            "Question {name} criteria must be an object."
                        )));
                    };
                    let mut normalized_criteria = Map::new();
                    for key in ["true", "false"] {
                        if let Some(value) = criteria.get(key) {
                            if !value.is_string() {
                                return Err(failure(format!(
                                    "Question {name} criteria.{key} must be a string."
                                )));
                            }
                            normalized_criteria.insert(key.into(), value.clone());
                        }
                    }
                    normalized.insert("criteria".into(), Value::Object(normalized_criteria));
                }
            }
            "choice" => {
                let Some(choices) = object.get("choices").and_then(Value::as_array) else {
                    return Err(failure(format!("Question {name} needs a choices array.")));
                };
                if choices.is_empty() {
                    return Err(failure(format!(
                        "Question {name} needs at least one choice."
                    )));
                }
                let mut normalized_choices = Vec::with_capacity(choices.len());
                for choice in choices {
                    let Some(choice) = choice.as_object() else {
                        return Err(failure(format!("Question {name} choices must be objects.")));
                    };
                    let Some(value) = choice.get("value") else {
                        return Err(failure(format!("Question {name} choices need a value.")));
                    };
                    let value = match value {
                        Value::String(_) | Value::Bool(_) => value.clone(),
                        Value::Number(number) => json!(
                            number
                                .as_i64()
                                .map(|value| value.to_string())
                                .or_else(|| number.as_u64().map(|value| value.to_string()))
                                .or_else(|| number.as_f64().map(|value| value.to_string()))
                                .unwrap_or_else(|| number.to_string())
                        ),
                        _ => {
                            return Err(failure(format!(
                                "Question {name} choice values must be strings, booleans, or numbers."
                            )));
                        }
                    };
                    let mut normalized_choice = Map::new();
                    normalized_choice.insert("value".into(), value);
                    if let Some(description) = choice.get("description") {
                        if !description.is_string() {
                            return Err(failure(format!(
                                "Question {name} choice descriptions must be strings."
                            )));
                        }
                        normalized_choice.insert("description".into(), description.clone());
                    }
                    normalized_choices.push(Value::Object(normalized_choice));
                }
                normalized.insert("choices".into(), Value::Array(normalized_choices));
            }
            "score" => {
                let Some(levels) = object.get("levels").and_then(Value::as_array) else {
                    return Err(failure(format!("Question {name} needs a levels array.")));
                };
                if levels.is_empty() {
                    return Err(failure(format!(
                        "Question {name} needs at least one level."
                    )));
                }
                let mut normalized_levels = Vec::with_capacity(levels.len());
                for level in levels {
                    let Some(level) = level.as_object() else {
                        return Err(failure(format!("Question {name} levels must be objects.")));
                    };
                    let Some(label) = level.get("label").and_then(Value::as_str) else {
                        return Err(failure(format!(
                            "Question {name} levels need string labels."
                        )));
                    };
                    let mut normalized_level = Map::new();
                    normalized_level.insert("label".into(), json!(label));
                    if let Some(description) = level.get("description") {
                        if !description.is_string() {
                            return Err(failure(format!(
                                "Question {name} level descriptions must be strings."
                            )));
                        }
                        normalized_level.insert("description".into(), description.clone());
                    }
                    normalized_levels.push(Value::Object(normalized_level));
                }
                normalized.insert("levels".into(), Value::Array(normalized_levels));
            }
            _ => {
                return Err(failure(format!(
                    "Question {name} type must be predicate, choice, or score."
                )));
            }
        }
        output.push(Value::Object(normalized));
    }
    Ok(output)
}

fn model_ref(input: &str) -> Option<ModelRef> {
    crate::tools::subagent::parse_model(input)
}

fn value_label(value: &Value) -> String {
    match value {
        Value::String(value) => value.clone(),
        Value::Bool(value) => value.to_string(),
        Value::Number(value) => value.to_string(),
        _ => value.to_string(),
    }
}

fn probability(value: f64) -> String {
    let rounded = (value * 100.0).round() / 100.0;
    rounded.to_string()
}

fn answer_line(answer: &Value) -> String {
    let name = answer.get("name").and_then(Value::as_str).unwrap_or("?");
    match answer.get("type").and_then(Value::as_str) {
        Some("error") => {
            let reason = answer
                .get("reason")
                .and_then(Value::as_str)
                .unwrap_or("unknown");
            let message = answer.get("message").and_then(Value::as_str);
            format!(
                "{name}: error {reason}{}",
                message.map(|m| format!(": {m}")).unwrap_or_default()
            )
        }
        Some("predicate") => {
            let p = answer
                .get("probability")
                .and_then(Value::as_f64)
                .unwrap_or(0.0);
            format!("{name}: {} {}", p >= 0.5, probability(p.max(1.0 - p)))
        }
        _ => {
            let options = answer
                .get("probabilities")
                .and_then(Value::as_array)
                .cloned()
                .unwrap_or_default();
            let top = options.iter().enumerate().max_by(|(_, left), (_, right)| {
                left.get("probability")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0)
                    .total_cmp(
                        &right
                            .get("probability")
                            .and_then(Value::as_f64)
                            .unwrap_or(0.0),
                    )
            });
            let (label, confidence, top_index) = if let Some((index, option)) = top {
                let label = option
                    .get("label")
                    .or_else(|| option.get("value"))
                    .map(value_label)
                    .unwrap_or_default();
                let p = option
                    .get("probability")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0);
                (label, p, Some(index))
            } else {
                let label = answer
                    .get("choice")
                    .or_else(|| answer.get("score"))
                    .map(value_label)
                    .unwrap_or_default();
                let p = answer
                    .get("confidence")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0);
                (label, p, None)
            };
            let mut close: Vec<(String, f64)> = options
                .iter()
                .enumerate()
                .filter(|(index, option)| {
                    Some(*index) != top_index
                        && option
                            .get("probability")
                            .and_then(Value::as_f64)
                            .unwrap_or(0.0)
                            >= 0.1
                })
                .map(|(_, option)| {
                    (
                        option
                            .get("label")
                            .or_else(|| option.get("value"))
                            .map(value_label)
                            .unwrap_or_default(),
                        option
                            .get("probability")
                            .and_then(Value::as_f64)
                            .unwrap_or(0.0),
                    )
                })
                .collect();
            close.sort_by(|left, right| right.1.total_cmp(&left.1));
            let close = close
                .into_iter()
                .map(|(label, p)| format!("{label} {}", probability(p)))
                .collect::<Vec<_>>();
            format!(
                "{name}: {label} {}{}",
                probability(confidence),
                if close.is_empty() {
                    String::new()
                } else {
                    format!(" ({})", close.join(", "))
                }
            )
        }
    }
}

#[async_trait]
impl Tool for ClassifyTool {
    fn name(&self) -> &str {
        NAME
    }

    fn options(&self) -> ToolOptions {
        ToolOptions {
            codemode: true,
            ..ToolOptions::default()
        }
    }

    fn definition(&self, _: &DefinitionContext) -> ToolDefinition {
        super::definition(
            NAME,
            DESCRIPTION,
            include_str!("../../schemas/classify.json"),
        )
    }

    async fn execute(&self, input: Value, ctx: ToolContext) -> Result<ToolResult, ToolError> {
        let parts = input_parts(input.get("input").unwrap_or(&Value::Null))?;
        let questions = questions(input.get("questions").unwrap_or(&Value::Null))?;
        let models = ctx
            .host
            .models_list(&["decision".to_string()])
            .await
            .map_err(failure)?;
        if models.is_empty() {
            return Err(failure("No decision model is available."));
        }

        let selected = if let Some(input_model) = input.get("model").and_then(Value::as_str) {
            let reference = model_ref(input_model).ok_or_else(|| {
                failure(format!(
                    "Invalid model \"{input_model}\". Use \"providerID/modelID\"."
                ))
            })?;
            if !models
                .iter()
                .any(|model| model.provider_id == reference.provider_id && model.id == reference.id)
            {
                return Err(failure(format!(
                    "Model \"{}/{}\" is not an available decision model. Use the models tool with type: \"decision\" to see what is available.",
                    reference.provider_id, reference.id
                )));
            }
            reference
        } else {
            let session = ctx
                .host
                .session_get(&ctx.session_id)
                .await
                .map_err(failure)?;
            let preferred = session.model.map(|model| model.provider_id);
            let selected = preferred
                .as_deref()
                .and_then(|provider| models.iter().find(|model| model.provider_id == provider))
                .or_else(|| models.first())
                .expect("models.is_empty() was rejected above");
            ModelRef {
                id: selected.id.clone(),
                provider_id: selected.provider_id.clone(),
                variant: None,
            }
        };

        let request = json!({
            "model": selected,
            "input": parts,
            "questions": questions,
        });
        let result = tokio::select! {
            _ = ctx.cancel.cancelled() => return Err(ToolError::interrupted()),
            result = ctx.host.generate_decisions(request) => result.map_err(failure)?,
        };
        let answers = result
            .get("answers")
            .and_then(Value::as_array)
            .ok_or_else(|| failure("Decision provider returned no answers."))?;
        let mut output = Map::new();
        let mut lines = Vec::with_capacity(answers.len());
        for answer in answers {
            let mut answer = answer
                .as_object()
                .cloned()
                .ok_or_else(|| failure("Decision provider returned an invalid answer."))?;
            let name = answer
                .remove("name")
                .and_then(|name| name.as_str().map(str::to_owned))
                .ok_or_else(|| failure("Decision provider returned an answer without a name."))?;
            let mut line = answer.clone();
            line.insert("name".into(), json!(name));
            lines.push(answer_line(&Value::Object(line)));
            output.insert(name, Value::Object(answer));
        }
        let model_name = format!("{}/{}", selected.provider_id, selected.id);
        let mut metadata = oc_schema::Metadata::new();
        metadata.insert("model".into(), json!(model_name));
        if let Some(cost) = result.get("cost") {
            metadata.insert("cost".into(), cost.clone());
        }
        if let Some(tokens) = result.get("tokens") {
            metadata.insert("tokens".into(), tokens.clone());
        }
        Ok(ToolResult::text(lines.join("\n"))
            .with_output(Value::Object(output))
            .with_metadata(metadata))
    }
}

#[cfg(test)]
mod tests {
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
}
