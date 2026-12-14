//! Reading pages of one space or of several within a shared row budget.

use oc_storage::space::{self as rows, From, Row};

use super::page::{Page, deleted, entries, parse_cursor};
use super::{BATCH_SIZE, SpaceStore};

impl SpaceStore {
    /// One page of at most `limit` rows. A snapshot reads live rows only, up to the head it started from, and its last
    /// page reports that head; a key written meanwhile moves above it, and `next` continues with a delta from there.
    /// A delta reads every row after its cursor, so a key rewritten meanwhile moves to a later page.
    fn page(&self, space: &str, cursor: Option<&str>, limit: i64) -> anyhow::Result<Page> {
        let position = cursor.and_then(|cursor| parse_cursor(&self.epoch(), cursor));
        let from = match &position {
            None => From::Snapshot {
                since: 0,
                until: None,
            },
            Some((since, None)) => From::Delta {
                since: *since,
                snapshot: true,
            },
            Some((since, Some(head))) => {
                if *since > *head {
                    From::Snapshot {
                        since: 0,
                        until: None,
                    }
                } else {
                    From::Snapshot {
                        since: *since,
                        until: Some(*head),
                    }
                }
            }
        };
        let read = self.db.with(|c| rows::read(c, space, &from, limit + 1))?;
        let more = read.rows.len() as i64 > limit;
        let kept: Vec<Row> = read.rows.into_iter().take(limit as usize).collect();
        if read.continued && matches!(from, From::Delta { .. }) {
            let revision = kept
                .last()
                .map(|row| row.revision)
                .unwrap_or_else(|| match from {
                    From::Delta { since, .. } => since,
                    From::Snapshot { since, .. } => since,
                });
            let cursor = format!("{}.{}", self.epoch(), revision);
            return Ok(Page::Delta {
                space: space.to_string(),
                epoch: self.epoch(),
                revision,
                entries: entries(&kept),
                cursor: cursor.clone(),
                next: if more { Some(cursor.clone()) } else { None },
                deleted: deleted(&kept),
            });
        }
        let since = match from {
            From::Snapshot { since, .. } => since,
            From::Delta { since, .. } => since,
        };
        let since = if read.continued { since } else { 0 };
        let until = if read.continued {
            match from {
                From::Snapshot { until, .. } => until.unwrap_or(read.head),
                From::Delta { .. } => read.head,
            }
        } else {
            read.head
        };
        let revision = if more {
            kept.last().map(|row| row.revision).unwrap_or(since)
        } else {
            until
        };
        let cursor = format!("{}.{}", self.epoch(), revision);
        let next = if more {
            Some(format!("{}.{}.{}", self.epoch(), revision, until))
        } else if read.head > until {
            Some(format!("{}.{}", self.epoch(), until))
        } else {
            None
        };
        Ok(Page::Snapshot {
            space: space.to_string(),
            epoch: self.epoch(),
            revision,
            entries: entries(&kept),
            cursor,
            next,
        })
    }

    /// One page per space after its cursor, in order, of `BATCH_SIZE` rows in total; `next` continues it. Once the
    /// rows are used up, the remaining spaces are not read and get no page.
    pub fn sync(&self, spaces: &[(String, Option<String>)]) -> anyhow::Result<Vec<Page>> {
        let mut pages = Vec::new();
        let mut budget = BATCH_SIZE as i64;
        for (space, cursor) in spaces {
            if budget == 0 {
                break;
            }
            let page = self.page(space, cursor.as_deref(), budget)?;
            budget -= page.rows() as i64;
            pages.push(page);
        }
        Ok(pages)
    }
}
