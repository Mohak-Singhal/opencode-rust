//! Public OAuth and command attempt records and their statuses.

use super::oauth::AttemptMode;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct AttemptTime {
    pub created: u64,
    pub expires: u64,
}

/// `Integration.Attempt`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct Attempt {
    #[serde(rename = "attemptID")]
    pub attempt_id: String,
    pub url: String,
    pub instructions: String,
    pub mode: AttemptMode,
    /// An `auto` attempt also accepts the redirect URL pasted from the browser as its `code`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paste: Option<bool>,
    pub time: AttemptTime,
}

/// `Integration.AttemptStatus`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "lowercase")]
pub enum AttemptStatus {
    Pending { time: AttemptTime },
    Complete { time: AttemptTime },
    Failed { message: String, time: AttemptTime },
    Expired { time: AttemptTime },
}

/// `Integration.CommandAttempt`.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct CommandAttempt {
    #[serde(rename = "attemptID")]
    pub attempt_id: String,
    pub time: AttemptTime,
}

/// `Integration.CommandAttemptStatus`.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[serde(tag = "status", rename_all = "lowercase")]
pub enum CommandAttemptStatus {
    Pending {
        #[serde(skip_serializing_if = "Option::is_none")]
        message: Option<String>,
        time: AttemptTime,
    },
    Complete {
        time: AttemptTime,
    },
    Failed {
        message: String,
        time: AttemptTime,
    },
    Expired {
        time: AttemptTime,
    },
}
