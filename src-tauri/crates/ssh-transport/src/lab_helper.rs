use super::{json, Action, Error, Result, Value};
use memory_forge_helper_client::{Client, Limits};
use memory_forge_remote_cache::{CacheMode, CachePolicy};
use memory_forge_remote_protocol::{Code, Item};
use memory_forge_session_core::codex::{self, CodexAgentMetadata, SummaryData};
use memory_forge_ssh::session_identity::{locator, Catalog};
use memory_forge_ssh::{
    helper_index::{self, Inventory, Source},
    remote,
};
use std::{collections::HashMap, path::PathBuf, time::Duration};
use tokio::{
    sync::{mpsc, oneshot},
    time::Instant,
};

fn failure(e: helper_index::Error) -> Error {
    use memory_forge_helper_client::Error as C;
    match e {
        helper_index::Error::Changed
        | helper_index::Error::Client(C::Remote(Code::SessionChanged | Code::StaleSnapshot)) => {
            Error::Changed
        }
        helper_index::Error::Client(C::Remote(Code::PermissionDenied)) => Error::Denied,
        helper_index::Error::Client(C::Remote(Code::Limit)) => Error::Limit,
        helper_index::Error::Client(C::Timeout) => Error::Timeout,
        helper_index::Error::Client(_) => Error::HelperFailed,
        _ => Error::HelperCache,
    }
}

type Target = (
    tokio::process::Command,
    PathBuf,
    memory_forge_remote_cache::Identity,
);
#[cfg(feature = "offline-tests")]
fn target() -> Result<Target> {
    let mut cmd =
        tokio::process::Command::new(std::env::var_os("MF_TEST_NODE").ok_or(Error::Launch)?);
    cmd.env_remove("NODE_OPTIONS")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/index-peer.cjs"))
        .arg(std::env::var("MF_PEER_MODE").map_err(|_| Error::Launch)?);
    let root = PathBuf::from(std::env::var_os("MF_OFFLINE_CACHE").ok_or(Error::Denied)?);
    let id = memory_forge_remote_cache::Identity::new(
        "ssh-lab-b",
        [1; 32],
        "mf-helper",
        "/home/mf-helper/.codex",
        1,
    )
    .map_err(|_| Error::Denied)?;
    Ok((cmd, root, id))
}

#[cfg(all(not(feature = "offline-tests"), feature = "lab-b"))]
fn target() -> Result<Target> {
    let cmd = memory_forge_ssh::LabB::Run.command()?;
    let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or(Error::Denied)?)
        .join("MemoryForge-Lab/ssh-b");
    let id = remote::lab_identity(&dir, true)?;
    let root = PathBuf::from(std::env::var_os("APPDATA").ok_or(Error::Denied)?)
        .join("dev.memoryforge.sshlab");
    Ok((cmd, root, id))
}

#[cfg(not(any(feature = "lab-b", feature = "offline-tests")))]
fn target() -> Result<Target> {
    Err(Error::HelperUnsupported)
}

type Job = (Action, oneshot::Sender<Result<Value>>);
pub struct Link(mpsc::Sender<Job>);
impl Link {
    pub async fn start(
        source_id: &'static str,
        standard: bool,
        test: bool,
    ) -> Result<Option<Self>> {
        let (cmd, root, id) = target()?;
        let client = Client::start(cmd, Limits::default())
            .await
            .map_err(|_| Error::HelperFailed)?;
        if client.helper_version != "0.1.0"
            || !client.capabilities.batch_summary
            || !client.capabilities.read_detail
            || !client.capabilities.inventory
        {
            return Err(Error::HelperFailed);
        }
        if test {
            client.disconnect().await.map_err(|_| Error::HelperFailed)?;
            return Ok(None);
        }
        let policy = CachePolicy {
            mode: if standard {
                CacheMode::Standard
            } else {
                CacheMode::Strict
            },
            ..Default::default()
        };
        let source = Source::open(client, &root, id, policy)
            .await
            .map_err(failure)?;
        let (tx, rx) = mpsc::channel(1);
        tokio::spawn(run(source_id, source, standard, rx));
        Ok(Some(Self(tx)))
    }
    pub async fn send(&self, a: Action) -> Result<Value> {
        let (tx, rx) = oneshot::channel();
        self.0.send((a, tx)).await.map_err(|_| Error::Closed)?;
        rx.await.map_err(|_| Error::Closed)?
    }
}

async fn run(
    source_id: &'static str,
    mut source: Source,
    standard: bool,
    mut jobs: mpsc::Receiver<Job>,
) {
    let mut deadline = Instant::now() + Duration::from_secs(300);
    let mut job: Option<Job> = None;
    'scan: loop {
        let (action, tx) = if let Some(j) = job.take() {
            j
        } else {
            tokio::select! {
            _=tokio::time::sleep_until(deadline)=>break,
            next=jobs.recv()=>match next{Some(j)=>j,None=>break}
            }
        };
        if !matches!(action, Action::Refresh {}) {
            let _ = tx.send(if matches!(action, Action::Status {}) {
                Ok(Value::Null)
            } else {
                Err(Error::UnknownSession)
            });
            continue;
        }
        let inventory = match source.refresh().await {
            Ok(view) => view,
            Err(e) => {
                let _ = tx.send(Err(failure(e)));
                continue;
            }
        };
        let mut page = Page::new(source_id, inventory, standard);
        let _=tx.send(Ok(json!({"total":page.paths.len(),"skippedDirectories":page.view.skipped_directories,"unreadable":page.view.unavailable})));
        deadline = Instant::now() + Duration::from_secs(300);
        loop {
            let (action, tx) = tokio::select! {
            _=tokio::time::sleep_until(deadline)=>break 'scan,
            next=jobs.recv()=>match next{Some(j)=>j,None=>break 'scan}
            };
            if matches!(action, Action::Refresh {}) {
                job = Some((action, tx));
                continue 'scan;
            }
            if matches!(action, Action::Detail { .. } | Action::Page { .. }) {
                deadline = Instant::now() + Duration::from_secs(300);
            }
            let result = page.execute(action).await;
            if page.view.closed() {
                let _ = tx.send(Err(Error::Closed));
                break 'scan;
            }
            let _ = tx.send(result);
        }
    }
    let _ = source.disconnect().await;
}

struct Page<'a> {
    view: Inventory<'a>,
    standard: bool,
    paths: Vec<String>,
    source_id: &'static str,
    keys: Catalog<usize>,
    reused: usize,
    skipped: usize,
    scheduled: usize,
}
impl<'a> Page<'a> {
    fn new(source_id: &'static str, view: Inventory<'a>, standard: bool) -> Self {
        let mut paths = view.paths().to_vec();
        paths.sort_by_cached_key(|p| std::cmp::Reverse(view.modified(p)));
        let scheduled = view.report().needs_metadata().count();
        Self {
            view,
            standard,
            paths,
            source_id,
            keys: Catalog::default(),
            reused: 0,
            skipped: 0,
            scheduled,
        }
    }
    fn cache(&self) -> Result<Value> {
        Ok(
            json!({"mode":if self.standard{"standard"}else{"strict"},"reused":self.reused,"scheduled":self.scheduled,"pending":self.view.pending().map_err(failure)?,"skipped":self.skipped}),
        )
    }
    async fn execute(&mut self, a: Action) -> Result<Value> {
        match a {
            Action::Status {} => Ok(Value::Null),
            Action::IndexStep {} => {
                if let Some(batch) = self.view.index_next().await.map_err(failure)? {
                    self.skipped += batch.skipped;
                }
                self.cache()
            }
            Action::Detail { key } => {
                let path = &self.paths[*self.keys.resolve(&key)?];
                let body = self.view.detail(path).await.map_err(failure)?;
                let name = path
                    .rsplit('/')
                    .next()
                    .unwrap_or_default()
                    .trim_end_matches(".jsonl")
                    .to_owned();
                let detail = tokio::task::spawn_blocking(move || remote::decode(body, &key, &name))
                    .await
                    .map_err(|_| Error::InvalidRecording)??;
                self.keys.verify(&detail.session_key, &detail.session_id)?;
                serde_json::to_value(detail).map_err(|_| Error::Protocol)
            }
            Action::Page { offset, limit } => self.page(offset, limit).await,
            _ => Err(Error::InvalidBinding),
        }
    }
    async fn page(&mut self, offset: usize, limit: usize) -> Result<Value> {
        let end = offset.saturating_add(limit).min(self.paths.len());
        let paths = self.paths.get(offset..end).ok_or(Error::Limit)?;
        let mut summaries = HashMap::new();
        let mut missing = Vec::new();
        let mut verified = if self.standard {
            self.view.verified_previews(paths).await.map_err(failure)?
        } else {
            HashMap::new()
        };
        for path in paths {
            if let Some(m) = verified.remove(path) {
                if let Some(preview) = m.preview {
                    summaries.insert(
                        path.clone(),
                        SummaryData {
                            session_id: m.session_id,
                            cwd: m.project_path,
                            preview,
                            agent: None,
                        },
                    );
                    self.reused += 1;
                    continue;
                }
            }
            missing.push(path.clone());
        }
        for batch in missing.chunks(16) {
            for row in self.view.visible(batch).await.map_err(failure)? {
                if let Item::Available {
                    relative_path,
                    summary: Some(s),
                    ..
                } = row
                {
                    let agent = s.agent.map(|a| CodexAgentMetadata {
                        parent_session_id: a.parent_session_id,
                        depth: a.depth,
                        nickname: a.nickname,
                        path: a.path,
                        role: a.role,
                    });
                    summaries.insert(
                        relative_path,
                        SummaryData {
                            session_id: s.session_id,
                            cwd: s.cwd,
                            preview: s.preview,
                            agent,
                        },
                    );
                }
            }
        }
        let mut items = Vec::new();
        let mut unavailable = Vec::new();
        for (i, path) in paths.iter().enumerate() {
            let key = locator(self.source_id, path);
            if let Some(s) = summaries.remove(path) {
                let key = self.keys.register(key, &s.session_id, offset + i);
                let mut item = codex::list_item(
                    s,
                    key,
                    String::new(),
                    self.view.modified(path).ok_or(Error::Changed)?.to_string(),
                    false,
                );
                if !item.preview.trim().is_empty() {
                    item.display_title.clone_from(&item.preview);
                }
                items.push(item);
            } else {
                self.keys.revoke(&key);
                unavailable.push(json!({"key":key,"error":"Changed"}));
            }
        }
        Ok(
            json!({"total":self.paths.len(),"nextOffset":(end<self.paths.len()).then_some(end),"items":items,"unavailable":unavailable,"cache":self.cache()?}),
        )
    }
}
