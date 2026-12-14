//! Terminal input and output: write, resize, control, input, snapshot and read.

use super::*;

impl PersistentPty {
    /// `write(id, data, attachmentID?)`.
    pub async fn write(&self, id: &str, data: &[u8], attachment_id: Option<&str>) -> Result<()> {
        self.get(id).await?;
        let response = self
            .request(
                json!({
                    "op": "write",
                    "id": Self::wire_id(id)?,
                    "attachment_id": attachment_id,
                    "data_base64": wire::encode_base64(data),
                }),
                false,
            )
            .await?;
        Self::expect_ok(response)
    }

    /// `resize(id, cols, rows, attachmentID?)` (`persistentPty.update`); selects the terminal.
    pub async fn resize(
        &self,
        id: &str,
        cols: u64,
        rows: u64,
        attachment_id: Option<&str>,
    ) -> Result<()> {
        let terminal = self.get(id).await?;
        let response = self
            .request(
                json!({
                    "op": "resize",
                    "id": Self::wire_id(id)?,
                    "attachment_id": attachment_id,
                    "cols": cols,
                    "rows": rows,
                }),
                false,
            )
            .await?;
        Self::expect_ok(response)?;
        self.inner
            .current
            .lock()
            .insert(terminal.session_id, id.to_string());
        Ok(())
    }

    /// `control(id, attachmentID, cols, rows)` (framed input type 0); selects the terminal.
    pub async fn control(&self, id: &str, attachment_id: &str, cols: u64, rows: u64) -> Result<()> {
        let terminal = self.get(id).await?;
        let response = self
            .request(
                json!({
                    "op": "control",
                    "id": Self::wire_id(id)?,
                    "attachment_id": attachment_id,
                    "cols": cols,
                    "rows": rows,
                }),
                false,
            )
            .await?;
        Self::expect_ok(response)?;
        self.inner
            .current
            .lock()
            .insert(terminal.session_id, id.to_string());
        Ok(())
    }

    /// `input(id, attachmentID, cols, rows, data)` (framed input type 1 / legacy input); selects the terminal.
    pub async fn input(
        &self,
        id: &str,
        attachment_id: &str,
        cols: u64,
        rows: u64,
        data: &[u8],
    ) -> Result<()> {
        let terminal = self.get(id).await?;
        let response = self
            .request(
                json!({
                    "op": "input",
                    "id": Self::wire_id(id)?,
                    "attachment_id": attachment_id,
                    "cols": cols,
                    "rows": rows,
                    "data_base64": wire::encode_base64(data),
                }),
                false,
            )
            .await?;
        Self::expect_ok(response)?;
        self.inner
            .current
            .lock()
            .insert(terminal.session_id, id.to_string());
        Ok(())
    }

    /// `snapshot(id)`.
    pub async fn snapshot(&self, id: &str) -> Result<Snapshot> {
        self.get(id).await?;
        let response = self
            .request(json!({ "op": "snapshot", "id": Self::wire_id(id)? }), false)
            .await?;
        let wire::WireResponse::Snapshot {
            process: terminal,
            text,
            checkpoint_base64,
            cursor_x,
            cursor_y,
        } = response
        else {
            return Err(unexpected(&response));
        };
        Ok(Snapshot {
            info: Info::from_wire(&terminal),
            text,
            checkpoint: wire::decode_base64(&checkpoint_base64),
            cursor: Cursor {
                x: cursor_x,
                y: cursor_y,
            },
        })
    }

    /// `read(sessionID, lines?)`: rows of the session's current (controller-selected) terminal.
    pub async fn read(&self, session_id: &str, lines: Option<i64>) -> Result<Option<ReadResult>> {
        if let Some(lines) = lines
            && !(1..=65535).contains(&lines)
        {
            return Err(Error::Unavailable(
                "lines must be an integer between 1 and 65535".into(),
            ));
        }
        let Some(id) = self.inner.current.lock().get(session_id).cloned() else {
            return Ok(None);
        };
        let terminal = match self.get(&id).await {
            Ok(terminal) => Some(terminal),
            Err(Error::NotFound(_)) => None,
            Err(error) => return Err(error),
        };
        if terminal.is_none_or(|t| t.session_id != session_id) {
            let mut current = self.inner.current.lock();
            if current.get(session_id) == Some(&id) {
                current.remove(session_id);
            }
            return Ok(None);
        }
        // Let the daemon choose the live height in the same snapshot when lines is omitted.
        let mut request = json!({ "op": "read_rows", "id": Self::wire_id(&id)? });
        if let Some(lines) = lines {
            request["rows"] = lines.into();
        }
        let response = self.request(request, false).await?;
        let wire::WireResponse::Rows {
            process: terminal,
            lines,
            cursor_x,
            cursor_y,
        } = response
        else {
            return Err(unexpected(&response));
        };
        let info = Info::from_wire(&terminal);
        Ok(Some(ReadResult {
            pty_id: info.id,
            title: info.title,
            cwd: info.cwd,
            foreground_process: info.foreground_process,
            screen: Screen {
                text: lines.join("\n"),
                cols: info.size.cols,
                rows: info.size.rows,
                cursor: Cursor {
                    x: cursor_x,
                    y: cursor_y,
                },
            },
        }))
    }
}
