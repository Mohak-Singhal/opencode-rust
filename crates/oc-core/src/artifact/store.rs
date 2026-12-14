//! Persistence of artifact metadata and publication receipts.

use rusqlite::{OptionalExtension, params};
use serde_json::Value;

use super::{Error, Info, Manifest, Time};

/// The stored `artifact` row (`artifact/sql.ts` + the artifact-provider migration).
#[derive(Debug, Clone, PartialEq)]
pub(super) struct Row {
    pub(super) id: String,
    pub(super) project_id: String,
    pub(super) session_id: Option<String>,
    pub(super) directory: String,
    pub(super) provider: String,
    pub(super) title: String,
    pub(super) entry: String,
    pub(super) url: String,
    pub(super) visibility: Option<String>,
    pub(super) destination: Option<String>,
    pub(super) manifest: Manifest,
    pub(super) receipt: Option<Value>,
    pub(super) created: i64,
    pub(super) updated: i64,
}

impl Row {
    pub(super) fn to_info(&self) -> Info {
        Info {
            id: self.id.clone(),
            provider: self.provider.clone(),
            session_id: self.session_id.clone(),
            title: self.title.clone(),
            entry: self.entry.clone(),
            url: self.url.clone(),
            visibility: self.visibility.clone(),
            time: Time {
                created: self.created as f64,
                updated: self.updated as f64,
            },
        }
    }
}

type RawRow = (
    String,
    String,
    Option<String>,
    String,
    String,
    String,
    String,
    String,
    Option<String>,
    Option<String>,
    String,
    Option<String>,
    i64,
    i64,
);

const ROW_COLUMNS: &str = "id, project_id, session_id, directory, provider, title, entry, url, \
    visibility, destination, manifest, receipt, time_created, time_updated";

fn raw_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<RawRow> {
    Ok((
        r.get(0)?,
        r.get(1)?,
        r.get(2)?,
        r.get(3)?,
        r.get(4)?,
        r.get(5)?,
        r.get(6)?,
        r.get(7)?,
        r.get(8)?,
        r.get(9)?,
        r.get(10)?,
        r.get(11)?,
        r.get(12)?,
        r.get(13)?,
    ))
}

fn decode_row(raw: RawRow) -> Result<Row, Error> {
    let (
        id,
        project_id,
        session_id,
        directory,
        provider,
        title,
        entry,
        url,
        visibility,
        destination,
        manifest,
        receipt,
        created,
        updated,
    ) = raw;
    // Corrupt manifest/receipt JSON is a defect, like upstream's decode dying on the row.
    let manifest: Manifest = serde_json::from_str(&manifest)
        .map_err(|e| Error::Defect(format!("Invalid artifact manifest: {e}")))?;
    let receipt = receipt
        .map(|s| {
            serde_json::from_str(&s)
                .map_err(|e| Error::Defect(format!("Invalid artifact receipt: {e}")))
        })
        .transpose()?;
    Ok(Row {
        id,
        project_id,
        session_id,
        directory,
        provider,
        title,
        entry,
        url,
        visibility,
        destination,
        manifest,
        receipt,
        created,
        updated,
    })
}

pub(super) fn load_row(
    db: &oc_storage::Database,
    id: &str,
    project_id: &str,
) -> Result<Option<Row>, Error> {
    let raw: Option<RawRow> = db.with(|c| {
        c.query_row(
            &format!("SELECT {ROW_COLUMNS} FROM artifact WHERE id = ?1 AND project_id = ?2"),
            params![id, project_id],
            raw_row,
        )
        .optional()
    })?;
    raw.map(decode_row).transpose()
}

fn manifest_json(row: &Row) -> Result<String, Error> {
    serde_json::to_string(&row.manifest)
        .map_err(|e| Error::Defect(format!("Invalid artifact manifest: {e}")))
}

fn receipt_json(row: &Row) -> Result<Option<String>, Error> {
    row.receipt
        .as_ref()
        .map(serde_json::to_string)
        .transpose()
        .map_err(|e| Error::Defect(format!("Invalid artifact receipt: {e}")))
}

pub(super) fn insert_row(db: &oc_storage::Database, row: &Row) -> Result<(), Error> {
    let manifest = manifest_json(row)?;
    let receipt = receipt_json(row)?;
    db.with(|c| {
        c.execute(
            "INSERT INTO artifact (id, project_id, session_id, directory, provider, title, entry, \
             url, visibility, destination, manifest, receipt, time_created, time_updated) \
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)",
            params![
                row.id,
                row.project_id,
                row.session_id,
                row.directory,
                row.provider,
                row.title,
                row.entry,
                row.url,
                row.visibility,
                row.destination,
                manifest,
                receipt,
                row.created,
                row.updated
            ],
        )
    })?;
    Ok(())
}

pub(super) fn update_row(db: &oc_storage::Database, row: &Row) -> Result<(), Error> {
    let manifest = manifest_json(row)?;
    let receipt = receipt_json(row)?;
    db.with(|c| {
        c.execute(
            "UPDATE artifact SET session_id = ?1, title = ?2, entry = ?3, url = ?4, \
             visibility = ?5, destination = ?6, manifest = ?7, receipt = ?8, time_updated = ?9 \
             WHERE id = ?10",
            params![
                row.session_id,
                row.title,
                row.entry,
                row.url,
                row.visibility,
                row.destination,
                manifest,
                receipt,
                row.updated,
                row.id
            ],
        )
    })?;
    Ok(())
}

pub(super) fn delete_row(db: &oc_storage::Database, id: &str) -> Result<(), Error> {
    db.with(|c| c.execute("DELETE FROM artifact WHERE id = ?1", params![id]))?;
    Ok(())
}

pub(super) fn list_rows(
    db: &oc_storage::Database,
    project_id: &str,
    session_id: Option<&str>,
    provider: Option<&str>,
) -> Result<Vec<Row>, Error> {
    let raw: Vec<RawRow> = db.with(|c| {
        let mut stmt = c.prepare(&format!(
            "SELECT {ROW_COLUMNS} FROM artifact WHERE project_id = ?1 \
             AND (?2 IS NULL OR session_id = ?2) AND (?3 IS NULL OR provider = ?3) \
             ORDER BY time_updated DESC, id DESC"
        ))?;
        let rows = stmt
            .query_map(params![project_id, session_id, provider], raw_row)?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    })?;
    raw.into_iter().map(decode_row).collect()
}
