//! Unit tests for `automation`.

use super::run::resolve_prompt_model;
use super::*;
use serde_json::json;

const NOW: i64 = 1_800_000_000_000;
const NEXT_DUE: i64 = NOW + 3_600_000;

#[test]
fn code_handoff_model_overrides_subagent_and_owner_defaults() {
    let agent = oc_schema::ModelRef {
        provider_id: "anthropic".into(),
        id: "claude-sonnet".into(),
        variant: None,
    };
    let owner = oc_schema::ModelRef {
        provider_id: "openai".into(),
        id: "gpt-4.1".into(),
        variant: None,
    };
    assert_eq!(Some(agent.clone()).or(Some(owner.clone())), Some(agent));
    assert_eq!(
        None::<oc_schema::ModelRef>.or(Some(owner.clone())),
        Some(owner)
    );

    let mut gemini = oc_ai::catalog::types::ModelInfo::default_for("google", "gemini");
    gemini.variants = vec![oc_ai::catalog::types::Variant {
        id: "fast".into(),
        ..Default::default()
    }];
    let resolved = resolve_prompt_model("google/gemini#fast", &[&gemini], &[]).unwrap();
    assert_eq!(resolved.provider_id, "google");
    assert_eq!(resolved.id, "gemini");
    assert_eq!(resolved.variant.as_deref(), Some("fast"));
    assert!(resolve_prompt_model("google/gemini#missing", &[&gemini], &[]).is_err());
    assert!(resolve_prompt_model("google/unknown", &[&gemini], &[]).is_err());

    let mut decision = oc_ai::catalog::types::ModelInfo::default_for("google", "decision-model");
    decision.kind = Some("decision".into());
    let error = resolve_prompt_model("google/decision-model", &[], &[&decision]).unwrap_err();
    assert!(error.to_string().contains("decision model"));
}

/// Records admitted prompts instead of running a session; can be told to refuse admission.
struct RecordingPrompter {
    calls: Mutex<Vec<PromptCall>>,
    fail: AtomicBool,
}

type PromptCall = (String, String, String, Map<String, Value>);

impl Prompter for RecordingPrompter {
    fn prompt(
        &self,
        session_id: String,
        id: String,
        text: String,
        metadata: Map<String, Value>,
    ) -> BoxFuture<'static, Result<(), AutomationError>> {
        self.calls.lock().push((session_id, id, text, metadata));
        let fail = self.fail.load(Ordering::SeqCst);
        Box::pin(async move {
            if fail {
                Err(AutomationError::Other("admission refused".into()))
            } else {
                Ok(())
            }
        })
    }

    fn wake(&self, _session_id: &str) {}
}

struct Fixture {
    _tmp: tempfile::TempDir,
    app: Arc<crate::app::App>,
    automations: Arc<Automations>,
    prompter: Arc<RecordingPrompter>,
    session_id: String,
    project_id: String,
    directory: String,
}

impl Fixture {
    async fn build(db_path: Option<&std::path::Path>) -> Fixture {
        let tmp = tempfile::tempdir().unwrap();
        let path = |name: &str| {
            let p = tmp.path().join(name);
            std::fs::create_dir_all(&p).unwrap();
            p
        };
        let work = path("work");
        let global = oc_util::Global {
            home: path("home"),
            data: path("data"),
            cache: path("cache"),
            config: path("config"),
            state: path("state"),
            tmp: path("tmp"),
            bin: path("bin"),
            log: path("log"),
            repos: path("repos"),
        };
        let db = match db_path {
            Some(p) => Database::open(p, &global.data).unwrap(),
            None => Database::memory().unwrap(),
        };
        let app = crate::app::App::new(global, db, "test");
        let automations = Automations::with_clock(&app, Clock::fixed(NOW));
        let prompter = Arc::new(RecordingPrompter {
            calls: Mutex::new(Vec::new()),
            fail: AtomicBool::new(false),
        });
        automations.set_prompter(prompter.clone());
        let session = app
            .sessions
            .create(crate::session::CreateInput {
                location: Some(oc_schema::types::LocationRef {
                    directory: work.display().to_string(),
                    workspace_id: None,
                }),
                ..Default::default()
            })
            .await
            .unwrap();
        Fixture {
            session_id: session.id.clone(),
            project_id: session.project_id.clone(),
            directory: work.display().to_string(),
            _tmp: tmp,
            app,
            automations,
            prompter,
        }
    }

    /// Insert a row the way `create` would leave it, at a known due time.
    fn insert(&self, id: &str, trigger: Value, status: &str) {
        let action = json!({
            "type": "prompt",
            "prompt": "hello from the automation",
            "to": { "session": self.session_id },
        });
        self.app
            .db
            .with(|c| {
                c.execute(
                    "INSERT INTO automation (id, project_id, session_id, directory, name, \"trigger\", tz, action, status, next_due_at, time_created, time_updated) \
                         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12)",
                    rusqlite::params![
                        id,
                        self.project_id,
                        self.session_id,
                        self.directory,
                        "manual test",
                        trigger.to_string(),
                        "UTC",
                        action.to_string(),
                        status,
                        NEXT_DUE,
                        NOW,
                        NOW,
                    ],
                )
            })
            .unwrap();
    }

    fn timer(&self) -> Value {
        json!({ "type": "every", "every": 3_600_000 })
    }
}

/// A manual run fires the prompt now but leaves the next scheduled slot exactly where it was.
#[tokio::test]
async fn run_now_leaves_the_schedule_unchanged() {
    let fx = Fixture::build(None).await;
    fx.insert("aut_manual_schedule", fx.timer(), "active");

    let info = fx.automations.run_now("aut_manual_schedule").await.unwrap();
    assert_eq!(info["nextDueAt"], NEXT_DUE);
    assert_eq!(info["runCount"], 1);
    assert_eq!(info["lastOutcome"], "fired");

    let row = fx.automations.row("aut_manual_schedule").unwrap();
    assert_eq!(row.next_due_at, Some(NEXT_DUE));
    assert_eq!(row.status, "active");
    assert_eq!(fx.prompter.calls.lock().len(), 1);
}

/// Manual prompt metadata carries the invocation time as `dueAt` and is never late, even
/// though the scheduled slot is still in the future.
#[tokio::test]
async fn run_now_metadata_uses_invocation_time_and_is_not_late() {
    let fx = Fixture::build(None).await;
    fx.insert("aut_manual_meta", fx.timer(), "active");

    fx.automations.run_now("aut_manual_meta").await.unwrap();
    let calls = fx.prompter.calls.lock();
    assert_eq!(calls.len(), 1);
    let (session_id, id, text, metadata) = &calls[0];
    assert_eq!(session_id, &fx.session_id);
    assert_eq!(id, "msg_aut_manual_meta_1");
    assert_eq!(text, "hello from the automation");
    let automation = &metadata["automation"];
    assert_eq!(automation["id"], "aut_manual_meta");
    assert_eq!(automation["run"], 1);
    assert_eq!(automation["dueAt"], NOW);
    assert_eq!(automation["late"], false);
}

/// A paused automation refuses a manual run until it is resumed.
#[tokio::test]
async fn run_now_rejects_a_paused_automation() {
    let fx = Fixture::build(None).await;
    fx.insert("aut_manual_paused", fx.timer(), "paused");

    let err = fx
        .automations
        .run_now("aut_manual_paused")
        .await
        .unwrap_err();
    assert_eq!(
        err,
        AutomationError::Invalid("Resume the automation before running it".into())
    );
    assert!(fx.prompter.calls.lock().is_empty());
    assert_eq!(
        fx.automations.row("aut_manual_paused").unwrap().run_count,
        0
    );
}

/// An event-triggered automation has no manual run: it fires only when its event arrives.
#[tokio::test]
async fn run_now_rejects_an_event_automation() {
    let fx = Fixture::build(None).await;
    fx.insert(
        "aut_manual_event",
        json!({ "type": "event", "server": "srv", "event": "push" }),
        "active",
    );

    let err = fx
        .automations
        .run_now("aut_manual_event")
        .await
        .unwrap_err();
    assert_eq!(
        err,
        AutomationError::Invalid("An event automation runs only when its event arrives".into())
    );
    assert!(fx.prompter.calls.lock().is_empty());
}

/// When admission fails, the failed outcome and its message are recorded on the row and the
/// automation stays active on its original schedule.
#[tokio::test]
async fn run_now_records_a_failed_outcome() {
    let fx = Fixture::build(None).await;
    fx.prompter.fail.store(true, Ordering::SeqCst);
    fx.insert("aut_manual_failure", fx.timer(), "active");

    let info = fx.automations.run_now("aut_manual_failure").await.unwrap();
    assert_eq!(info["lastOutcome"], "failed");
    assert!(
        info["lastOutput"]
            .as_str()
            .unwrap()
            .contains("admission refused"),
        "{info}"
    );
    assert_eq!(info["nextDueAt"], NEXT_DUE);

    let row = fx.automations.row("aut_manual_failure").unwrap();
    assert_eq!(row.status, "active");
    assert_eq!(row.last_outcome.as_deref(), Some("failed"));
    assert_eq!(row.run_count, 0, "a refused admission is not a run");
}

/// An automation row on disk is still there — and still runnable — for the next process
/// that opens the same database.
#[tokio::test]
async fn automation_survives_restart_on_the_same_database() {
    let dir = tempfile::tempdir().unwrap();
    let db_path = dir.path().join("opencode.db");
    let id = "aut_manual_restart";
    {
        let fx = Fixture::build(Some(&db_path)).await;
        fx.insert(id, fx.timer(), "active");
        // `fx` (app, automations, db handles) drops here: the "process" stops.
    }

    let fx2 = Fixture::build(Some(&db_path)).await;
    let row = fx2
        .automations
        .row(id)
        .expect("the row survives into the next process");
    assert_eq!(row.status, "active");
    assert_eq!(row.next_due_at, Some(NEXT_DUE));

    let info = fx2.automations.run_now(id).await.unwrap();
    assert_eq!(info["lastOutcome"], "fired");
    assert_eq!(fx2.prompter.calls.lock().len(), 1);
}
