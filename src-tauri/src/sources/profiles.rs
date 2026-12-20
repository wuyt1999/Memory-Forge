//! Local SSH configuration only. Nothing here depends on the transport crate.
use crate::lab::check_profile;
use memory_forge_ssh_profile::{valid_alias, valid_home};
use rusqlite::{params, Connection, OpenFlags, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;
use std::sync::Mutex;
use uuid::Uuid;

const STORAGE: &str = "SSH_PROFILE_STORAGE";
const INVALID: &str = "SSH_PROFILE_INVALID";
const CONFLICT: &str = "SSH_PROFILE_CONFLICT";
const LIMIT: usize = 128;
const MAX_REVISION: i64 = 9_007_199_254_740_991;

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ProfileInput {
    pub label: String,
    pub ssh_alias: String,
    pub codex_home: Option<String>,
}

impl ProfileInput {
    fn validate(&self) -> Result<(), String> {
        if self.label.is_empty()
            || self.label.trim() != self.label
            || self.label.chars().count() > 80
            || self.label.chars().any(char::is_control)
            || !valid_alias(&self.ssh_alias)
            || self
                .codex_home
                .as_deref()
                .is_some_and(|home| !valid_home(home))
        {
            return Err(INVALID.into());
        }
        Ok(())
    }

    fn same_endpoint(&self, other: &Self) -> bool {
        self.ssh_alias.eq_ignore_ascii_case(&other.ssh_alias) && self.codex_home == other.codex_home
    }
}

#[derive(Clone, Debug, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Profile {
    pub id: String,
    pub revision: i64,
    #[serde(flatten)]
    pub config: ProfileInput,
}

fn valid_id(id: &str) -> bool {
    id.strip_prefix("ssh-")
        .and_then(|s| Uuid::parse_str(s).ok())
        .is_some_and(|uuid| uuid.get_version_num() == 4 && format!("ssh-{uuid}") == id)
}

// Only generated IDs become directory names. Removed or rebound profiles
// never inherit another binding's metadata, even if its SSH alias is reused.
pub(super) struct Store {
    root: PathBuf,
    // Serializes first-use schema setup and filesystem checks with local commits.
    operations: Mutex<()>,
}

#[derive(PartialEq, Eq)]
enum Access {
    List,
    Create,
    Modify,
}

impl Store {
    pub(super) fn simulation_root(&self, profile: &Profile) -> PathBuf {
        self.root.join(&profile.id).join("simulation")
    }

    pub(super) fn new(root: PathBuf) -> Self {
        Self {
            root,
            operations: Mutex::new(()),
        }
    }

    fn open(&self, access: Access) -> Result<Option<Connection>, String> {
        check_profile(&self.root).map_err(|_| STORAGE)?;
        let path = self.root.join("profiles.sqlite");
        let create = access == Access::Create;
        if !create && !path.try_exists().map_err(|_| STORAGE)? {
            return Ok(None);
        }
        if create {
            fs::create_dir_all(&self.root).map_err(|_| STORAGE)?;
        }
        let flags = if access == Access::List {
            OpenFlags::SQLITE_OPEN_READ_ONLY
        } else if create {
            OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_CREATE
        } else {
            OpenFlags::SQLITE_OPEN_READ_WRITE
        };
        let mut db = Connection::open_with_flags(&path, flags | OpenFlags::SQLITE_OPEN_NOFOLLOW)
            .map_err(|_| STORAGE)?;
        db.pragma_update(None, "trusted_schema", false)
            .map_err(|_| STORAGE)?;
        db.busy_timeout(std::time::Duration::from_millis(500))
            .map_err(|_| STORAGE)?;
        let version: i64 = db
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .map_err(|_| STORAGE)?;
        match version {
            1 => {}
            0 if create => {
                let tx = db
                    .transaction_with_behavior(TransactionBehavior::Immediate)
                    .map_err(|_| STORAGE)?;
                let empty: bool = tx
                    .query_row("SELECT NOT EXISTS(SELECT 1 FROM sqlite_schema)", [], |r| {
                        r.get(0)
                    })
                    .map_err(|_| STORAGE)?;
                if !empty {
                    return Err(STORAGE.into());
                }
                tx.execute_batch(
                    "CREATE TABLE profiles (
                        id TEXT PRIMARY KEY NOT NULL,
                        revision INTEGER NOT NULL CHECK(revision > 0),
                        label TEXT NOT NULL COLLATE NOCASE UNIQUE,
                        alias TEXT NOT NULL COLLATE NOCASE,
                        home TEXT
                    ) STRICT;
                    CREATE UNIQUE INDEX endpoint ON profiles(alias, ifnull(home, ''));
                    PRAGMA user_version=1;",
                )
                .map_err(|_| STORAGE)?;
                tx.commit().map_err(|_| STORAGE)?;
            }
            _ => return Err(STORAGE.into()),
        }
        Ok(Some(db))
    }

    fn read(&self, db: &Connection) -> Result<Vec<Profile>, String> {
        let mut stmt = db
            .prepare(
                "SELECT id, revision, label, alias, home FROM profiles ORDER BY rowid LIMIT ?1",
            )
            .map_err(|_| STORAGE)?;
        let rows = stmt
            .query_map([LIMIT + 1], |row| {
                Ok(Profile {
                    id: row.get(0)?,
                    revision: row.get(1)?,
                    config: ProfileInput {
                        label: row.get(2)?,
                        ssh_alias: row.get(3)?,
                        codex_home: row.get(4)?,
                    },
                })
            })
            .map_err(|_| STORAGE)?;
        let mut profiles = Vec::new();
        for row in rows {
            let profile = row.map_err(|_| STORAGE)?;
            if !valid_id(&profile.id)
                || !(1..=MAX_REVISION).contains(&profile.revision)
                || profiles.len() >= LIMIT
            {
                return Err(STORAGE.into());
            }
            profile.config.validate().map_err(|_| STORAGE)?;
            check_profile(&self.root.join(&profile.id)).map_err(|_| STORAGE)?;
            profiles.push(profile);
        }
        Ok(profiles)
    }

    pub(super) fn list(&self) -> Result<Vec<Profile>, String> {
        let _guard = self.operations.lock().map_err(|_| STORAGE)?;
        match self.open(Access::List)? {
            Some(db) => self.read(&db),
            None => Ok(Vec::new()),
        }
    }

    pub(super) fn save(
        &self,
        current: Option<(&str, i64)>,
        config: ProfileInput,
    ) -> Result<Profile, String> {
        config.validate()?;
        let _guard = self.operations.lock().map_err(|_| STORAGE)?;
        let access = if current.is_none() {
            Access::Create
        } else {
            Access::Modify
        };
        let mut db = self.open(access)?.ok_or(CONFLICT)?;
        let tx = db
            .transaction_with_behavior(TransactionBehavior::Immediate)
            .map_err(|_| STORAGE)?;
        let profiles = self.read(&tx)?;
        let previous = match current {
            Some((id, revision)) => Some(
                profiles
                    .iter()
                    .find(|p| p.id == id && p.revision == revision)
                    .ok_or(CONFLICT)?,
            ),
            None if profiles.len() >= LIMIT => return Err("SSH_PROFILE_LIMIT".into()),
            None => None,
        };
        if profiles.iter().any(|p| {
            Some(p) != previous
                && (p.config.same_endpoint(&config)
                    || p.config.label.eq_ignore_ascii_case(&config.label))
        }) {
            return Err("SSH_PROFILE_DUPLICATE".into());
        }

        let (id, revision, fresh) = match previous {
            Some(p)
                if p.config.ssh_alias == config.ssh_alias
                    && p.config.codex_home == config.codex_home =>
            {
                (p.id.clone(), p.revision + 1, false)
            }
            _ => (format!("ssh-{}", Uuid::new_v4()), 1, true),
        };
        if revision > MAX_REVISION {
            return Err(CONFLICT.into());
        }
        if let Some(p) = previous {
            tx.execute(
                "UPDATE profiles SET id=?1,revision=?2,label=?3,alias=?4,home=?5 WHERE id=?6",
                params![
                    id,
                    revision,
                    config.label,
                    config.ssh_alias,
                    config.codex_home,
                    p.id
                ],
            )
            .map_err(|_| STORAGE)?;
        } else {
            tx.execute(
                "INSERT INTO profiles (id,revision,label,alias,home) VALUES (?1,?2,?3,?4,?5)",
                params![
                    id,
                    revision,
                    config.label,
                    config.ssh_alias,
                    config.codex_home
                ],
            )
            .map_err(|_| STORAGE)?;
        }
        let dir = self.root.join(&id);
        if fresh {
            fs::create_dir(&dir).map_err(|_| STORAGE)?;
        } else {
            fs::create_dir_all(&dir).map_err(|_| STORAGE)?;
        }
        if tx.commit().is_err() {
            if fresh {
                let _ = fs::remove_dir(&dir);
            }
            return Err(STORAGE.into());
        }
        Ok(Profile {
            id,
            revision,
            config,
        })
    }

    pub(super) fn delete(&self, id: &str, revision: i64) -> Result<(), String> {
        if !valid_id(id) || revision < 1 {
            return Err(INVALID.into());
        }
        let _guard = self.operations.lock().map_err(|_| STORAGE)?;
        let db = self.open(Access::Modify)?.ok_or(CONFLICT)?;
        let removed = db
            .execute(
                "DELETE FROM profiles WHERE id=?1 AND revision=?2",
                params![id, revision],
            )
            .map_err(|_| STORAGE)?;
        if removed != 1 {
            return Err(CONFLICT.into());
        }
        // Never recursively delete a cache directory as part of removing a profile.
        Ok(())
    }
}
