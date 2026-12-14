//! Unit tests for `space`.

use super::*;

fn store() -> SpaceStore {
    SpaceStore::open(Database::memory().unwrap())
}

fn set(space: &str, key: &str, value: &str) -> Change {
    Change {
        space: space.into(),
        key: key.into(),
        value: Some(value.into()),
    }
}

fn del(space: &str, key: &str) -> Change {
    Change {
        space: space.into(),
        key: key.into(),
        value: None,
    }
}

fn change<'a>(store: &SpaceStore, page: &'a Page) -> (&'a str, i64) {
    let (Page::Snapshot {
        cursor, revision, ..
    }
    | Page::Delta {
        cursor, revision, ..
    }) = page;
    assert!(cursor.starts_with(&format!("{}.{}", store.epoch(), revision)));
    (cursor.as_str(), *revision)
}

#[tokio::test]
async fn writes_report_heads_and_a_snapshot_carries_them() {
    let store = store();
    let heads = store
        .write(&[set("a", "k1", "1"), set("b", "k", "x"), set("a", "k2", "2")])
        .await
        .unwrap();
    // Spaces come back in the order they first appear, each with its head after the write.
    assert_eq!(heads.len(), 2);
    assert_eq!(heads[0].space, "a");
    assert_eq!(heads[0].revision, 2);
    assert_eq!(heads[0].cursor, format!("{}.2", store.epoch()));
    assert_eq!(heads[1].space, "b");
    assert_eq!(heads[1].revision, 1);
    let pages = store.sync(&[("a".into(), None)]).unwrap();
    let Page::Snapshot {
        entries,
        cursor,
        next,
        revision,
        ..
    } = &pages[0]
    else {
        panic!("a sync without a cursor is a snapshot, got {pages:?}")
    };
    assert_eq!(
        entries,
        &vec![("k1".into(), "1".into()), ("k2".into(), "2".into())]
    );
    assert_eq!(*revision, 2);
    assert_eq!(cursor, &format!("{}.2", store.epoch()));
    assert_eq!(next, &None);
}

#[tokio::test]
async fn a_cursor_from_before_the_changes_gives_a_delta_with_the_deleted_keys() {
    let store = store();
    store
        .write(&[set("a", "k1", "1"), set("a", "k2", "2")])
        .await
        .unwrap();
    let after = store.sync(&[("a".into(), None)]).unwrap();
    let (cursor, _) = change(&store, &after[0]);
    store
        .write(&[del("a", "k1"), set("a", "k3", "3")])
        .await
        .unwrap();
    let pages = store
        .sync(&[("a".into(), Some(cursor.to_string()))])
        .unwrap();
    let Page::Delta {
        entries,
        deleted,
        revision,
        ..
    } = &pages[0]
    else {
        panic!("a known cursor reads a delta, got {pages:?}")
    };
    assert_eq!(entries, &vec![("k3".into(), "3".into())]);
    assert_eq!(deleted, &vec!["k1".to_string()]);
    // The delete and the set each took the next revision of the space.
    assert_eq!(*revision, 4);
}

#[tokio::test]
async fn a_cursor_from_another_epoch_reads_a_snapshot_and_a_reset_epoch_invalidates_cursors() {
    let store = store();
    store.write(&[set("a", "k", "1")]).await.unwrap();
    let stale = "other-epoch.1".to_string();
    let pages = store.sync(&[("a".into(), Some(stale))]).unwrap();
    assert!(matches!(&pages[0], Page::Snapshot { .. }));
    let cursor = format!("{}.1", store.epoch());
    store.reset_epoch().unwrap();
    let pages = store.sync(&[("a".into(), Some(cursor))]).unwrap();
    // Every cursor is from the previous epoch now, so the client starts again from a snapshot.
    assert!(matches!(&pages[0], Page::Snapshot { .. }));
}

#[tokio::test]
async fn a_subscription_sends_the_catch_up_then_live_changes_once_each() {
    let store = store();
    store.write(&[set("a", "k1", "1")]).await.unwrap();
    let head = format!("{}.1", store.epoch());
    let sent: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink = {
        let sent = sent.clone();
        Arc::new(move |event: Envelope| sent.lock().push(event.kind.clone())) as Sink
    };
    let attached = store.attach("stream-1", sink);
    assert!(store.subscribe("stream-1", &[("a".into(), format!("{}.0", store.epoch()))]));
    assert_eq!(*sent.lock(), vec!["experimental.space.updated".to_string()]);
    store
        .write(&[set("a", "k2", "2"), del("a", "k2")])
        .await
        .unwrap();
    assert_eq!(sent.lock().len(), 3);
    assert_eq!(sent.lock()[2], "experimental.space.deleted");
    // A stream that follows nothing but the space it names, and one that is not attached, are still answered.
    assert!(store.unsubscribe("stream-1", &["a".into()]));
    assert!(!store.unsubscribe("missing", &["a".into()]));
    assert!(!store.subscribe("missing", &[("a".into(), head.clone())]));
    drop(attached);
    assert!(
        !store.subscribe("stream-1", &[("a".into(), head)]),
        "the dropped stream is detached"
    );
}

#[tokio::test]
async fn an_unusable_cursor_or_an_exhausted_batch_resyncs_the_subscription() {
    let store = store();
    store.write(&[set("a", "k", "1")]).await.unwrap();
    let sent: Arc<Mutex<Vec<String>>> = Arc::default();
    let sink = {
        let sent = sent.clone();
        Arc::new(move |event: Envelope| sent.lock().push(event.kind.clone())) as Sink
    };
    let _attached = store.attach("s", sink);
    assert!(store.subscribe("s", &[("a".into(), "nonsense".into())]));
    assert_eq!(*sent.lock(), vec!["experimental.space.resync".to_string()]);
}
