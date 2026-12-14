//! RPC failures and browser call results.

use super::{RPC_ID, files};
use serde_json::{Value, json};

/// A failed RPC call: the failure `type`, its message and the declared error's data.
#[derive(Debug, Clone, PartialEq)]
pub struct RpcFailure {
    pub kind: String,
    pub message: String,
    pub data: Option<Value>,
}

impl RpcFailure {
    pub(super) fn system(kind: &str, message: impl Into<String>) -> Self {
        RpcFailure {
            kind: kind.into(),
            message: message.into(),
            data: None,
        }
    }

    /// `call.error("unavailable", message, {})`.
    pub(super) fn unavailable(message: impl Into<String>) -> Self {
        RpcFailure {
            kind: "unavailable".into(),
            message: message.into(),
            data: Some(json!({})),
        }
    }

    pub(super) fn rpc_unavailable() -> Self {
        Self::system("rpc.unavailable", format!("RPC is unavailable: {RPC_ID}"))
    }
}

/// `Browser.Result`: the desktop's JSON value and its files.
#[derive(Debug, Clone, PartialEq)]
pub struct BrowserResult {
    pub value: Value,
    pub files: Vec<files::File>,
}
