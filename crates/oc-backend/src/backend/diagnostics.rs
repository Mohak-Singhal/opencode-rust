//! Debug endpoints (`debug.heapDump`, `debug.location.list`, migration status) plus process memory
//! reporting and the heap snapshot fallback they use.

use oc_server::generated::{
    DebugHeapDumpRequest, DebugHeapDumpResponse, DebugHeapDumpResponseMemory,
    DebugLocationListRequest, ExperimentalMigrationV1StatusRequest,
    ExperimentalMigrationV1StatusResponse, JsNumber, LocationPublicRef,
};
use oc_server::{ApiError, RequestContext};
use serde_json::json;

use crate::engine::Engine;
use crate::util::{defect, from_json};

/// `process.memoryUsage()` analog: rss from `getrusage` (macOS reports bytes,
/// Linux KiB); the JS-heap fields have no Rust equivalent and read 0.
pub(super) fn process_memory_usage() -> DebugHeapDumpResponseMemory {
    #[cfg(unix)]
    // SAFETY: `ru` is a zeroed plain-C struct that getrusage fills in; it is only read when the call returns 0.
    let rss = unsafe {
        let mut ru = std::mem::zeroed::<libc::rusage>();
        if libc::getrusage(libc::RUSAGE_SELF, &mut ru) == 0 {
            #[cfg(target_os = "macos")]
            {
                ru.ru_maxrss as f64
            }
            #[cfg(not(target_os = "macos"))]
            {
                ru.ru_maxrss as f64 * 1024.0
            }
        } else {
            0.0
        }
    };
    #[cfg(not(unix))]
    let rss = 0.0;
    DebugHeapDumpResponseMemory {
        rss: JsNumber(rss),
        heap_total: JsNumber(0.0),
        heap_used: JsNumber(0.0),
        external: JsNumber(0.0),
        array_buffers: JsNumber(0.0),
    }
}

/// A minimal well-formed V8 heap snapshot document (one `<root>` node): opencode-rs has
/// no JavaScript heap graph to serialize, unlike upstream's `v8.writeHeapSnapshot`.
pub(super) fn minimal_heap_snapshot() -> &'static str {
    r#"{"snapshot":{"meta":{"node_types":["string","object","object","object","object","object","object","object","object","object","object","object","object","object","object","object","object","object","object","object","object","object","object","object","object","object"],"node_fields":["type","name","id","self_size","edge_count","trace_node_id"],"edge_types":["context","element","property","internal","hidden","shortcut","weak"],"edge_fields":["type","name_or_index","to_node"],"trace_function_info_fields":[],"trace_node_fields":["id","function_info_index","count","size","children"]},"node_count":1,"edge_count":0,"trace_function_count":0},"nodes":[1,0,1,0,0,0],"edges":[],"trace_function_infos":[],"trace_nodes":[],"strings":["<root>"]}"#
}

impl Engine {
    /// `debug.heapDump`. Upstream writes a V8 heap snapshot (`HeapSnapshot.write`): the
    /// requested directory or the server log directory, created when missing, file
    /// `heap-<pid>-<ISO timestamp with separators stripped>.heapsnapshot` created
    /// owner-only, memory read just before writing. opencode-rs has no JavaScript heap to
    /// serialize, so the file carries a minimal well-formed V8 snapshot document
    /// instead of a real heap graph (the snapshot contents are inherently
    /// runtime-specific; the API behavior — path, pid, memory, file — matches).
    pub(super) async fn debug_heap_dump_inherent(
        &self,
        _ctx: &RequestContext,
        req: DebugHeapDumpRequest,
    ) -> Result<DebugHeapDumpResponse, ApiError> {
        if let Some(directory) = &req.directory
            && !std::path::Path::new(directory).has_root()
        {
            return Err(
                ApiError::invalid_request("directory must be an absolute path")
                    .with_field("directory"),
            );
        }
        let directory = req
            .directory
            .as_deref()
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| self.app.global.log.clone());
        let fail = |e: std::io::Error| {
            ApiError::unknown_with_message(format!("Failed to write heap snapshot: {e}"))
        };
        std::fs::create_dir_all(&directory).map_err(fail)?;
        let stamp = chrono::Utc::now()
            .format("%Y-%m-%dT%H%M%S%.3fZ")
            .to_string();
        let file = directory.join(format!("heap-{}-{stamp}.heapsnapshot", std::process::id()));
        let memory = process_memory_usage();
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            options.mode(0o600);
        }
        let mut handle = options.open(&file).map_err(fail)?;
        use std::io::Write;
        writeln!(handle, "{}", minimal_heap_snapshot()).map_err(fail)?;
        Ok(DebugHeapDumpResponse {
            path: file.display().to_string(),
            pid: std::process::id() as i64,
            memory,
        })
    }

    pub(super) async fn debug_location_list_inherent(
        &self,
        _ctx: &RequestContext,
        _req: DebugLocationListRequest,
    ) -> Result<Vec<LocationPublicRef>, ApiError> {
        self.locations
            .keys()
            .into_iter()
            .map(|k| from_json(json!({"directory": k})))
            .collect()
    }

    pub(super) async fn experimental_migration_v1_status_inherent(
        &self,
        _ctx: &RequestContext,
        _req: ExperimentalMigrationV1StatusRequest,
    ) -> Result<ExperimentalMigrationV1StatusResponse, ApiError> {
        // V1 → V2 history import status (`V1Migration.status()`); the import itself starts with the server.
        let status = oc_core::v1_import::Importer::global()
            .status(&self.app.db)
            .map_err(defect)?;
        from_json(status.to_json())
    }
}
