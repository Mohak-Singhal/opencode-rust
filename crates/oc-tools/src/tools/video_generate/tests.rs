//! Unit tests for `video_generate`.

use super::*;
use crate::host::{
    JobInfo, ModelSummary, PermissionError, PermissionRequest, SessionSummary, SyntheticMessage,
};
use crate::tool::ToolConfig;
use oc_schema::types::ModelRef;
use parking_lot::Mutex;
use tokio::sync::Notify;

const PNG: &[u8] = &[
    0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0x00, 0x00, 0x00, 0x0d, 0x49, 0x48, 0x44, 0x52,
    0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x01, 0x08, 0x06, 0x00, 0x00, 0x00, 0x1f, 0x15, 0xc4,
    0x89, 0x00, 0x00, 0x00, 0x0a, 0x49, 0x44, 0x41, 0x54, 0x78, 0x9c, 0x63, 0x00, 0x01, 0x00, 0x00,
    0x05, 0x00, 0x01, 0x0d, 0x0a, 0x2d, 0xb4, 0x00, 0x00, 0x00, 0x00, 0x49, 0x45, 0x4e, 0x44, 0xae,
    0x42, 0x60, 0x82,
];
const MP4: &[u8] = b"\x00\x00\x00\x18ftypisom\x00\x00\x00\x00";

#[test]
fn duration_schema_uses_exclusive_minimum() {
    let schema: Value = serde_json::from_str(SCHEMA).unwrap();
    assert_eq!(
        schema["inputSchema"]["properties"]["duration"],
        json!({"type":"integer","exclusiveMinimum":0,"description":"Length in seconds."})
    );
}

#[derive(Default)]
struct FakeHost {
    models: Mutex<Vec<ModelSummary>>,
    starts: Mutex<Vec<Value>>,
    permissions: Mutex<Vec<(String, Vec<String>)>>,
    notices: Mutex<Vec<SyntheticMessage>>,
    job: Mutex<Option<JobInfo>>,
    done: Notify,
    blobs_dir: PathBuf,
    videos: Mutex<usize>,
}

#[async_trait]
impl ToolHost for FakeHost {
    async fn session_get(&self, id: &str) -> Result<SessionSummary, String> {
        Ok(SessionSummary {
            id: id.into(),
            parent_id: None,
            agent: None,
            model: Some(ModelRef {
                provider_id: "test".into(),
                id: "chat".into(),
                variant: None,
            }),
            directory: String::new(),
        })
    }

    async fn models_list(&self, _types: &[String]) -> Result<Vec<ModelSummary>, String> {
        Ok(self.models.lock().clone())
    }

    async fn ask_permission(&self, req: PermissionRequest) -> Result<(), PermissionError> {
        self.permissions.lock().push((req.action, req.resources));
        Ok(())
    }

    async fn generate_video_start(&self, request: Value) -> Result<Value, String> {
        self.starts.lock().push(request);
        let vid = "video_0123456789abABCDEFGHIJKLMN".to_string();
        let count = (*self.videos.lock()).max(1);
        std::fs::create_dir_all(&self.blobs_dir).unwrap();
        for i in 0..count {
            let mut payload = MP4.to_vec();
            payload.push(i as u8);
            std::fs::write(self.blobs_dir.join(format!("blob_{i}")), payload).unwrap();
        }
        Ok(json!({ "id": vid, "status": "running" }))
    }

    async fn generate_video_wait(&self, _id: &str) -> Result<Value, String> {
        let count = (*self.videos.lock()).max(1);
        let blobs: Vec<Value> = (0..count)
            .map(|i| json!({ "id": format!("blob_{i}"), "mime": "video/mp4", "bytes": MP4.len() + 1 }))
            .collect();
        Ok(json!({ "status": "completed", "blobs": blobs }))
    }

    async fn job_start(&self, start: JobStart) -> Result<JobInfo, String> {
        let mut info = JobInfo {
            id: start.id.clone(),
            kind: start.kind,
            title: start.title,
            status: JobStatus::Running,
            started_at: 1,
            completed_at: None,
            output: None,
            error: None,
            notification_id: Some("msg_notice_1".into()),
        };
        *self.job.lock() = Some(info.clone());
        let host_res = start.run.await;
        match host_res {
            Ok(out) => {
                info.status = JobStatus::Completed;
                info.output = Some(out);
            }
            Err(err) => {
                info.status = JobStatus::Error;
                info.error = Some(err);
            }
        }
        info.completed_at = Some(2);
        *self.job.lock() = Some(info.clone());
        self.done.notify_waiters();
        Ok(info)
    }

    async fn job_wait(&self, _id: &str) -> Result<Option<JobInfo>, String> {
        loop {
            if let Some(info) = self.job.lock().clone()
                && info.status != JobStatus::Running
            {
                return Ok(Some(info));
            }
            self.done.notified().await;
        }
    }

    async fn session_synthetic(&self, message: SyntheticMessage) -> Result<(), String> {
        self.notices.lock().push(message);
        self.done.notify_waiters();
        Ok(())
    }
}

fn video_model(provider: &str, id: &str) -> ModelSummary {
    ModelSummary {
        provider_id: provider.into(),
        id: id.into(),
        name: id.into(),
        family: None,
        released: 0.0,
        variants: vec![],
        cost: json!({}),
        status: "active".into(),
        input: vec!["text".into()],
    }
}

#[test]
fn video_path_inserts_index_before_extension() {
    assert_eq!(
        video_path(Path::new("/a/kite.mp4"), 0),
        Path::new("/a/kite.mp4")
    );
    assert_eq!(
        video_path(Path::new("/a/kite.mp4"), 1),
        Path::new("/a/kite-1.mp4")
    );
    assert_eq!(video_path(Path::new("/a/.env"), 1), Path::new("/a/.env-1"));
}

#[tokio::test]
async fn generate_video_runs_permissions_frames_references_and_saves_multiple_files() {
    let tmp = tempfile::tempdir().unwrap();
    let data = tmp.path().join("data");
    let work = tmp.path().join("work");
    std::fs::create_dir_all(&work).unwrap();
    std::fs::write(work.join("first.png"), PNG).unwrap();

    let host = Arc::new(FakeHost {
        blobs_dir: data.join("blobs"),
        models: Mutex::new(vec![video_model("test", "director")]),
        videos: Mutex::new(2),
        ..Default::default()
    });
    let mut global = oc_util::Global::resolve();
    global.data = data.clone();
    global.tmp = tmp.path().join("tmp");
    global.home = tmp.path().join("home");
    let ctx = ToolContext {
        codemode: false,
        automation_id: None,
        session_id: "ses_test".into(),
        message_id: "msg_test".into(),
        call_id: "call_1".into(),
        agent: "build".into(),
        directory: work.clone(),
        worktree: work.clone(),
        project_id: "prj".into(),
        workspace_id: None,
        global: Arc::new(global),
        cancel: tokio_util::sync::CancellationToken::new(),
        stop: Default::default(),
        progress: Arc::new(|_| {}),
        config: Arc::new(ToolConfig::default()),
        host: host.clone(),
    };

    let tool = VideoGenerateTool::new();
    assert!(tool.options().codemode);

    let result = tool
        .execute(
            json!({
                "prompt": "the kite takes off",
                "start": "first.png",
                "end": "https://example.test/last.png",
                "references": ["https://example.test/voice.mp3?sig=1", "https://example.test/motion.mp4"],
                "duration": 6,
                "aspect": "16:9",
                "resolution": "720p",
                "sound": true,
                "path": "kite.mp4"
            }),
            ctx,
        )
        .await
        .unwrap();

    let meta = result.metadata.as_ref().unwrap();
    let id = meta["jobID"].as_str().unwrap().to_string();
    assert!(id.starts_with("video_"));
    let first = work.join("kite.mp4");
    let second = work.join("kite-1.mp4");
    assert_eq!(meta["path"], first.display().to_string());
    assert_eq!(meta["model"], "test/director");

    // Wait for notify_when_done to emit synthetic notice.
    for _ in 0..50 {
        if !host.notices.lock().is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let notices = host.notices.lock();
    assert_eq!(notices.len(), 1);
    assert_eq!(
        notices[0].text,
        format!(
            "<background-result kind=\"video\" id=\"{id}\" state=\"completed\">\nVideo request finished. Saved 2 videos: {}, {}.\n</background-result>",
            first.display(),
            second.display()
        )
    );
    assert_eq!(std::fs::read(&first).unwrap(), [MP4, &[0]].concat());
    assert_eq!(std::fs::read(&second).unwrap(), [MP4, &[1]].concat());

    let start = &host.starts.lock()[0];
    assert_eq!(start["duration"], 6);
    assert_eq!(start["aspect"], "16:9");
    assert_eq!(start["resolution"], "720p");
    assert_eq!(start["sound"], true);
    assert_eq!(start["start"]["source"]["mediaType"], "image/png");
    assert_eq!(
        start["end"]["source"]["url"],
        "https://example.test/last.png"
    );
    assert_eq!(start["references"][0]["source"]["mediaType"], "audio/mpeg");
    assert_eq!(start["references"][1]["source"]["mediaType"], "video/mp4");

    let perms = host.permissions.lock();
    let pairs: Vec<(&str, Vec<&str>)> = perms
        .iter()
        .map(|(a, r)| (a.as_str(), r.iter().map(String::as_str).collect()))
        .collect();
    assert_eq!(
        pairs,
        vec![
            ("generate_video", vec!["test/director"]),
            ("edit", vec!["kite.mp4"]),
            ("read", vec!["first.png"]),
            ("webfetch", vec!["https://example.test/last.png"]),
            ("webfetch", vec!["https://example.test/voice.mp3?sig=1"]),
            ("webfetch", vec!["https://example.test/motion.mp4"]),
        ]
    );
}
