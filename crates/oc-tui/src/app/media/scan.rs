//! The media of a whole session (`<leader>i`, tile clicks) beyond the loaded
//! window: older pages read newest-first in the background, kept for the
//! last few sessions (upstream `media/scan.rs`, port-shaped).
//!
//! Bounded port: no lazy-URI compaction and no async reply-existence checks
//! (page groups use the reply cache as-is), no task abort handles
//! (completions are generation-guarded), pending inbox prompts are not
//! merged into the gallery yet.

use std::collections::HashSet;

use crate::api::types::Message;
use crate::app::App;
use crate::ui::dialog::{Body, Dialog, Size};

use super::{MediaItem, MediaViewer, collect_media_inner, media_source_key, viewer_media};

/// The sessions whose scans are kept, least recently asked for first.
const SESSIONS: usize = 8;
const PAGE_SIZE: u32 = 100;

/// The media of a message, by its id: `None` for a loaded message, whose
/// media the store has.
type Group = (String, Option<Vec<MediaItem>>);

/// [`Revert`] over every message, fed newest first: the staged revert's
/// message and the messages after it hide by position; a session without
/// that message hides none.
#[derive(Clone, Default)]
pub(super) struct Revert {
    boundary: Option<String>,
    held: Vec<Group>,
}

impl Revert {
    fn feed(&mut self, group: Group, kept: &mut Vec<Group>) {
        if self.boundary.as_ref() == Some(&group.0) {
            self.boundary = None;
            self.held.clear();
        } else if group.1.as_ref().is_none_or(|items| !items.is_empty()) {
            if self.boundary.is_some() {
                self.held.push(group)
            } else {
                kept.push(group)
            }
        }
    }

    fn end(&mut self, kept: &mut Vec<Group>) {
        if self.boundary.take().is_some() {
            kept.append(&mut self.held);
        }
    }
}

/// The gallery of a scan's `groups` around the `live` media of the loaded
/// messages, fed newest first (upstream `arrange`; pending prompts are
/// appended by the caller in upstream and are empty here for now).
fn arrange(
    groups: &[Group],
    head: Option<&str>,
    boundary: Option<&str>,
    pending: &[(String, Vec<MediaItem>)],
    live: &[(String, Vec<MediaItem>)],
) -> Vec<MediaItem> {
    let loaded: HashSet<&str> = live.iter().map(|(id, _)| id.as_str()).collect();
    let window = groups
        .iter()
        .position(|(id, _)| loaded.contains(id.as_str()));
    let split = match window {
        Some(at) => at,
        None if head.is_some_and(|head| loaded.contains(head)) => 0,
        None => groups.len(),
    };
    let shown: Vec<&Vec<MediaItem>> = match boundary {
        Some(boundary) if loaded.contains(boundary) => live
            .iter()
            .skip_while(|(id, _)| id != boundary)
            .skip(1)
            .map(|(_, items)| items)
            .collect(),
        Some(_) if window.is_none() => Vec::new(),
        _ => live.iter().map(|(_, items)| items).collect(),
    };
    let unloaded = |(id, _): &&Group| !loaded.contains(id.as_str());
    let newer = groups[..split]
        .iter()
        .filter(unloaded)
        .filter_map(|(_, items)| items.as_ref());
    let older = groups[split..]
        .iter()
        .filter(unloaded)
        .filter_map(|(_, items)| items.as_ref());
    let newest_first: Vec<&Vec<MediaItem>> = pending
        .iter()
        .map(|(_, items)| items)
        .chain(newer)
        .chain(shown)
        .chain(older)
        .collect();
    newest_first.into_iter().rev().flatten().cloned().collect()
}

type Fingerprint = (Option<String>, Option<String>, Option<String>, usize);

pub struct Scan {
    session: String,
    boundary: Option<String>,
    /// What the loaded window was when the scan started (upstream
    /// `incarnation` + boundary substitute).
    fingerprint: Fingerprint,
    groups: Vec<Group>,
    head: Option<String>,
    revert: Revert,
    /// The page to read next: `Some(cursor)` to read, `None` = exhausted
    /// (outer), the inner cursor to pass (`None` = newest page).
    next: Option<Option<String>>,
    busy: bool,
    /// Bumped on pause/restart; completions with an older generation drop.
    generation: u64,
    open: Option<Option<MediaItem>>,
}

fn fingerprint(app: &App, sid: &str) -> Fingerprint {
    let boundary = app
        .store
        .session(sid)
        .and_then(|s| s.revert.as_ref().map(|r| r.message_id.clone()));
    let messages = app.store.messages(sid);
    (
        boundary,
        messages.first().map(|m| m.id.clone()),
        messages.last().map(|m| m.id.clone()),
        messages.len(),
    )
}

impl Scan {
    fn new(app: &App, sid: &str) -> Self {
        let boundary = app
            .store
            .session(sid)
            .and_then(|s| s.revert.as_ref().map(|r| r.message_id.clone()));
        let mut scan = Scan {
            session: sid.to_string(),
            boundary: boundary.clone(),
            fingerprint: fingerprint(app, sid),
            groups: Vec::new(),
            head: None,
            revert: Revert {
                boundary,
                held: Vec::new(),
            },
            next: None,
            busy: false,
            generation: 0,
            open: None,
        };
        let pending: HashSet<&str> = app
            .store
            .pending
            .get(sid)
            .map(|p| p.iter().map(|i| i.id.as_str()).collect())
            .unwrap_or_default();
        for message in app.store.messages(sid).iter().rev() {
            if pending.contains(message.id.as_str()) {
                continue;
            }
            scan.head.get_or_insert_with(|| message.id.clone());
            scan.revert
                .feed((message.id.clone(), None), &mut scan.groups);
        }
        // The next unread page: the store's older-page cursor when it has one.
        scan.next = match app.store.message_cursor.get(sid) {
            Some(Some(cursor)) => Some(Some(cursor.clone())),
            Some(None) => None,
            None => Some(None),
        };
        if scan.next.is_none() {
            scan.revert.end(&mut scan.groups);
        }
        scan
    }

    fn current(&self, app: &App) -> bool {
        if self.fingerprint != fingerprint(app, &self.session) {
            return false;
        }
        let loaded: HashSet<&str> = app
            .store
            .messages(&self.session)
            .iter()
            .map(|m| m.id.as_str())
            .collect();
        self.groups
            .iter()
            .chain(self.revert.held.iter())
            .all(|(id, items)| items.is_some() || loaded.contains(id.as_str()))
    }

    fn reading(&self) -> bool {
        self.busy && self.next.is_some()
    }

    /// The gallery: live collect over the visible loaded window, arranged
    /// with the scanned older/newer groups around it.
    fn items(&self, app: &App) -> Vec<MediaItem> {
        let live = loaded_groups(app, &self.session);
        // Prompts waiting in the inbox show last, unless a revert is staged
        // (upstream `pending_rows`): unseen ones only.
        let pending: Vec<(String, Vec<MediaItem>)> = if self.boundary.is_some() {
            Vec::new()
        } else {
            let directory = app
                .session()
                .filter(|s| s.id == self.session)
                .map(|s| s.location.directory.clone());
            let home = app.reply_home();
            let known: HashSet<&str> = live
                .iter()
                .map(|(id, _)| id.as_str())
                .chain(self.groups.iter().map(|(id, _)| id.as_str()))
                .collect();
            app.store
                .pending
                .get(&self.session)
                .map(|items| {
                    items
                        .iter()
                        .filter(|item| item.kind == "user" && !known.contains(item.id.as_str()))
                        .rev()
                        .filter_map(|item| {
                            let synthetic = serde_json::json!({
                                "id": item.id,
                                "type": "user",
                                "files": item.payload.get("files").cloned().unwrap_or(serde_json::json!([])),
                            });
                            let message = Message::from_value(synthetic)?;
                            let media = collect_media_inner(
                                std::slice::from_ref(&message),
                                directory.as_deref(),
                                home.as_deref(),
                                app.opts.local_server,
                                Some(&|file| app.reply_found(file)),
                            );
                            (!media.is_empty()).then_some((item.id.clone(), media))
                        })
                        .collect()
                })
                .unwrap_or_default()
        };
        arrange(
            &self.groups,
            self.head.as_deref(),
            self.boundary.as_deref(),
            &pending,
            &live,
        )
    }
}

/// The media of each visible loaded message of `session`, newest first.
fn loaded_groups(app: &App, sid: &str) -> Vec<(String, Vec<MediaItem>)> {
    let directory = app
        .session()
        .filter(|s| s.id == sid)
        .map(|s| s.location.directory.clone());
    let home = app.reply_home();
    app.gallery_messages(sid)
        .iter()
        .rev()
        .map(|message| {
            let items = collect_media_inner(
                std::slice::from_ref(message),
                directory.as_deref(),
                home.as_deref(),
                app.opts.local_server,
                Some(&|file| app.reply_found(file)),
            );
            (message.id.clone(), items)
        })
        .collect()
}

impl App {
    /// The current scan of `session` for `sid` with its gallery, when one is
    /// still current (upstream `gallery`).
    fn scan_gallery(&self, sid: &str) -> Option<Vec<MediaItem>> {
        self.media_scans
            .iter()
            .find(|scan| scan.session == sid && scan.current(self))
            .map(|scan| scan.items(self))
    }

    /// Every image and video of `session`: its loaded window now, and the
    /// pages a current scan read around them once they arrive.
    pub(super) fn session_gallery(&self, sid: &str) -> Vec<MediaItem> {
        if let Some(items) = self.scan_gallery(sid) {
            return items;
        }
        let directory = self
            .session()
            .filter(|s| s.id == sid)
            .map(|s| s.location.directory.clone());
        let home = self.reply_home();
        collect_media_inner(
            &self.gallery_messages(sid),
            directory.as_deref(),
            home.as_deref(),
            self.opts.local_server,
            Some(&|file| self.reply_found(file)),
        )
    }

    /// Opens the viewer over the gallery of `session` at `item`, reading the
    /// pages it lacks behind it (upstream `open_gallery`).
    pub(crate) fn open_gallery(&mut self, sid: &str, item: Option<MediaItem>) {
        // A tile of a hidden message (queued/reverted) shows its own item at
        // once: no page holds it.
        if let Some(item) = &item {
            let message_id = item.id.split(':').next().unwrap_or_default();
            let visible = self.gallery_messages(sid);
            if !visible.iter().any(|m| m.id == message_id) {
                self.open_media_viewer(vec![item.clone()], 0, Some(sid.to_string()), false);
                return;
            }
        }
        let gallery = self.session_gallery(sid);
        let holds = item.as_ref().is_none_or(|item| {
            gallery
                .iter()
                .any(|known| media_source_key(known) == media_source_key(item))
        });
        if gallery.is_empty() || !holds {
            self.start_scan(sid, Some(item));
            return;
        }
        self.start_scan(sid, None);
        let (items, index) = viewer_media(&gallery, item.as_ref());
        self.open_media_viewer(items, index, Some(sid.to_string()), self.scan_reading(sid));
    }

    fn open_media_viewer(
        &mut self,
        items: Vec<MediaItem>,
        index: usize,
        scan_session: Option<String>,
        scanning: bool,
    ) {
        let mut viewer = MediaViewer::new(items, index);
        viewer.scan_session = scan_session;
        viewer.scanning = scanning;
        let mut dialog = Dialog::new("session-media", Body::Media(Box::new(viewer)));
        dialog.size = Size::Large;
        self.open_dialog(dialog);
    }

    fn scan_reading(&self, sid: &str) -> bool {
        self.media_scans
            .iter()
            .any(|scan| scan.session == sid && scan.reading() && scan.current(self))
    }

    /// Starts (or keeps) the scan of `session`, optionally waiting to open
    /// the viewer at `open` once the gallery holds it (upstream `start`).
    fn start_scan(&mut self, sid: &str, open: Option<Option<MediaItem>>) {
        let mut scan = match self
            .media_scans
            .iter()
            .position(|scan| scan.session == sid && scan.current(self))
        {
            Some(index) => self
                .media_scans
                .remove(index)
                .unwrap_or_else(|| Scan::new(self, sid)),
            None => {
                self.media_scans.retain(|scan| scan.session != sid);
                Scan::new(self, sid)
            }
        };
        scan.open = open;
        let idle = !scan.busy;
        self.media_scans.push_back(scan);
        while self.media_scans.len() > SESSIONS {
            self.media_scans.pop_front();
        }
        if idle {
            self.scan_step(sid);
        }
        self.scan_show(sid);
    }

    /// Stops waiting to open and invalidates in-flight page completions.
    pub(crate) fn pause_media_scans(&mut self) {
        for scan in self.media_scans.iter_mut() {
            scan.open = None;
            scan.generation += 1;
            scan.busy = false;
        }
    }

    /// Reads the next page of the scan of `session`, if any is left.
    fn scan_step(&mut self, sid: &str) {
        let Some(scan) = self.media_scans.iter().find(|scan| scan.session == sid) else {
            return;
        };
        let Some(cursor) = scan.next.clone() else {
            return;
        };
        if !scan.current(self) {
            // The store moved past it: start over with a fresh scan.
            let open = scan.open.clone();
            self.media_scans.retain(|s| s.session != sid);
            let generation = self
                .media_scans
                .iter()
                .find(|s| s.session == sid)
                .map(|s| s.generation)
                .unwrap_or(0);
            let _ = generation;
            self.start_scan(sid, open);
            return;
        }
        let generation = scan.generation;
        let client = self.client.clone();
        let sid_owned = sid.to_string();
        if let Some(scan) = self.media_scans.iter_mut().find(|s| s.session == sid) {
            scan.busy = true;
        }
        let callback_sid = sid_owned.clone();
        self.spawn(
            async move {
                client
                    .messages_refs(&sid_owned, PAGE_SIZE, cursor.as_deref())
                    .await
                    .map(|page| (sid_owned, page))
            },
            move |app, result| app.scan_merged(&callback_sid, generation, result),
        );
    }

    fn scan_merged(
        &mut self,
        sid: &str,
        generation: u64,
        result: Result<(String, crate::api::types::Page<serde_json::Value>), anyhow::Error>,
    ) {
        {
            let Some(scan) = self.media_scans.iter_mut().find(|s| s.session == sid) else {
                return;
            };
            if scan.generation != generation {
                return;
            }
            scan.busy = false;
        }
        let (page_messages, next_cursor) = match result {
            Ok((_, page)) => {
                let messages: Vec<Message> = page
                    .data
                    .into_iter()
                    .filter_map(Message::from_value)
                    .collect();
                (messages, page.cursor.next)
            }
            Err(error) => {
                let was_open = self
                    .media_scans
                    .iter_mut()
                    .find(|s| s.session == sid)
                    .is_some_and(|scan| scan.open.take().is_some());
                if was_open {
                    self.toast(super::super::Toast::new("error", error.to_string()));
                }
                self.scan_show(sid);
                return;
            }
        };
        let directory = self
            .session()
            .filter(|s| s.id == sid)
            .map(|s| s.location.directory.clone());
        let home = self.reply_home();
        let mut revert = match self.media_scans.iter().find(|s| s.session == sid) {
            Some(scan) => scan.revert.clone(),
            None => return,
        };
        let mut groups: Vec<Group> = Vec::new();
        for message in &page_messages {
            let items = collect_media_inner(
                std::slice::from_ref(message),
                directory.as_deref(),
                home.as_deref(),
                self.opts.local_server,
                Some(&|file| self.reply_found(file)),
            );
            revert.feed((message.id.clone(), Some(items)), &mut groups);
        }
        {
            let Some(scan) = self.media_scans.iter_mut().find(|s| s.session == sid) else {
                return;
            };
            if scan.head.is_none() {
                scan.head = page_messages.first().map(|m| m.id.clone());
            }
            scan.groups.extend(groups);
            scan.revert = revert;
            scan.next = next_cursor.map(Some);
            if scan.next.is_none() {
                let mut held_groups = std::mem::take(&mut scan.groups);
                scan.revert.end(&mut held_groups);
                scan.groups = held_groups;
            }
        }
        self.scan_step(sid);
        self.scan_show(sid);
    }

    /// Shows what is known of the gallery: in the following viewer, or by
    /// opening the viewer a tile/`leader-i` is waiting for (upstream `show`).
    fn scan_show(&mut self, sid: &str) {
        if self.drawer_is_media_for(sid) {
            let items = self.session_gallery(sid);
            let (items, _) = viewer_media(&items, None);
            let scanning = self.scan_reading(sid);
            if let Some(viewer) = self.media_viewer_mut() {
                viewer.update_items(items, scanning);
            }
            return;
        }
        let target = match self.media_scans.iter().find(|s| s.session == sid) {
            Some(scan) if scan.open.is_some() => scan.open.clone().flatten(),
            _ => return,
        };
        if !self.dialogs.is_empty() {
            if let Some(scan) = self.media_scans.iter_mut().find(|s| s.session == sid) {
                scan.open = None;
            }
            return;
        }
        if self.session_id() != Some(sid) {
            return;
        }
        let gallery = self.session_gallery(sid);
        let found = gallery.iter().any(|known| {
            target
                .as_ref()
                .is_none_or(|item| media_source_key(known) == media_source_key(item))
        });
        if (gallery.is_empty() || !found) && self.scan_reading(sid) {
            return;
        }
        for scan in self.media_scans.iter_mut().filter(|s| s.session == sid) {
            scan.open = None;
        }
        if gallery.is_empty() {
            self.toast(super::super::Toast::new("info", "No media in this session"));
            return;
        }
        let (items, index) = viewer_media(&gallery, target.as_ref().filter(|_| found));
        self.open_media_viewer(items, index, Some(sid.to_string()), self.scan_reading(sid));
    }

    fn drawer_is_media_for(&mut self, sid: &str) -> bool {
        matches!(
            self.dialogs.last().map(|d| &d.body),
            Some(Body::Media(v)) if v.scan_session.as_deref() == Some(sid)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::super::{MediaItem, MediaKind};
    use super::*;

    fn image(id: &str) -> MediaItem {
        MediaItem {
            id: id.into(),
            kind: MediaKind::Image,
            mime: "image/png".into(),
            uri: id.into(),
            name: None,
            directory: None,
        }
    }

    #[test]
    fn window_keeps_its_place_among_the_groups() {
        let live = |id: &str| (id.to_owned(), vec![image(id)]);
        let groups = [("msg_1".to_owned(), Some(vec![image("msg_1")]))];
        let items = arrange(
            &groups,
            Some("msg_3"),
            None,
            &[],
            &[live("msg_4"), live("msg_3")],
        );
        assert_eq!(
            items.into_iter().map(|item| item.id).collect::<Vec<_>>(),
            ["msg_1", "msg_3", "msg_4"]
        );
    }

    #[test]
    fn revert_hides_by_position() {
        for (boundary, end, shown) in [
            ("msg_1", false, &["msg_5"][..]),
            ("gone", false, &[]),
            ("gone", true, &["msg_9", "msg_1", "msg_5"]),
        ] {
            let (mut revert, mut kept) = (
                Revert {
                    boundary: Some(boundary.into()),
                    held: Vec::new(),
                },
                Vec::new(),
            );
            ["msg_9", "msg_1", "msg_5"]
                .iter()
                .for_each(|id| revert.feed(((*id).into(), None), &mut kept));
            if end {
                revert.end(&mut kept);
            }
            assert_eq!(
                kept.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(),
                shown
            );
        }
    }
}
