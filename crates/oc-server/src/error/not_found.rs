//! `ApiError` not-found constructors (split from `error` for size; a
//! second `impl ApiError` block in a child module).

use serde_json::json;

use super::{ApiError, tagged};

impl ApiError {
    /// `404 ArtifactNotFoundError` — `Artifact not found: <id>`.
    pub fn artifact_not_found(artifact_id: impl Into<String>, message: impl Into<String>) -> Self {
        tagged(
            404,
            "ArtifactNotFoundError",
            json!({ "artifactID": artifact_id.into(), "message": message.into() }),
        )
    }

    /// `404 IntegrationNotFoundError` — `Integration not found: <id>`.
    pub fn integration_not_found(integration_id: impl Into<String>) -> Self {
        let id = integration_id.into();
        tagged(
            404,
            "IntegrationNotFoundError",
            json!({ "integrationID": id, "message": format!("Integration not found: {id}") }),
        )
    }

    /// `404 IntegrationAttemptNotFoundError` with an explicit message (`OAuth attempt not
    /// found: <id>` / `Command attempt not found: <id>`).
    pub fn integration_attempt_not_found(
        integration_id: impl Into<String>,
        attempt_id: impl Into<String>,
        message: impl Into<String>,
    ) -> Self {
        tagged(
            404,
            "IntegrationAttemptNotFoundError",
            json!({ "integrationID": integration_id.into(), "attemptID": attempt_id.into(), "message": message.into() }),
        )
    }

    /// `404 IntegrationMethodNotFoundError` — `Integration method not found: <id>`.
    pub fn integration_method_not_found(
        integration_id: impl Into<String>,
        method_id: impl Into<String>,
    ) -> Self {
        let m = method_id.into();
        tagged(
            404,
            "IntegrationMethodNotFoundError",
            json!({ "integrationID": integration_id.into(), "methodID": m, "message": format!("Integration method not found: {m}") }),
        )
    }

    /// `404 ProjectNotFoundError` — `Project not found: <id>`.
    pub fn project_not_found(project_id: impl Into<String>) -> Self {
        let id = project_id.into();
        tagged(
            404,
            "ProjectNotFoundError",
            json!({ "projectID": id, "message": format!("Project not found: {id}") }),
        )
    }

    /// `404 FileNotFoundError` with an explicit message.
    pub fn file_not_found_message(path: impl Into<String>, message: impl Into<String>) -> Self {
        tagged(
            404,
            "FileNotFoundError",
            json!({ "path": path.into(), "message": message.into() }),
        )
    }

    /// `404 FileNotFoundError` — `File not found: <p>`.
    pub fn file_not_found(path: impl Into<String>) -> Self {
        let p = path.into();
        let m = format!("File not found: {p}");
        Self::file_not_found_message(p, m)
    }

    /// `404 FileNotFoundError` — `Directory not found: <p>` (fs.list).
    pub fn directory_not_found(path: impl Into<String>) -> Self {
        let p = path.into();
        let m = format!("Directory not found: {p}");
        Self::file_not_found_message(p, m)
    }

    /// `404 SkillNotFoundError` — `Skill not found: <id>`.
    pub fn skill_not_found(skill: impl Into<String>) -> Self {
        let s = skill.into();
        tagged(
            404,
            "SkillNotFoundError",
            json!({ "skill": s, "message": format!("Skill not found: {s}") }),
        )
    }

    /// `404 PushDeviceNotFoundError` — `No phone registered with ID <id>.`.
    pub fn push_device_not_found(id: impl Into<String>) -> Self {
        let id = id.into();
        tagged(
            404,
            "PushDeviceNotFoundError",
            json!({ "deviceID": id, "message": format!("No phone registered with ID {id}.") }),
        )
    }

    /// `404 McpServerNotFoundError{server, message}`.
    pub fn mcp_server_not_found(server: impl Into<String>, message: impl Into<String>) -> Self {
        tagged(
            404,
            "McpServerNotFoundError",
            json!({ "server": server.into(), "message": message.into() }),
        )
    }

    /// `404 CommandNotFoundError{command, message}`.
    pub fn command_not_found(command: impl Into<String>, message: impl Into<String>) -> Self {
        tagged(
            404,
            "CommandNotFoundError",
            json!({ "command": command.into(), "message": message.into() }),
        )
    }

    /// `404 PermissionNotFoundError` — `Permission request not found: <id>`.
    pub fn permission_not_found(request_id: impl Into<String>) -> Self {
        let id = request_id.into();
        tagged(
            404,
            "PermissionNotFoundError",
            json!({ "requestID": id, "message": format!("Permission request not found: {id}") }),
        )
    }

    /// `404 PermissionSavedNotFoundError` — `Saved permission not found: <id>`.
    pub fn permission_saved_not_found(id: impl Into<String>) -> Self {
        let id = id.into();
        tagged(
            404,
            "PermissionSavedNotFoundError",
            json!({ "id": id, "message": format!("Saved permission not found: {id}") }),
        )
    }

    /// `404 FormNotFoundError` — `Form not found: <id>`.
    pub fn form_not_found(id: impl Into<String>) -> Self {
        let id = id.into();
        tagged(
            404,
            "FormNotFoundError",
            json!({ "id": id, "message": format!("Form not found: {id}") }),
        )
    }

    /// `404 PtyNotFoundError` — `PTY session not found: <id>`.
    pub fn pty_not_found(pty_id: impl Into<String>) -> Self {
        let id = pty_id.into();
        tagged(
            404,
            "PtyNotFoundError",
            json!({ "ptyID": id, "message": format!("PTY session not found: {id}") }),
        )
    }

    /// `501 PtyFeatureUnsupportedError` — the running terminal service lacks `feature`.
    pub fn pty_feature_unsupported(feature: impl Into<String>, message: impl Into<String>) -> Self {
        tagged(
            501,
            "PtyFeatureUnsupportedError",
            json!({ "feature": feature.into(), "message": message.into() }),
        )
    }

    /// `404 ShellNotFoundError` — `Shell command not found: <id>`.
    pub fn shell_not_found(id: impl Into<String>) -> Self {
        let id = id.into();
        tagged(
            404,
            "ShellNotFoundError",
            json!({ "id": id, "message": format!("Shell command not found: {id}") }),
        )
    }

    // ---- 409 / 413 ----------------------------------------------------------------------

    /// `409 ConflictError{message, resource?}`.
    pub fn conflict(message: impl Into<String>, resource: Option<String>) -> Self {
        tagged(
            409,
            "ConflictError",
            json!({ "message": message.into(), "resource": resource }),
        )
    }

    /// `409 SessionBusyError` — `Session is busy: <id>`.
    pub fn session_busy(session_id: impl Into<String>) -> Self {
        let id = session_id.into();
        tagged(
            409,
            "SessionBusyError",
            json!({ "sessionID": id, "message": format!("Session is busy: {id}") }),
        )
    }

    /// `409 FormAlreadySettledError{id, message}`.
    pub fn form_already_settled(id: impl Into<String>, message: impl Into<String>) -> Self {
        tagged(
            409,
            "FormAlreadySettledError",
            json!({ "id": id.into(), "message": message.into() }),
        )
    }

    /// `413 InstructionEntryValueTooLargeError{actualBytes, maxBytes, message}`.
    pub fn instruction_entry_too_large(
        actual_bytes: i64,
        max_bytes: i64,
        message: impl Into<String>,
    ) -> Self {
        tagged(
            413,
            "InstructionEntryValueTooLargeError",
            json!({ "actualBytes": actual_bytes, "maxBytes": max_bytes, "message": message.into() }),
        )
    }
}
