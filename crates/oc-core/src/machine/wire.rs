//! Machine worker wire protocol (`packages/core/src/machine/wire.ts`).

use std::collections::HashMap;

use base64::Engine as _;
use base64::engine::general_purpose::STANDARD;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use serde_json::Value;

use crate::environment::{DirEntry, EnvironmentError, FileInfo, FileType, ReadRange};

pub const PROTOCOL: u32 = 3;
pub const MAX_STDIN_CHUNK_SIZE: usize = 49_152;

/// The worker version this home recommends to a worker it refuses, and updates a machine to when none is named.
pub const WORKER_VERSION: &str = "0.2.0";

/// How an update waits for work in progress: `drain` lets it finish and refuses new work; `force` stops it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum UpdateMode {
    Drain,
    Force,
}

/// Where an update is: fetching and verifying the new version, staged and waiting for work in progress,
/// exiting so the supervisor starts the new version, or already on that version.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum UpdateState {
    Downloading,
    Draining,
    Restarting,
    UpToDate,
}

/// `major.minor.patch` with no leading zeros (`Machine.Version`).
pub fn is_worker_version(value: &str) -> bool {
    let parts: Vec<&str> = value.split('.').collect();
    parts.len() == 3
        && parts.iter().all(|part| {
            !part.is_empty()
                && part.bytes().all(|b| b.is_ascii_digit())
                && (part == &"0" || !part.starts_with('0'))
        })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct ParsedVersion(u64, u64, u64);

fn parse_version(value: &str) -> Option<ParsedVersion> {
    if !is_worker_version(value) {
        return None;
    }
    let mut parts = value.split('.').map(|part| part.parse::<u64>().ok());
    Some(ParsedVersion(
        parts.next()??,
        parts.next()??,
        parts.next()??,
    ))
}

/// Whether `current` is `wanted` or newer.
pub fn at_least(current: &str, wanted: &str) -> bool {
    match (parse_version(current), parse_version(wanted)) {
        (Some(current), Some(wanted)) => current >= wanted,
        _ => false,
    }
}

pub fn is_valid_signal(sig: &str) -> bool {
    matches!(
        sig,
        "SIGABRT"
            | "SIGALRM"
            | "SIGBUS"
            | "SIGCHLD"
            | "SIGCONT"
            | "SIGFPE"
            | "SIGHUP"
            | "SIGILL"
            | "SIGINT"
            | "SIGIO"
            | "SIGIOT"
            | "SIGKILL"
            | "SIGPIPE"
            | "SIGPOLL"
            | "SIGPROF"
            | "SIGPWR"
            | "SIGQUIT"
            | "SIGSEGV"
            | "SIGSTKFLT"
            | "SIGSTOP"
            | "SIGSYS"
            | "SIGTERM"
            | "SIGTRAP"
            | "SIGTSTP"
            | "SIGTTIN"
            | "SIGTTOU"
            | "SIGURG"
            | "SIGUSR1"
            | "SIGUSR2"
            | "SIGVTALRM"
            | "SIGWINCH"
            | "SIGXCPU"
            | "SIGXFSZ"
    )
}

pub mod b64_bytes {
    use super::*;

    pub fn serialize<S: Serializer>(bytes: &[u8], serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&STANDARD.encode(bytes))
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(deserializer: D) -> Result<Vec<u8>, D::Error> {
        let s = String::deserialize(deserializer)?;
        STANDARD.decode(&s).map_err(serde::de::Error::custom)
    }
}

pub mod b64_opt_bytes {
    use super::*;

    pub fn serialize<S: Serializer>(
        bytes: &Option<Vec<u8>>,
        serializer: S,
    ) -> Result<S::Ok, S::Error> {
        match bytes {
            Some(b) => serializer.serialize_some(&STANDARD.encode(b)),
            None => serializer.serialize_none(),
        }
    }

    pub fn deserialize<'de, D: Deserializer<'de>>(
        deserializer: D,
    ) -> Result<Option<Vec<u8>>, D::Error> {
        let opt = Option::<String>::deserialize(deserializer)?;
        match opt {
            Some(s) => STANDARD
                .decode(&s)
                .map(Some)
                .map_err(serde::de::Error::custom),
            None => Ok(None),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ProcessState {
    Running,
    Exited,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProcessEntry {
    pub id: String,
    pub pid: u32,
    pub state: ProcessState,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Hello {
    pub protocol: u32,
    pub instance: String,
    pub os: String,
    pub arch: String,
    pub home: String,
    /// The worker version, absent on workers that predate remote updates. Ignored on `FromWorker::Hello`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub processes: Vec<ProcessEntry>,
    #[serde(default)]
    pub links: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OutputStream {
    Stdout,
    Stderr,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum FailedRequest {
    Start,
    Attach,
    Kill,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsError {
    pub kind: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub actual: Option<FileType>,
    pub message: String,
}

/// One `update` message from a worker: the answer to a request, then the progress of the same update.
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize)]
pub struct UpdateReply {
    pub ok: bool,
    #[serde(default)]
    pub state: Option<UpdateState>,
    #[serde(default, rename = "runningProcesses")]
    pub running_processes: Option<u32>,
    #[serde(default, rename = "activeForwards")]
    pub active_forwards: Option<u32>,
    #[serde(default)]
    pub reason: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize)]
pub struct ReadResult {
    pub info: FileInfo,
    #[serde(with = "b64_bytes")]
    pub bytes: Vec<u8>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum FromWorker {
    #[serde(rename = "hello")]
    Hello {
        protocol: u32,
        instance: String,
        os: String,
        arch: String,
        home: String,
        /// The worker version: a machine reports it, and a home never sends it back.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        version: Option<String>,
        processes: Vec<ProcessEntry>,
        #[serde(default)]
        links: Vec<String>,
    },
    #[serde(rename = "started")]
    Started { id: String, pid: u32 },
    #[serde(rename = "output")]
    Output {
        id: String,
        stream: OutputStream,
        offset: usize,
        #[serde(with = "b64_bytes")]
        data: Vec<u8>,
    },
    #[serde(rename = "exit")]
    Exit {
        id: String,
        bytes: usize,
        code: Option<i32>,
        signal: Option<String>,
    },
    #[serde(rename = "stdin")]
    Stdin {
        id: String,
        req: u64,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    #[serde(rename = "failed")]
    Failed {
        id: String,
        request: FailedRequest,
        message: String,
    },
    #[serde(rename = "fs")]
    Fs {
        req: u64,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        result: Option<Value>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        error: Option<FsError>,
    },
    #[serde(rename = "peer")]
    Peer {
        req: u64,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
    #[serde(rename = "peer-closed")]
    PeerClosed { link: String },
    /// The answer to `update`, with its `req`, then the later progress of the same update with that `req` again.
    #[serde(rename = "update")]
    Update {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        req: Option<u64>,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        state: Option<UpdateState>,
        #[serde(
            default,
            rename = "runningProcesses",
            skip_serializing_if = "Option::is_none"
        )]
        running_processes: Option<u32>,
        #[serde(
            default,
            rename = "activeForwards",
            skip_serializing_if = "Option::is_none"
        )]
        active_forwards: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        message: Option<String>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "call", rename_all = "snake_case")]
pub enum FileCallOp {
    Stat {
        path: String,
    },
    List {
        path: String,
    },
    Read {
        path: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        range: Option<ReadRange>,
    },
    Write {
        path: String,
        #[serde(with = "b64_bytes")]
        bytes: Vec<u8>,
    },
    Append {
        path: String,
        #[serde(with = "b64_bytes")]
        bytes: Vec<u8>,
    },
    Remove {
        path: String,
    },
    Mkdir {
        path: String,
    },
    Move {
        from: String,
        to: String,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FsCall {
    pub req: u64,
    #[serde(flatten)]
    pub op: FileCallOp,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ToWorker {
    #[serde(rename = "start")]
    Start {
        id: String,
        argv: Vec<String>,
        cwd: String,
        env: HashMap<String, String>,
        stdin: bool,
    },
    #[serde(rename = "stdin")]
    Stdin {
        id: String,
        req: u64,
        #[serde(with = "b64_opt_bytes")]
        data: Option<Vec<u8>>,
    },
    #[serde(rename = "attach")]
    Attach { id: String, from: usize },
    #[serde(rename = "kill")]
    Kill { id: String, signal: String },
    #[serde(rename = "release")]
    Release { id: String },
    #[serde(rename = "fs")]
    Fs(FsCall),
    #[serde(rename = "peer-accept")]
    PeerAccept { req: u64, link: String, key: String },
    #[serde(rename = "peer-connect")]
    PeerConnect { req: u64, link: String, key: String },
    #[serde(rename = "peer-close")]
    PeerClose { req: u64, link: String },
    #[serde(rename = "peer-send")]
    PeerSend {
        req: u64,
        link: String,
        token: String,
        path: String,
    },
    #[serde(rename = "peer-receive")]
    PeerReceive {
        req: u64,
        link: String,
        token: String,
        path: String,
    },
    #[serde(rename = "peer-allow")]
    PeerAllow {
        req: u64,
        link: String,
        token: String,
        port: u16,
    },
    #[serde(rename = "peer-forward")]
    PeerForward {
        req: u64,
        link: String,
        token: String,
        port: u16,
    },
    #[serde(rename = "peer-revoke")]
    PeerRevoke { req: u64, token: String },
    /// Updates to `version` from the machine's own update source, never one the home names.
    #[serde(rename = "update")]
    Update {
        req: u64,
        version: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mode: Option<UpdateMode>,
    },
}

pub fn decode_fs_result<T: serde::de::DeserializeOwned>(
    path: &str,
    expected_kind: &'static str,
    ok: bool,
    result: Option<Value>,
    error: Option<FsError>,
) -> Result<T, EnvironmentError> {
    if ok {
        let val = result.unwrap_or(Value::Null);
        return serde_json::from_value::<T>(val).map_err(|e| EnvironmentError::Failed {
            path: path.to_string(),
            message: format!("invalid fs reply payload: {e}"),
        });
    }
    if let Some(err) = error {
        if err.kind == "not_found" {
            return Err(EnvironmentError::NotFound {
                path: path.to_string(),
            });
        }
        if err.kind == "wrong_kind"
            && let Some(actual) = err.actual
        {
            return Err(EnvironmentError::WrongKind {
                path: path.to_string(),
                expected: expected_kind,
                actual,
            });
        }
        return Err(EnvironmentError::Failed {
            path: path.to_string(),
            message: err.message,
        });
    }
    Err(EnvironmentError::Failed {
        path: path.to_string(),
        message: "unknown fs error".to_string(),
    })
}

pub fn decode_fs_unit(
    path: &str,
    ok: bool,
    error: Option<FsError>,
) -> Result<(), EnvironmentError> {
    if ok {
        return Ok(());
    }
    let _: Value = decode_fs_result(path, "entry", false, None, error)?;
    Ok(())
}

pub fn decode_fs_list(
    path: &str,
    ok: bool,
    result: Option<Value>,
    error: Option<FsError>,
) -> Result<Vec<DirEntry>, EnvironmentError> {
    decode_fs_result(path, "directory", ok, result, error)
}

pub fn decode_fs_stat(
    path: &str,
    ok: bool,
    result: Option<Value>,
    error: Option<FsError>,
) -> Result<FileInfo, EnvironmentError> {
    decode_fs_result(path, "file", ok, result, error)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wire_roundtrip_hello_fs_and_peer() {
        let hello_json = r#"{
            "type":"hello",
            "protocol":3,
            "instance":"550e8400-e29b-41d4-a716-446655440000",
            "os":"linux",
            "arch":"x64",
            "home":"/home/opencode",
            "processes":[{"id":"p1","pid":42,"state":"running"}]
        }"#;
        let msg: FromWorker = serde_json::from_str(hello_json).unwrap();
        match msg {
            FromWorker::Hello {
                protocol,
                os,
                arch,
                home,
                processes,
                links,
                ..
            } => {
                assert_eq!(protocol, PROTOCOL);
                assert_eq!(os, "linux");
                assert_eq!(arch, "x64");
                assert_eq!(home, "/home/opencode");
                assert_eq!(processes.len(), 1);
                assert!(links.is_empty());
            }
            other => panic!("unexpected variant: {other:?}"),
        }

        let write_call = ToWorker::Fs(FsCall {
            req: 7,
            op: FileCallOp::Write {
                path: "/tmp/a.txt".into(),
                bytes: b"hello".to_vec(),
            },
        });
        let encoded = serde_json::to_value(&write_call).unwrap();
        assert_eq!(encoded["type"], "fs");
        assert_eq!(encoded["req"], 7);
        assert_eq!(encoded["call"], "write");
        assert_eq!(encoded["bytes"], "aGVsbG8=");

        let stdin_eof = ToWorker::Stdin {
            id: "p1".into(),
            req: 9,
            data: None,
        };
        let encoded_eof = serde_json::to_value(&stdin_eof).unwrap();
        assert!(encoded_eof["data"].is_null());
    }
}
