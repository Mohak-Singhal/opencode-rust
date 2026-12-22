#[cfg(unix)]
use tokio_util::sync::CancellationToken;

use super::*;

use serde_json::{Value, json};

mod more;
mod more2;
// ---------------------------------------------------------------------------
// TS-oracle comparison (upstream cli-rs media tests): the same generated cases run
// through `RM-media.ts` under bun; skipped when the upstream checkout is absent
// (set OC_REF_246 to its path). Structural divergences are counted, not hidden:
// the port MediaItem has no path/source fields, so `path`/`key` kinds are skipped
// and Other-kind items map onto Image for the comparable subsets.
// ---------------------------------------------------------------------------
struct OracleRng(u64);

impl OracleRng {
    fn new(seed: u64) -> Self {
        Self(seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1)
    }
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 >> 12;
        self.0 ^= self.0 << 25;
        self.0 ^= self.0 >> 27;
        self.0.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

fn oracle_root() -> Option<std::path::PathBuf> {
    let root = std::env::var_os("OC_REF_246")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::env::home_dir().unwrap_or_default().join("oc-ref-246"));
    let present = root.join("node_modules").is_dir()
        && std::process::Command::new("bun")
            .arg("--version")
            .output()
            .is_ok();
    present.then_some(root)
}

fn typescript(kind: &str, cases: &[serde_json::Value]) -> Option<Vec<serde_json::Value>> {
    use std::io::Write;
    let root = oracle_root()?;
    let script = root.join("packages/cli-rs/parity/oracle/RM-media.ts");
    let mut child = std::process::Command::new("bun")
        .arg("--cwd")
        .arg(root.join("packages/tui"))
        .args(["--preload", "@opentui/solid/preload"])
        .arg(&script)
        .arg(&root)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .ok()?;
    let input = serde_json::json!({ "kind": kind, "cases": cases }).to_string();
    child.stdin.take()?.write_all(input.as_bytes()).ok()?;
    let output = child.wait_with_output().ok()?;
    if !output.status.success() {
        eprintln!(
            "oracle {kind} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        return None;
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    let last = stdout.lines().last()?;
    serde_json::from_str::<Vec<serde_json::Value>>(last).ok()
}

const ORACLE_MIMES: &[&str] = &[
    "image/png",
    "IMAGE/JPEG",
    "video/mp4",
    "Video/QuickTime",
    "video/x-m4v",
    "video/webm",
    "application/octet-stream",
    "",
    "text/plain",
    "application/pdf",
];
const ORACLE_NAMES: &[&str] = &[
    "a.png",
    "clip.MOV",
    "dir/b.m4v",
    "C:\\clips\\c.mp4",
    "dir\\d.mp4",
    ".mp4",
    "x.tar.gz",
    "photo.JPEG",
    "movie.webm",
    "notes",
    "",
];
const ORACLE_URIS: &[&str] = &[
    "file:///tmp/a%20b.mp4",
    "file:///tmp/a b.mp4",
    "file:///c:/clips/x.png",
    "file:///C:/clips/x.png",
    "file://server/share/y.mov",
    "file://localhost/tmp/z.mp4",
    "file:///tmp/bad%ZZ.mp4",
    "file:///tmp/%E2%9C%93.png",
    "data:video/mp4;base64,AAAA",
    "data:image/png;base64,iVBO",
    "media:0000000000000000000000000000000000000000000000000000000000000000",
    "https://example.com/a.mp4",
];

#[derive(Clone, Copy, PartialEq)]
enum OracleKind {
    Image,
    Video,
    Other,
}

impl OracleKind {
    fn label(self) -> &'static str {
        match self {
            Self::Image => "image",
            Self::Video => "video",
            Self::Other => "other",
        }
    }
}

fn oracle_item(
    rng: &mut OracleRng,
    id: usize,
) -> (MediaItem, serde_json::Value, OracleKind, Option<String>) {
    let pick_opt = |rng: &mut OracleRng, pool: &[&str]| {
        (rng.below(4) > 0).then(|| (*rng.pick(pool)).to_owned())
    };
    let kind = *rng.pick(&[OracleKind::Image, OracleKind::Video, OracleKind::Other]);
    let mime = (*rng.pick(ORACLE_MIMES)).to_owned();
    let uri = (*rng.pick(ORACLE_URIS)).to_owned();
    let name = pick_opt(rng, ORACLE_NAMES);
    let path = (rng.below(4) == 0)
        .then(|| (*rng.pick(&["/home/me/v.mp4", "C:\\v\\w.MOV", "/tmp/x.png"])).to_owned());
    let source = (rng.below(3) == 0).then(|| (*rng.pick(ORACLE_URIS)).to_owned());
    let mut value = serde_json::json!({
        "id": format!("i{id}"), "kind": kind.label(), "mime": mime, "uri": uri,
        "name": name, "path": path, "source": source,
    });
    if let Some(obj) = value.as_object_mut() {
        obj.retain(|_, v| !v.is_null());
    }
    let item = MediaItem {
        id: format!("i{id}"),
        kind: match kind {
            OracleKind::Image => MediaKind::Image,
            OracleKind::Video => MediaKind::Video,
            OracleKind::Other => MediaKind::Other,
        },
        mime: mime.clone(),
        uri: uri.clone(),
        name: name.clone(),
        path: path.clone(),
        source: source.clone(),
        directory: None,
    };
    (item, value, kind, path)
}

const ORACLE_TOKENS: &[&str] = &[
    "see",
    "out.mp4",
    "./clips/a.MOV",
    "/abs/b.m4v",
    "~/c.mp4",
    "C:\\v\\d.mp4",
    "file:///tmp/e%20f.mp4",
    "file://host/g.mp4",
    "file:///README.md#.mp4",
    "FILE:///C:/x/y.mp4",
    "https://x.com/h.mp4",
    "*.mp4",
    "a?.mp4",
    "demo(1).mp4",
    "(i.mp4)",
    "**j.mp4**",
    "k.mp4.",
    "--output=l.mp4",
    "\\\\server\\share\\m.mp4",
    "media:n.mp4",
    "n.webm",
    "it's",
    "o.mp4,",
    "’p.mp4",
    "é.mp4",
    "q.mov。",
    "r.mp4…",
    "bad%ZZ.mp4",
    "s t.mp4",
    "-i",
    "x\\y.mp4",
    "//proto/rel.mp4",
    "a=b=c.mp4",
];

fn oracle_reply_line(rng: &mut OracleRng) -> String {
    let words: Vec<String> = (0..1 + rng.below(7))
        .map(|_| {
            let token = *rng.pick(ORACLE_TOKENS);
            match rng.below(9) {
                0 => format!("`{token} {}`", rng.pick(ORACLE_TOKENS)),
                1 => format!("\"{token}\""),
                2 => format!("'{token}'"),
                3 => format!("[label]({token})"),
                4 => format!("[label](<{token} {}>)", rng.pick(ORACLE_TOKENS)),
                5 => format!("[l]({token} \"title\")"),
                6 => format!("x\"{token}"),
                _ => token.to_owned(),
            }
        })
        .collect();
    words.join(*rng.pick(&[" ", "  ", "\t", ", "]))
}
