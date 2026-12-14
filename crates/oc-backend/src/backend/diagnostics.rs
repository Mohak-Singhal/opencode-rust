//! Process memory reporting and heap snapshot fallback for debug endpoints.

use oc_server::generated::{DebugHeapDumpResponseMemory, JsNumber};

/// `process.memoryUsage()` analog: rss from `getrusage` (macOS reports bytes,
/// Linux KiB); the JS-heap fields have no Rust equivalent and read 0.
pub(super) fn process_memory_usage() -> DebugHeapDumpResponseMemory {
    #[cfg(unix)]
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
