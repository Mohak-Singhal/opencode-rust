//! `MediaLimit` (v2.4.6 `packages/core/src/session/media-limit.ts`, #68824) and the media bounding of
//! `SessionModelRequest` (`model-request.ts` `measureMedia` / `boundMedia`).
//!
//! A provider that rejects a request for carrying too many images, PDFs, audio or video items (`media-limit`), or
//! for its body size (`payload-too-large`), teaches a cap. The next request keeps only the newest media within the
//! learned cap and replaces older items with a note, so the session recovers instead of failing on every turn.
//! Explicit per-request count caps are shared per route (provider/model/baseURL); fallback halving, per-turn or
//! per-message caps and byte caps stay scoped to (session, route).

use std::collections::HashMap;
use std::sync::Mutex;

use oc_ai::types::{ContentPart, Message, ToolContent, ToolResultValue};
use once_cell::sync::Lazy;
use regex::Regex;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MediaKind {
    Image,
    Pdf,
    Video,
    Audio,
}

/// `KINDS`, in upstream order.
pub const KINDS: [MediaKind; 4] = [
    MediaKind::Image,
    MediaKind::Pdf,
    MediaKind::Video,
    MediaKind::Audio,
];

impl MediaKind {
    fn index(self) -> usize {
        match self {
            MediaKind::Image => 0,
            MediaKind::Pdf => 1,
            MediaKind::Video => 2,
            MediaKind::Audio => 3,
        }
    }
}

/// Sendable media parts per kind, indexed like [`KINDS`].
pub type MediaCounts = [u64; 4];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Window {
    pub trigger: u64,
    pub target: u64,
}

/// Per-kind count caps, indexed like [`KINDS`].
pub type CountCaps = [Option<Window>; 4];

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Bounds {
    pub counts: Option<CountCaps>,
    pub total_bytes: Option<Window>,
}

/// `Mime.essence` + `mimeToModality`: the media kind of a MIME type, ignoring parameters and case.
pub fn media_kind(mime: &str) -> Option<MediaKind> {
    let essence = mime.split(';').next().unwrap_or("").trim().to_lowercase();
    if essence.starts_with("image/") {
        Some(MediaKind::Image)
    } else if essence.starts_with("audio/") {
        Some(MediaKind::Audio)
    } else if essence.starts_with("video/") {
        Some(MediaKind::Video)
    } else if essence == "application/pdf" {
        Some(MediaKind::Pdf)
    } else {
        None
    }
}

static KIND_PATTERNS: Lazy<Vec<(MediaKind, Regex)>> = Lazy::new(|| {
    [
        (
            MediaKind::Pdf,
            r"(?i)\bpdfs?\b|\bdocuments?\b|\btoo_many_pdfs\b",
        ),
        (MediaKind::Video, r"(?i)\bvideos?\b|\btoo_many_videos\b"),
        (MediaKind::Audio, r"(?i)\baudios?\b|\btoo_many_audios\b"),
        (MediaKind::Image, r"(?i)\bimages?\b|\btoo_many_images\b"),
    ]
    .into_iter()
    .map(|(k, p)| (k, Regex::new(p).expect("valid kind pattern")))
    .collect()
});

static MAX_COUNT_PATTERNS: Lazy<Vec<Regex>> = Lazy::new(|| {
    [
        r"(?i)\bmax(?:imum)?(?:\s+allowed)?(?:\s+(?:number\s+of\s+)?(?:images?|pdfs?|documents?|videos?|audios?))?(?:\s+for\s+model\s+\S+)?(?:\s+(?:of|is))?(?:\s*:\s*|\s*\(\s*|\s+)(\d+)\b",
        r"(?i)\bat most (\d+) (?:new )?(?:image|pdf|document|video|audio)(?:s|\(s\))?\b",
        r"(?i)\b(?:\d+|images?|pdfs?|documents?|pages?|videos?|audios?)\s*>\s*(\d+)\b",
        r"(?i)\blimit\s*(?:of\s+|\(\s*)(\d+)\b",
        r"(?i)\bmay include (one|\d+) (?:images?|pdfs?|documents?|videos?|audios?)\b",
    ]
    .into_iter()
    .map(|p| Regex::new(p).expect("valid max-count pattern"))
    .collect()
});

static SCOPED_CAP_PATTERN: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)\bper (?:turn|message)\b").expect("valid scoped pattern"));

/// `parseMediaCountLimit`: which kinds and optional numeric cap a provider media-limit error reported.
pub fn parse_media_count_limit(message: &str) -> (Vec<MediaKind>, Option<u64>) {
    let matched: Vec<MediaKind> = KIND_PATTERNS
        .iter()
        .filter(|(_, p)| p.is_match(message))
        .map(|(k, _)| *k)
        .collect();
    let kinds = if matched.is_empty() {
        KINDS.to_vec()
    } else {
        matched
    };
    let raw = MAX_COUNT_PATTERNS
        .iter()
        .find_map(|p| p.captures(message).map(|c| c[1].to_string()));
    let max = raw.and_then(|raw| {
        if raw.eq_ignore_ascii_case("one") {
            Some(1)
        } else {
            raw.parse::<u64>().ok()
        }
    });
    (kinds, max)
}

/// `toWindow`: ~25% headroom below a learned count cap keeps the provider's prompt cache warm on following turns.
fn to_window(trigger: u64) -> Window {
    Window {
        trigger,
        target: if trigger <= 1 {
            trigger
        } else {
            ((trigger as f64 * 0.75).floor() as u64).max(1)
        },
    }
}

fn merge_counts(route: Option<&CountCaps>, session: Option<&CountCaps>) -> Option<CountCaps> {
    match (route, session) {
        (None, s) => s.copied(),
        (r, None) => r.copied(),
        (Some(r), Some(s)) => {
            let mut merged = *r;
            for kind in KINDS {
                let i = kind.index();
                if let Some(sc) = s[i]
                    && merged[i].is_none_or(|m| sc.trigger < m.trigger)
                {
                    merged[i] = Some(sc);
                }
            }
            Some(merged)
        }
    }
}

enum Cap {
    Reuse,
    New { explicit: bool, cap: u64 },
}

/// `nextCap`. `prev` is `u64::MAX` for no cap yet (upstream `Infinity`).
fn next_cap(count: u64, max: Option<u64>, prev: u64) -> Option<Cap> {
    // Another concurrent session may have already lowered the route cap below what this request sent.
    if prev < count && max.is_none_or(|m| m >= prev) {
        return Some(Cap::Reuse);
    }
    if let Some(m) = max
        && m < count
        && m < prev
    {
        return Some(Cap::New {
            explicit: true,
            cap: m,
        });
    }
    let halved = if count <= 1 {
        (max == Some(0) && prev > 0).then_some(0)
    } else {
        Some((count.min(prev) / 2).max(1))
    };
    match halved {
        Some(h) if h < prev => Some(Cap::New {
            explicit: false,
            cap: h,
        }),
        _ => None,
    }
}

/// The learned media caps (`MediaLimit.Service`, a process-wide node upstream).
#[derive(Default)]
pub struct MediaLimit {
    route_counts: Mutex<HashMap<String, CountCaps>>,
    sessions: Mutex<HashMap<String, HashMap<String, Bounds>>>,
}

/// The process-wide instance, like upstream's global node.
pub static MEDIA_LIMITS: Lazy<MediaLimit> = Lazy::new(MediaLimit::default);

/// `routeKey`: `${providerID}/${modelID}/${baseURL}` of the pre-hook route.
pub fn route_key(provider_id: &str, model_id: &str, base_url: &str) -> String {
    format!("{provider_id}/{model_id}/{base_url}")
}

impl MediaLimit {
    /// `bounds`: the learned per-route and per-session media caps, or `None` when none apply.
    pub fn bounds(&self, session_id: &str, route: &str) -> Option<Bounds> {
        let session = self
            .sessions
            .lock()
            .unwrap()
            .get(session_id)
            .and_then(|by_route| by_route.get(route))
            .cloned();
        let routes = self.route_counts.lock().unwrap();
        let counts = merge_counts(
            routes.get(route),
            session.as_ref().and_then(|s| s.counts.as_ref()),
        );
        let total_bytes = session.and_then(|s| s.total_bytes);
        if counts.is_none() && total_bytes.is_none() {
            return None;
        }
        Some(Bounds {
            counts,
            total_bytes,
        })
    }

    /// `recordCountFailure`: records a provider media-count rejection; returns whether the retry will send fewer
    /// items.
    pub fn record_count_failure(
        &self,
        session_id: &str,
        route: &str,
        message: &str,
        sent: MediaCounts,
    ) -> bool {
        let (kinds, max) = parse_media_count_limit(message);
        let mut routes = self.route_counts.lock().unwrap();
        let mut sessions = self.sessions.lock().unwrap();
        let current_route = routes.get(route).copied();
        let current_session = sessions
            .get(session_id)
            .and_then(|by_route| by_route.get(route))
            .and_then(|b| b.counts);
        let share_across_route = max.is_some() && !SCOPED_CAP_PATTERN.is_match(message);
        let mut next_route = current_route;
        let mut next_session = current_session;
        let mut will_shrink = false;
        for kind in kinds {
            let i = kind.index();
            if sent[i] == 0 {
                continue;
            }
            let prev = current_route
                .and_then(|c| c[i])
                .map_or(u64::MAX, |w| w.trigger)
                .min(
                    current_session
                        .and_then(|c| c[i])
                        .map_or(u64::MAX, |w| w.trigger),
                );
            let Some(update) = next_cap(sent[i], max, prev) else {
                continue;
            };
            will_shrink = true;
            let Cap::New { explicit, cap } = update else {
                continue;
            };
            if explicit && share_across_route {
                next_route.get_or_insert([None; 4])[i] = Some(to_window(cap));
            } else {
                next_session.get_or_insert([None; 4])[i] = Some(to_window(cap));
            }
        }
        if !will_shrink {
            return false;
        }
        if next_route != current_route
            && let Some(next) = next_route
        {
            routes.insert(route.to_string(), next);
        }
        if next_session != current_session
            && let Some(next) = next_session
        {
            sessions
                .entry(session_id.to_string())
                .or_default()
                .entry(route.to_string())
                .or_default()
                .counts = Some(next);
        }
        true
    }

    /// `recordPayloadFailure`: tightens the session's inline media byte budget for this route.
    pub fn record_payload_failure(&self, session_id: &str, route: &str, sent_bytes: u64) -> bool {
        if sent_bytes == 0 {
            return false;
        }
        let mut sessions = self.sessions.lock().unwrap();
        let prev = sessions
            .get(session_id)
            .and_then(|by_route| by_route.get(route))
            .and_then(|b| b.total_bytes)
            .map(|w| w.trigger);
        let trigger = match prev {
            None => sent_bytes as i64 - 1,
            Some(prev) => (prev as i64 - 1).min(sent_bytes as i64 - 1),
        };
        if trigger < 0 {
            return false;
        }
        let trigger = trigger as u64;
        sessions
            .entry(session_id.to_string())
            .or_default()
            .entry(route.to_string())
            .or_default()
            .total_bytes = Some(Window {
            trigger,
            target: trigger / 2,
        });
        true
    }

    /// `clearSession`: drops a session's learned caps after compaction shrinks its history.
    pub fn clear_session(&self, session_id: &str) {
        self.sessions.lock().unwrap().remove(session_id);
    }
}

// ---- model-request media bounding ----

const IMAGE_BYTES_TRIGGER: u64 = 25 * 1024 * 1024;
const IMAGE_BYTES_TARGET: u64 = 15 * 1024 * 1024;
/// Audio and video keep a few of the newest within a budget of their own; with the image budget a request stays
/// under Gemini's 100 MB inline limit.
const AUDIO_VIDEO_TRIGGER: Budget = Budget {
    bytes: 60 * 1024 * 1024,
    count: Some(4),
};
const AUDIO_VIDEO_TARGET: Budget = Budget {
    bytes: 30 * 1024 * 1024,
    count: Some(2),
};

#[derive(Clone, Copy)]
struct Budget {
    bytes: u64,
    count: Option<u64>,
}

/// `removedNote`.
fn removed_note(mime: &str, name: Option<&str>) -> String {
    let kind = media_kind(mime);
    if kind == Some(MediaKind::Image) {
        return crate::prompt::REMOVED_IMAGE.to_string();
    }
    let label = match kind {
        Some(MediaKind::Pdf) => "PDF",
        Some(MediaKind::Audio) => "audio",
        Some(MediaKind::Video) => "video",
        _ => "attachment",
    };
    format!(
        "[This {label} was removed to reduce the request size and is no longer available. Do not make claims about its contents from memory. If needed, read {} again or ask the user to attach it again.]",
        name.unwrap_or("the file")
    )
}

/// `forEachMedia`: media parts by their inline size, tool-result files by their `data:` URI length (0 otherwise).
fn for_each_media(messages: &[Message], mut visit: impl FnMut(&str, u64)) {
    for part in messages.iter().flat_map(|m| m.content.iter()) {
        match part {
            ContentPart::Media(m) => visit(
                &m.media.media_type(),
                crate::prompt::encoded_len(&m.media) as u64,
            ),
            ContentPart::ToolResult(r) => {
                if let ToolResultValue::Content(items) = &r.result {
                    for item in items {
                        if let ToolContent::File { uri, mime, .. } = item {
                            let size = if uri.starts_with("data:") {
                                uri.len() as u64
                            } else {
                                0
                            };
                            visit(mime, size);
                        }
                    }
                }
            }
            _ => {}
        }
    }
}

/// `measureMedia`: sendable media parts per kind and their summed inline size.
pub fn measure_media(messages: &[Message]) -> (MediaCounts, u64) {
    let mut counts = [0u64; 4];
    let mut bytes = 0u64;
    for_each_media(messages, |mime, size| {
        if let Some(kind) = media_kind(mime) {
            counts[kind.index()] += 1;
            bytes += size;
        }
    });
    (counts, bytes)
}

/// `bound`: replays the matching media in order, dropping the oldest down to `target` whenever the kept payload
/// passes `trigger`, so the replaced prefix (and the provider's prompt cache) only moves every (trigger - target).
fn bound(
    messages: &mut [Message],
    matches: impl Fn(&str) -> bool,
    trigger: Budget,
    target: Budget,
) {
    let mut sizes: Vec<u64> = Vec::new();
    for_each_media(messages, |mime, size| {
        if matches(mime) {
            sizes.push(size)
        }
    });
    if sizes.is_empty() {
        return;
    }
    let (mut cut, mut kept) = (0usize, 0u64);
    for index in 0..sizes.len() {
        kept += sizes[index];
        let held = (index + 1 - cut) as u64;
        if kept <= trigger.bytes && trigger.count.is_none_or(|c| held <= c) {
            continue;
        }
        while kept > target.bytes || target.count.is_some_and(|c| (index + 1 - cut) as u64 > c) {
            kept -= sizes[cut];
            cut += 1;
        }
    }
    if cut == 0 {
        return;
    }
    let mut index = 0usize;
    crate::prompt::replace_media(messages, |m| {
        if !matches(&m.mime) {
            return None;
        }
        let removed = index < cut;
        index += 1;
        removed.then(|| removed_note(&m.mime, m.name))
    });
}

/// `boundMedia`: keeps the newest media within the default and learned budgets, replacing older items with a note
/// to read them again.
pub fn bound_media(messages: &mut [Message], overrides: Option<&Bounds>) {
    bound(
        messages,
        |mime| media_kind(mime) == Some(MediaKind::Image),
        Budget {
            bytes: IMAGE_BYTES_TRIGGER,
            count: None,
        },
        Budget {
            bytes: IMAGE_BYTES_TARGET,
            count: None,
        },
    );
    bound(
        messages,
        |mime| matches!(media_kind(mime), Some(MediaKind::Audio | MediaKind::Video)),
        AUDIO_VIDEO_TRIGGER,
        AUDIO_VIDEO_TARGET,
    );
    let Some(overrides) = overrides else { return };
    if let Some(counts) = &overrides.counts {
        for kind in KINDS {
            let Some(cap) = counts[kind.index()] else {
                continue;
            };
            bound(
                messages,
                |mime| media_kind(mime) == Some(kind),
                Budget {
                    bytes: u64::MAX,
                    count: Some(cap.trigger),
                },
                Budget {
                    bytes: u64::MAX,
                    count: Some(cap.target),
                },
            );
        }
    }
    if let Some(total) = overrides.total_bytes {
        bound(
            messages,
            |mime| media_kind(mime).is_some(),
            Budget {
                bytes: total.trigger,
                count: None,
            },
            Budget {
                bytes: total.target,
                count: None,
            },
        );
    }
}
