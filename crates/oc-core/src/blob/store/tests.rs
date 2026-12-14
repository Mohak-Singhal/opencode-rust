//! Unit tests for `blob::store`.

use super::*;

fn store() -> (tempfile::TempDir, BlobStore) {
    let dir = tempfile::tempdir().unwrap();
    let db = Database::memory().unwrap();
    oc_storage::migrate::apply(&db, None).unwrap();
    let store = BlobStore::new(db, dir.path());
    (dir, store)
}

#[test]
fn writes_reads_and_lists() {
    let (_dir, store) = store();
    let info = store
        .write(
            b"hello world",
            WriteOptions {
                name: Some("greeting".into()),
                mime: Some("text/plain".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert!(crate::blob::is_id(info.id()));
    let read = store.get(info.id()).unwrap();
    assert_eq!(read.bytes(), 11);
    assert_eq!(read.name(), Some("greeting"));
    assert_eq!(read.mime(), "text/plain");
    assert_eq!(read.tag(), "file");
    let page = store.list(ListQuery::default()).unwrap();
    assert_eq!(page.data.len(), 1);
    assert!(page.previous.is_some() && page.next.is_some());
    let (_, path) = store.content(info.id()).unwrap();
    assert_eq!(std::fs::read(path).unwrap(), b"hello world");
}

#[test]
fn bytes_are_shared_and_removed_once_the_last_reference_goes() {
    let (_dir, store) = store();
    let a = store.write(b"same", WriteOptions::default()).unwrap();
    let b = store.write(b"same", WriteOptions::default()).unwrap();
    let hash = store.find(a.id()).unwrap().hash.clone();
    let file = store.file(&hash);
    assert!(file.exists());
    store.remove(a.id()).unwrap();
    assert!(file.exists(), "a shared file survives the first removal");
    store.remove(b.id()).unwrap();
    assert!(!file.exists(), "the last reference takes the file with it");
}

#[test]
fn update_only_touches_name_and_metadata() {
    let (_dir, store) = store();
    let info = store.write(b"x", WriteOptions::default()).unwrap();
    let mut metadata = serde_json::Map::new();
    metadata.insert("k".to_string(), serde_json::json!("v"));
    let updated = store
        .update(info.id(), Some("named"), Some(&metadata))
        .unwrap();
    assert_eq!(updated.name(), Some("named"));
    assert_eq!(
        updated.metadata().unwrap().get("k"),
        Some(&serde_json::json!("v"))
    );
    assert_eq!(updated.bytes(), 1);
    // Only the fields a patch names change: a name-only update keeps the metadata.
    let renamed = store.update(info.id(), Some("again"), None).unwrap();
    assert_eq!(renamed.name(), Some("again"));
    assert_eq!(
        renamed.metadata().unwrap().get("k"),
        Some(&serde_json::json!("v"))
    );
    // A patch with neither field is a plain read.
    let same = store.update(info.id(), None, None).unwrap();
    assert_eq!(same.name(), Some("again"));
}

#[test]
fn cursor_carries_its_filter() {
    let (_dir, store) = store();
    let first = store
        .write(
            b"a",
            WriteOptions {
                session_id: Some("ses_a".into()),
                ..Default::default()
            },
        )
        .unwrap();
    let second = store
        .write(
            b"b",
            WriteOptions {
                session_id: Some("ses_b".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_ne!(first.id(), second.id());
    let page = store
        .list(ListQuery {
            session_id: Some("ses_a".into()),
            limit: Some(1),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(page.data.len(), 1);
    assert_eq!(page.data[0].id(), first.id());
    // The cursor carries ses_a, so the caller's ses_b is ignored.
    let next = store
        .list(ListQuery {
            session_id: Some("ses_b".into()),
            cursor: page.next.clone(),
            ..Default::default()
        })
        .unwrap();
    assert!(next.data.is_empty());
    // An empty page has no ends to walk from.
    assert!(next.next.is_none() && next.previous.is_none());
    // The newest of the filter has nothing before it.
    let back = store
        .list(ListQuery {
            cursor: page.previous,
            ..Default::default()
        })
        .unwrap();
    assert!(back.data.is_empty());
    assert!(back.next.is_none() && back.previous.is_none());
}

#[test]
fn lists_newest_first_and_pages_by_time() {
    let (_dir, store) = store();
    let a = store.write(b"a", WriteOptions::default()).unwrap();
    let b = store.write(b"b", WriteOptions::default()).unwrap();
    let page = store
        .list(ListQuery {
            limit: Some(1),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(page.data[0].id(), b.id(), "newest first");
    let older = store
        .list(ListQuery {
            limit: Some(1),
            cursor: page.next,
            ..Default::default()
        })
        .unwrap();
    assert_eq!(older.data[0].id(), a.id());
}

#[test]
fn mime_filter_is_a_literal_prefix() {
    let (_dir, store) = store();
    store
        .write(
            b"%",
            WriteOptions {
                mime: Some("text/plain".into()),
                ..Default::default()
            },
        )
        .unwrap();
    let page = store
        .list(ListQuery {
            mime: Some("text".into()),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(page.data.len(), 1);
    // The prefix is matched literally: a wildcard in the value is just a character.
    let none = store
        .list(ListQuery {
            mime: Some("%".into()),
            ..Default::default()
        })
        .unwrap();
    assert!(none.data.is_empty(), "wildcards in the value are literal");
    let all = store
        .list(ListQuery {
            mime: Some("TEXT".into()),
            ..Default::default()
        })
        .unwrap();
    assert!(all.data.is_empty(), "the prefix is case-sensitive");
}

#[test]
fn rejects_unknown_cursor() {
    let (_dir, store) = store();
    assert!(
        store
            .list(ListQuery {
                cursor: Some("nope".into()),
                ..Default::default()
            })
            .is_err()
    );
}

#[test]
fn missing_blobs_are_not_found() {
    let (_dir, store) = store();
    let id = "blob_000000000000AAAAAAAAAAAAAA";
    assert!(store.get(id).is_err());
    assert!(store.remove(id).is_err());
    assert!(store.update(id, Some("x"), None).is_err());
    assert!(store.content(id).is_err());
}

#[test]
fn reads_the_type_from_the_bytes_before_the_claim() {
    let (_dir, store) = store();
    // A 1x1 PNG.
    let png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x01\0\0\0\x01\x08\x06\0\0\0\x1f\x15\xc4\x89";
    let info = store
        .write(
            png,
            WriteOptions {
                mime: Some("text/plain".into()),
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(info.mime(), "image/png");
    assert_eq!(info.tag(), "image");
}
