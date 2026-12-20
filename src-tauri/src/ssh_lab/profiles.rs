//! Manual, unverified endpoints. No transport handles, credentials or config discovery.
use crate::lab::check_profile;
use memory_forge_ssh_profile::{normalize_host, valid_home, valid_login};
use rusqlite::{params, Connection, OpenFlags, TransactionBehavior};
use serde::{Deserialize, Serialize};
use std::{fs, path::PathBuf, sync::Mutex, time::Duration};
use uuid::Uuid;

const STORAGE: &str = "SSH_DIRECT_STORAGE";
const INVALID: &str = "SSH_DIRECT_INVALID";
const CONFLICT: &str = "SSH_DIRECT_CONFLICT";
const LIMIT: usize = 128;
const MAX_REV: i64 = 9_007_199_254_740_991;
const APP_ID: i32 = 0x4d464450;
const TABLE: &str = "CREATE TABLE endpoints (
    id TEXT PRIMARY KEY NOT NULL,
    revision INTEGER NOT NULL CHECK(revision > 0),
    config TEXT NOT NULL
) STRICT";
type Result<T> = std::result::Result<T, &'static str>;

#[derive(Clone, Copy, Serialize, Deserialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Authentication {
    Agent,
    KeyFile,
}
#[derive(Clone, Copy, Serialize, Deserialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) enum CachePreference {
    Strict,
    Memory,
}

#[derive(Clone, Serialize, Deserialize, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Input {
    label: String,
    // Display provenance only. Never use this value to resolve a connection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    imported_from: Option<String>,
    // Snapshot metadata, never an SSH option or authorization to open a file.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    identity_file: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    identities_only: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    server_alive_interval: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    server_alive_count_max: Option<u32>,
    host: String,
    port: u16,
    user: String,
    codex_home: Option<String>,
    authentication: Authentication,
    cache: CachePreference,
}

fn key_reference(raw: &str) -> Result<String> {
    let path = raw.replace('\\', "/");
    if path.encode_utf16().count() > 1024 {
        return Err(INVALID);
    }
    let rest = if path.starts_with("~/.ssh/") {
        &path[2..]
    } else if path.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
        && path.get(1..3) == Some(":/")
    {
        &path[3..]
    } else {
        return Err(INVALID);
    };
    let (parent, _) = rest.rsplit_once('/').ok_or(INVALID)?;
    if !parent.split('/').any(|s| s == ".ssh") {
        return Err(INVALID);
    }
    for part in rest.split('/') {
        let stem = part
            .split('.')
            .next()
            .unwrap_or_default()
            .trim_end()
            .to_ascii_lowercase();
        let reserved = matches!(stem.as_str(), "con" | "prn" | "aux" | "nul")
            || stem
                .strip_prefix("com")
                .or_else(|| stem.strip_prefix("lpt"))
                .is_some_and(|n| n.chars().count() == 1 && "0123456789¹²³".contains(n));
        if part.is_empty()
            || part.trim() != part
            || part.ends_with('.')
            || part.encode_utf16().count() > 255
            || reserved
            || !part
                .chars()
                .all(|c| c.is_alphanumeric() || "_. -".contains(c))
        {
            return Err(INVALID);
        }
    }
    Ok(path)
}

impl Input {
    fn normalize(mut self) -> Result<Self> {
        if [self.server_alive_interval, self.server_alive_count_max]
            .into_iter()
            .flatten()
            .any(|v| v > i32::MAX as u32)
        {
            return Err(INVALID);
        }
        if let Some(reference) = &self.identity_file {
            if self.authentication != Authentication::KeyFile {
                return Err(INVALID);
            }
            self.identity_file = Some(key_reference(reference)?);
        }
        if self.imported_from.as_ref().is_some_and(|alias| {
            alias.len() > 80
                || !alias.starts_with(|c: char| c.is_ascii_alphanumeric())
                || !alias
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        }) {
            return Err(INVALID);
        }
        if self.label.is_empty()
            || self.label.trim() != self.label
            || self.label.chars().count() > 80
            || self.label.chars().any(char::is_control)
            || self.port == 0
            || !valid_login(&self.user)
            || self
                .codex_home
                .as_deref()
                .is_some_and(|p| p.trim() != p || !valid_home(p))
        {
            return Err(INVALID);
        }
        self.host = normalize_host(&self.host).ok_or(INVALID)?;
        Ok(self)
    }
    fn same_endpoint(&self, other: &Self) -> bool {
        self.host == other.host
            && self.port == other.port
            && self.user == other.user
            && self.codex_home == other.codex_home
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct Profile {
    // Menu hint only. The worker revalidates the entire binding on connect.
    #[serde(rename = "savedTrust", skip_serializing_if = "Option::is_none")]
    saved_trust: Option<bool>,
    id: String,
    revision: i64,
    #[serde(flatten)]
    input: Input,
}

#[derive(Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", deny_unknown_fields)]
pub(crate) enum Request {
    List {},
    Create {
        input: Input,
    },
    Update {
        id: String,
        revision: i64,
        input: Input,
    },
    Delete {
        id: String,
        revision: i64,
    },
}

pub(super) fn valid_id(id: &str) -> bool {
    id.strip_prefix("ssh-direct-").is_some_and(|s| {
        Uuid::parse_str(s).is_ok_and(|u| u.get_version_num() == 4 && u.to_string() == s)
    })
}

pub(crate) struct Store {
    root: PathBuf,
    enabled: bool,
    lock: Mutex<()>,
    prepared: Mutex<Option<super::protocol::DynamicPlan>>,
}

impl Store {
    pub(crate) fn new(root: PathBuf, enabled: bool) -> Self {
        Self {
            root,
            enabled,
            lock: Mutex::new(()),
            prepared: Mutex::new(None),
        }
    }

    fn open(&self, create: bool, write: bool) -> rusqlite::Result<Option<Connection>> {
        let path = self.root.join("profiles.sqlite");
        let invalid = || rusqlite::Error::InvalidQuery;
        check_profile(&self.root).map_err(|_| invalid())?;
        let fresh = !path.try_exists().map_err(|_| invalid())?;
        if fresh && !create {
            return Ok(None);
        }
        if fresh {
            fs::create_dir_all(&self.root).map_err(|_| invalid())?;
            fs::File::create_new(&path).map_err(|_| invalid())?;
        }
        let flags = if write {
            OpenFlags::SQLITE_OPEN_READ_WRITE
        } else {
            OpenFlags::SQLITE_OPEN_READ_ONLY
        };
        let mut db = Connection::open_with_flags(path, flags | OpenFlags::SQLITE_OPEN_NOFOLLOW)?;
        db.pragma_update(None, "trusted_schema", false)?;
        db.pragma_update(None, "secure_delete", true)?;
        db.busy_timeout(Duration::from_millis(500))?;
        if fresh {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute_batch(TABLE)?;
            tx.pragma_update(None, "application_id", APP_ID)?;
            tx.pragma_update(None, "user_version", 1)?;
            tx.commit()?;
        }
        Ok(Some(db))
    }

    fn read(db: &Connection) -> rusqlite::Result<Vec<Profile>> {
        let valid: bool = db.query_row(
            "SELECT (SELECT application_id FROM pragma_application_id)=?1
             AND (SELECT user_version FROM pragma_user_version)=1
             AND (SELECT count(*) FROM sqlite_schema WHERE sql IS NOT NULL)=1
             AND EXISTS(SELECT 1 FROM sqlite_schema WHERE type='table' AND sql=?2)",
            params![APP_ID, TABLE],
            |r| r.get(0),
        )?;
        if !valid {
            return Err(rusqlite::Error::InvalidQuery);
        }
        let mut stmt =
            db.prepare("SELECT id,revision,config FROM endpoints ORDER BY rowid LIMIT ?1")?;
        let mut rows = stmt.query([LIMIT + 1])?;
        let mut profiles: Vec<Profile> = Vec::new();
        while let Some(row) = rows.next()? {
            let id: String = row.get(0)?;
            let revision: i64 = row.get(1)?;
            let input: Input = serde_json::from_str(
                row.get_ref(2)?
                    .as_str()
                    .map_err(|_| rusqlite::Error::InvalidQuery)?,
            )
            .map_err(|_| rusqlite::Error::InvalidQuery)?;
            if profiles.len() >= LIMIT
                || !valid_id(&id)
                || !(1..=MAX_REV).contains(&revision)
                || input.clone().normalize().as_ref() != Ok(&input)
                || Self::duplicate(&profiles, None, &input)
            {
                return Err(rusqlite::Error::InvalidQuery);
            }
            profiles.push(Profile {
                saved_trust: None,
                id,
                revision,
                input,
            });
        }
        Ok(profiles)
    }

    fn duplicate(rows: &[Profile], except: Option<&str>, input: &Input) -> bool {
        rows.iter().any(|p| {
            Some(p.id.as_str()) != except
                && (p.input.label.eq_ignore_ascii_case(&input.label)
                    || p.input.same_endpoint(input))
        })
    }

    pub(super) fn dynamic_plan(
        &self,
        source: &str,
        revision: i64,
    ) -> Result<super::protocol::DynamicPlan> {
        if !source.starts_with("ssh-plan-") {
            return self.build_plan(source, revision, None);
        }
        let saved = self
            .prepared
            .lock()
            .map_err(|_| STORAGE)?
            .clone()
            .ok_or("SSH_PLAN_REQUIRED")?;
        if saved.source != source || saved.revision != revision as u64 {
            return Err("SSH_PLAN_REQUIRED");
        }
        let pin = saved.offline.as_ref().map(|o| o.pin);
        if self.build_plan(source, revision, pin)? != saved {
            return Err("SSH_PLAN_REQUIRED");
        }
        Ok(saved)
    }

    fn build_plan(
        &self,
        source: &str,
        revision: i64,
        pin: Option<[u8; 32]>,
    ) -> Result<super::protocol::DynamicPlan> {
        use sha2::{Digest, Sha256};
        let id = source
            .replacen("ssh-live-", "ssh-direct-", 1)
            .replacen("ssh-preview-", "ssh-direct-", 1)
            .replacen("ssh-plan-", "ssh-direct-", 1);
        if !valid_id(&id) {
            return Err(INVALID);
        }
        let row = self
            .apply(Request::List {})?
            .into_iter()
            .find(|row| row.id == id && row.revision == revision)
            .ok_or("SSH_STALE_CONNECTION")?;
        let input = row.input;
        if source.starts_with("ssh-direct-")
            && (input.host != "127.0.0.1"
                || input.port != 22222
                || input.user != "mf-test"
                || input.authentication != Authentication::KeyFile
                || input.identity_file.is_some()
                || input
                    .codex_home
                    .as_deref()
                    .is_some_and(|h| h != "/home/mf-test/.codex"))
        {
            return Err("SSH_INVALID_REQUEST");
        }
        let mut digest = Sha256::new();
        for field in [
            input.host.as_str(),
            input.user.as_str(),
            input
                .codex_home
                .as_deref()
                .unwrap_or(if source.starts_with("ssh-direct-") {
                    "/home/mf-test/.codex"
                } else {
                    ""
                }),
        ] {
            digest.update(field.as_bytes());
            digest.update([0]);
        }
        let live = if source.starts_with("ssh-live-") {
            if input.identities_only == Some(false) {
                return Err("SSH_PLAN_POLICY");
            }
            let identity = match (input.authentication, input.identity_file.as_ref()) {
                (Authentication::KeyFile, None)
                    if !cfg!(feature = "ssh-live") && input.host == "127.0.0.1"
                        && input.port == 22222
                        && input.user == "mf-test"
                        && input
                            .codex_home
                            .as_deref()
                            .is_none_or(|h| h == "/home/mf-test/.codex") =>
                {
                    Some(super::protocol::LAB_A_IDENTITY.to_owned())
                }
                (Authentication::KeyFile, None) => return Err("SSH_PLAN_KEY"),
                _ => input.identity_file.clone(),
            };
            Some(super::protocol::LiveTarget {
                host: input.host.clone(),
                login: input.user.clone(),
                home: input.codex_home.clone(),
                identity,
                interval: input.server_alive_interval,
                count: input.server_alive_count_max,
                control: None,
            })
        } else {
            None
        };
        let offline = if source.starts_with("ssh-plan-") {
            let pin = pin.ok_or("SSH_PLAN_REQUIRED")?;
            if input.identities_only == Some(false) {
                return Err("SSH_PLAN_POLICY");
            }
            if input.authentication == Authentication::KeyFile && input.identity_file.is_none() {
                return Err("SSH_PLAN_KEY");
            }
            Some(super::protocol::OfflineTarget {
                host: input.host,
                login: input.user,
                home: input.codex_home,
                selector: input
                    .identity_file
                    .map(|path| Sha256::digest(path.as_bytes()).into()),
                pin,
                interval: input.server_alive_interval,
                count: input.server_alive_count_max,
            })
        } else {
            None
        };
        Ok(super::protocol::DynamicPlan {
            live,
            offline,
            source: source.into(),
            revision: revision as u64,
            port: input.port,
            endpoint: digest.finalize().into(),
            key_file: input.authentication == Authentication::KeyFile,
            memory_only: input.cache == CachePreference::Memory,
        })
    }

    pub(super) fn apply(&self, request: Request) -> Result<Vec<Profile>> {
        if !self.enabled {
            return Err("SSH_LAB_DISABLED");
        }
        let (edit, input) = match request {
            Request::List {} => (None, None),
            Request::Create { input } => (None, Some(input.normalize()?)),
            Request::Update {
                id,
                revision,
                input,
            } => (Some((id, revision)), Some(input.normalize()?)),
            Request::Delete { id, revision } => (Some((id, revision)), None),
        };
        if edit
            .as_ref()
            .is_some_and(|(id, v)| !valid_id(id) || !(1..=MAX_REV).contains(v))
        {
            return Err(INVALID);
        }
        let _guard = self.lock.lock().map_err(|_| STORAGE)?;
        let write = edit.is_some() || input.is_some();
        let Some(mut db) = self
            .open(edit.is_none() && input.is_some(), write)
            .map_err(|_| STORAGE)?
        else {
            return if write { Err(CONFLICT) } else { Ok(Vec::new()) };
        };
        let behavior = if write {
            TransactionBehavior::Immediate
        } else {
            TransactionBehavior::Deferred
        };
        let tx = db
            .transaction_with_behavior(behavior)
            .map_err(|_| STORAGE)?;
        let rows = Self::read(&tx).map_err(|_| STORAGE)?;
        if !write {
            return Ok(rows);
        }
        let previous = match &edit {
            Some((id, revision)) => Some(
                rows.iter()
                    .find(|p| p.id == *id && p.revision == *revision)
                    .ok_or(CONFLICT)?,
            ),
            None if rows.len() >= LIMIT => return Err("SSH_DIRECT_LIMIT"),
            None => None,
        };
        if let Some(input) = input {
            if Self::duplicate(&rows, previous.map(|p| p.id.as_str()), &input) {
                return Err("SSH_DIRECT_DUPLICATE");
            }
            let (id, version) = match previous {
                Some(p) if p.input.same_endpoint(&input) => (p.id.clone(), p.revision + 1),
                _ => (format!("ssh-direct-{}", Uuid::new_v4()), 1),
            };
            if version > MAX_REV {
                return Err(CONFLICT);
            }
            let config = serde_json::to_string(&input).map_err(|_| STORAGE)?;
            if let Some(p) = previous {
                tx.execute(
                    "UPDATE endpoints SET id=?1,revision=?2,config=?3 WHERE id=?4",
                    params![id, version, config, p.id],
                )
                .map_err(|_| STORAGE)?;
            } else {
                tx.execute(
                    "INSERT INTO endpoints VALUES (?1,?2,?3)",
                    params![id, version, config],
                )
                .map_err(|_| STORAGE)?;
            }
        } else if let Some(p) = previous {
            tx.execute("DELETE FROM endpoints WHERE id=?1", [&p.id])
                .map_err(|_| STORAGE)?;
        }
        let next = Self::read(&tx).map_err(|_| STORAGE)?;
        tx.commit().map_err(|_| STORAGE)?;
        Ok(next)
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct TrustRequest {
    id: String,
    revision: i64,
    document: String,
}

impl Store {
    pub(super) fn prepare_offline(
        &self,
        request: TrustRequest,
    ) -> Result<super::known_hosts::Match> {
        let id = request.id.clone();
        let revision = request.revision;
        self.prepared.lock().map_err(|_| STORAGE)?.take();
        let checked = self.inspect_host(request)?;
        // Only the in-process sample peer's synthetic pin can be selected.
        if checked.fingerprint != "SHA256:gNSIRW+2Iyiuvsdp/bgjy38bvWHw6wQm3tuoXrl3WjQ" {
            return Err("SSH_PLAN_MISMATCH");
        }
        let plan = self.build_plan(
            &id.replacen("ssh-direct-", "ssh-plan-", 1),
            revision,
            Some(checked.digest),
        )?;
        *self.prepared.lock().map_err(|_| STORAGE)? = Some(plan);
        Ok(checked)
    }

    fn inspect_host(&self, request: TrustRequest) -> Result<super::known_hosts::Match> {
        use super::known_hosts::{inspect, Failure, MAX_BYTES};
        if request.document.len() > MAX_BYTES {
            return Err("SSH_TRUST_LIMIT");
        }
        if !valid_id(&request.id) {
            return Err(INVALID);
        }
        let row = self
            .apply(Request::List {})?
            .into_iter()
            .find(|p| p.id == request.id && p.revision == request.revision)
            .ok_or(CONFLICT)?;
        inspect(&request.document, &row.input.host, row.input.port).map_err(|e| match e {
            Failure::Conflict => "SSH_TRUST_CONFLICT",
            Failure::Unknown => "SSH_TRUST_UNKNOWN",
            Failure::Revoked => "SSH_TRUST_REVOKED",
            Failure::Unsupported => "SSH_TRUST_UNSUPPORTED",
            Failure::Invalid => "SSH_TRUST_INVALID",
            Failure::Limit => "SSH_TRUST_LIMIT",
        })
    }
}

#[tauri::command]
pub(crate) async fn ssh_prepare_offline(
    app: tauri::AppHandle,
    request: TrustRequest,
) -> Result<super::known_hosts::Match> {
    use tauri::Manager;
    tauri::async_runtime::spawn_blocking(move || {
        let backend = app.state::<super::Backend>();
        let slot = backend.active.lock().map_err(|_| STORAGE)?;
        if slot.is_some() {
            return Err("SSH_BUSY");
        }
        backend.profiles.prepare_offline(request)
    })
    .await
    .map_err(|_| STORAGE)?
}

#[tauri::command]
pub(crate) async fn ssh_inspect_host(
    app: tauri::AppHandle,
    request: TrustRequest,
) -> Result<super::known_hosts::Match> {
    use tauri::Manager;
    tauri::async_runtime::spawn_blocking(move || {
        app.state::<super::Backend>().profiles.inspect_host(request)
    })
    .await
    .map_err(|_| STORAGE)?
}

// Existing installations have no separate recent-host history. Only query
// membership of saved IDs, without starting workers or reading key material.
fn annotate_trust(dir: &std::path::Path, profiles: &mut [Profile]) -> Option<()> {
    let root = dir.join("trust-v1");
    let path = root.join("trust.sqlite");
    check_profile(dir).ok()?;
    check_profile(&root).ok()?;
    if !path.is_file() {
        return None;
    }
    let db = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NOFOLLOW,
    )
    .ok()?;
    db.pragma_update(None, "trusted_schema", false).ok()?;
    let mut stmt = db
        .prepare("SELECT 1 FROM trust_v1 WHERE id=?1 AND epoch>0")
        .ok()?;
    for profile in profiles {
        profile.saved_trust = stmt.exists([&profile.id]).ok().filter(|present| *present);
    }
    Some(())
}

#[tauri::command]
pub(crate) async fn ssh_direct_profiles(
    app: tauri::AppHandle,
    request: Request,
) -> Result<Vec<Profile>> {
    use tauri::Manager;
    tauri::async_runtime::spawn_blocking(move || {
        let backend = app.state::<super::Backend>();
        let active = backend.active.lock().map_err(|_| STORAGE)?;
        if let Request::Update { id, .. } | Request::Delete { id, .. } = &request {
            if active.as_ref().is_some_and(|link| {
                link.source_id == *id
                    || link.source_id == id.replacen("ssh-direct-", "ssh-live-", 1)
                    || link.source_id == id.replacen("ssh-direct-", "ssh-plan-", 1)
                    || link.source_id == id.replacen("ssh-direct-", "ssh-preview-", 1)
            }) {
                return Err(CONFLICT);
            }
        }
        let mut profiles = backend.profiles.apply(request)?;
        drop(active);
        if backend.enabled && !profiles.is_empty() {
            let _ = annotate_trust(&backend.dir, &mut profiles);
        }
        Ok(profiles)
    })
    .await
    .map_err(|_| STORAGE)?
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct Fixture(Store);
    impl Fixture {
        fn new() -> Self {
            Self(Store::new(
                std::env::temp_dir().join(format!("mf-direct-{}", Uuid::new_v4())),
                true,
            ))
        }
        fn list(&self) -> Result<Vec<Profile>> {
            self.0.apply(Request::List {})
        }
        fn add(&self, input: Input) -> Result<Vec<Profile>> {
            self.0.apply(Request::Create { input })
        }
    }
    impl Drop for Fixture {
        fn drop(&mut self) {
            if self.0.root.exists() {
                fs::remove_dir_all(&self.0.root).unwrap();
            }
        }
    }
    fn input() -> Input {
        Input {
            label: "开发机".into(),
            imported_from: None,
            identity_file: None,
            identities_only: None,
            server_alive_interval: None,
            server_alive_count_max: None,
            host: "TEST.example".into(),
            user: "dev".into(),
            port: 22,
            codex_home: None,
            authentication: Authentication::Agent,
            cache: CachePreference::Strict,
        }
    }
    fn update(row: &Profile, input: Input) -> Request {
        Request::Update {
            id: row.id.clone(),
            revision: row.revision,
            input,
        }
    }

    #[test]
    fn menu_hint_is_local_read_only_and_drops_revoked_profiles() {
        let fixture = Fixture::new();
        let tmp = &fixture.0.root;
        let root = tmp.join("trust-v1");
        let mut rows = [Profile {
            saved_trust: None,
            id: "saved".into(),
            revision: 1,
            input: input(),
        }];
        assert!(annotate_trust(tmp, &mut rows).is_none());
        assert!(!root.exists());
        fs::create_dir_all(&root).unwrap();
        let db = Connection::open(root.join("trust.sqlite")).unwrap();
        db.execute_batch("CREATE TABLE trust_v1(id TEXT PRIMARY KEY,epoch INTEGER); INSERT INTO trust_v1 VALUES('saved',1);").unwrap();
        annotate_trust(tmp, &mut rows).unwrap();
        assert_eq!(rows[0].saved_trust, Some(true));
        db.execute_batch("DELETE FROM trust_v1").unwrap();
        annotate_trust(tmp, &mut rows).unwrap();
        assert_eq!(rows[0].saved_trust, None);
    }

    #[test]
    fn trust_inspection_only_returns_the_saved_endpoints_fingerprint_and_count() {
        let f = Fixture::new();
        let row = f.add(input()).unwrap().remove(0);
        let document="test.example ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcH private-comment\n[test.example]:2333 ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgI";
        let request = |revision| TrustRequest {
            id: row.id.clone(),
            revision,
            document: document.into(),
        };
        let result = f.0.inspect_host(request(1)).unwrap();
        assert_eq!(
            serde_json::to_value(&result).unwrap(),
            json!({"count":1,"fingerprint":"SHA256:gNSIRW+2Iyiuvsdp/bgjy38bvWHw6wQm3tuoXrl3WjQ"})
        );
        assert_eq!(f.0.inspect_host(request(2)).unwrap_err(), CONFLICT);
        let mut injected = json!({"id":row.id,"revision":1,"document":document});
        for k in ["path", "host", "port", "trusted", "fingerprint"] {
            injected[k] = json!("test");
            assert!(serde_json::from_value::<TrustRequest>(injected.clone()).is_err());
            injected.as_object_mut().unwrap().remove(k);
        }
        assert_eq!(f.list().unwrap()[0].revision, 1);
    }

    #[test]
    fn ssh_snapshot_roundtrips_without_opening_key_and_rejects_unsafe_paths() {
        let f = Fixture::new();
        let mut row = input();
        row.authentication = Authentication::KeyFile;
        row.identities_only = Some(true);
        row.server_alive_interval = Some(30);
        row.server_alive_count_max = Some(0);
        row.identity_file = Some(r"C:\Test User\.ssh\test_key".into());
        f.add(row).unwrap();
        let stored = f.list().unwrap().remove(0);
        let mut value = stored.input.clone();
        assert_eq!(
            value.identity_file.as_deref(),
            Some("C:/Test User/.ssh/test_key")
        );
        let json = serde_json::to_value(&stored).unwrap();
        assert_eq!(json["identitiesOnly"], true);
        assert_eq!(json["serverAliveInterval"], 30);
        assert_eq!(json["serverAliveCountMax"], 0);
        value.identity_file = None;
        f.0.apply(update(&stored, value.clone())).unwrap();
        assert!(f.list().unwrap()[0].input.identity_file.is_none());
        value.server_alive_interval = Some(u32::MAX);
        assert_eq!(value.normalize().unwrap_err(), INVALID);
        for path in [
            r"\\server\.ssh\key",
            "C:/.ssh/../key",
            "~/.ssh/NUL.txt",
            "~/.ssh/a:b",
            "~/.ssh/test.",
            "C:/tmp/key",
            "~/.ssh/$HOME",
            "~/.ssh/%h",
            "~/.ssh/a\nb",
            "~/.ssh//foo",
            "~/.ssh/COM1",
        ] {
            assert_eq!(key_reference(path).unwrap_err(), INVALID);
        }
        assert_eq!(key_reference("~/.ssh/测试").unwrap(), "~/.ssh/测试");
        let mut agent = input();
        agent.identity_file = Some("~/.ssh/test".into());
        assert_eq!(agent.normalize().unwrap_err(), INVALID);
    }

    #[test]
    fn snapshot_provenance_is_optional_bounded_and_never_an_endpoint() {
        let f = Fixture::new();
        let old = serde_json::to_value(input()).unwrap();
        assert!(old.get("importedFrom").is_none());
        let mut snapshot: Input = serde_json::from_value(old).unwrap();
        for invalid in ["", "-F", "a b", "a/b", "a*", "a\nb", &"a".repeat(81)] {
            snapshot.imported_from = Some(invalid.into());
            assert_eq!(f.add(snapshot.clone()).unwrap_err(), INVALID);
        }
        snapshot.imported_from = Some("demo-A".into());
        f.add(snapshot).unwrap();
        let saved = f.list().unwrap().remove(0);
        assert_eq!(saved.input.imported_from.as_deref(), Some("demo-A"));
        assert_eq!(saved.input.host, "test.example");
        assert_eq!(f.add(input()).unwrap_err(), "SSH_DIRECT_DUPLICATE");
    }

    #[test]
    fn isolated_storage_and_read_only_open() {
        let mut f = Fixture::new();
        f.0.enabled = false;
        assert_eq!(f.add(input()).unwrap_err(), "SSH_LAB_DISABLED");
        f.0.enabled = true;
        assert!(f.list().unwrap().is_empty());
        assert!(!f.0.root.exists());
        let row = f.add(input()).unwrap().remove(0);
        assert!(valid_id(&row.id));
        assert_eq!(row.input.host, "test.example");
        assert_eq!(fs::read_dir(&f.0.root).unwrap().count(), 1);
        let again = Store::new(f.0.root.clone(), true)
            .apply(Request::List {})
            .unwrap();
        assert_eq!(again[0].id, row.id);
        assert_eq!(again[0].input, row.input);
        let exported = serde_json::to_value(&row).unwrap();
        assert_eq!(exported["cache"], "strict");
        assert_eq!(exported["authentication"], "agent");
        assert!(exported.get("canBrowse").is_none());
    }

    #[test]
    fn rename_rebind_and_stale_requests() {
        let f = Fixture::new();
        let row = f.add(input()).unwrap().remove(0);
        let mut change = row.input.clone();
        change.label = "renamed".into();
        change.cache = CachePreference::Memory;
        change.authentication = Authentication::KeyFile;
        let renamed = f.0.apply(update(&row, change.clone())).unwrap().remove(0);
        assert_eq!((renamed.id.clone(), renamed.revision), (row.id.clone(), 2));
        assert_eq!(f.0.apply(update(&row, input())).unwrap_err(), CONFLICT);
        assert_eq!(
            f.0.apply(Request::Delete {
                id: row.id,
                revision: 1
            })
            .unwrap_err(),
            CONFLICT
        );
        let mut current = renamed;
        for field in 0..4 {
            match field {
                0 => change.host = "2001:db8::1".into(),
                1 => change.user = "other".into(),
                2 => change.port = 2200,
                _ => change.codex_home = Some("/数据/.codex".into()),
            }
            let next =
                f.0.apply(update(&current, change.clone()))
                    .unwrap()
                    .remove(0);
            assert_ne!(next.id, current.id);
            assert_eq!(next.revision, 1);
            current = next;
        }
        assert!(f
            .0
            .apply(Request::Delete {
                id: current.id,
                revision: 1
            })
            .unwrap()
            .is_empty());
        assert!(f.list().unwrap().is_empty());
    }

    #[test]
    fn reject_duplicates_and_invalid_endpoints_before_persistence() {
        let f = Fixture::new();
        for host in [
            "",
            "-p",
            "some host",
            "u@host",
            "192.0.2.999",
            "host:22",
            "x;test",
            "a..b",
            "*.example",
            "a/../x",
            "x%h",
        ] {
            assert_eq!(
                f.add(Input {
                    host: host.into(),
                    ..input()
                })
                .unwrap_err(),
                INVALID
            );
        }
        for user in ["", "-o", "dev@host", "x y", "a/b", "root;cmd"] {
            assert_eq!(
                f.add(Input {
                    user: user.into(),
                    ..input()
                })
                .unwrap_err(),
                INVALID
            );
        }
        for home in ["~/x", "/home/../dev", "/dev//x", "C:/x", "/x\\y"] {
            assert_eq!(
                f.add(Input {
                    codex_home: Some(home.into()),
                    ..input()
                })
                .unwrap_err(),
                INVALID
            );
        }
        assert_eq!(f.add(Input { port: 0, ..input() }).unwrap_err(), INVALID);
        assert!(!f.0.root.exists());
        f.add(input()).unwrap();
        for duplicate in [
            Input {
                label: "new".into(),
                host: "test.EXAMPLE".into(),
                ..input()
            },
            Input {
                host: "192.0.2.3".into(),
                ..input()
            },
        ] {
            assert_eq!(f.add(duplicate).unwrap_err(), "SSH_DIRECT_DUPLICATE");
        }
        assert_eq!(f.list().unwrap().len(), 1);
    }

    #[test]
    fn reject_credentials_actions_and_foreign_ids() {
        for key in [
            "password",
            "privateKey",
            "sshAlias",
            "id",
            "command",
            "canEdit",
            "trusted",
            "proxyCommand",
        ] {
            let mut value = serde_json::to_value(input()).unwrap();
            value[key] = json!("forbidden");
            assert!(
                serde_json::from_value::<Request>(json!({"op":"create","input":value})).is_err()
            );
        }
        for op in ["connect", "test", "deploy", "import"] {
            assert!(serde_json::from_value::<Request>(json!({"op":op})).is_err());
        }
        let f = Fixture::new();
        for id in [
            "ssh-lab-a",
            "ssh-lab-b",
            "local",
            "ssh-01234567-0000-4000-8000-000000000001",
        ] {
            assert_eq!(
                f.0.apply(Request::Delete {
                    id: id.into(),
                    revision: 1
                })
                .unwrap_err(),
                INVALID
            );
        }
        assert!(!f.0.root.exists());
    }

    #[test]
    fn refuse_unrecognized_schema_without_repair() {
        let f = Fixture::new();
        f.add(input()).unwrap();
        let path = f.0.root.join("profiles.sqlite");
        Connection::open(&path)
            .unwrap()
            .execute_batch("PRAGMA user_version=7")
            .unwrap();
        let before = fs::read(&path).unwrap();
        assert_eq!(f.list().unwrap_err(), STORAGE);
        assert_eq!(f.add(input()).unwrap_err(), STORAGE);
        assert_eq!(fs::read(path).unwrap(), before);
    }
}
