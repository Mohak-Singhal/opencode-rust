//! Conversion and error-mapping helpers shared by every endpoint.

use oc_server::ApiError;
use oc_storage::projector::ProjectError;
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

/// Convert between two serde types with the same JSON shape (core/schema type → generated API
/// type and back). A mismatch is a server bug: like a response that fails its schema upstream it is a
/// `500 UnknownError` ("Server failed to encode its response…") with a logged `ref`.
pub fn conv<T: DeserializeOwned>(value: impl Serialize) -> Result<T, ApiError> {
    let json = serde_json::to_value(value)
        .map_err(|e| ApiError::encode_failed(format!("encode failed: {e}")))?;
    from_json(json)
}

/// Construct the API session directly instead of allocating a JSON tree for every list row.
/// The nested legacy fork/revert shapes retain their checked conversion until those types are shared.
pub fn session_info(
    s: &oc_schema::SessionInfo,
) -> Result<oc_server::generated::SessionInfo, ApiError> {
    use oc_schema::types::Outcome;
    use oc_server::generated as api;
    // The old JSON conversion rejects a non-finite cost (serialized as null). Keep its error shape.
    if !s.cost.is_finite() {
        return conv(s);
    }
    Ok(api::SessionInfo {
        id: s.id.clone(),
        parent_id: s.parent_id.clone(),
        fork: s.fork.as_ref().map(conv).transpose()?,
        project_id: s.project_id.clone(),
        agent: s.agent.clone(),
        model: s.model.clone().map(model_ref),
        cost: s.cost,
        tokens: api::TokenUsageInfo {
            input: s.tokens.input as f64,
            output: s.tokens.output as f64,
            reasoning: s.tokens.reasoning as f64,
            cache: api::TokenUsageInfoCache {
                read: s.tokens.cache.read as f64,
                write: s.tokens.cache.write as f64,
            },
        },
        outcome: s.outcome.map(|v| match v {
            Outcome::Succeeded => api::SessionInfoOutcome::Succeeded,
            Outcome::Failed => api::SessionInfoOutcome::Failed,
            Outcome::Interrupted => api::SessionInfoOutcome::Interrupted,
        }),
        time: api::SessionInfoTime {
            created: s.time.created as f64,
            updated: s.time.updated as f64,
            busy: s.time.busy.map(|v| v as f64),
            idle: s.time.idle.map(|v| v as f64),
            viewed: s.time.viewed.map(|v| v as f64),
            archived: s.time.archived.map(|v| v as f64),
        },
        title: s.title.clone(),
        subpath: s.subpath.clone().filter(|path| !path.is_empty()),
        metadata: s.metadata.clone(),
        permissions: s.permissions.as_ref().map(|rules| {
            rules
                .iter()
                .map(|r| api::PermissionRule {
                    action: r.action.clone(),
                    resource: r.resource.clone(),
                    effect: match r.effect {
                        oc_schema::Effect::Allow => api::PermissionEffect::Allow,
                        oc_schema::Effect::Deny => api::PermissionEffect::Deny,
                        oc_schema::Effect::Ask => api::PermissionEffect::Ask,
                    },
                })
                .collect()
        }),
        revert: s.revert.as_ref().map(conv).transpose()?,
        // The public session location intentionally omits the internal workspace identifier.
        location: api::LocationPublicRef {
            directory: s.location.directory.clone(),
        },
    })
}

pub fn model_ref(value: oc_schema::ModelRef) -> oc_server::generated::ModelRef {
    oc_server::generated::ModelRef {
        id: value.id,
        provider_id: value.provider_id,
        variant: value.variant,
    }
}

pub fn core_model_ref(value: oc_server::generated::ModelRef) -> oc_schema::ModelRef {
    oc_schema::ModelRef {
        id: value.id,
        provider_id: value.provider_id,
        variant: value.variant,
    }
}

/// Agent lists share their dynamic request maps with the provider schema. Check those maps,
/// but transfer the remaining known fields without a second whole-agent JSON conversion.
pub fn agent_info(a: &oc_core::agent::Agent) -> Result<oc_server::generated::AgentInfo, ApiError> {
    use oc_core::agent::{Instructions, Mode};
    use oc_server::generated as api;
    Ok(api::AgentInfo {
        id: a.id.clone(),
        name: a.name.clone(),
        model: a.model.clone().map(model_ref),
        request: conv(&a.request)?,
        system: a.system.clone(),
        instructions: a.instructions.as_ref().map(|i| match i {
            Instructions::Text(s) => api::AgentInfoInstructions::String(s.clone()),
            Instructions::Selection {
                selected,
                unselected,
            } => api::AgentInfoInstructionsObject {
                selected: selected.clone(),
                unselected: unselected.clone(),
            }
            .into(),
        }),
        description: a.description.clone(),
        mode: match a.mode {
            Mode::Subagent => api::AgentInfoMode::Subagent,
            Mode::Primary => api::AgentInfoMode::Primary,
            Mode::All => api::AgentInfoMode::All,
        },
        hidden: a.hidden,
        color: a.color.clone(),
        steps: a.steps.map(i64::from),
        permissions: a
            .permissions
            .iter()
            .map(|r| api::PermissionRule {
                action: r.action.clone(),
                resource: r.resource.clone(),
                effect: match r.effect {
                    oc_schema::Effect::Allow => api::PermissionEffect::Allow,
                    oc_schema::Effect::Deny => api::PermissionEffect::Deny,
                    oc_schema::Effect::Ask => api::PermissionEffect::Ask,
                },
            })
            .collect(),
    })
}

/// Decode a JSON value into an API type (`UnknownError` with a `ref` on mismatch).
pub fn from_json<T: DeserializeOwned>(json: Value) -> Result<T, ApiError> {
    let text = if tracing::enabled!(tracing::Level::DEBUG) {
        Some(json.to_string())
    } else {
        None
    };
    serde_json::from_value(json).map_err(|e| {
        ApiError::encode_failed(format!(
            "value does not match the API schema ({e}){}",
            text.map(|t| format!(": {}", truncate(&t, 2000)))
                .unwrap_or_default()
        ))
    })
}

fn truncate(s: &str, n: usize) -> &str {
    match s.char_indices().nth(n) {
        Some((i, _)) => &s[..i],
        None => s,
    }
}

/// A listed background job as the API's `Job.Info` (`JobList.toItem`).
pub fn job_info(job: oc_core::job::ListedJob) -> oc_server::generated::JobInfo {
    use oc_server::generated::{
        JobCodeMode, JobImage, JobShell, JobStatus, JobSubagent, JobTime, JobVideo, LitCodemode,
        LitImage, LitShell, LitSubagent, LitVideo,
    };
    use oc_tools::host::{JobRecovery, JobStatus as Status};
    let status = match job.status {
        Status::Running => JobStatus::Running,
        Status::Completed => JobStatus::Completed,
        Status::Error => JobStatus::Error,
        Status::Cancelled => JobStatus::Cancelled,
    };
    let time = JobTime {
        started: job.started as f64,
        completed: job.completed.map(|c| c as f64),
    };
    let (id, title) = (job.id, job.title);
    match job.recovery {
        JobRecovery::Shell {
            session_id,
            shell_id,
            command,
        } => JobShell {
            kind: LitShell,
            id,
            session_id,
            status,
            title,
            time,
            progress: None,
            shell_id,
            command,
            persistent: None,
        }
        .into(),
        JobRecovery::Subagent {
            parent_session_id,
            child_session_id,
            agent,
            description,
            ..
        } => JobSubagent {
            kind: LitSubagent,
            id,
            session_id: parent_session_id,
            status,
            title,
            time,
            progress: None,
            child_session_id,
            agent,
            description,
        }
        .into(),
        JobRecovery::Codemode { session_id, .. } => JobCodeMode {
            kind: LitCodemode,
            id,
            session_id,
            status,
            title,
            time,
            progress: None,
        }
        .into(),
        JobRecovery::Image {
            session_id,
            path,
            model,
        } => JobImage {
            kind: LitImage,
            id,
            session_id,
            status,
            title,
            time,
            progress: None,
            path,
            model,
        }
        .into(),
        JobRecovery::Video {
            session_id, path, ..
        } => JobVideo {
            kind: LitVideo,
            id,
            session_id,
            status,
            title,
            time,
            progress: None,
            path,
        }
        .into(),
    }
}

/// Any unexpected failure → defect: `500 UnknownError` with a ref, or with the storage reason when the failure is a
/// storage failure (`StorageFailure.message`: a full disk, a locked, read-only or damaged database).
pub fn defect<E: std::fmt::Display + 'static>(e: E) -> ApiError {
    match storage_failure(&e) {
        Some(reason) => ApiError::storage(reason, format!("{e:#}")),
        None => ApiError::defect(e.to_string()),
    }
}

/// [`defect`] of an `anyhow` error, logging its whole chain.
pub fn defect_chain(e: anyhow::Error) -> ApiError {
    match oc_storage::failure::message(&e) {
        Some(reason) => ApiError::storage(reason, format!("{e:#}")),
        None => ApiError::defect(format!("{e:#}")),
    }
}

/// The storage reason of an error of any type that can carry a SQLite failure.
pub fn storage_failure<E: 'static>(e: &E) -> Option<&'static str> {
    let any = e as &dyn std::any::Any;
    if let Some(e) = any.downcast_ref::<anyhow::Error>() {
        return oc_storage::failure::message(e);
    }
    if let Some(e) = any.downcast_ref::<rusqlite::Error>() {
        return oc_storage::failure::from_sqlite(e);
    }
    None
}

/// `SessionInbox.LifecycleConflict` raised by the projector (the row was already consumed or the
/// ID collides with a durable record).
pub fn is_lifecycle_conflict(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        matches!(
            c.downcast_ref::<ProjectError>(),
            Some(ProjectError::LifecycleConflict(_))
        )
    })
}

/// `SessionProjector.SessionAlreadyProjected`.
pub fn is_already_projected(e: &anyhow::Error) -> bool {
    e.chain().any(|c| {
        matches!(
            c.downcast_ref::<ProjectError>(),
            Some(ProjectError::SessionAlreadyProjected)
        )
    })
}

pub fn now_ms() -> i64 {
    oc_schema::id::now_ms() as i64
}

#[cfg(test)]
mod direct_conversion_tests {
    use super::*;
    use oc_schema::types::*;
    use serde_json::json;

    fn session() -> SessionInfo {
        SessionInfo {
            id: "ses_test".into(),
            parent_id: None,
            fork: None,
            project_id: "project".into(),
            agent: None,
            model: None,
            cost: 0.0,
            tokens: TokenUsage::default(),
            outcome: None,
            time: SessionTime::default(),
            title: None,
            location: LocationRef {
                directory: "/project".into(),
                workspace_id: Some("internal".into()),
            },
            subpath: None,
            metadata: None,
            permissions: None,
            revert: None,
        }
    }

    fn assert_session(s: &SessionInfo) {
        let old: oc_server::generated::SessionInfo = conv(s).unwrap();
        let direct = session_info(s).unwrap();
        assert_eq!(direct, old);
        assert_eq!(
            serde_json::to_string(&direct).unwrap(),
            serde_json::to_string(&old).unwrap()
        );
    }

    #[test]
    fn sessions_match_checked_conversion_for_optional_and_large_values() {
        let mut s = session();
        assert_session(&s);
        s.parent_id = Some("ses_parent".into());
        s.fork = Some(SessionFork {
            session_id: "ses_origin".into(),
            boundary: ForkBoundary {
                kind: ForkBoundaryType::Through,
                message_id: "msg_1".into(),
            },
        });
        s.agent = Some("build".into());
        s.model = Some(ModelRef {
            id: "model".into(),
            provider_id: "provider".into(),
            variant: Some("high".into()),
        });
        s.cost = 3.125;
        s.tokens.input = u64::MAX;
        s.tokens.cache.write = 1u64 << 54;
        s.time = SessionTime {
            created: u64::MAX,
            updated: 42,
            busy: Some(1),
            idle: Some(0),
            viewed: Some(4),
            archived: Some(5),
        };
        s.title = Some(String::new());
        s.subpath = Some("sub/dir".into());
        s.metadata = Some(
            serde_json::from_value(json!({"null": null,"unicode": "😀", "items": [1,2]})).unwrap(),
        );
        s.permissions = Some(vec![PermissionRule {
            action: "read".into(),
            resource: "*.env".into(),
            effect: Effect::Ask,
        }]);
        s.revert = Some(Revert {
            message_id: "msg_2".into(),
            part_id: Some("part".into()),
            snapshot: Some("snapshot".into()),
            files: Some(vec![]),
        });
        for outcome in [Outcome::Succeeded, Outcome::Failed, Outcome::Interrupted] {
            s.outcome = Some(outcome);
            assert_session(&s);
        }
    }

    #[test]
    fn an_empty_subpath_is_omitted_from_the_api() {
        let mut s = session();
        s.subpath = Some(String::new());
        assert_eq!(session_info(&s).unwrap().subpath, None);
        s.subpath = Some("sub".into());
        assert_eq!(session_info(&s).unwrap().subpath.as_deref(), Some("sub"));
    }

    #[test]
    fn sessions_reject_nonfinite_costs_as_before() {
        for cost in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
            let mut s = session();
            s.cost = cost;
            assert!(session_info(&s).is_err());
            assert!(conv::<oc_server::generated::SessionInfo>(&s).is_err());
        }
    }

    #[test]
    fn agents_match_checked_conversion_and_keep_request_validation() {
        use oc_core::agent::{Agent, Instructions, Mode};
        let mut a = Agent::default_for("build");
        for mode in [Mode::Primary, Mode::Subagent, Mode::All] {
            a.mode = mode;
            for instructions in [
                None,
                Some(Instructions::Text("prompt".into())),
                Some(Instructions::Selection {
                    selected: "yes".into(),
                    unselected: "no".into(),
                }),
            ] {
                a.instructions = instructions;
                let old: oc_server::generated::AgentInfo = conv(&a).unwrap();
                assert_eq!(agent_info(&a).unwrap(), old);
            }
        }
        a.request
            .headers
            .insert("bad".into(), json!({"not": "a string"}));
        assert!(agent_info(&a).is_err());
        assert!(conv::<oc_server::generated::AgentInfo>(&a).is_err());
    }
}
