//! v2.4.6 `fix(core): recover sessions from media count and payload-too-large errors` (#68824), step side
//! (`session/runner/step.ts:243-272`, `:331-337`): before durable output a `media-limit` or `payload-too-large`
//! rejection asks `recoverMedia` and returns `TrimMedia` when the learned bounds shrank; `payload-too-large` also
//! falls back to overflow compaction; neither kind (nor `media-limit`) is ever offered to the retry policy.

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use async_trait::async_trait;
use futures::FutureExt;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio_util::sync::CancellationToken;

use oc_ai::{AIError, Client, LLMRequest};
use oc_schema::types::ModelRef;

use crate::bus::Bus;
use crate::retry::Policy;
use crate::step::{Input, Outcome, Progress, StepError, ToolCall, ToolRun, ToolRunner, attempt};

struct NoTools;

#[async_trait]
impl ToolRunner for NoTools {
    async fn run(
        &self,
        _call: ToolCall,
        _progress: Progress,
        _cancel: CancellationToken,
        _stop: oc_tools::Stop,
    ) -> ToolRun {
        ToolRun::Defect("no tools in this test".into())
    }
}

#[derive(Default)]
struct Calls {
    media: AtomicUsize,
    overflow: AtomicUsize,
    retry_hook: AtomicUsize,
}

/// One attempt against a stub endpoint answering `status` with an OpenAI-style error `message`.
/// `media` is what `recoverMedia` answers (`None`: no media recovery wired); `overflow` what compaction answers.
async fn run(
    status: u16,
    message: &str,
    media: Option<bool>,
    overflow: bool,
) -> (Result<Outcome, StepError>, Arc<Calls>, Option<AIError>) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let body = serde_json::json!({
        "error": { "message": message, "type": "invalid_request_error" }
    })
    .to_string();
    let server = tokio::spawn(async move {
        let (mut socket, _) = listener.accept().await.unwrap();
        let mut request = Vec::new();
        let mut chunk = [0u8; 4096];
        while !request.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = socket.read(&mut chunk).await.unwrap();
            if n == 0 {
                break;
            }
            request.extend_from_slice(&chunk[..n]);
        }
        let response = format!(
            "HTTP/1.1 {status} Bad Request\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
            body.len()
        );
        socket.write_all(response.as_bytes()).await.unwrap();
        socket.shutdown().await.unwrap();
    });

    let route = oc_ai::Route::new(
        "media-recovery-openai-chat",
        oc_ai::protocols::openai_chat::protocol(),
        oc_ai::Endpoint::new(Some(&origin), "/chat/completions"),
        oc_ai::route::Framing::SseWithDone,
    )
    .initial_provider("openai", Some("openai"));
    let request = LLMRequest::new(route.model("gpt-test").unwrap()).prompt("look at these");

    let db = oc_storage::Database::memory().unwrap();
    db.with(|conn| {
        conn.execute_batch(
            "INSERT INTO project (id, worktree, time_created, time_updated, sandboxes) VALUES ('global', '/', 0, 0, '[]');
             INSERT INTO session_v2 (id, project_id, slug, directory, version, time_created, time_updated)
               VALUES ('ses_media', 'global', 'media', '/', '2.4.6', 1, 1);",
        )
    })
    .unwrap();
    let bus = Bus::new(db);
    let calls = Arc::new(Calls::default());
    let seen: Arc<std::sync::Mutex<Option<AIError>>> = Arc::default();
    let mut retry = Policy::default();
    let (media_calls, media_seen) = (calls.clone(), seen.clone());
    let overflow_calls = calls.clone();
    let hook_calls = calls.clone();
    let retry_hook: crate::step::RetryHook = Arc::new(move |_e, _a, _d| {
        hook_calls.retry_hook.fetch_add(1, Ordering::SeqCst);
        async { serde_json::json!({ "retry": true, "delay": 0 }) }.boxed()
    });

    let result = tokio::time::timeout(
        std::time::Duration::from_secs(10),
        attempt(Input {
            bus: bus.clone(),
            client: Client::with_http_client(reqwest::Client::new()),
            session_id: "ses_media".into(),
            assistant_message_id: "msg_media".into(),
            agent: "build".into(),
            model: ModelRef {
                id: "gpt-test".into(),
                provider_id: "openai".into(),
                variant: None,
            },
            provider_metadata_key: "openai".into(),
            cost: vec![],
            request,
            tool_choice_none: false,
            tools: Arc::new(NoTools),
            snapshots: None,
            recover_continuation: false,
            retry: &mut retry,
            cancel: CancellationToken::new(),
            location_closed: Arc::new(|| false),
            interruption: None,
            handoff_prepared: None,
            retry_attempt: None,
            // A plugin that would always retry: media and body-size failures must never reach it.
            retry_hook: Some(retry_hook),
            http_hook: None,
            web_socket: None,
            recover_overflow: Box::new(move || {
                overflow_calls.overflow.fetch_add(1, Ordering::SeqCst);
                async move { overflow }.boxed()
            }),
            recover_media: media.map(|answer| {
                Box::new(move |failure: AIError| {
                    media_calls.media.fetch_add(1, Ordering::SeqCst);
                    *media_seen.lock().unwrap() = Some(failure);
                    async move { answer }.boxed()
                }) as _
            }),
            recover_signature: Box::new(|| async { false }.boxed()),
            sends_empty_signature: false,
        }),
    )
    .await
    .expect("attempt settles");
    server.await.unwrap();
    let seen = seen.lock().unwrap().take();
    (result, calls, seen)
}

fn name(result: &Result<Outcome, StepError>) -> String {
    match result {
        Ok(Outcome::TrimMedia) => "TrimMedia".into(),
        Ok(Outcome::Compacted) => "Compacted".into(),
        Ok(Outcome::Retry { .. }) => "Retry".into(),
        Ok(_) => "Ok(other)".into(),
        Err(e) => format!("Err({e:?})"),
    }
}

#[tokio::test]
async fn media_count_rejection_trims_media_before_output() {
    let (result, calls, seen) = run(
        400,
        "too many images in request (max 32)",
        Some(true),
        false,
    )
    .await;
    assert!(
        matches!(result, Ok(Outcome::TrimMedia)),
        "{}",
        name(&result)
    );
    assert_eq!(calls.media.load(Ordering::SeqCst), 1);
    assert_eq!(
        calls.overflow.load(Ordering::SeqCst),
        0,
        "media-limit never compacts"
    );
    assert_eq!(
        seen.and_then(|e| e.classification()),
        Some(oc_ai::error::FailureClassification::MediaLimit)
    );
}

#[tokio::test]
async fn media_count_rejection_that_cannot_shrink_fails_without_a_retry() {
    let (result, calls, _) = run(
        400,
        "too many images in request (max 32)",
        Some(false),
        true,
    )
    .await;
    assert!(
        matches!(result, Err(StepError::Failed(_) | StepError::Defect(_))),
        "{}",
        name(&result)
    );
    assert_eq!(calls.media.load(Ordering::SeqCst), 1);
    assert_eq!(calls.overflow.load(Ordering::SeqCst), 0);
    assert_eq!(
        calls.retry_hook.load(Ordering::SeqCst),
        0,
        "media-limit is never offered to the retry policy"
    );
}

#[tokio::test]
async fn payload_too_large_trims_media_first_then_falls_back_to_compaction() {
    let message = "Request size exceeds the limit of 20MB";
    let (result, calls, seen) = run(400, message, Some(true), true).await;
    assert!(
        matches!(result, Ok(Outcome::TrimMedia)),
        "{}",
        name(&result)
    );
    assert_eq!(
        seen.and_then(|e| e.classification()),
        Some(oc_ai::error::FailureClassification::PayloadTooLarge)
    );
    assert_eq!(calls.overflow.load(Ordering::SeqCst), 0);

    // Nothing left to trim: payload-too-large compacts like an overflow.
    let (result, calls, _) = run(400, message, Some(false), true).await;
    assert!(
        matches!(result, Ok(Outcome::Compacted)),
        "{}",
        name(&result)
    );
    assert_eq!(calls.media.load(Ordering::SeqCst), 1);
    assert_eq!(calls.overflow.load(Ordering::SeqCst), 1);

    // Neither recovery: the step fails and the retry hook is never consulted.
    let (result, calls, _) = run(400, message, None, false).await;
    assert!(
        matches!(result, Err(StepError::Failed(_) | StepError::Defect(_))),
        "{}",
        name(&result)
    );
    assert_eq!(calls.retry_hook.load(Ordering::SeqCst), 0);
}
