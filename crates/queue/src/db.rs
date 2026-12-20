use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use downloader::{PartSpec, PartSplitEvent};
use rusqlite::{params, Connection, OptionalExtension, Row, TransactionBehavior};

use crate::models::{
    current_time_millis, sanitize_filename_stem, DownloadRecord, DownloadStatus, MediaKind,
    PairRole, PartStatus, PartView, QueueError, Settings,
};

#[derive(Debug, Clone)]
pub struct Database {
    conn: Arc<StdMutex<Connection>>,
    flush_count: Arc<AtomicU64>,
}

impl Database {
    pub fn open<P: AsRef<Path>>(path: P) -> Result<Self, QueueError> {
        let path_ref = path.as_ref();
        if let Some(parent) = path_ref.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }
        let conn = Connection::open(path_ref)?;
        Self::init_connection(conn)
    }

    pub fn open_in_memory() -> Result<Self, QueueError> {
        let conn = Connection::open_in_memory()?;
        Self::init_connection(conn)
    }

    fn init_connection(conn: Connection) -> Result<Self, QueueError> {
        conn.busy_timeout(Duration::from_millis(5000))?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "foreign_keys", "ON")?;
        conn.pragma_update(None, "synchronous", "NORMAL")?;

        conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS downloads (
                id TEXT PRIMARY KEY,
                url TEXT NOT NULL,
                active_url TEXT NOT NULL,
                fallback_url TEXT,
                headers_json TEXT NOT NULL,
                title TEXT NOT NULL,
                kind TEXT NOT NULL,
                pair_id TEXT,
                pair_role TEXT,
                pair_total INTEGER,
                page_url TEXT,
                video_id TEXT,
                quality TEXT,
                status TEXT NOT NULL,
                total_bytes INTEGER,
                downloaded_bytes INTEGER NOT NULL DEFAULT 0,
                etag TEXT,
                last_modified TEXT,
                supports_ranges INTEGER NOT NULL DEFAULT 0,
                file_path TEXT NOT NULL,
                error_code TEXT,
                error_message TEXT,
                created_at INTEGER NOT NULL,
                updated_at INTEGER NOT NULL
            );

            CREATE INDEX IF NOT EXISTS idx_downloads_created_at
                ON downloads(created_at DESC);
            CREATE INDEX IF NOT EXISTS idx_downloads_reattach
                ON downloads(page_url, video_id, kind, status);
            CREATE INDEX IF NOT EXISTS idx_downloads_pair_id
                ON downloads(pair_id);
            CREATE INDEX IF NOT EXISTS idx_downloads_file_path
                ON downloads(file_path);

            CREATE TABLE IF NOT EXISTS download_parts (
                download_id TEXT NOT NULL,
                part_index INTEGER NOT NULL,
                start_byte INTEGER NOT NULL,
                end_byte INTEGER NOT NULL,
                current_byte INTEGER NOT NULL,
                status TEXT NOT NULL,
                PRIMARY KEY (download_id, part_index),
                FOREIGN KEY (download_id) REFERENCES downloads(id) ON DELETE CASCADE
            );

            CREATE TABLE IF NOT EXISTS settings (
                key TEXT PRIMARY KEY,
                value_json TEXT NOT NULL
            );
            "#,
        )?;

        Ok(Self {
            conn: Arc::new(StdMutex::new(conn)),
            flush_count: Arc::new(AtomicU64::new(0)),
        })
    }

    pub fn flush_count(&self) -> u64 {
        self.flush_count.load(Ordering::Relaxed)
    }

    pub fn reset_flush_count(&self) {
        self.flush_count.store(0, Ordering::Relaxed);
    }

    pub fn with_conn<F, T>(&self, f: F) -> Result<T, QueueError>
    where
        F: FnOnce(&mut Connection) -> Result<T, QueueError>,
    {
        let mut guard = self.conn.lock().expect("sqlite connection mutex poisoned");
        f(&mut guard)
    }

    pub fn resolve_unique_file_path(
        &self,
        dir: &Path,
        raw_title: &str,
        extension: &str,
    ) -> Result<PathBuf, QueueError> {
        let stem = sanitize_filename_stem(raw_title);
        let ext = extension.trim_start_matches('.');
        self.with_conn(|conn| Self::resolve_unique_file_path_inner(conn, dir, &stem, ext))
    }

    fn resolve_unique_file_path_inner(
        conn: &Connection,
        dir: &Path,
        stem: &str,
        ext: &str,
    ) -> Result<PathBuf, QueueError> {
        let mut counter: usize = 0;
        loop {
            let file_name = if counter == 0 {
                if ext.is_empty() {
                    stem.to_string()
                } else {
                    format!("{stem}.{ext}")
                }
            } else if ext.is_empty() {
                format!("{stem} ({counter})")
            } else {
                format!("{stem} ({counter}).{ext}")
            };

            let candidate = dir.join(&file_name);
            if !candidate.exists() {
                let candidate_str = candidate.to_string_lossy();
                let exists_in_db: Option<i64> = conn
                    .query_row(
                        "SELECT 1 FROM downloads WHERE LOWER(file_path) = LOWER(?1) LIMIT 1",
                        params![candidate_str.as_ref()],
                        |row| row.get(0),
                    )
                    .optional()?;
                if exists_in_db.is_none() {
                    return Ok(candidate);
                }
            }

            counter += 1;
        }
    }

    pub fn insert_download(&self, record: &DownloadRecord) -> Result<(), QueueError> {
        self.with_conn(|conn| {
            conn.execute(
                r#"
                INSERT INTO downloads (
                    id, url, active_url, fallback_url, headers_json, title, kind,
                    pair_id, pair_role, pair_total, page_url, video_id, quality,
                    status, total_bytes, downloaded_bytes, etag, last_modified,
                    supports_ranges, file_path, error_code, error_message,
                    created_at, updated_at
                ) VALUES (
                    ?1, ?2, ?3, ?4, ?5, ?6, ?7,
                    ?8, ?9, ?10, ?11, ?12, ?13,
                    ?14, ?15, ?16, ?17, ?18,
                    ?19, ?20, ?21, ?22,
                    ?23, ?24
                )
                "#,
                params![
                    record.id,
                    record.url,
                    record.active_url,
                    record.fallback_url,
                    record.headers_json,
                    record.title,
                    record.kind.as_str(),
                    record.pair_id,
                    record.pair_role.map(|r| r.as_str()),
                    record.pair_total.map(|t| t as i64),
                    record.page_url,
                    record.video_id,
                    record.quality,
                    record.status.as_str(),
                    record.total_bytes.map(|v| v as i64),
                    record.downloaded_bytes as i64,
                    record.etag,
                    record.last_modified,
                    if record.supports_ranges { 1i64 } else { 0i64 },
                    record.file_path,
                    record.error_code,
                    record.error_message,
                    record.created_at,
                    record.updated_at,
                ],
            )?;
            Ok(())
        })
    }

    pub fn get_download(&self, id: &str) -> Result<Option<DownloadRecord>, QueueError> {
        self.with_conn(|conn| {
            conn.query_row(
                "SELECT * FROM downloads WHERE id = ?1",
                params![id],
                row_to_download_record,
            )
            .optional()
            .map_err(QueueError::from)
        })
    }

    pub fn list_downloads(&self) -> Result<Vec<DownloadRecord>, QueueError> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare("SELECT * FROM downloads ORDER BY created_at DESC")?;
            let rows = stmt.query_map([], row_to_download_record)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    pub fn find_reattachable(
        &self,
        page_url: &str,
        video_id: &str,
        kind: MediaKind,
    ) -> Result<Option<DownloadRecord>, QueueError> {
        if page_url.trim().is_empty() || video_id.trim().is_empty() {
            return Ok(None);
        }
        self.with_conn(|conn| {
            conn.query_row(
                r#"
                SELECT * FROM downloads
                WHERE page_url = ?1
                  AND video_id = ?2
                  AND kind = ?3
                  AND status IN ('expired', 'failed', 'paused')
                ORDER BY updated_at DESC
                LIMIT 1
                "#,
                params![page_url, video_id, kind.as_str()],
                row_to_download_record,
            )
            .optional()
            .map_err(QueueError::from)
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn reattach_download(
        &self,
        id: &str,
        url: &str,
        fallback_url: Option<&str>,
        headers_json: &str,
        pair_id: Option<&str>,
        pair_role: Option<PairRole>,
        pair_total: Option<u8>,
        quality: Option<&str>,
    ) -> Result<DownloadRecord, QueueError> {
        let now = current_time_millis();
        self.with_conn(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let updated = tx.execute(
                r#"
                UPDATE downloads
                SET url = ?1,
                    active_url = ?1,
                    fallback_url = ?2,
                    headers_json = ?3,
                    pair_id = COALESCE(?4, pair_id),
                    pair_role = COALESCE(?5, pair_role),
                    pair_total = COALESCE(?6, pair_total),
                    quality = COALESCE(?7, quality),
                    status = 'queued',
                    error_code = NULL,
                    error_message = NULL,
                    updated_at = ?8
                WHERE id = ?9
                "#,
                params![
                    url,
                    fallback_url,
                    headers_json,
                    pair_id,
                    pair_role.map(|r| r.as_str()),
                    pair_total.map(|t| t as i64),
                    quality,
                    now,
                    id,
                ],
            )?;
            if updated == 0 {
                return Err(QueueError::NotFound(id.to_string()));
            }
            let rec = tx.query_row(
                "SELECT * FROM downloads WHERE id = ?1",
                params![id],
                row_to_download_record,
            )?;
            tx.commit()?;
            Ok(rec)
        })
    }

    pub fn get_pair_tracks(&self, pair_id: &str) -> Result<Vec<DownloadRecord>, QueueError> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT * FROM downloads WHERE pair_id = ?1 ORDER BY created_at ASC",
            )?;
            let rows = stmt.query_map(params![pair_id], row_to_download_record)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    pub fn update_status(
        &self,
        id: &str,
        status: DownloadStatus,
        error_code: Option<&str>,
        error_message: Option<&str>,
    ) -> Result<(), QueueError> {
        let now = current_time_millis();
        self.with_conn(|conn| {
            let updated = conn.execute(
                r#"
                UPDATE downloads
                SET status = ?1,
                    error_code = ?2,
                    error_message = ?3,
                    updated_at = ?4
                WHERE id = ?5
                "#,
                params![status.as_str(), error_code, error_message, now, id],
            )?;
            if updated == 0 {
                return Err(QueueError::NotFound(id.to_string()));
            }
            Ok(())
        })
    }

    pub fn update_active_url(&self, id: &str, active_url: &str) -> Result<(), QueueError> {
        let now = current_time_millis();
        self.with_conn(|conn| {
            conn.execute(
                "UPDATE downloads SET active_url = ?1, updated_at = ?2 WHERE id = ?3",
                params![active_url, now, id],
            )?;
            Ok(())
        })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn set_probe_result_and_parts(
        &self,
        id: &str,
        active_url: &str,
        total_bytes: Option<u64>,
        etag: Option<&str>,
        last_modified: Option<&str>,
        supports_ranges: bool,
        parts: &[PartSpec],
    ) -> Result<(), QueueError> {
        let now = current_time_millis();
        self.with_conn(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                r#"
                UPDATE downloads
                SET active_url = ?1,
                    total_bytes = ?2,
                    etag = ?3,
                    last_modified = ?4,
                    supports_ranges = ?5,
                    updated_at = ?6
                WHERE id = ?7
                "#,
                params![
                    active_url,
                    total_bytes.map(|v| v as i64),
                    etag,
                    last_modified,
                    if supports_ranges { 1i64 } else { 0i64 },
                    now,
                    id,
                ],
            )?;
            tx.execute("DELETE FROM download_parts WHERE download_id = ?1", params![id])?;
            for part in parts {
                let status = if part.is_completed() {
                    PartStatus::Completed
                } else {
                    PartStatus::Pending
                };
                tx.execute(
                    r#"
                    INSERT INTO download_parts (
                        download_id, part_index, start_byte, end_byte, current_byte, status
                    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                    "#,
                    params![
                        id,
                        part.part_index as i64,
                        part.start_byte as i64,
                        part.end_byte as i64,
                        part.current_byte as i64,
                        status.as_str(),
                    ],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
    }

    pub fn reset_download_for_restart(&self, id: &str) -> Result<(), QueueError> {
        let now = current_time_millis();
        self.with_conn(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                r#"
                UPDATE downloads
                SET downloaded_bytes = 0,
                    etag = NULL,
                    last_modified = NULL,
                    supports_ranges = 0,
                    updated_at = ?1
                WHERE id = ?2
                "#,
                params![now, id],
            )?;
            tx.execute("DELETE FROM download_parts WHERE download_id = ?1", params![id])?;
            tx.commit()?;
            Ok(())
        })
    }

    pub fn mark_download_completed(
        &self,
        id: &str,
        total_bytes: u64,
        active_url: Option<&str>,
        etag: Option<&str>,
        last_modified: Option<&str>,
        supports_ranges: bool,
    ) -> Result<(), QueueError> {
        let now = current_time_millis();
        self.with_conn(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                r#"
                UPDATE downloads
                SET status = 'completed',
                    total_bytes = ?1,
                    downloaded_bytes = ?1,
                    -- Captured request headers (Cookie, Authorization...) are only needed
                    -- while downloading; do not keep session credentials at rest.
                    headers_json = '{}',
                    active_url = COALESCE(?2, active_url),
                    etag = COALESCE(?3, etag),
                    last_modified = COALESCE(?4, last_modified),
                    supports_ranges = ?5,
                    error_code = NULL,
                    error_message = NULL,
                    updated_at = ?6
                WHERE id = ?7
                "#,
                params![
                    total_bytes as i64,
                    active_url,
                    etag,
                    last_modified,
                    if supports_ranges { 1i64 } else { 0i64 },
                    now,
                    id,
                ],
            )?;
            tx.execute(
                r#"
                UPDATE download_parts
                SET current_byte = end_byte + 1,
                    status = 'completed'
                WHERE download_id = ?1
                "#,
                params![id],
            )?;
            tx.commit()?;
            Ok(())
        })
    }

    pub fn update_muxed_output(
        &self,
        id: &str,
        file_path: &str,
        merged_size: u64,
    ) -> Result<(), QueueError> {
        let now = current_time_millis();
        self.with_conn(|conn| {
            let updated = conn.execute(
                r#"
                UPDATE downloads
                SET status = 'completed',
                    file_path = ?1,
                    total_bytes = ?2,
                    downloaded_bytes = ?2,
                    error_code = NULL,
                    error_message = NULL,
                    updated_at = ?3
                WHERE id = ?4
                "#,
                params![file_path, merged_size as i64, now, id],
            )?;
            if updated == 0 {
                return Err(QueueError::NotFound(id.to_string()));
            }
            Ok(())
        })
    }

    pub fn flush_progress(
        &self,
        id: &str,
        downloaded_bytes: u64,
        parts: &[PartSpec],
    ) -> Result<(), QueueError> {
        let now = current_time_millis();
        self.with_conn(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "UPDATE downloads SET downloaded_bytes = ?1, updated_at = ?2 WHERE id = ?3",
                params![downloaded_bytes as i64, now, id],
            )?;
            for part in parts {
                let status = if part.is_completed() {
                    PartStatus::Completed
                } else {
                    PartStatus::Downloading
                };
                tx.execute(
                    r#"
                    INSERT INTO download_parts (
                        download_id, part_index, start_byte, end_byte, current_byte, status
                    ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                    ON CONFLICT(download_id, part_index) DO UPDATE SET
                        end_byte = excluded.end_byte,
                        current_byte = excluded.current_byte,
                        status = excluded.status
                    "#,
                    params![
                        id,
                        part.part_index as i64,
                        part.start_byte as i64,
                        part.end_byte as i64,
                        part.current_byte as i64,
                        status.as_str(),
                    ],
                )?;
            }
            tx.commit()?;
            Ok(())
        })?;
        self.flush_count.fetch_add(1, Ordering::Relaxed);
        Ok(())
    }

    /// Atomically applies a work-stealing split inside a single `BEGIN IMMEDIATE ... COMMIT`
    /// transaction: shrinks the victim's `end_byte` and inserts the stolen `part_index`.
    pub fn apply_work_steal_split(
        &self,
        download_id: &str,
        split: &PartSplitEvent,
    ) -> Result<(), QueueError> {
        self.with_conn(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let updated = tx.execute(
                r#"
                UPDATE download_parts
                SET end_byte = ?1
                WHERE download_id = ?2 AND part_index = ?3
                "#,
                params![
                    split.victim_new_end as i64,
                    download_id,
                    split.victim_part_index as i64,
                ],
            )?;
            if updated == 0 {
                return Err(QueueError::InvalidState(format!(
                    "victim part {} missing for download {}",
                    split.victim_part_index, download_id
                )));
            }
            tx.execute(
                r#"
                INSERT INTO download_parts (
                    download_id, part_index, start_byte, end_byte, current_byte, status
                ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                ON CONFLICT(download_id, part_index) DO UPDATE SET
                    start_byte = excluded.start_byte,
                    end_byte = excluded.end_byte,
                    current_byte = MAX(download_parts.current_byte, excluded.current_byte),
                    status = CASE
                        WHEN download_parts.status = 'completed' THEN 'completed'
                        ELSE excluded.status
                    END
                "#,
                params![
                    download_id,
                    split.new_part_index as i64,
                    split.new_start as i64,
                    split.new_end as i64,
                    split.new_start as i64,
                    PartStatus::Downloading.as_str(),
                ],
            )?;
            tx.commit()?;
            Ok(())
        })
    }

    pub fn get_parts(&self, download_id: &str) -> Result<Vec<PartView>, QueueError> {
        self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT part_index, start_byte, end_byte, current_byte, status FROM download_parts WHERE download_id = ?1 ORDER BY part_index ASC",
            )?;
            let rows = stmt.query_map(params![download_id], row_to_part_view)?;
            let mut out = Vec::new();
            for row in rows {
                out.push(row?);
            }
            Ok(out)
        })
    }

    pub fn get_part_specs(&self, download_id: &str) -> Result<Vec<PartSpec>, QueueError> {
        let views = self.get_parts(download_id)?;
        Ok(views
            .into_iter()
            .map(|p| PartSpec {
                part_index: p.part_index,
                start_byte: p.start_byte,
                end_byte: p.end_byte,
                current_byte: p.current_byte,
            })
            .collect())
    }

    pub fn mark_part_completed(
        &self,
        download_id: &str,
        part_index: usize,
        final_cursor: u64,
    ) -> Result<(), QueueError> {
        self.with_conn(|conn| {
            conn.execute(
                r#"
                UPDATE download_parts
                SET current_byte = ?1,
                    status = 'completed'
                WHERE download_id = ?2 AND part_index = ?3
                "#,
                params![final_cursor as i64, download_id, part_index as i64],
            )?;
            Ok(())
        })
    }

    pub fn delete_download(&self, id: &str) -> Result<Option<DownloadRecord>, QueueError> {
        self.with_conn(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let existing = tx
                .query_row(
                    "SELECT * FROM downloads WHERE id = ?1",
                    params![id],
                    row_to_download_record,
                )
                .optional()?;
            if existing.is_some() {
                tx.execute("DELETE FROM downloads WHERE id = ?1", params![id])?;
            }
            tx.commit()?;
            Ok(existing)
        })
    }

    pub fn pause_stale_active_downloads(&self) -> Result<usize, QueueError> {
        let now = current_time_millis();
        self.with_conn(|conn| {
            let changed = conn.execute(
                r#"
                UPDATE downloads
                SET status = 'paused',
                    updated_at = ?1
                WHERE status IN ('probing', 'downloading', 'muxing', 'queued')
                "#,
                params![now],
            )?;
            Ok(changed)
        })
    }

    pub fn get_settings(&self) -> Result<Settings, QueueError> {
        self.with_conn(|conn| {
            let mut settings = Settings::default();
            let mut stmt = conn.prepare("SELECT key, value_json FROM settings")?;
            let rows = stmt.query_map([], |row| {
                Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
            })?;
            for row in rows {
                let (key, val) = row?;
                match key.as_str() {
                    "download_dir" => {
                        if let Ok(v) = serde_json::from_str::<String>(&val) {
                            settings.download_dir = v;
                        }
                    }
                    "max_concurrent_downloads" => {
                        if let Ok(v) = serde_json::from_str::<usize>(&val) {
                            settings.max_concurrent_downloads = v.max(1);
                        }
                    }
                    "parts_per_download" => {
                        if let Ok(v) = serde_json::from_str::<usize>(&val) {
                            settings.parts_per_download = v.max(1);
                        }
                    }
                    "ffmpeg_path" => {
                        if let Ok(v) = serde_json::from_str::<Option<String>>(&val) {
                            settings.ffmpeg_path = v;
                        }
                    }
                    "server_port" => {
                        if let Ok(v) = serde_json::from_str::<u16>(&val) {
                            settings.server_port = v;
                        }
                    }
                    "allowed_extension_ids" => {
                        if let Ok(v) = serde_json::from_str::<Vec<String>>(&val) {
                            settings.allowed_extension_ids = v;
                        }
                    }
                    "max_retries_per_part" => {
                        if let Ok(v) = serde_json::from_str::<usize>(&val) {
                            settings.max_retries_per_part = v;
                        }
                    }
                    _ => {}
                }
            }
            Ok(settings)
        })
    }

    pub fn save_settings(&self, settings: &Settings) -> Result<(), QueueError> {
        let entries: [(&str, String); 7] = [
            ("download_dir", serde_json::to_string(&settings.download_dir)?),
            (
                "max_concurrent_downloads",
                serde_json::to_string(&settings.max_concurrent_downloads.max(1))?,
            ),
            (
                "parts_per_download",
                serde_json::to_string(&settings.parts_per_download.max(1))?,
            ),
            ("ffmpeg_path", serde_json::to_string(&settings.ffmpeg_path)?),
            ("server_port", serde_json::to_string(&settings.server_port)?),
            (
                "allowed_extension_ids",
                serde_json::to_string(&settings.allowed_extension_ids)?,
            ),
            (
                "max_retries_per_part",
                serde_json::to_string(&settings.max_retries_per_part)?,
            ),
        ];

        self.with_conn(|conn| {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            for (k, v) in &entries {
                tx.execute(
                    r#"
                    INSERT INTO settings (key, value_json) VALUES (?1, ?2)
                    ON CONFLICT(key) DO UPDATE SET value_json = excluded.value_json
                    "#,
                    params![k, v],
                )?;
            }
            tx.commit()?;
            Ok(())
        })
    }
}

fn row_to_download_record(row: &Row<'_>) -> rusqlite::Result<DownloadRecord> {
    let kind_str: String = row.get("kind")?;
    let pair_role_str: Option<String> = row.get("pair_role")?;
    let status_str: String = row.get("status")?;
    let pair_total_i: Option<i64> = row.get("pair_total")?;
    let total_bytes_i: Option<i64> = row.get("total_bytes")?;
    let downloaded_bytes_i: i64 = row.get("downloaded_bytes")?;
    let supports_ranges_i: i64 = row.get("supports_ranges")?;

    let kind = MediaKind::from_db_str(&kind_str).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(
            0,
            rusqlite::types::Type::Text,
            Box::new(e),
        )
    })?;
    let pair_role = match pair_role_str {
        Some(s) => Some(PairRole::from_db_str(&s).map_err(|e| {
            rusqlite::Error::FromSqlConversionFailure(
                0,
                rusqlite::types::Type::Text,
                Box::new(e),
            )
        })?),
        None => None,
    };
    let status = DownloadStatus::from_db_str(&status_str).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(
            0,
            rusqlite::types::Type::Text,
            Box::new(e),
        )
    })?;

    Ok(DownloadRecord {
        id: row.get("id")?,
        url: row.get("url")?,
        active_url: row.get("active_url")?,
        fallback_url: row.get("fallback_url")?,
        headers_json: row.get("headers_json")?,
        title: row.get("title")?,
        kind,
        pair_id: row.get("pair_id")?,
        pair_role,
        pair_total: pair_total_i.and_then(|v| u8::try_from(v).ok()),
        page_url: row.get("page_url")?,
        video_id: row.get("video_id")?,
        quality: row.get("quality")?,
        status,
        total_bytes: total_bytes_i.and_then(|v| u64::try_from(v).ok()),
        downloaded_bytes: u64::try_from(downloaded_bytes_i).unwrap_or(0),
        etag: row.get("etag")?,
        last_modified: row.get("last_modified")?,
        supports_ranges: supports_ranges_i != 0,
        file_path: row.get("file_path")?,
        error_code: row.get("error_code")?,
        error_message: row.get("error_message")?,
        created_at: row.get("created_at")?,
        updated_at: row.get("updated_at")?,
    })
}

fn row_to_part_view(row: &Row<'_>) -> rusqlite::Result<PartView> {
    let status_str: String = row.get("status")?;
    let status = PartStatus::from_db_str(&status_str).map_err(|e| {
        rusqlite::Error::FromSqlConversionFailure(
            0,
            rusqlite::types::Type::Text,
            Box::new(e),
        )
    })?;
    let part_index_i: i64 = row.get("part_index")?;
    let start_byte_i: i64 = row.get("start_byte")?;
    let end_byte_i: i64 = row.get("end_byte")?;
    let current_byte_i: i64 = row.get("current_byte")?;

    Ok(PartView {
        part_index: usize::try_from(part_index_i).unwrap_or(0),
        start_byte: u64::try_from(start_byte_i).unwrap_or(0),
        end_byte: u64::try_from(end_byte_i).unwrap_or(0),
        current_byte: u64::try_from(current_byte_i).unwrap_or(0),
        status,
    })
}
