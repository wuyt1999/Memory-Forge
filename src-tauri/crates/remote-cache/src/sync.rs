//! File inventory reconciliation. Collect verified observations outside SQLite.
//! Only a successfully finished walk may be committed, never a failed request.
use crate::{model, Cache, Error, Result};
use rusqlite::{params, Transaction, TransactionBehavior};
use std::{
    collections::BTreeMap,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
};

// Match the transport's inventory bounds, including for offline callers.
const MAX_FILES: usize = 100_000;
const MAX_PATH_BYTES: usize = 16 * 1024 * 1024;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Coverage {
    Complete,
    /// At least one subtree could not be listed. No absence counts as a deletion.
    Partial,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Stamp {
    size: u64,
    modified: u32,
    revision: Option<[u8; 32]>,
}

/// One-shot capability scoped to a single Cache instance and scan attempt.
pub struct Scan {
    token: Arc<AtomicBool>,
    files: BTreeMap<String, Stamp>,
    path_bytes: usize,
    invalid: bool,
}

#[derive(Clone)]
pub struct ScanCancel(Arc<AtomicBool>);

impl ScanCancel {
    /// Cooperative cancellation up to the final check immediately before COMMIT.
    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }
}

impl Scan {
    pub fn cancellation(&self) -> ScanCancel {
        ScanCancel(self.token.clone())
    }

    fn check(&self) -> Result<()> {
        if self.token.load(Ordering::Acquire) {
            return Err(Error::Cancelled);
        }
        if self.invalid {
            return Err(Error::InvalidInput);
        }
        Ok(())
    }

    /// Reject the entire walk on a malformed or duplicate entry, even if the
    /// caller accidentally ignores the error and attempts a complete commit.
    pub fn observe(&mut self, relative_path: &str, size: u64, modified: u32) -> Result<()> {
        self.observe_stamp(
            relative_path,
            Stamp {
                size,
                modified,
                revision: None,
            },
        )
    }

    /// Digest includes the remote revision and nanosecond timestamp.
    pub fn observe_helper(
        &mut self,
        relative_path: &str,
        size: u64,
        modified: u32,
        revision: [u8; 32],
    ) -> Result<()> {
        self.observe_stamp(
            relative_path,
            Stamp {
                size,
                modified,
                revision: Some(revision),
            },
        )
    }

    fn observe_stamp(&mut self, relative_path: &str, stamp: Stamp) -> Result<()> {
        self.check()?;
        self.invalid = true;
        model::validate_path(relative_path)?;
        self.path_bytes += relative_path.len();
        if stamp.size > i64::MAX as u64
            || self.files.len() >= MAX_FILES
            || self.path_bytes > MAX_PATH_BYTES
            || self.files.insert(relative_path.to_owned(), stamp).is_some()
        {
            return Err(Error::InvalidInput);
        }
        self.invalid = false;
        Ok(())
    }
}

/// Only the caller that receives a successful commit gets a delta.
/// Paths are case sensitive. Do not emit them to logs or the UI.
pub struct SyncReport {
    token: Arc<AtomicBool>,
    pub generation: u64,
    pub coverage: Coverage,
    pub added: Vec<String>,
    pub modified: Vec<String>,
    pub reappeared: Vec<String>,
    pub unchanged: usize,
    /// Previously indexed paths that have not yet been parsed.
    pub pending: Vec<String>,
    pub missing: Vec<String>,
    pub removed: Vec<String>,
    pub unverified: usize,
}

impl SyncReport {
    pub(crate) fn check_cancelled(&self) -> Result<()> {
        if self.token.load(Ordering::Acquire) {
            return Err(Error::Cancelled);
        }
        Ok(())
    }

    pub fn needs_metadata(&self) -> impl Iterator<Item = &str> {
        self.added
            .iter()
            .chain(&self.modified)
            .chain(&self.reappeared)
            .chain(&self.pending)
            .map(String::as_str)
    }
}

impl Cache {
    pub fn generation(&self) -> Result<u64> {
        Ok(self.db.query_row(
            "SELECT generation FROM sync_state WHERE singleton=1",
            [],
            |r| r.get(0),
        )?)
    }

    /// Starting a newer walk supersedes the previous one, even if the newer
    /// attempt subsequently fails. Dropping a Scan abandons it without writes.
    pub fn begin_scan(&mut self) -> Scan {
        let token = Arc::new(AtomicBool::new(false));
        self.current = Some(token.clone());
        Scan {
            token,
            files: BTreeMap::new(),
            path_bytes: 0,
            invalid: false,
        }
    }

    pub fn commit_scan(&mut self, mut scan: Scan, coverage: Coverage) -> Result<SyncReport> {
        if !self
            .current
            .as_ref()
            .is_some_and(|token| Arc::ptr_eq(token, &scan.token))
        {
            return Err(Error::StaleScan);
        }
        self.current = None;
        scan.check()?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        let mut report = SyncReport {
            token: scan.token.clone(),
            generation: 0,
            coverage,
            added: vec![],
            modified: vec![],
            reappeared: vec![],
            unchanged: 0,
            pending: vec![],
            missing: vec![],
            removed: vec![],
            unverified: 0,
        };
        reconcile(&tx, &mut scan, &mut report)?;
        report.generation = tx.query_row(
            "UPDATE sync_state SET generation=generation+1
             WHERE singleton=1 AND generation<9223372036854775807 RETURNING generation",
            [],
            |row| row.get(0),
        )?;
        scan.check()?;
        tx.commit()?;
        self.hot.after_scan(&report);
        self.current = Some(scan.token);
        Ok(report)
    }

    /// Apply a parsed batch only to the still-current snapshot of this open
    /// cache. A generation number alone could collide across sources or reopens.
    pub fn store_metadata(&mut self, report: &SyncReport, records: &[crate::Record]) -> Result<()> {
        if !self
            .current
            .as_ref()
            .is_some_and(|token| Arc::ptr_eq(token, &report.token))
        {
            return Err(Error::StaleScan);
        }
        report.check_cancelled()?;
        self.write_records(records, Some(report))
    }
}

fn reconcile(tx: &Transaction<'_>, scan: &mut Scan, report: &mut SyncReport) -> Result<()> {
    let mut hidden = Vec::new();
    // Finish reading the old snapshot before mutating any table. No per-file
    // lookup, JSON parse, or remote request while the transaction is held.
    {
        let mut query = tx.prepare(
            "SELECT f.relative_path, f.file_size, f.modified_at, u.missing,
                    m.relative_path IS NOT NULL, h.digest
             FROM session_files f LEFT JOIN unobserved u USING(relative_path)
             LEFT JOIN session_metadata m USING(relative_path)
             LEFT JOIN helper_revisions h USING(relative_path) ORDER BY f.relative_path",
        )?;
        let mut rows = query.query([])?;
        while let Some(row) = rows.next()? {
            scan.check()?;
            let path: String = row.get(0)?;
            model::validate_path(&path).map_err(|_| Error::Corrupt)?;
            let previous: Option<bool> = row.get(3)?;
            if let Some(stamp) = scan.files.get(&path) {
                if previous.is_some() {
                    report.reappeared.push(path);
                } else if stamp.size != row.get::<_, u64>(1)?
                    || stamp.modified != row.get::<_, u32>(2)?
                    || stamp.revision != row.get::<_, Option<[u8; 32]>>(5)?
                {
                    report.modified.push(path);
                } else {
                    scan.files.remove(&path);
                    report.unchanged += 1;
                    if !row.get::<_, bool>(4)? {
                        report.pending.push(path);
                    }
                }
            } else if report.coverage == Coverage::Partial {
                report.unverified += 1;
                if previous.is_none() {
                    hidden.push(path);
                }
            } else if previous == Some(true) {
                report.removed.push(path);
            } else {
                report.missing.push(path);
            }
        }
    }

    let mut hide = tx.prepare(
        "INSERT INTO unobserved(relative_path, missing) VALUES (?1, ?2)
         ON CONFLICT(relative_path) DO UPDATE SET missing=excluded.missing",
    )?;
    for path in hidden.iter().chain(&report.missing) {
        scan.check()?;
        hide.execute(params![path, report.coverage == Coverage::Complete])?;
    }
    let mut delete = tx.prepare("DELETE FROM session_files WHERE relative_path=?1")?;
    for path in &report.removed {
        scan.check()?;
        delete.execute([path])?;
    }

    let mut forget = tx.prepare("DELETE FROM helper_revisions WHERE relative_path=?1")?;
    let mut remember =
        tx.prepare("INSERT INTO helper_revisions(relative_path,digest) VALUES (?1,?2)")?;
    let mut update =
        tx.prepare("UPDATE session_files SET file_size=?2, modified_at=?3 WHERE relative_path=?1")?;
    let mut clear = tx.prepare("DELETE FROM session_metadata WHERE relative_path=?1")?;
    let mut show = tx.prepare("DELETE FROM unobserved WHERE relative_path=?1")?;
    for path in report.modified.iter().chain(&report.reappeared) {
        scan.check()?;
        let stamp = scan.files.remove(path).ok_or(Error::Corrupt)?;
        update.execute(params![path, stamp.size, stamp.modified])?;
        clear.execute([path])?;
        forget.execute([path])?;
        if let Some(digest) = stamp.revision {
            remember.execute(params![path, digest])?;
        }
        show.execute([path])?;
    }
    let mut insert = tx.prepare(
        "INSERT INTO session_files(relative_path, file_size, modified_at) VALUES (?1,?2,?3)",
    )?;
    for (path, stamp) in &scan.files {
        scan.check()?;
        insert.execute(params![path, stamp.size, stamp.modified])?;
        if let Some(digest) = stamp.revision {
            remember.execute(params![path, digest])?;
        }
        report.added.push(path.clone());
    }
    Ok(())
}
