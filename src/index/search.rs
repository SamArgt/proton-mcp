//! Encrypted, expiring search snapshots. Live IMAP validation stays in the adapter.
use super::*;
use crate::mail::SearchSort;

#[derive(Clone)]
pub(crate) struct Search {
    pub folder: String,
    pub generation: u32,
    pub filter: String,
    pub sender: Option<String>,
    pub subject: Option<String>,
    pub query: Option<String>,
    pub sort: SearchSort,
    pub upper_uid: u32,
    pub exists: u32,
}

#[cfg(test)]
impl Search {
    pub(crate) fn test(folder: &str, generation: u32, filter: &str, query: &str) -> Self {
        Self {
            folder: folder.into(),
            generation,
            filter: filter.into(),
            sender: None,
            subject: None,
            query: Some(query.into()),
            sort: SearchSort::Relevance,
            upper_uid: u32::MAX,
            exists: 0,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize)]
pub(crate) enum Position {
    Offset(usize),
    Before(i64, u32),
}

#[derive(Serialize, Deserialize)]
enum Candidates {
    Matches(Vec<u32>),
    Browse { last_id: i64, upper_uid: u32 },
}

#[derive(Serialize, Deserialize)]
struct Stored {
    candidates: Candidates,
    coverage: Coverage,
}

#[derive(Debug)]
pub(crate) struct Candidate {
    pub uid: u32,
    pub position: Position,
    pub check_live: bool,
}

#[derive(Debug)]
pub(crate) struct Snapshot {
    pub items: Vec<Candidate>,
    pub more: bool,
    pub coverage: Coverage,
}

impl Index {
    pub(crate) async fn snapshot(&self, search: &Search) -> Result<i64, MailError> {
        let search = search.clone();
        let expression = search
            .query
            .as_deref()
            .map(|q| expression(q, &self.config).map_err(|_| MailError::InvalidField(
                "query", "Use 1–32 words or quoted phrases within 1024 bytes. Close quotes and omit control characters.",
            )))
            .transpose()?;
        let full = self.storage_full.clone();
        self.run(move |db, c| search.create(db, c, expression, full.load(Ordering::Relaxed)))
            .await
    }

    pub(crate) async fn page(
        &self,
        search: &Search,
        id: i64,
        position: Option<Position>,
        count: usize,
    ) -> Result<Snapshot, MailError> {
        let search = search.clone();
        let full = self.storage_full.clone();
        self.run(move |db, _| search.load(db, id, position, count, full.load(Ordering::Relaxed)))
            .await
    }

    pub(crate) async fn search_hints(
        &self,
        search: &Search,
        uids: Vec<u32>,
    ) -> Result<Vec<(Option<bool>, bool)>, MailError> {
        let folder = search.folder.clone();
        let generation = search.generation;
        self.run(move |db, _| {
            let mut q = db
                .prepare(
                    "SELECT has_attachments,header_only FROM documents
                 WHERE folder=? AND generation=? AND uid=? AND failed=0",
                )
                .map_err(sql_error)?;
            uids.into_iter()
                .map(|uid| {
                    q.query_row(params![folder, generation, uid], |row| {
                        Ok((row.get(0)?, row.get(1)?))
                    })
                    .optional()
                    .map(Option::unwrap_or_default)
                    .map_err(sql_error)
                })
                .collect()
        })
        .await
    }

    // Compute excerpts only for the final page of live messages. Each UID
    // keeps its slot even if the corresponding index row has disappeared.
    pub(crate) async fn snippets(
        &self,
        search: &Search,
        uids: Vec<u32>,
    ) -> Result<Vec<Option<String>>, MailError> {
        let terms = expression(
            search.query.as_deref().ok_or(MailError::InvalidArguments)?,
            &self.config,
        )?;
        let folder = search.folder.clone();
        let generation = search.generation;
        self.run(move |db, c| {
            // An empty subquery must match no rows. FTS5 can treat a NULL
            // scalar rowid constraint as an unrestricted text search.
            let mut q = db
                .prepare(
                    "SELECT substr(snippet(documents_fts,3,'','','…',24),1,?)
                     FROM documents_fts WHERE documents_fts MATCH ? AND rowid IN (
                         SELECT id FROM documents
                         WHERE folder=? AND generation=? AND uid=? AND failed=0
                     )",
                )
                .map_err(sql_error)?;
            uids.into_iter()
                .map(|uid| {
                    let mut snippet: Option<String> = q
                        .query_row(
                            params![c.snippet_bytes as i64, terms, folder, generation, uid],
                            |r| r.get(0),
                        )
                        .optional()
                        .map_err(sql_error)?;
                    if let Some(text) = &mut snippet {
                        truncate(text, c.snippet_bytes);
                    }
                    Ok(snippet)
                })
                .collect()
        })
        .await
    }
}

impl Search {
    // Use identical comparisons for cached preselection and live header validation.
    pub(crate) fn matches_headers(&self, sender: Option<&str>, subject: Option<&str>) -> bool {
        let matches = |needle: &Option<String>, value: Option<&str>| {
            needle
                .as_ref()
                .is_none_or(|q| value.is_some_and(|s| s.to_lowercase().contains(q)))
        };
        matches(&self.sender, sender) && matches(&self.subject, subject)
    }

    fn create(
        self,
        db: &mut Connection,
        c: &IndexConfig,
        expression: Option<String>,
        full: bool,
    ) -> Result<i64, MailError> {
        let Search {
            folder,
            generation,
            filter,
            sort,
            upper_uid,
            exists,
            ..
        } = self;
        require_folder(db, &folder, generation)?;
        let tx = db.transaction().map_err(sql_error)?;
        tx.execute("DELETE FROM sessions WHERE expires<=?", [now()])
            .map_err(sql_error)?;
        // Clients often read only the first page. Evict the oldest snapshot
        // under the same transaction so abandoned cursors cannot block search.
        tx.execute(
            "DELETE FROM sessions WHERE id IN (
                 SELECT id FROM sessions ORDER BY id DESC LIMIT -1 OFFSET ?
             )",
            [(c.max_sessions - 1) as i64],
        )
        .map_err(sql_error)?;
        let candidates = if let Some(expression) = expression {
            // Both fragments are constants. Mail and query data are always parameters.
            let rank = match sort {
                SearchSort::Relevance => "bm25(documents_fts,8.0,2.0,2.0,1.0),",
                SearchSort::ReceivedDesc => "",
            };
            let mut q = tx
                .prepare(&format!(
                    "SELECT d.uid FROM documents_fts JOIN documents d ON d.id=documents_fts.rowid
                 WHERE documents_fts MATCH ? AND d.folder=? AND d.generation=?
                   AND d.failed=0 AND d.uid<=?
                 ORDER BY {rank} d.received_at DESC, d.uid DESC LIMIT ?"
                ))
                .map_err(sql_error)?;
            let ids = q
                .query_map(
                    params![
                        expression,
                        folder,
                        generation,
                        upper_uid,
                        (c.max_results + 1) as i64
                    ],
                    |r| r.get(0),
                )
                .map_err(sql_error)?
                .collect::<Result<Vec<_>, _>>()
                .map_err(sql_error)?;
            if ids.len() > c.max_results {
                return Err(MailError::SearchTooBroad);
            }
            Candidates::Matches(ids)
        } else {
            // IDs are monotonic even across deletions and failed extraction retries.
            // This boundary freezes membership without materializing a whole folder.
            let last_id = tx
                .query_row("SELECT coalesce(max(id),0) FROM documents", [], |r| {
                    r.get(0)
                })
                .map_err(sql_error)?;
            Candidates::Browse { last_id, upper_uid }
        };
        let mut coverage = coverage(&tx, c, Some(&folder), full)?;
        let indexed_upper: u32 = tx
            .query_row(
                "SELECT upper_uid FROM folders WHERE name=?",
                [&folder],
                |r| r.get(0),
            )
            .map_err(sql_error)?;
        let known = coverage.indexed + coverage.header_only + coverage.failed;
        coverage.pending = coverage
            .pending
            .max(u64::from(exists).saturating_sub(known));
        if !coverage.storage.full
            && (upper_uid > indexed_upper || known != u64::from(exists) || coverage.pending > 0)
        {
            coverage.sync_state = SyncState::Indexing;
            coverage.state = "indexing".into();
        }
        let stored = serde_json::to_string(&Stored {
            candidates,
            coverage,
        })
        .map_err(unavailable)?;
        tx.execute(
            "INSERT INTO sessions(folder,generation,filter,expires,candidates) VALUES(?,?,?,?,?)",
            params![
                folder,
                generation,
                filter,
                now() + c.session_ttl_seconds as i64,
                stored
            ],
        )
        .map_err(sql_error)?;
        let id = tx.last_insert_rowid();
        tx.commit().map_err(sql_error)?;
        Ok(id)
    }

    fn load(
        self,
        db: &Connection,
        id: i64,
        position: Option<Position>,
        count: usize,
        full: bool,
    ) -> Result<Snapshot, MailError> {
        let Search {
            folder,
            generation,
            filter,
            query,
            ..
        } = &self;
        let stored = db
            .query_row(
                "SELECT folder,generation,filter,expires,candidates FROM sessions WHERE id=?",
                [id],
                |r| {
                    Ok((
                        r.get::<_, String>(0)?,
                        r.get::<_, u32>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, String>(4)?,
                    ))
                },
            )
            .optional()
            .map_err(sql_error)?;
        let Some((f, g, digest, expires, raw)) = stored else {
            return Err(MailError::CursorExpired);
        };
        if expires <= now() {
            return Err(MailError::CursorExpired);
        }
        if &f != folder || g != *generation || &digest != filter {
            return Err(MailError::InvalidReference);
        }
        let Stored {
            candidates,
            mut coverage,
        } = serde_json::from_str(&raw).map_err(unavailable)?;
        if full {
            coverage.storage.full = true;
            coverage.sync_state = SyncState::StorageFull;
            coverage.state = "storage_full".into();
        }
        let filter_headers = self.sender.is_some() || self.subject.is_some();
        let mut items = Vec::new();
        let more = match (candidates, query) {
            (Candidates::Matches(ids), Some(_)) => {
                let Position::Offset(offset) = position.unwrap_or(Position::Offset(0)) else {
                    return Err(MailError::InvalidReference);
                };
                if offset > ids.len() {
                    return Err(MailError::InvalidReference);
                }
                for (n, &uid) in ids.iter().enumerate().skip(offset).take(count) {
                    items.push(Candidate {
                        uid,
                        position: Position::Offset(n + 1),
                        check_live: true,
                    });
                }
                offset + items.len() < ids.len()
            }
            (Candidates::Browse { last_id, upper_uid }, None) => {
                let Position::Before(date, uid) = position.unwrap_or(Position::Before(i64::MAX, 0))
                else {
                    return Err(MailError::InvalidReference);
                };
                // Keep the covering index for ordinary browsing. Read only the
                // extra columns needed to preselect a bounded filtered window.
                let extra = if filter_headers {
                    ",failed OR header_only,truncated,sender,subject"
                } else {
                    ""
                };
                let mut q = db
                    .prepare(&format!(
                        "SELECT uid,received_key{extra} FROM documents INDEXED BY documents_browse
                         WHERE folder=? AND generation=? AND id<=? AND uid<=?
                           AND (received_key,uid)<(?,?)
                         ORDER BY received_key DESC,uid DESC LIMIT ?"
                    ))
                    .map_err(sql_error)?;
                items = q
                    .query_map(
                        params![
                            folder,
                            generation,
                            last_id,
                            upper_uid,
                            date,
                            uid,
                            (count + 1) as i64
                        ],
                        |r| {
                            let uid = r.get(0)?;
                            Ok(Candidate {
                                uid,
                                position: Position::Before(r.get(1)?, uid),
                                check_live: !filter_headers
                                    || r.get::<_, bool>(2)?
                                    || r.get::<_, bool>(3)?
                                    || self.matches_headers(
                                        Some(&r.get::<_, String>(4)?),
                                        Some(&r.get::<_, String>(5)?),
                                    ),
                            })
                        },
                    )
                    .map_err(sql_error)?
                    .collect::<Result<Vec<_>, _>>()
                    .map_err(sql_error)?;
                let more = items.len() > count;
                items.truncate(count);
                more
            }
            _ => return Err(MailError::InvalidReference),
        };
        // Filter only within this bounded batch. Keep skipped positions so a
        // sparse search still advances its cursor when no header matches.
        if query.is_some() && filter_headers {
            let mut headers = db
                .prepare(
                    "SELECT sender,subject FROM documents
                 WHERE folder=? AND generation=? AND uid=? AND failed=0 AND header_only=0 AND truncated=0",
                )
                .map_err(sql_error)?;
            for item in &mut items {
                item.check_live = headers
                    .query_row(params![folder, generation, item.uid], |r| {
                        Ok(self.matches_headers(
                            Some(&r.get::<_, String>(0)?),
                            Some(&r.get::<_, String>(1)?),
                        ))
                    })
                    .optional()
                    .map_err(sql_error)?
                    .unwrap_or(true);
            }
        }
        Ok(Snapshot {
            items,
            more,
            coverage,
        })
    }
}
