use std::fs;
use std::io;
use std::path::PathBuf;
use std::time::Duration;

use bs_core::{HistoryEntry, HistoryQuery, HistoryRetention, HistorySourceKind, NewHistoryEntry};
use rusqlite::{
    Connection, ErrorCode, OptionalExtension, TransactionBehavior, named_params, params,
};
use uuid::Uuid;

use crate::{AppDataPaths, StorageError};

const COLUMNS: &str =
    "id, created_at_utc, source_kind, source_app, source_language, target_language,
    source_text, translated_text, translation_model, ocr_engine, latency_ms, result_file_path";
const CONTENT_SCHEMA: &str = "
    CREATE TABLE IF NOT EXISTS translation_history(
        id TEXT PRIMARY KEY NOT NULL, created_at_utc INTEGER NOT NULL, source_kind TEXT NOT NULL,
        source_app TEXT, source_language TEXT NOT NULL, target_language TEXT NOT NULL,
        source_text TEXT NOT NULL, translated_text TEXT NOT NULL, translation_model TEXT NOT NULL,
        ocr_engine TEXT, latency_ms INTEGER NOT NULL, result_file_path TEXT
    );
    CREATE INDEX IF NOT EXISTS history_by_date ON translation_history(created_at_utc DESC);
";
const FTS_SCHEMA: &str = "
    CREATE VIRTUAL TABLE IF NOT EXISTS translation_history_fts USING fts5(
        source_text, translated_text, translation_model, source_app,
        content='translation_history', content_rowid='rowid'
    );
    CREATE TRIGGER IF NOT EXISTS history_insert AFTER INSERT ON translation_history BEGIN
        INSERT INTO translation_history_fts(rowid, source_text, translated_text, translation_model, source_app)
        VALUES(new.rowid, new.source_text, new.translated_text, new.translation_model, new.source_app);
    END;
    CREATE TRIGGER IF NOT EXISTS history_delete AFTER DELETE ON translation_history BEGIN
        INSERT INTO translation_history_fts(translation_history_fts, rowid, source_text, translated_text, translation_model, source_app)
        VALUES('delete', old.rowid, old.source_text, old.translated_text, old.translation_model, old.source_app);
    END;
    CREATE TRIGGER IF NOT EXISTS history_update AFTER UPDATE ON translation_history BEGIN
        INSERT INTO translation_history_fts(translation_history_fts, rowid, source_text, translated_text, translation_model, source_app)
        VALUES('delete', old.rowid, old.source_text, old.translated_text, old.translation_model, old.source_app);
        INSERT INTO translation_history_fts(rowid, source_text, translated_text, translation_model, source_app)
        VALUES(new.rowid, new.source_text, new.translated_text, new.translation_model, new.source_app);
    END;
";
const FTS_REBUILD: &str =
    "INSERT INTO translation_history_fts(translation_history_fts) VALUES ('rebuild')";
const FTS_CHECK: &str = "INSERT INTO translation_history_fts(translation_history_fts, rank) VALUES ('integrity-check', 1)";

pub struct SqliteHistoryStore {
    database: PathBuf,
}

impl SqliteHistoryStore {
    pub fn new(paths: &AppDataPaths) -> Self {
        Self {
            database: paths.history_db.clone(),
        }
    }

    fn connect(&self) -> Result<Connection, StorageError> {
        let connection = Connection::open(&self.database)?;
        connection.busy_timeout(Duration::from_millis(5000))?;
        Ok(connection)
    }

    pub fn initialize(&self) -> Result<(), StorageError> {
        if let Some(parent) = self
            .database
            .parent()
            .filter(|path| !path.as_os_str().is_empty())
        {
            fs::create_dir_all(parent)?;
        }
        let mut connection = self.connect()?;
        let mode: String =
            connection.query_row("PRAGMA journal_mode = WAL", [], |row| row.get(0))?;
        if !mode.eq_ignore_ascii_case("wal") {
            return Err(io::Error::other("SQLite did not enable WAL mode").into());
        }
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        tx.execute_batch(CONTENT_SCHEMA)?;
        let exists = tx.query_row(
            "SELECT 1 FROM sqlite_schema WHERE type = 'table' AND name = 'translation_history_fts'",
            [], |_| Ok(()),
        ).optional()?.is_some();
        let check = tx
            .execute_batch(FTS_SCHEMA)
            .and_then(|()| tx.execute(if exists { FTS_CHECK } else { FTS_REBUILD }, []));
        if let Err(error) = check {
            if !matches!(
                error.sqlite_error_code(),
                Some(ErrorCode::Unknown | ErrorCode::DatabaseCorrupt | ErrorCode::SchemaChanged)
            ) && !matches!(error, rusqlite::Error::SqlInputError { .. })
            {
                return Err(error.into());
            }
            tx.rollback()?;
            return self.rebuild_fts();
        }
        tx.commit()?;
        Ok(())
    }

    fn rebuild_fts(&self) -> Result<(), StorageError> {
        // A failed integrity check can leave the connection's FTS module in a
        // corrupt state. Open a fresh connection before running the repair DDL.
        let mut connection = self.connect()?;
        connection.execute_batch("PRAGMA writable_schema = ON;")?;
        let tx = connection.transaction_with_behavior(TransactionBehavior::Immediate)?;
        // Allow DROP to disconnect an FTS table with missing shadow tables.
        tx.execute_batch(
            "
            DROP TRIGGER IF EXISTS history_insert;
            DROP TRIGGER IF EXISTS history_delete;
            DROP TRIGGER IF EXISTS history_update;
            DROP TABLE IF EXISTS translation_history_fts;
            PRAGMA writable_schema = RESET;
        ",
        )?;
        tx.execute_batch(CONTENT_SCHEMA)?;
        tx.execute_batch(FTS_SCHEMA)?;
        tx.execute(FTS_REBUILD, [])?;
        tx.commit()?;
        Ok(())
    }

    pub fn record(
        &self,
        entry: &NewHistoryEntry,
        retention: HistoryRetention,
        now_utc_ms: i64,
    ) -> Result<Option<String>, StorageError> {
        self.record_with_id(Uuid::new_v4(), entry, retention, now_utc_ms)
    }

    /// Reserve the same identifier for a pending write and a subsequent export.
    pub fn record_with_id(
        &self,
        id: Uuid,
        entry: &NewHistoryEntry,
        retention: HistoryRetention,
        now_utc_ms: i64,
    ) -> Result<Option<String>, StorageError> {
        if retention == HistoryRetention::Off {
            return Ok(None);
        }
        self.record_batch([(id, entry, now_utc_ms)], retention)?;
        Ok(Some(id.to_string()))
    }

    /// Consecutive writes share one durable commit. The caller keeps intervening
    /// reads, exports, deletes and retention changes outside this transaction.
    pub fn record_batch<'a>(
        &self,
        entries: impl IntoIterator<Item = (Uuid, &'a NewHistoryEntry, i64)>,
        retention: HistoryRetention,
    ) -> Result<(), StorageError> {
        if retention == HistoryRetention::Off {
            return Ok(());
        }
        let mut connection = self.connect()?;
        let tx = connection.transaction()?;
        {
            let mut statement = tx.prepare(
                &format!("INSERT INTO translation_history ({COLUMNS}) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)"),
            )?;
            for (id, entry, now_utc_ms) in entries {
                let result_path = entry
                    .result_file_path
                    .as_ref()
                    .map(|path| {
                        path.to_str().ok_or_else(|| {
                            io::Error::new(io::ErrorKind::InvalidInput, "result path is not UTF-8")
                        })
                    })
                    .transpose()?;
                statement.execute(params![
                    id.to_string(),
                    now_utc_ms,
                    source_kind_name(entry.source_kind),
                    entry.source_app,
                    entry.source_language,
                    entry.target_language,
                    entry.source_text,
                    entry.translated_text,
                    entry.translation_model,
                    entry.ocr_engine_name,
                    entry.latency_ms,
                    result_path
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn search(&self, query: &HistoryQuery) -> Result<Vec<HistoryEntry>, StorageError> {
        let term = query
            .search
            .as_deref()
            .unwrap_or_default()
            .replace('\0', "");
        let term = term.trim();
        let kind = query.source_kind.map(source_kind_name);
        let (fts, substring) = if term.is_empty() {
            (None, None)
        } else if needs_literal_search(term) {
            let literal = term
                .replace('!', "!!")
                .replace('%', "!%")
                .replace('_', "!_");
            (None, Some(format!("%{literal}%")))
        } else {
            // Quote the entire phrase. Add a prefix only when the query ends in a word,
            // so a search such as C++ cannot expand the token C into Code or Capture.
            let suffix = if term.ends_with(char::is_alphanumeric) {
                "*"
            } else {
                ""
            };
            (
                Some(format!("\"{}\"{suffix}", term.replace('"', "\"\""))),
                None,
            )
        };
        let sql = format!(
            "SELECT {COLUMNS} FROM translation_history
             WHERE (:kind IS NULL OR source_kind = :kind)
               AND (:fts IS NULL OR rowid IN (
                   SELECT rowid FROM translation_history_fts WHERE translation_history_fts MATCH :fts
               ))
               AND (:substring IS NULL OR source_text LIKE :substring ESCAPE '!'
                   OR translated_text LIKE :substring ESCAPE '!' OR translation_model LIKE :substring ESCAPE '!'
                   OR source_app LIKE :substring ESCAPE '!')
             ORDER BY created_at_utc DESC, rowid DESC LIMIT :limit OFFSET :offset"
        );
        let connection = self.connect()?;
        let mut statement = connection.prepare(&sql)?;
        let rows = statement.query_map(
            named_params! {
                ":kind": kind, ":fts": fts, ":substring": substring,
                ":limit": i64::try_from(query.limit).unwrap_or(i64::MAX),
                ":offset": i64::try_from(query.offset).unwrap_or(i64::MAX),
            },
            |row| {
                Ok(HistoryEntry {
                    id: row.get(0)?,
                    created_at_utc_ms: row.get(1)?,
                    content: NewHistoryEntry {
                        source_kind: parse_source_kind(&row.get::<_, String>(2)?),
                        source_app: row.get(3)?,
                        source_language: row.get(4)?,
                        target_language: row.get(5)?,
                        source_text: row.get(6)?,
                        translated_text: row.get(7)?,
                        translation_model: row.get(8)?,
                        ocr_engine_name: row.get(9)?,
                        latency_ms: row.get(10)?,
                        result_file_path: row.get::<_, Option<String>>(11)?.map(PathBuf::from),
                    },
                })
            },
        )?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn set_result_file(&self, id: &str, path: &std::path::Path) -> Result<(), StorageError> {
        let path = path.to_str().ok_or(StorageError::InvalidExportPath)?;
        self.connect()?.execute(
            "UPDATE translation_history SET result_file_path = ? WHERE id = ?",
            params![path, id],
        )?;
        Ok(())
    }

    pub fn delete(&self, id: &str) -> Result<bool, StorageError> {
        Ok(self
            .connect()?
            .execute("DELETE FROM translation_history WHERE id = ?", [id])?
            > 0)
    }

    pub fn clear_all(&self) -> Result<usize, StorageError> {
        Ok(self
            .connect()?
            .execute("DELETE FROM translation_history", [])?)
    }

    pub fn purge_expired(
        &self,
        retention: HistoryRetention,
        now_utc_ms: i64,
    ) -> Result<usize, StorageError> {
        let Some(cutoff) = retention.cutoff_utc_ms(now_utc_ms) else {
            return Ok(0);
        };
        Ok(self.connect()?.execute(
            "DELETE FROM translation_history WHERE created_at_utc < ?",
            [cutoff],
        )?)
    }
}

fn source_kind_name(kind: HistorySourceKind) -> &'static str {
    // Match the archived history table's source codes.
    match kind {
        HistorySourceKind::Capture => "Capture",
        HistorySourceKind::IoText => "IoText",
        HistorySourceKind::IoImage => "IoImage",
        HistorySourceKind::IoDocument => "IoDocument",
        HistorySourceKind::Selection => "Selection",
    }
}

fn parse_source_kind(value: &str) -> HistorySourceKind {
    match value {
        "Capture" => HistorySourceKind::Capture,
        "IoImage" => HistorySourceKind::IoImage,
        "IoDocument" => HistorySourceKind::IoDocument,
        "Selection" => HistorySourceKind::Selection,
        _ => HistorySourceKind::IoText,
    }
}

fn needs_literal_search(term: &str) -> bool {
    // unicode61 treats consecutive Han characters as a token. Support substring searches
    // within such runs, as well as queries made entirely of punctuation.
    term.chars().any(|ch| {
        matches!(ch as u32,
            0x3040..=0x9fff | 0xac00..=0xd7af | 0xf900..=0xfaff | 0x20000..=0x323af
        )
    }) || !term.chars().any(char::is_alphanumeric)
}
