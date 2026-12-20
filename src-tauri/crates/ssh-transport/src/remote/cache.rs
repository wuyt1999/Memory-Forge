use super::{Inventory, Rollout};
use crate::{Error, Result};
use base64::{engine::general_purpose::STANDARD, Engine};
use memory_forge_remote_cache::{
    Cache, CacheMode, CachePolicy, Coverage, Identity, Metadata, Record, ScanCancel, SyncReport,
};
use memory_forge_session_core::codex::SummaryData;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::Path,
    sync::{Arc, Mutex},
};

type Db = Arc<Mutex<Cache>>;

pub struct LabCache {
    db: Option<Db>,
    standard: bool,
}

pub fn lab_identity(dir: &Path, b: bool) -> Result<Identity> {
    let denied = Error::Denied;
    let pin = std::fs::read_to_string(dir.join("known_hosts")).map_err(|_| denied)?;
    let active = std::fs::read_to_string(dir.join("active.sha256")).map_err(|_| denied)?;
    let digest = format!("{:x}", Sha256::digest(pin.as_bytes()));
    if active.lines().nth(1) != Some(&digest) {
        return Err(denied);
    }
    let key = pin
        .trim_end()
        .strip_prefix(if b {
            "[127.0.0.1]:22223 ssh-ed25519 "
        } else {
            "[127.0.0.1]:22222 ssh-ed25519 "
        })
        .ok_or(denied)?;
    let raw = STANDARD.decode(key).map_err(|_| denied)?;
    if raw.len() != 51 || !raw.starts_with(b"\0\0\0\x0bssh-ed25519\0\0\0\x20") {
        return Err(denied);
    }
    Identity::new(
        if b { "ssh-lab-b" } else { "ssh-lab-a" },
        Sha256::digest(raw).into(),
        if b { "mf-helper" } else { "mf-test" },
        if b {
            "/home/mf-helper/.codex"
        } else {
            "/home/mf-test/.codex"
        },
        1,
    )
    .map_err(|_| denied)
}

impl LabCache {
    /// A managed connection supplies its own verified SFTP root. Each
    /// route has its own cache, even when the saved profile ID is the same.
    pub async fn dynamic(
        connection: &crate::Connection,
        plan: Arc<crate::direct::Frozen>,
    ) -> Result<Option<Self>> {
        let Some(id) = connection.bound_identity(plan.clone()).await? else {
            return Ok(None);
        };
        let live = connection.source_id.starts_with("ssh-live-");
        let planned = connection.source_id.starts_with("ssh-plan-");
        tokio::task::spawn_blocking(move || {
            plan.verify_material()?;
            let exe = std::env::current_exe().map_err(|_| Error::Denied)?;
            let root = exe.parent().ok_or(Error::Denied)?.join(if live {
                "live-v1"
            } else if planned {
                "profile-v1"
            } else if plan.lab.is_some() {
                "lab-direct-v1"
            } else {
                "preview-v1"
            });
            if (live || plan.lab.is_some()) && !root.try_exists().map_err(|_| Error::Denied)? {
                std::fs::create_dir(&root).map_err(|_| Error::Denied)?;
            }
            if !root.symlink_metadata().is_ok_and(|m| m.is_dir()) {
                return Err(Error::UnsafePath);
            }
            let root = if live {
                root.join(plan.live_partition())
            } else if planned {
                root.join(plan.cache_partition())
            } else {
                root.join(plan.auth_namespace())
            };
            match std::fs::create_dir(&root) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
                Err(_) => return Err(Error::Denied),
            }
            Self::at(&root, &id, false).map(Some)
        })
        .await
        .map_err(|_| Error::Denied)?
    }

    pub fn available(&self) -> bool {
        self.db.is_some()
    }

    /// Called only after the SSH handshake and directory check. No path from IPC.
    pub async fn open(dir: &Path, standard: bool) -> Result<Self> {
        Self::open_at(dir, standard, false).await
    }
    pub async fn open_at(dir: &Path, standard: bool, b: bool) -> Result<Self> {
        let dir = dir.to_owned();
        tokio::task::spawn_blocking(move || {
            let id = lab_identity(&dir, b)?;
            let root = std::env::var_os("APPDATA").ok_or(Error::Denied)?;
            Self::at(
                &Path::new(&root).join("dev.memoryforge.sshlab"),
                &id,
                standard,
            )
        })
        .await
        .map_err(|_| Error::Denied)?
    }

    pub(super) fn at(root: &Path, id: &Identity, standard: bool) -> Result<Self> {
        use memory_forge_remote_cache::Error as Failure;
        let policy = CachePolicy {
            mode: if standard {
                CacheMode::Standard
            } else {
                CacheMode::Strict
            },
            ..Default::default()
        };
        let db = match Cache::open_with_policy(root, id, policy) {
            Ok(db) => Some(Arc::new(Mutex::new(db))),
            Err(
                Failure::Busy | Failure::Storage | Failure::Corrupt | Failure::UnsupportedSchema,
            ) => None,
            Err(_) => return Err(Error::Denied),
        };
        Ok(Self { db, standard })
    }
}

#[derive(Default)]
pub(super) struct Index {
    lab: Option<LabCache>,
    report: Option<Arc<SyncReport>>,
    cancel: Option<ScanCancel>,
    candidates: HashMap<usize, Metadata>,
    pending: Vec<Record>,
    work: BTreeSet<usize>,
    scheduled: usize,
    skipped: usize,
    pub(super) reused: usize,
    reads: usize,
}

impl Drop for Index {
    fn drop(&mut self) {
        if let Some(cancel) = self.cancel.take() {
            cancel.cancel();
        }
    }
}

impl Inventory {
    pub fn take_cache(&mut self) -> Option<LabCache> {
        self.cache.lab.take()
    }

    pub async fn attach_cache(&mut self, lab: LabCache) {
        self.cache.lab = Some(lab);
        let Some(db) = self.cache.db() else { return };
        let mut scan = match db.lock() {
            Ok(mut cache) => cache.begin_scan(),
            Err(_) => return,
        };
        self.cache.cancel = Some(scan.cancellation());
        for f in &self.files {
            if scan
                .observe(&f.path, f.version.size, f.version.modified)
                .is_err()
            {
                return;
            }
        }
        let coverage = if self.skipped_directories == 0 {
            Coverage::Complete
        } else {
            Coverage::Partial
        };
        self.cache.report = tokio::task::spawn_blocking(move || {
            db.lock()
                .ok()?
                .commit_scan(scan, coverage)
                .ok()
                .map(Arc::new)
        })
        .await
        .ok()
        .flatten();
        if let Some(report) = &self.cache.report {
            let paths: HashSet<_> = report.needs_metadata().collect();
            self.cache.work = self
                .files
                .iter()
                .enumerate()
                .filter_map(|(i, f)| paths.contains(f.path.as_str()).then_some(i))
                .collect();
            self.cache.scheduled = self.cache.work.len();
        }
    }

    /// One cooperative timeslice. No path or offset is accepted from the UI.
    pub async fn index_step(&mut self) -> Result<()> {
        if self.cache.report.is_none() {
            return Ok(());
        }
        if let Some(&i) = self.cache.work.first() {
            self.page(i, 1).await?;
        }
        Ok(())
    }

    pub fn cache_status(&self) -> Value {
        let c = &self.cache;
        let Some(lab) = &c.lab else {
            return Value::Null;
        };
        let Some(report) = &c.report else {
            return json!({"mode":"direct"});
        };
        json!({"mode":if lab.standard {"standard"} else {"strict"},
            "generation":report.generation,"reused":c.reused,"reads":c.reads,
            "added":report.added.len(),"modified":report.modified.len(),
            "pending":c.work.len(),"scheduled":c.scheduled,"skipped":c.skipped,"removed":report.removed.len()})
    }
}

impl Index {
    pub(super) fn stop_indexing(&mut self) {
        self.work.clear();
        self.scheduled = 0;
    }

    pub(super) fn project_hint(&mut self, index: usize) -> Option<Metadata> {
        self.candidates.remove(&index)
    }

    pub(super) fn processed(&mut self, i: usize, unavailable: bool) {
        if self.work.remove(&i) && unavailable {
            self.skipped += 1;
        }
    }

    fn db(&self) -> Option<Db> {
        self.lab.as_ref()?.db.clone()
    }

    pub(super) async fn prepare(&mut self, files: &[Rollout], start: usize, end: usize) {
        self.pending.clear();
        self.candidates.clear();
        if start >= end || self.report.is_none() {
            return;
        }
        let Some(db) = self.db() else { return };
        let paths: Vec<_> = files[start..end].iter().map(|f| f.path.clone()).collect();
        let rows = tokio::task::spawn_blocking(move || {
            let mut cache = db.lock().ok()?;
            let mut rows = HashMap::new();
            for (i, path) in paths.iter().enumerate() {
                if let Some(meta) = cache.lookup(path, None).ok()?.and_then(|r| r.metadata) {
                    rows.insert(start + i, meta);
                }
            }
            Some(rows)
        })
        .await
        .ok()
        .flatten();
        if let Some(rows) = rows {
            self.candidates = rows;
        } else {
            self.report = None;
        }
    }

    pub(super) fn candidate(&mut self, index: usize) -> Option<Metadata> {
        let meta = self.candidates.get(&index)?;
        if self.lab.as_ref()?.standard && meta.preview.is_some() {
            self.candidates.remove(&index)
        } else {
            None
        }
    }

    pub(super) fn record(
        &mut self,
        index: usize,
        file: &Rollout,
        bytes: &[u8],
        data: &SummaryData,
    ) {
        self.reads += 1;
        if self.report.is_none() || bytes.is_empty() || data.agent.is_some() {
            return;
        }
        let meta = Metadata {
            parser_version: 1,
            session_id: data.session_id.clone(),
            project_path: data.cwd.clone(),
            prefix_length: bytes.len() as u32,
            prefix_sha256: Sha256::digest(bytes).into(),
            preview: self
                .lab
                .as_ref()
                .filter(|l| l.standard && !data.preview.is_empty())
                .map(|_| data.preview.clone()),
        };
        if self.candidates.get(&index) == Some(&meta) {
            return;
        }
        self.pending.push(Record {
            relative_path: file.path.clone(),
            file_size: file.version.size,
            modified_at: file.version.modified,
            metadata: Some(meta),
        });
    }

    pub(super) async fn flush(&mut self) {
        if self.pending.is_empty() {
            return;
        }
        let (Some(db), Some(report)) = (self.db(), self.report.clone()) else {
            return;
        };
        let rows = std::mem::take(&mut self.pending);
        if tokio::task::spawn_blocking(move || db.lock().ok()?.store_metadata(&report, &rows).ok())
            .await
            .ok()
            .flatten()
            .is_none()
        {
            self.report = None;
        }
    }

    pub(super) async fn invalidate(&mut self, path: &str) {
        self.report = None;
        if let Some(db) = self.db() {
            let path = path.to_owned();
            let _ = tokio::task::spawn_blocking(move || db.lock().ok()?.remove(&path).ok()).await;
        }
    }
}
