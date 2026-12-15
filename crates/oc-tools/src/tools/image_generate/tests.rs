//! Unit tests for the `generate_image` tool.

use super::*;

use async_trait::async_trait;

use std::sync::Arc;

use crate::host::{JobStart, JobStatus, PermissionError, SyntheticMessage, ToolHost};
use crate::tool::ToolResult;

fn model(provider: &str, id: &str, input: &[&str]) -> ModelSummary {
    ModelSummary {
        provider_id: provider.into(),
        id: id.into(),
        name: id.into(),
        family: None,
        released: 0.0,
        variants: vec![],
        cost: json!([]),
        status: "active".into(),
        input: input.iter().map(|s| s.to_string()).collect(),
    }
}

// `test/tool/image-generate.test.ts` "defaultModel".
#[test]
fn default_model_prefers_the_session_provider() {
    let available = [
        model("openai", "gpt-image-2", &["text", "image"]),
        model("google", "imagen", &["text"]),
    ];
    assert_eq!(
        default_model(&available, Some("google"), false).unwrap().id,
        "imagen"
    );
    assert_eq!(
        default_model(&available, Some("xai"), false).unwrap().id,
        "gpt-image-2"
    );
    assert_eq!(
        default_model(&available, Some("google"), true).unwrap().id,
        "gpt-image-2"
    );
    assert!(default_model(&[model("google", "imagen", &["text"])], None, true).is_none());
}

#[test]
fn parses_model_refs() {
    assert_eq!(
        parse_ref("openai/gpt-image-2"),
        Some(("openai".into(), "gpt-image-2".into(), None))
    );
    assert_eq!(
        parse_ref("openrouter/google/gemini#high"),
        Some((
            "openrouter".into(),
            "google/gemini".into(),
            Some("high".into())
        ))
    );
    assert_eq!(parse_ref("openai"), None);
    assert_eq!(parse_ref("/x"), None);
    assert_eq!(parse_ref("a/b#"), None);
}

#[test]
fn notices() {
    assert_eq!(
        notice("image_1", "completed", "done"),
        "<background-result kind=\"image\" id=\"image_1\" state=\"completed\">\ndone\n</background-result>"
    );
}

// ---- the tool against a fake host (`test/tool-image-generate.test.ts`) ----

use crate::host::{JobInfo, PermissionRequest, SessionSummary};
use parking_lot::Mutex;
use std::collections::HashMap;

const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mNk+M9QDwADhgGAWjR9awAAAABJRU5ErkJggg==";
const JPEG: &str = "/9j/4AAQSkZJRgABAQAAAQABAAD/2wBDAAgGBgcGBQgHBwcJCQgKDBQNDAsLDBkSEw8UHRofHh0aHBwgJC4nICIsIxwcKDcpLDAxNDQ0Hyc5PTgyPC4zNDL/2Q==";

#[derive(Default)]
struct Fake {
    models: Mutex<Vec<ModelSummary>>,
    session_provider: Mutex<Option<String>>,
    asked: Mutex<Vec<PermissionRequest>>,
    checked: Mutex<Vec<PermissionRequest>>,
    deny: Mutex<Option<String>>,
    requests: Mutex<Vec<Value>>,
    result: Mutex<Option<Result<Value, String>>>,
    jobs: Mutex<HashMap<String, tokio::sync::watch::Receiver<Option<JobInfo>>>>,
    notices: Mutex<Vec<SyntheticMessage>>,
    notified: tokio::sync::Notify,
}

#[async_trait]
impl ToolHost for Fake {
    async fn ask_permission(&self, request: PermissionRequest) -> Result<(), PermissionError> {
        let denied = self.deny.lock().as_deref() == Some(request.action.as_str());
        self.asked.lock().push(request);
        if denied {
            Err(PermissionError::Blocked {
                message: "denied".into(),
            })
        } else {
            Ok(())
        }
    }
    async fn check_permission(&self, request: PermissionRequest) -> Result<(), PermissionError> {
        self.checked.lock().push(request);
        Ok(())
    }
    async fn models_list(&self, _types: &[String]) -> Result<Vec<ModelSummary>, String> {
        Ok(self.models.lock().clone())
    }
    async fn session_get(&self, session_id: &str) -> Result<SessionSummary, String> {
        let model = self
            .session_provider
            .lock()
            .clone()
            .map(|p| oc_schema::ModelRef {
                id: "m".into(),
                provider_id: p,
                variant: None,
            });
        Ok(SessionSummary {
            id: session_id.into(),
            parent_id: None,
            agent: None,
            model,
            directory: String::new(),
        })
    }
    async fn generate_image(&self, request: Value) -> Result<Value, String> {
        self.requests.lock().push(request);
        self.result.lock().clone().unwrap_or_else(|| {
            Ok(json!({ "images": [{ "type": "image", "data": PNG, "mime": "image/png" }] }))
        })
    }
    async fn job_start(&self, start: JobStart) -> Result<JobInfo, String> {
        let info = JobInfo {
            id: start.id.clone(),
            kind: start.kind,
            title: start.title,
            status: JobStatus::Running,
            started_at: 0,
            completed_at: None,
            output: None,
            error: None,
            notification_id: Some(format!("msg_{}", start.id)),
        };
        let (tx, rx) = tokio::sync::watch::channel(None);
        self.jobs.lock().insert(start.id.clone(), rx);
        let mut done = info.clone();
        let run = start.run;
        tokio::spawn(async move {
            match run.await {
                Ok(output) => (done.status, done.output) = (JobStatus::Completed, Some(output)),
                Err(error) => (done.status, done.error) = (JobStatus::Error, Some(error)),
            }
            let _ = tx.send(Some(done));
        });
        Ok(info)
    }
    async fn job_wait(&self, id: &str) -> Result<Option<JobInfo>, String> {
        let Some(mut rx) = self.jobs.lock().get(id).cloned() else {
            return Ok(None);
        };
        loop {
            if let Some(info) = rx.borrow().clone() {
                return Ok(Some(info));
            }
            if rx.changed().await.is_err() {
                return Ok(None);
            }
        }
    }
    async fn session_synthetic(&self, message: SyntheticMessage) -> Result<(), String> {
        self.notices.lock().push(message);
        self.notified.notify_one();
        Ok(())
    }
}

fn image_model(provider: &str, id: &str, input: &[&str], variants: &[&str]) -> ModelSummary {
    ModelSummary {
        variants: variants.iter().map(|v| v.to_string()).collect(),
        ..model(provider, id, input)
    }
}

fn setup(fake: Arc<Fake>, configured: Option<ConfiguredModel>) -> (tempfile::TempDir, ToolContext) {
    let dir = tempfile::tempdir().unwrap();
    let mut global = oc_util::Global::resolve();
    global.tmp = dir.path().join(".tmp");
    global.home = dir.path().join(".home");
    let ctx = ToolContext {
        codemode: false,
        automation_id: None,
        session_id: "ses_test".into(),
        message_id: "msg_test".into(),
        call_id: "call_1".into(),
        agent: "build".into(),
        directory: dir.path().to_path_buf(),
        worktree: dir.path().to_path_buf(),
        project_id: "prj".into(),
        workspace_id: None,
        global: Arc::new(global),
        cancel: tokio_util::sync::CancellationToken::new(),
        stop: Default::default(),
        progress: Arc::new(|_| {}),
        config: Arc::new(crate::tool::ToolConfig {
            image_model: configured,
            ..Default::default()
        }),
        host: fake,
    };
    (dir, ctx)
}

async fn run(ctx: &ToolContext, input: Value) -> Result<ToolResult, ToolError> {
    let tool = ImageGenerateTool::new(reqwest::Client::new());
    crate::registry::execute_tool(&tool, NAME, input, ctx.clone(), &crate::registry::NoHooks).await
}

async fn notice_of(fake: &Fake, result: &ToolResult) -> String {
    let id = result.metadata.as_ref().unwrap()["jobID"]
        .as_str()
        .unwrap()
        .to_string();
    loop {
        if let Some(n) = fake
            .notices
            .lock()
            .iter()
            .find(|n| n.metadata["jobID"] == json!(id))
        {
            return n.text.clone();
        }
        fake.notified.notified().await;
    }
}

fn configured(provider: &str, model: &str, variant: Option<&str>) -> Option<ConfiguredModel> {
    Some(ConfiguredModel {
        provider_id: provider.into(),
        model: model.into(),
        variant: variant.map(String::from),
    })
}

#[tokio::test]
async fn reads_input_images_asks_permission_and_saves_the_result() {
    let fake = Arc::new(Fake::default());
    *fake.models.lock() = vec![image_model("test", "painter", &["text", "image"], &[])];
    let (dir, ctx) = setup(fake.clone(), None);
    std::fs::write(
        dir.path().join("in.png"),
        base64::engine::general_purpose::STANDARD
            .decode(PNG)
            .unwrap(),
    )
    .unwrap();
    let result = run(
        &ctx,
        json!({ "prompt": "make it blue", "images": ["in.png"], "path": "out.png" }),
    )
    .await
    .unwrap();
    let file = dir.path().join("out.png");
    let stem = dir.path().join("out").display().to_string();
    let id = result.metadata.as_ref().unwrap()["jobID"]
        .as_str()
        .unwrap()
        .to_string();
    assert!(id.starts_with("image_"));
    assert_eq!(result.output, Some(json!(result.text_content())));
    assert_eq!(result.metadata.as_ref().unwrap()["path"], stem);
    assert_eq!(result.metadata.as_ref().unwrap()["model"], "test/painter");
    assert_eq!(
            result.text_content(),
            [
                format!("Image job {id} started in the background with test/painter. It will be saved as {stem} with the extension of its real format (.png, .jpg, .webp or .gif); the notice gives the exact path."),
                "You will be notified automatically when it finishes or fails.".into(),
                "DO NOT sleep, poll, check whether the file exists, or request the same image again while it runs.".into(),
                "Work on other tasks, or briefly tell the user what you started and end your response.".into(),
            ]
            .join("\n")
        );
    assert_eq!(
        notice_of(&fake, &result).await,
        format!(
            "<background-result kind=\"image\" id=\"{id}\" state=\"completed\">\nImage request finished. Saved image: {} (test/painter).\nUse the read tool on this path to view the image.\n</background-result>",
            file.display()
        )
    );
    assert_eq!(
        base64::engine::general_purpose::STANDARD.encode(std::fs::read(&file).unwrap()),
        PNG
    );
    assert_eq!(
        fake.requests.lock()[0],
        json!({ "model": { "providerID": "test", "id": "painter" }, "prompt": "make it blue", "n": 1, "images": [{ "data": PNG, "mime": "image/png", "name": "in.png" }] })
    );
    let asked: Vec<(String, Vec<String>)> = fake
        .asked
        .lock()
        .iter()
        .map(|r| (r.action.clone(), r.resources.clone()))
        .collect();
    assert_eq!(
        asked,
        [
            (
                "generate_image".to_string(),
                vec!["test/painter".to_string()]
            ),
            ("edit".into(), vec!["out.png".into()]),
            ("read".into(), vec!["in.png".into()]),
        ]
    );
}

#[tokio::test]
async fn saves_with_the_extension_of_the_images_real_format() {
    let fake = Arc::new(Fake::default());
    *fake.models.lock() = vec![image_model("test", "painter", &["text"], &[])];
    *fake.result.lock() = Some(Ok(
        json!({ "images": [{ "type": "image", "data": JPEG, "mime": "image/jpeg" }] }),
    ));
    let (dir, ctx) = setup(fake.clone(), None);
    let result = run(&ctx, json!({ "prompt": "a cat" })).await.unwrap();
    let path = result.metadata.as_ref().unwrap()["path"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        Path::new(&path).parent().unwrap(),
        ctx.global.tmp.join("images").join("ses_test")
    );
    assert!(
        notice_of(&fake, &result)
            .await
            .contains(&format!("Saved image: {path}.jpg (test/painter)."))
    );
    assert!(Path::new(&format!("{path}.jpg")).exists());
    let explicit = run(&ctx, json!({ "prompt": "a cat", "path": "cat.png" }))
        .await
        .unwrap();
    assert!(notice_of(&fake, &explicit).await.contains(&format!(
        "Saved image: {} (test/painter).",
        dir.path().join("cat.jpg").display()
    )));
    let edits = |list: &Mutex<Vec<PermissionRequest>>| -> Vec<Vec<String>> {
        list.lock()
            .iter()
            .filter(|r| r.action == "edit")
            .map(|r| r.resources.clone())
            .collect()
    };
    assert_eq!(edits(&fake.asked), [vec!["cat.png".to_string()]]);
    assert_eq!(edits(&fake.checked), [vec!["cat.jpg".to_string()]]);
    // Replacing an existing file under the real extension asks for its own edit approval.
    fake.asked.lock().clear();
    fake.checked.lock().clear();
    let again = run(&ctx, json!({ "prompt": "a cat", "path": "cat.png" }))
        .await
        .unwrap();
    notice_of(&fake, &again).await;
    assert_eq!(
        edits(&fake.asked),
        [vec!["cat.png".to_string()], vec!["cat.jpg".to_string()]]
    );
    assert!(fake.checked.lock().is_empty());
}

#[tokio::test]
async fn reports_a_failed_generation_in_the_completion_notice() {
    let fake = Arc::new(Fake::default());
    *fake.models.lock() = vec![image_model("test", "painter", &["text"], &[])];
    *fake.result.lock() = Some(Err("The prompt was rejected".into()));
    let (dir, ctx) = setup(fake.clone(), None);
    let result = run(&ctx, json!({ "prompt": "x", "path": "out.png" }))
        .await
        .unwrap();
    let id = result.metadata.as_ref().unwrap()["jobID"]
        .as_str()
        .unwrap()
        .to_string();
    assert_eq!(
        notice_of(&fake, &result).await,
        format!(
            "<background-result kind=\"image\" id=\"{id}\" state=\"error\">\nImage request failed for {}: The prompt was rejected\n</background-result>",
            dir.path().join("out").display()
        )
    );
    assert!(!dir.path().join("out.png").exists());
}

#[tokio::test]
async fn starts_no_job_when_a_permission_is_denied() {
    let fake = Arc::new(Fake::default());
    *fake.models.lock() = vec![image_model("test", "painter", &["text", "image"], &[])];
    *fake.deny.lock() = Some("edit".into());
    let (_dir, ctx) = setup(fake.clone(), None);
    assert!(
        run(&ctx, json!({ "prompt": "x", "path": "out.png" }))
            .await
            .is_err()
    );
    let actions: Vec<String> = fake.asked.lock().iter().map(|r| r.action.clone()).collect();
    assert_eq!(actions, ["generate_image", "edit"]);
    *fake.deny.lock() = Some("webfetch".into());
    fake.asked.lock().clear();
    assert!(
        run(
            &ctx,
            json!({ "prompt": "x", "images": ["https://example.invalid/cat.png"] })
        )
        .await
        .is_err()
    );
    let asked: Vec<(String, Vec<String>)> = fake
        .asked
        .lock()
        .iter()
        .map(|r| (r.action.clone(), r.resources.clone()))
        .collect();
    assert_eq!(
        asked,
        [
            (
                "generate_image".to_string(),
                vec!["test/painter".to_string()]
            ),
            (
                "webfetch".into(),
                vec!["https://example.invalid/cat.png".into()]
            )
        ]
    );
    assert!(fake.requests.lock().is_empty());
}

#[tokio::test]
async fn validates_an_explicit_model_its_variant_and_its_input_images() {
    let fake = Arc::new(Fake::default());
    *fake.models.lock() = vec![
        image_model("test", "text-only", &["text"], &[]),
        image_model("other", "editor", &["text", "image"], &[]),
        image_model("test", "painter", &["text"], &["hd"]),
    ];
    let (dir, ctx) = setup(fake.clone(), None);
    std::fs::write(
        dir.path().join("in.png"),
        base64::engine::general_purpose::STANDARD
            .decode(PNG)
            .unwrap(),
    )
    .unwrap();
    std::fs::write(dir.path().join("notes.txt"), "hello").unwrap();
    let failure = |r: Result<ToolResult, ToolError>| r.unwrap_err().message;
    assert_eq!(
        failure(run(&ctx, json!({ "prompt": "x", "model": "test/missing" })).await),
        "Model \"test/missing\" is not an available image model. Use the models tool with type: \"image\" to see what is available."
    );
    assert_eq!(
        failure(
            run(
                &ctx,
                json!({ "prompt": "x", "model": "test/text-only", "images": ["in.png"] })
            )
            .await
        ),
        "Model \"test/text-only\" does not accept input images. Image models that do: other/editor."
    );
    assert_eq!(
        failure(
            run(
                &ctx,
                json!({ "prompt": "x", "model": "test/painter#bogus" })
            )
            .await
        ),
        "Variant \"bogus\" is not available for \"test/painter\". Available: hd."
    );
    assert_eq!(
        failure(run(&ctx, json!({ "prompt": "x", "model": "test/text-only#hd" })).await),
        "Model \"test/text-only\" has no variants. Omit the variant."
    );
    assert_eq!(
        failure(run(&ctx, json!({ "prompt": "x", "images": ["notes.txt"] })).await),
        "notes.txt is not a PNG, JPEG, WebP or GIF image."
    );
    assert_eq!(
        failure(run(&ctx, json!({ "prompt": "x", "images": ["missing.png"] })).await),
        "File not found: missing.png"
    );
    let steered = run(&ctx, json!({ "prompt": "x", "images": ["in.png"] }))
        .await
        .unwrap();
    assert_eq!(steered.metadata.as_ref().unwrap()["model"], "other/editor");
    let explicit = run(&ctx, json!({ "prompt": "x", "model": "test/painter#hd" }))
        .await
        .unwrap();
    assert_eq!(
        explicit.metadata.as_ref().unwrap()["model"],
        "test/painter#hd"
    );
    notice_of(&fake, &steered).await;
    notice_of(&fake, &explicit).await;
    assert_eq!(
        fake.requests.lock().last().unwrap()["model"],
        json!({ "providerID": "test", "id": "painter", "variant": "hd" })
    );
}

#[tokio::test]
async fn uses_the_configured_model_unless_the_agent_picks_one_and_falls_back_with_a_note() {
    let fake = Arc::new(Fake::default());
    *fake.models.lock() = vec![
        image_model("test", "painter", &["text", "image"], &["hd"]),
        image_model("other", "text-only", &["text"], &[]),
    ];
    let (dir, ctx) = setup(fake.clone(), configured("other", "text-only", None));
    std::fs::write(
        dir.path().join("in.png"),
        base64::engine::general_purpose::STANDARD
            .decode(PNG)
            .unwrap(),
    )
    .unwrap();
    let first = run(&ctx, json!({ "prompt": "x" })).await.unwrap();
    assert_eq!(first.metadata.as_ref().unwrap()["model"], "other/text-only");
    assert!(!first.text_content().contains("used"));
    assert_eq!(
        run(&ctx, json!({ "prompt": "x", "model": "test/painter" }))
            .await
            .unwrap()
            .metadata
            .unwrap()["model"],
        "test/painter"
    );
    let edit = run(&ctx, json!({ "prompt": "x", "images": ["in.png"] }))
        .await
        .unwrap();
    assert_eq!(edit.metadata.as_ref().unwrap()["model"], "test/painter");
    assert!(
        edit.text_content()
            .contains("other/text-only doesn't accept input images; used test/painter.")
    );
    let (_dir, ctx) = setup(fake.clone(), configured("gone", "model", None));
    assert!(
        run(&ctx, json!({ "prompt": "x" }))
            .await
            .unwrap()
            .text_content()
            .contains("gone/model isn't available; used test/painter.")
    );
    let (_dir, ctx) = setup(fake.clone(), configured("test", "painter", Some("hd")));
    assert_eq!(
        run(&ctx, json!({ "prompt": "x" }))
            .await
            .unwrap()
            .metadata
            .unwrap()["model"],
        "test/painter#hd"
    );
    let (_dir, ctx) = setup(fake.clone(), configured("test", "painter", Some("bogus")));
    assert!(
        run(&ctx, json!({ "prompt": "x" }))
            .await
            .unwrap()
            .text_content()
            .contains("test/painter#bogus has no variant \"bogus\"; used ")
    );
}
