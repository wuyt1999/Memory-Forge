//! Durable confirmation is separate from consent to connect. Only the backend
//! supplies paths; the database never supplies a file to open.
use super::{checked_path, Approval, Denied, Grant, Material, Scope, Target};
use crate::direct::Credential;
use memory_forge_windows_file_guard::private_storage;
use rusqlite::{params, Connection, OpenFlags, OptionalExtension};
use sha2::{Digest, Sha256};
use std::{
    fs,
    path::{Path, PathBuf},
};

#[derive(Debug, PartialEq, Eq)]
pub enum Failure {
    Storage,
    Missing,
    Conflict,
    Changed,
    Policy(Denied),
}
impl From<rusqlite::Error> for Failure {
    fn from(_: rusqlite::Error) -> Self {
        Self::Storage
    }
}
impl From<Denied> for Failure {
    fn from(e: Denied) -> Self {
        Self::Policy(e)
    }
}
type Result<T> = std::result::Result<T, Failure>;

#[derive(Clone)]
pub struct Store(PathBuf);
pub(super) struct Binding {
    store: Store,
    source: Option<PathBuf>,
}

fn digest(a: &Approval, source: Option<&Path>) -> Result<[u8; 32]> {
    let t = &a.approved_target;
    // Revision and memory-only preference are checked on each grant, not
    // part of the long-lived identity. A display rename preserves trust.
    let encoded = serde_json::to_vec(&(
        "mf-trust-v1",
        &t.source_id,
        &t.host,
        t.port,
        &t.login,
        &t.codex_home,
        matches!(t.credential, Credential::Agent(_)),
        t.credential.selector(),
        &a.pin_file,
        source,
        &a.host_record,
        &a.user_public,
        t.binding_epoch,
    ))
    .map_err(|_| Failure::Changed)?;
    Ok(Sha256::digest(encoded).into())
}

fn attach_source(grant: &mut Grant, path: Option<&Path>) -> Result<()> {
    if let Some(path) = path {
        check_source_file(grant, path)?;
        grant
            .plan
            .check_source(path)
            .map_err(|_| Failure::Changed)?;
        grant.plan.trust_source = Some(path.into());
    }
    Ok(())
}

fn check_source_file(grant: &Grant, path: &Path) -> std::result::Result<(), Denied> {
    let source = Material::external(path)?;
    if grant
        .material
        .iter()
        .any(|item| item.1.same_file(&source.1))
    {
        return Err(Denied::Path);
    }
    Ok(())
}

impl Binding {
    pub(super) fn verify(&self, grant: &Grant) -> std::result::Result<(), Denied> {
        if let Some(path) = self.source.as_deref() {
            check_source_file(grant, path)?;
        }
        let a = &grant.plan.approval;
        let restored = self
            .store
            .restore(&a.approved_target, &a.pin_file, self.source.as_deref())
            .map_err(|_| Denied::Changed)?;
        if restored != *a {
            return Err(Denied::Changed);
        }
        Ok(())
    }
}

impl Store {
    /// Caller provisions a private, inheritable directory under the lab root.
    pub fn open(root: &Path) -> Result<Self> {
        let store = Store(root.into());
        let db = store.db(true)?;
        db.execute_batch(
            "CREATE TABLE IF NOT EXISTS trust_v1(
            id TEXT PRIMARY KEY NOT NULL, epoch INTEGER NOT NULL CHECK(epoch>0),
            host_record TEXT NOT NULL, user_public TEXT NOT NULL,
            binding BLOB NOT NULL CHECK(length(binding)=32), confirmed INTEGER NOT NULL
        ) STRICT;",
        )?;
        Ok(store)
    }

    fn db(&self, init: bool) -> Result<Connection> {
        checked_path(&self.0)?;
        if !private_storage(&self.0, true) {
            return Err(Failure::Storage);
        }
        let path = self.0.join("trust.sqlite");
        if init {
            match fs::File::create_new(&path) {
                Ok(_) => (),
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => (),
                Err(_) => return Err(Failure::Storage),
            }
        }
        if !private_storage(&path, false) {
            return Err(Failure::Storage);
        }
        let db = Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        db.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA synchronous=FULL;")?;
        Ok(db)
    }

    /// Explicit approval only. Never replace a previous decision implicitly.
    pub fn confirm(&self, mut a: Approval, source: Option<&Path>) -> Result<u64> {
        let db = self.db(false)?;
        let epoch: i64 = db.query_row("SELECT (random() & 0x7fffffffffffffff) | 1", [], |row| {
            row.get(0)
        })?;
        a.approved_target.binding_epoch = epoch as u64;
        let mut grant = Grant::issue(Scope::Probe, a.approved_target.clone(), a.clone())?;
        attach_source(&mut grant, source)?;
        let n = db.execute(
            "INSERT INTO trust_v1 VALUES(?1,?2,?3,?4,?5,unixepoch()) ON CONFLICT(id) DO NOTHING",
            params![
                a.approved_target.source_id,
                epoch,
                a.host_record,
                a.user_public,
                digest(&a, source)?.as_slice()
            ],
        )?;
        if n != 1 {
            return Err(Failure::Conflict);
        }
        Ok(epoch as u64)
    }

    fn restore(&self, target: &Target, pin: &Path, source: Option<&Path>) -> Result<Approval> {
        let db = self.db(false)?;
        let (epoch, host_record, user_public, hash): (i64, String, String, Vec<u8>) = db
            .query_row(
                "SELECT epoch, host_record, user_public, binding FROM trust_v1
                 WHERE id=?1 AND length(CAST(host_record AS BLOB))<=1024
                 AND length(CAST(user_public AS BLOB))<=1024 AND length(binding)=32",
                [&target.source_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?)),
            )
            .optional()?
            .ok_or(Failure::Missing)?;
        let mut approved_target = target.clone();
        approved_target.binding_epoch = epoch as u64;
        let a = Approval {
            approved_target,
            host_record,
            user_public,
            pin_file: pin.into(),
        };
        if epoch <= 0 || hash != digest(&a, source)? {
            return Err(Failure::Changed);
        }
        Ok(a)
    }

    /// A v1 record already commits to the source path in its digest. Select
    /// the matching binding before opening any files. Never retry a failed
    /// source check as a manually pinned connection.
    pub fn issue_profile(
        &self,
        scope: Scope,
        target: &Target,
        pin: &Path,
        known: &Path,
    ) -> Result<(Grant, Approval)> {
        let source = match self.restore(target, pin, None) {
            Ok(_) => None,
            Err(Failure::Changed) => Some(known),
            Err(e) => return Err(e),
        };
        self.issue(scope, target, pin, source)
    }

    /// Return the store-assigned epoch in the approval. The caller must use
    /// that version of the target for consume and subsequent checks.
    pub fn issue(
        &self,
        scope: Scope,
        target: &Target,
        pin: &Path,
        source: Option<&Path>,
    ) -> Result<(Grant, Approval)> {
        let a = self.restore(target, pin, source)?;
        let mut grant = Grant::issue(scope, a.approved_target.clone(), a.clone())?;
        attach_source(&mut grant, source)?;
        grant.trust = Some(Binding {
            store: self.clone(),
            source: source.map(Path::to_owned),
        });
        Ok((grant, a))
    }

    /// Lookup for revocation even when the corresponding files disappeared.
    pub fn epoch(&self, id: &str) -> Result<u64> {
        self.db(false)?
            .query_row("SELECT epoch FROM trust_v1 WHERE id=?1", [id], |r| r.get(0))
            .optional()?
            .ok_or(Failure::Missing)
    }

    pub fn revoke(&self, id: &str, epoch: u64) -> Result<()> {
        if self.db(false)?.execute(
            "DELETE FROM trust_v1 WHERE id=?1 AND epoch=?2",
            params![id, epoch],
        )? != 1
        {
            return Err(Failure::Conflict);
        }
        Ok(())
    }
}
