use crate::{Error, Identity, Result};
use rusqlite::{params, Connection, OpenFlags, TransactionBehavior};
use std::{path::Path, time::Duration};

const APPLICATION_ID: i32 = 0x4d465243; // MFRC
const VERSION: i32 = 4;

// Only Helper inventory has a stronger identity than size and whole seconds.
const REVISIONS: &str = "CREATE TABLE helper_revisions (
    relative_path TEXT PRIMARY KEY NOT NULL COLLATE BINARY
        REFERENCES session_files(relative_path) ON DELETE CASCADE,
    digest BLOB NOT NULL CHECK (length(digest) = 32)
) STRICT";

const PREVIEWS: &str = "CREATE TABLE session_previews (
    relative_path TEXT PRIMARY KEY NOT NULL COLLATE BINARY
        REFERENCES session_metadata(relative_path) ON DELETE CASCADE,
    preview TEXT NOT NULL CHECK (length(preview) BETWEEN 1 AND 120 AND instr(preview, char(0)) = 0)
) STRICT";

// Freeze v1 DDL for validation before migration. Only absent paths need
// extra state, so an unchanged scan does not rewrite every file row.
const VISIBILITY: &str = "CREATE TABLE unobserved (
    relative_path TEXT PRIMARY KEY NOT NULL COLLATE BINARY
        REFERENCES session_files(relative_path) ON DELETE CASCADE,
    missing INTEGER NOT NULL CHECK (missing IN (0, 1))
) STRICT";

const SCHEMA: &str = "
CREATE TABLE cache_identity (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    source_id TEXT NOT NULL,
    binding_hash BLOB NOT NULL CHECK (length(binding_hash) = 32)
) STRICT;
CREATE TABLE session_files (
    relative_path TEXT PRIMARY KEY NOT NULL COLLATE BINARY,
    file_size INTEGER NOT NULL CHECK (file_size >= 0),
    modified_at INTEGER NOT NULL CHECK (modified_at BETWEEN 0 AND 4294967295)
) STRICT;
CREATE TABLE session_metadata (
    relative_path TEXT PRIMARY KEY NOT NULL COLLATE BINARY
        REFERENCES session_files(relative_path) ON DELETE CASCADE,
    parser_version INTEGER NOT NULL CHECK (parser_version > 0),
    session_id TEXT NOT NULL,
    project_path TEXT NOT NULL,
    prefix_length INTEGER NOT NULL CHECK (prefix_length BETWEEN 1 AND 262144),
    prefix_sha256 BLOB NOT NULL CHECK (length(prefix_sha256) = 32)
) STRICT;
CREATE TABLE sync_state (
    singleton INTEGER PRIMARY KEY CHECK (singleton = 1),
    generation INTEGER NOT NULL CHECK (generation >= 0)
) STRICT;";

pub(crate) fn open(path: &Path, fresh: bool, identity: &Identity) -> Result<Connection> {
    // The storage layer exclusively creates new files. Never adopt an existing
    // empty DB, repair unknown data, or downgrade a newer schema in place.
    let mut db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )?;
    db.busy_timeout(Duration::from_millis(250))?;
    db.pragma_update(None, "trusted_schema", false)?;
    db.pragma_update(None, "foreign_keys", true)?;
    db.pragma_update(None, "secure_delete", true)?;
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if fresh {
        tx.execute_batch(SCHEMA)?;
        tx.execute_batch(VISIBILITY)?;
        tx.execute_batch(PREVIEWS)?;
        tx.execute_batch(REVISIONS)?;
        tx.execute(
            "INSERT INTO cache_identity VALUES (1, ?1, ?2)",
            params![identity.source_id, identity.binding],
        )?;
        tx.execute("INSERT INTO sync_state VALUES (1, 0)", [])?;
        tx.pragma_update(None, "application_id", APPLICATION_ID)?;
        tx.pragma_update(None, "user_version", VERSION)?;
    } else {
        let app: i32 = tx.query_row("PRAGMA application_id", [], |r| r.get(0))?;
        let version: i32 = tx.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if app != APPLICATION_ID || !(1..=VERSION).contains(&version) {
            return Err(Error::UnsupportedSchema);
        }
        // Supported versions have only tables and SQLite implicit PK indexes. Reject
        // unexpected triggers/views or replaced tables before reading any rows.
        let mut query = tx.prepare("SELECT sql FROM sqlite_schema WHERE sql IS NOT NULL")?;
        let actual = query
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?;
        let mut expected: Vec<_> = SCHEMA.split_terminator(';').map(str::trim).collect();
        if version >= 2 {
            expected.push(VISIBILITY);
        }
        if version >= 3 {
            expected.push(PREVIEWS);
        }
        if version >= 4 {
            expected.push(REVISIONS);
        }
        if actual.len() != expected.len() || actual.iter().any(|s| !expected.contains(&s.as_str()))
        {
            return Err(Error::UnsupportedSchema);
        }
        let intact: String = tx.query_row("PRAGMA quick_check(1)", [], |r| r.get(0))?;
        if intact != "ok" || tx.prepare("PRAGMA foreign_key_check")?.exists([])? {
            return Err(Error::Corrupt);
        }
        let owned: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM cache_identity WHERE singleton=1
             AND source_id=?1 AND binding_hash=?2)",
            params![identity.source_id, identity.binding],
            |r| r.get(0),
        )?;
        if !owned {
            return Err(Error::IdentityMismatch);
        }
        if !tx
            .prepare("SELECT 1 FROM sync_state WHERE singleton=1")?
            .exists([])?
        {
            return Err(Error::Corrupt);
        }
        // No writes to an older database until integrity and binding pass.
        drop(query);
        if version == 1 {
            tx.execute_batch(VISIBILITY)?;
        }
        if version < 3 {
            tx.execute_batch(PREVIEWS)?;
        }
        if version < VERSION {
            tx.execute_batch(REVISIONS)?;
            tx.pragma_update(None, "user_version", VERSION)?;
        }
    }
    tx.commit()?;
    Ok(db)
}
