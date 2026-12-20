//! Disposable, per-source SQLite metadata. Call from a blocking task, never
//! inside a network await or a UI callback. No SSH, Tauri or credential storage.
#![forbid(unsafe_code)]

mod model;
mod policy;
mod schema;
mod storage;
mod sync;
#[cfg(test)]
mod tests;

pub use model::{Identity, Metadata, Record};
pub use policy::{CacheMode, CachePolicy, CacheStats};
use rusqlite::{params, Connection, ErrorCode, OptionalExtension, TransactionBehavior};
use std::{fs::File, path::Path, sync::Arc};
pub use sync::{Coverage, Scan, ScanCancel, SyncReport};

pub type Result<T> = std::result::Result<T, Error>;

/// Stable categories only. Never expose local paths, SQL or bound values.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("invalid cache input")]
    InvalidInput,
    #[error("unsafe cache storage path")]
    UnsafePath,
    #[error("cache belongs to another source or binding")]
    IdentityMismatch,
    #[error("unsupported cache schema")]
    UnsupportedSchema,
    #[error("cache is busy")]
    Busy,
    #[error("cache is corrupt")]
    Corrupt,
    #[error("scan cancelled")]
    Cancelled,
    #[error("scan has been superseded or belongs to another cache")]
    StaleScan,
    #[error("cache storage unavailable")]
    Storage,
}

impl From<rusqlite::Error> for Error {
    fn from(error: rusqlite::Error) -> Self {
        match error.sqlite_error_code() {
            Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked) => Self::Busy,
            Some(ErrorCode::DatabaseCorrupt | ErrorCode::NotADatabase) => Self::Corrupt,
            _ => Self::Storage,
        }
    }
}

pub struct Cache {
    // Drop the SQLite connection before releasing the per-source file lock.
    db: Connection,
    _lease: File,
    hot: policy::HotCache,
    current: Option<Arc<std::sync::atomic::AtomicBool>>,
}

impl Cache {
    /// app_data must be an existing trusted, private application directory.
    pub fn open(app_data: &Path, identity: &Identity) -> Result<Self> {
        Self::open_with_policy(app_data, identity, CachePolicy::default())
    }

    pub fn open_with_policy(
        app_data: &Path,
        identity: &Identity,
        policy: CachePolicy,
    ) -> Result<Self> {
        policy.validate()?;
        let (lease, path, fresh) = storage::acquire(app_data, identity)?;
        let db = schema::open(&path, fresh, identity)?;
        let mut cache = Self {
            hot: policy::HotCache::default(),
            db,
            _lease: lease,
            current: None,
        };
        cache.set_policy(policy)?;
        Ok(cache)
    }

    /// Only files visible in the last committed snapshot, excluding held rows.
    pub fn file_count(&self) -> Result<usize> {
        Ok(self.db.query_row(
            "SELECT count(*) FROM session_files
             WHERE relative_path NOT IN (SELECT relative_path FROM unobserved)",
            [],
            |r| r.get(0),
        )?)
    }

    /// One short, all-or-nothing write. None explicitly invalidates any old
    /// metadata, including when an updated file has not yet been parsed.
    /// For explicit local writes only. Async scan jobs must use store_metadata.
    pub fn put_batch(&mut self, records: &[Record]) -> Result<()> {
        self.write_records(records, None)?;
        self.current = None;
        Ok(())
    }

    fn write_records(&mut self, records: &[Record], report: Option<&SyncReport>) -> Result<()> {
        for item in records {
            item.validate()?;
            if item
                .metadata
                .as_ref()
                .is_some_and(|m| m.parser_version != self.hot.policy.parser_version)
            {
                return Err(Error::InvalidInput);
            }
            if report.is_some() && item.metadata.is_none() {
                return Err(Error::InvalidInput);
            }
        }
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        {
            let mut file = tx.prepare(
                "INSERT INTO session_files(relative_path, file_size, modified_at)
                 VALUES (?1, ?2, ?3) ON CONFLICT(relative_path) DO UPDATE
                 SET file_size=excluded.file_size, modified_at=excluded.modified_at",
            )?;
            let mut matches = tx.prepare(
                "SELECT 1 FROM session_files WHERE relative_path=?1 AND file_size=?2
                 AND modified_at=?3 AND NOT EXISTS (SELECT 1 FROM unobserved WHERE relative_path=?1)",
            )?;
            let mut clear = tx.prepare("DELETE FROM session_metadata WHERE relative_path=?1")?;
            let mut meta = tx.prepare(
                "INSERT INTO session_metadata
                 (relative_path, parser_version, session_id, project_path, prefix_length, prefix_sha256)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
            )?;
            let mut preview =
                tx.prepare("INSERT INTO session_previews(relative_path, preview) VALUES (?1, ?2)")?;
            for entry in records {
                let version = params![entry.relative_path, entry.file_size, entry.modified_at];
                if let Some(report) = report {
                    report.check_cancelled()?;
                    if !matches.exists(version)? {
                        return Err(Error::StaleScan);
                    }
                } else {
                    file.execute(version)?;
                    tx.execute(
                        "DELETE FROM helper_revisions WHERE relative_path=?1",
                        [&entry.relative_path],
                    )?;
                }
                clear.execute([&entry.relative_path])?;
                if let Some(m) = &entry.metadata {
                    meta.execute(params![
                        entry.relative_path,
                        m.parser_version,
                        m.session_id,
                        m.project_path,
                        m.prefix_length,
                        m.prefix_sha256,
                    ])?;
                    if let Some(text) = self.hot.policy.preview(m.preview.as_deref()) {
                        preview.execute(params![entry.relative_path, text])?;
                    }
                }
            }
        }
        if let Some(report) = report {
            report.check_cancelled()?;
        }
        tx.commit()?;
        for entry in records {
            self.hot.remove(&entry.relative_path);
        }
        Ok(())
    }

    /// A cache hit is a candidate, not proof of current remote access or version.
    pub fn get(&self, relative_path: &str) -> Result<Option<Record>> {
        model::validate_path(relative_path)?;
        let item = self
            .db
            .prepare_cached(
                "SELECT f.file_size, f.modified_at, m.parser_version, m.session_id,
             m.project_path, m.prefix_length, m.prefix_sha256, p.preview
             FROM session_files f LEFT JOIN session_metadata m USING(relative_path)
             LEFT JOIN session_previews p ON p.relative_path=m.relative_path
             WHERE f.relative_path=?1 AND NOT EXISTS (SELECT 1 FROM unobserved WHERE relative_path=?1)",
            )?
            .query_row(
                [relative_path],
                |row| {
                    let metadata = match row.get::<_, Option<u32>>(2)? {
                        None => None,
                        Some(parser_version) => Some(Metadata {
                            parser_version,
                            session_id: row.get(3)?,
                            project_path: row.get(4)?,
                            prefix_length: row.get(5)?,
                            prefix_sha256: row.get(6)?,
                            preview: self.hot.policy.preview(row.get::<_, Option<String>>(7)?.as_deref()),
                        }),
                    };
                    Ok(Record {
                        relative_path: relative_path.to_owned(),
                        file_size: row.get(0)?,
                        modified_at: row.get(1)?,
                        metadata,
                    })
                },
            )
            .optional()?;
        if let Some(row) = &item {
            row.validate().map_err(|_| Error::Corrupt)?;
        }
        Ok(item)
    }

    pub fn remove(&mut self, relative_path: &str) -> Result<bool> {
        model::validate_path(relative_path)?;
        let removed = self.db.execute(
            "DELETE FROM session_files WHERE relative_path=?1",
            [relative_path],
        )? == 1;
        if removed {
            self.hot.remove(relative_path);
            self.current = None;
        }
        Ok(removed)
    }
}
