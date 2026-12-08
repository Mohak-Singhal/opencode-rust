//! Restart doorbells (`session_inbox.wake_on_restart`): a row a server that stops before it delivers leaves behind,
//! so the next server resumes the session instead of the prompt waiting for a restart nobody noticed.

use rusqlite::{Connection, params};

/// `acknowledge(notificationID, wakeParent)`: transfer the wake to the admitted row before losing the outbox.
/// Promotion and inbox cancellation both consume the row, so neither can leave a stale wake. The row must still be a
/// `synthetic` one and its parent must still exist without a staged revert.
pub fn transfer_wake(c: &Connection, notification_id: &str, parent: &str) -> rusqlite::Result<()> {
    c.execute(
        "UPDATE session_inbox SET wake_on_restart = 1 \
         WHERE id = ? AND session_id = ? AND type = 'synthetic' \
         AND EXISTS (SELECT 1 FROM session_v2 WHERE id = ? AND revert IS NULL)",
        params![notification_id, parent, parent],
    )?;
    Ok(())
}

/// `retireWakes`: a session that reaches a terminal retires the wakes its execution started. A later admission may
/// have rung the doorbell during settlement and still need a successor, so only rows enqueued up to `through_seq` go.
pub fn retire_wakes(
    c: &Connection,
    session: &str,
    through_seq: Option<i64>,
) -> rusqlite::Result<()> {
    if let Some(seq) = through_seq {
        c.execute(
            "UPDATE session_inbox SET wake_on_restart = 0 \
             WHERE session_id = ? AND wake_on_restart = 1 AND enqueued_seq <= ?",
            params![session, seq],
        )?;
    } else {
        c.execute(
            "UPDATE session_inbox SET wake_on_restart = 0 WHERE session_id = ? AND wake_on_restart = 1",
            [session],
        )?;
    }
    Ok(())
}

/// Sessions a stopped server left a wake behind for (`restart.ts` `marked`).
pub fn pending_wakes(c: &Connection) -> rusqlite::Result<Vec<String>> {
    let mut stmt =
        c.prepare("SELECT DISTINCT session_id FROM session_inbox WHERE wake_on_restart = 1")?;
    let rows = stmt.query_map([], |r| r.get::<_, String>(0))?;
    rows.collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Two parents, one with a staged revert, and an inbox row for each, as a stopped server would leave them.
    fn seeded() -> oc_storage::Database {
        let db = oc_storage::Database::memory().unwrap();
        db.with(|c| {
            c.execute_batch(
                "INSERT INTO project (id, worktree, time_created, time_updated, sandboxes) VALUES ('global', '/', 0, 0, '[]');
                 INSERT INTO session_v2 (id, project_id, slug, directory, version, time_created, time_updated) VALUES
                   ('ses_p', 'global', 's', '/tmp', 'v', 1, 1),
                   ('ses_r', 'global', 's', '/tmp', 'v', 1, 1);
                 UPDATE session_v2 SET revert = 'msg_x' WHERE id = 'ses_r';"
            )
        })
        .unwrap();
        db
    }

    fn row(db: &oc_storage::Database, id: &str, session: &str, kind: &str, seq: i64) {
        db.with(|c| {
            c.execute(
                "INSERT INTO session_inbox (id, session_id, type, delivery, payload, enqueued_seq, time_created) \
                 VALUES (?,?,?,'steer','{}',?,0)",
                params![id, session, kind, seq],
            )
        })
        .unwrap();
    }

    fn wake_of(db: &oc_storage::Database, id: &str) -> i64 {
        db.with(|c| {
            c.query_row(
                "SELECT wake_on_restart FROM session_inbox WHERE id = ?",
                [id],
                |r| r.get(0),
            )
        })
        .unwrap()
    }

    fn pending(db: &oc_storage::Database) -> Vec<String> {
        db.with(pending_wakes).unwrap()
    }

    /// A subagent's settled report hands the restart doorbell to the parent's own inbox row, which the next server
    /// resumes. The row must be `synthetic` and its parent must be live: neither a user row nor a revert can be woken.
    #[test]
    fn a_subagent_report_transfers_its_wake_to_a_live_parent() {
        let db = seeded();
        row(&db, "msg_report", "ses_p", "synthetic", 4);
        db.with(|c| transfer_wake(c, "msg_report", "ses_p"))
            .unwrap();
        assert_eq!(wake_of(&db, "msg_report"), 1);
        assert_eq!(pending(&db), vec!["ses_p".to_string()]);

        row(&db, "msg_user", "ses_p", "user", 5);
        db.with(|c| transfer_wake(c, "msg_user", "ses_p")).unwrap();
        assert_eq!(wake_of(&db, "msg_user"), 0);

        row(&db, "msg_reverted", "ses_r", "synthetic", 6);
        db.with(|c| transfer_wake(c, "msg_reverted", "ses_r"))
            .unwrap();
        assert_eq!(wake_of(&db, "msg_reverted"), 0);
    }

    /// A terminal retires only the wakes it started: one rung during settlement still needs its successor.
    #[test]
    fn a_terminal_retires_only_the_wakes_it_started() {
        let db = seeded();
        row(&db, "msg_early", "ses_p", "synthetic", 3);
        row(&db, "msg_late", "ses_p", "synthetic", 9);
        db.with(|c| {
            c.execute(
                "UPDATE session_inbox SET wake_on_restart = 1 WHERE session_id = 'ses_p'",
                [],
            )
        })
        .unwrap();
        db.with(|c| retire_wakes(c, "ses_p", Some(5))).unwrap();
        assert_eq!(wake_of(&db, "msg_early"), 0);
        assert_eq!(wake_of(&db, "msg_late"), 1);
        // Without a sequence, which is what a user stop does, every wake of the session retires.
        db.with(|c| retire_wakes(c, "ses_p", None)).unwrap();
        assert_eq!(wake_of(&db, "msg_late"), 0);
    }

    /// End to end across a restart: a server stops with a subagent's report woken on its parent,
    /// the next process opens the same database file, and the wake is still there for the boot
    /// sweep (`restart.rs` reads `pending_wakes` and wakes those owners). Two sequential
    /// `Database` instances on one file stand in for the two processes.
    #[test]
    fn a_wake_survives_into_the_next_process_on_the_same_database() {
        let dir = tempfile::tempdir().unwrap();
        let db_path = dir.path().join("opencode.db");
        {
            let db = oc_storage::Database::open(&db_path, dir.path()).unwrap();
            db.with(|c| {
                c.execute_batch(
                    "INSERT INTO project (id, worktree, time_created, time_updated, sandboxes) VALUES ('global', '/', 0, 0, '[]');
                     INSERT INTO session_v2 (id, project_id, slug, directory, version, time_created, time_updated) VALUES
                       ('ses_p', 'global', 's', '/tmp', 'v', 1, 1), ('ses_c', 'global', 's', '/tmp', 'v', 1, 1);"
                )
            })
            .unwrap();
            // The child settles and hands its doorbell to the parent's synthetic row, then the
            // "server" stops before anything delivers it.
            row(&db, "msg_report", "ses_p", "synthetic", 4);
            db.with(|c| transfer_wake(c, "msg_report", "ses_p"))
                .unwrap();
            assert_eq!(wake_of(&db, "msg_report"), 1);
            // `db` drops here: process one is gone.
        }

        let db = oc_storage::Database::open(&db_path, dir.path()).unwrap();
        assert_eq!(
            pending(&db),
            vec!["ses_p".to_string()],
            "the next process must still see the wake the stopped one left"
        );
        // And the restarted process can still retire it once delivered/settled.
        db.with(|c| retire_wakes(c, "ses_p", None)).unwrap();
        assert!(pending(&db).is_empty());
    }

    /// A stopped server's wakes name each session once, which is exactly what the next server resumes.
    #[test]
    fn pending_wakes_name_each_session_once() {
        let db = seeded();
        row(&db, "msg_a", "ses_p", "synthetic", 1);
        row(&db, "msg_b", "ses_p", "synthetic", 2);
        row(&db, "msg_c", "ses_r", "synthetic", 3);
        db.with(|c| c.execute("UPDATE session_inbox SET wake_on_restart = 1", []))
            .unwrap();
        assert_eq!(pending(&db), vec!["ses_p".to_string(), "ses_r".to_string()]);
    }
}
