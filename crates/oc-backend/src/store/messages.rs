//! `session_message` row reads owned by `SessionStore`/`SessionHistory` (extracted from
//! `store.rs`; behavior-neutral relocation, re-exported at `store::`).

use super::{Database, Sql};
use oc_schema::Message;
use oc_server::CursorDirection;
use rusqlite::{OptionalExtension, params_from_iter};
use serde_json::{Map, Value};

/// A raw `session_message` row.
pub struct MessageRow {
    pub seq: i64,
    pub id: String,
    pub kind: String,
    pub data: String,
}

impl MessageRow {
    /// `{...data, id, type}` (API `Session.Message.Info` before schema encoding). Rows written before v2.1
    /// are upgraded to the current shape (`history.ts` `rowInput`).
    pub fn json(&self) -> Option<Value> {
        oc_schema::message::row_input(&self.id, &self.kind, &self.data)
            .ok()
            .map(Value::Object)
    }

    pub fn data(&self) -> Value {
        match serde_json::from_str::<Map<String, Value>>(&self.data) {
            Ok(data) => Value::Object(oc_schema::legacy::message(&self.kind, data)),
            Err(_) => Value::Null,
        }
    }

    pub(super) fn from_message(seq: i64, message: &Message) -> MessageRow {
        MessageRow {
            seq,
            id: message.id().into(),
            kind: message.kind().into(),
            data: message.to_row_data(),
        }
    }
}

impl oc_storage::stored::MessageRow for MessageRow {
    fn row(&mut self) -> (&str, &str, &mut String) {
        (&self.id, &self.kind, &mut self.data)
    }
}

pub(super) fn message_row(r: &rusqlite::Row) -> rusqlite::Result<MessageRow> {
    Ok(MessageRow {
        seq: r.get(0)?,
        id: r.get(1)?,
        kind: r.get(2)?,
        data: r.get(3)?,
    })
}

pub fn message_seq(db: &Database, session: &str, id: &str) -> anyhow::Result<Option<i64>> {
    db.with(|c| {
        c.query_row(
            "SELECT seq FROM session_message WHERE session_id = ? AND id = ?",
            [session, id],
            |r| r.get(0),
        )
        .optional()
    })
}

/// `SessionStore.messages`.
pub fn messages(
    db: &Database,
    session: &str,
    limit: Option<i64>,
    asc_requested: bool,
    kind: Option<&str>,
    cursor: Option<(&str, CursorDirection)>,
) -> anyhow::Result<Vec<MessageRow>> {
    // `decodeMessageRows`: parts a newer release moved to `session_part`, then media from `blob`.
    Ok(messages_read(
        db,
        session,
        limit,
        asc_requested,
        kind,
        cursor,
        oc_storage::stored::restore,
    )?
    .0)
}

/// `SessionStore.messagesWithRefs`: like [`messages`], but media stored in `blob` stays `media:` refs (those
/// whose blob is gone read as the unavailable placeholder); also the metadata of every blob still named.
pub fn messages_with_refs(
    db: &Database,
    session: &str,
    limit: Option<i64>,
    asc_requested: bool,
    kind: Option<&str>,
    cursor: Option<(&str, CursorDirection)>,
) -> anyhow::Result<(Vec<MessageRow>, MediaMeta)> {
    messages_read(
        db,
        session,
        limit,
        asc_requested,
        kind,
        cursor,
        oc_storage::stored::keep_refs,
    )
}

/// Blob metadata by hash (`SessionBlob.Meta`).
pub type MediaMeta = std::collections::HashMap<String, oc_storage::stored::Meta>;

fn messages_read<T: Default>(
    db: &Database,
    session: &str,
    limit: Option<i64>,
    asc_requested: bool,
    kind: Option<&str>,
    cursor: Option<(&str, CursorDirection)>,
    read: impl FnOnce(&rusqlite::Connection, &mut [MessageRow]) -> rusqlite::Result<T>,
) -> anyhow::Result<(Vec<MessageRow>, T)> {
    let direction = cursor.map(|c| c.1).unwrap_or(CursorDirection::Next);
    let asc = if direction == CursorDirection::Previous {
        !asc_requested
    } else {
        asc_requested
    };
    let anchor = match cursor {
        Some((id, _)) => match message_seq(db, session, id)? {
            Some(seq) => Some(seq),
            None => return Ok((vec![], T::default())),
        },
        None => None,
    };
    let mut sql =
        "SELECT seq, id, type, data FROM session_message WHERE session_id = ?".to_string();
    let mut args: Vec<Sql> = vec![Sql::Text(session.into())];
    if let Some(seq) = anchor {
        sql.push_str(if asc { " AND seq > ?" } else { " AND seq < ?" });
        args.push(Sql::Integer(seq));
    }
    if let Some(k) = kind {
        sql.push_str(" AND type = ?");
        args.push(Sql::Text(k.into()));
    }
    sql.push_str(if asc {
        " ORDER BY seq ASC"
    } else {
        " ORDER BY seq DESC"
    });
    if let Some(l) = limit {
        sql.push_str(&format!(" LIMIT {l}"));
    }
    let (mut rows, extra) = db.with(|c| {
        let mut s = c.prepare(&sql)?;
        let mut rows: Vec<MessageRow> = s
            .query_map(params_from_iter(args.iter()), message_row)?
            .collect::<rusqlite::Result<_>>()?;
        let extra = read(c, &mut rows)?;
        Ok((rows, extra))
    })?;
    if direction == CursorDirection::Previous {
        rows.reverse();
    }
    Ok((rows, extra))
}

/// `SessionStore.messageWithRefs`: one message by id (any session) with its refs kept.
pub fn message_with_refs(
    db: &Database,
    id: &str,
) -> anyhow::Result<Option<(String, MessageRow, MediaMeta)>> {
    db.with(|c| {
        let found = c
            .query_row(
                "SELECT seq, id, type, data, session_id FROM session_message WHERE id = ?",
                [id],
                |r| Ok((r.get::<_, String>(4)?, message_row(r)?)),
            )
            .optional()?;
        let Some((session, row)) = found else {
            return Ok(None);
        };
        let mut rows = [row];
        let meta = oc_storage::stored::keep_refs(c, &mut rows)?;
        let [row] = rows;
        Ok(Some((session, row, meta)))
    })
}

/// One message by id (any session).
pub fn message(db: &Database, id: &str) -> anyhow::Result<Option<(String, MessageRow)>> {
    db.with(|c| {
        let found = c
            .query_row(
                "SELECT seq, id, type, data, session_id FROM session_message WHERE id = ?",
                [id],
                |r| Ok((r.get::<_, String>(4)?, message_row(r)?)),
            )
            .optional()?;
        let Some((session, row)) = found else {
            return Ok(None);
        };
        let mut rows = [row];
        oc_storage::stored::restore(c, &mut rows)?;
        let [row] = rows;
        Ok(Some((session, row)))
    })
}

/// Rows of the given types in sequence order.
/// `seq`s of a Session's messages of one type, ascending. Selecting only `seq` lets the
/// `(session_id, type, seq)` index answer without reading message rows.
pub fn seqs_of_type(db: &Database, session: &str, kind: &str) -> anyhow::Result<Vec<i64>> {
    db.with(|c| {
        let mut s = c.prepare(
            "SELECT seq FROM session_message WHERE session_id = ? AND type = ? ORDER BY seq ASC",
        )?;
        s.query_map(rusqlite::params![session, kind], |r| r.get(0))?
            .collect()
    })
}

/// `(id, type, seq)` of one message of the Session, by point lookup.
pub fn message_ref(
    db: &Database,
    session: &str,
    id: &str,
) -> anyhow::Result<Option<(String, String, i64)>> {
    db.with(|c| {
        c.query_row(
            "SELECT id, type, seq FROM session_message WHERE id = ? AND session_id = ?",
            rusqlite::params![id, session],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()
    })
}

/// `(id, seq)` of the Session's latest message of one type.
pub fn last_of_type(
    db: &Database,
    session: &str,
    kind: &str,
) -> anyhow::Result<Option<(String, i64)>> {
    db.with(|c| {
        c.query_row(
            "SELECT id, seq FROM session_message WHERE session_id = ? AND type = ? ORDER BY seq DESC LIMIT 1",
            rusqlite::params![session, kind],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .optional()
    })
}
