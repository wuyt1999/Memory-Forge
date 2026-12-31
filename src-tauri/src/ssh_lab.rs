//! Desktop SSH bridge. The WSL binding is never resolved through the P2.5 simulator
//! or the local session adapter. IPC cannot select an executable or SSH config.
#[path = "../crates/ssh-transport/src/known_hosts.rs"]
mod known_hosts;
pub(crate) mod live;
mod process;
pub(crate) mod profiles;
#[path = "../crates/ssh-transport/src/lab_protocol.rs"]
mod protocol;
#[cfg(test)]
mod tests;

use protocol::{Action, Reply, SOURCE, SOURCE_B};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{path::PathBuf, sync::Mutex};
use tokio::sync::{mpsc, oneshot};
use uuid::Uuid;

type Result<T> = std::result::Result<T, &'static str>;
const DESKTOP_VERSION: u8 = 1;

// Resolve trusted target capabilities in the backend. The worker's legacy
// target flag is derived here, never selected independently by the WebView.
#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct Capabilities {
    helper: bool,
    can_browse: bool,
    can_edit: bool,
    can_search: bool,
}

struct Endpoint {
    id: String,
    lab_b: bool,
    capabilities: Capabilities,
}
impl Endpoint {
    fn resolve(id: &str) -> Result<Self> {
        let (id, lab_b) = match id {
            SOURCE => (SOURCE, false),
            SOURCE_B => (SOURCE_B, true),
            _ => return Err("SSH_INVALID_REQUEST"),
        };
        Ok(Self {
            id: id.into(),
            lab_b,
            capabilities: Capabilities {
                helper: lab_b,
                can_browse: true,
                can_edit: false,
                can_search: false,
            },
        })
    }
    fn bind(&self, action: &mut Action) -> Result<()> {
        if let Action::Connect { b, execute, .. } | Action::Test { b, execute, .. } = action {
            if b.is_some_and(|value| value != self.lab_b) || (*execute && !self.capabilities.helper)
            {
                return Err("SSH_INVALID_REQUEST");
            }
            *b = Some(self.lab_b);
        }
        if action.target().is_some_and(|id| id != self.id) || !action.valid() {
            return Err("SSH_INVALID_REQUEST");
        }
        Ok(())
    }
}

type Progress = Option<tauri::ipc::Channel<String>>;
type Job = (Action, oneshot::Sender<Result<Reply>>, Progress);

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct Request {
    version: u8,
    preview_revision: Option<i64>,
    snapshot_id: Option<String>,
    source_id: String,
    generation: Option<String>,
    action: Action,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Response {
    version: u8,
    snapshot_id: Option<String>,
    capabilities: Capabilities,
    source_id: String,
    generation: Option<String>,
    #[serde(flatten)]
    reply: Reply,
}

impl Response {
    fn state(endpoint: &Endpoint, generation: Option<String>, phase: &str) -> Self {
        Self {
            version: DESKTOP_VERSION,
            snapshot_id: None,
            capabilities: endpoint.capabilities,
            source_id: endpoint.id.clone(),
            generation,
            reply: Reply {
                phase: phase.into(),
                error: None,
                data: Value::Null,
            },
        }
    }
}

struct Link {
    snapshot_id: Option<String>,
    source_id: String,
    plan: Option<protocol::DynamicPlan>,
    generation: String,
    jobs: mpsc::Sender<Job>,
    task: tokio::task::JoinHandle<()>,
    starting: bool,
}

impl Drop for Link {
    fn drop(&mut self) {
        self.task.abort();
    }
}

pub(crate) struct Backend {
    dir: PathBuf,
    enabled: bool,
    #[cfg(test)]
    fixture: Option<&'static str>,
    profiles: profiles::Store,
    active: Mutex<Option<Link>>,
}

impl Backend {
    // Merely creating the backend or asking for status must not launch a worker.
    #[cfg(test)]
    fn new(dir: PathBuf, isolated: bool) -> Self {
        Self {
            profiles: profiles::Store::new(dir.join("direct-fixture"), true),
            dir,
            enabled: isolated && cfg!(windows),
            fixture: None,
            active: Mutex::new(None),
        }
    }

    pub(crate) fn desktop(dir: PathBuf, isolated: bool) -> Self {
        Self {
            profiles: profiles::Store::new(dir.join("ssh-direct"), crate::lab::live_ssh(isolated)),
            dir: dir.join("transport"),
            enabled: crate::lab::live_ssh(isolated),
            #[cfg(test)]
            fixture: None,
            active: Mutex::new(None),
        }
    }

    pub(crate) fn shutdown(&self) {
        self.active.lock().unwrap_or_else(|e| e.into_inner()).take();
    }

    fn current(&self, link: &Link) -> bool {
        link.plan.as_ref().is_none_or(|p| {
            self.profiles
                .dynamic_plan(&link.source_id, p.revision as i64)
                .as_ref()
                == Ok(p)
        })
    }

    #[cfg(test)]
    async fn request(&self, request: Request) -> Result<Response> {
        self.request_with_progress(request, None).await
    }

    async fn request_with_progress(&self, request: Request, progress: Progress) -> Result<Response> {
        let Request {
            source_id,
            preview_revision,
            version,
            snapshot_id,
            mut action,
            generation,
        } = request;
        if cfg!(feature = "ssh-live") && !source_id.starts_with("ssh-live-") {
            return Err("SSH_INVALID_REQUEST");
        }
        if version != DESKTOP_VERSION {
            return Err("SSH_UNSUPPORTED_VERSION");
        }
        if matches!(
            action,
            Action::Edit { .. }
                | Action::Restore { .. }
                | Action::Probe { .. }
                | Action::Inspect { .. }
                | Action::TurnPlan { .. }
                | Action::DeleteTurns { .. }
                | Action::Project { .. }
                | Action::RefreshTitles {}
        ) && !source_id.starts_with("ssh-live-")
        {
            return Err("SSH_INVALID_REQUEST");
        }
        let dynamic = source_id.starts_with("ssh-live-")
            || source_id.starts_with("ssh-plan-")
            || source_id.starts_with("ssh-preview-")
            || source_id.starts_with("ssh-direct-");
        let endpoint = if dynamic {
            if !profiles::valid_id(
                &source_id
                    .replacen("ssh-live-", "ssh-direct-", 1)
                    .replacen("ssh-preview-", "ssh-direct-", 1)
                    .replacen("ssh-plan-", "ssh-direct-", 1),
            ) || preview_revision.is_none_or(|v| v <= 0)
                || !action.valid()
            {
                return Err("SSH_INVALID_REQUEST");
            }
            Endpoint {
                id: source_id.clone(),
                lab_b: false,
                capabilities: Capabilities {
                    helper: false,
                    can_browse: true,
                    can_edit: false,
                    can_search: false,
                },
            }
        } else {
            if preview_revision.is_some() {
                return Err("SSH_INVALID_REQUEST");
            }
            Endpoint::resolve(&source_id)?
        };
        if dynamic {
            match &action {
                Action::Connect { standard: true, .. } => return Err("SSH_INVALID_REQUEST"),
                Action::Connect {
                    b: None,
                    mode: protocol::Mode::Sftp,
                    execute: false,
                    ..
                }
                | Action::Test {
                    b: None,
                    mode: protocol::Mode::Sftp,
                    execute: false,
                } => {}
                Action::Connect { .. } | Action::Test { .. } => return Err("SSH_INVALID_REQUEST"),
                _ => {}
            }
        } else {
            endpoint.bind(&mut action)?;
        }
        let source_id = endpoint.id.clone();
        let refresh = matches!(action, Action::Refresh {} | Action::RefreshTitles {});
        let scoped = matches!(
            action,
            Action::Edit { .. }
                | Action::Restore { .. }
                | Action::Probe { .. }
                | Action::Inspect { .. }
                | Action::TurnPlan { .. }
                | Action::DeleteTurns { .. }
                | Action::Project { .. }
                | Action::Page { .. }
                | Action::Window { .. }
                | Action::Detail { .. }
                | Action::IndexStep {}
        );
        if !scoped && snapshot_id.is_some() {
            return Err("SSH_INVALID_REQUEST");
        }
        let status = matches!(action, Action::Status {});
        if !self.enabled {
            return if status {
                Ok(Response::state(&endpoint, None, "disabled"))
            } else {
                Err("SSH_LAB_DISABLED")
            };
        }
        let test = matches!(action, Action::Test { .. });
        let opening = test || matches!(action, Action::Connect { .. });
        let (ticket, expected_snapshot, response) = {
            let mut slot = self.active.lock().map_err(|_| "SSH_INTERNAL")?;
            if slot.as_ref().is_some_and(|link| link.task.is_finished()) {
                slot.take();
            }
            if opening {
                if generation.is_some() {
                    return Err("SSH_INVALID_REQUEST");
                }
                if slot.is_some() {
                    return Err("SSH_BUSY");
                }
                let plan = preview_revision
                    .map(|v| self.profiles.dynamic_plan(&source_id, v))
                    .transpose()?;
                let (jobs, rx) = mpsc::channel(1);
                let task = tokio::spawn(process::run(
                    self.dir.clone(),
                    plan.clone(),
                    rx,
                    #[cfg(test)]
                    self.fixture,
                ));
                *slot = Some(Link {
                    snapshot_id: None,
                    source_id: source_id.clone(),
                    generation: Uuid::new_v4().to_string(),
                    jobs,
                    task,
                    plan,
                    starting: true,
                });
            }
            let Some(link) = slot.as_mut() else {
                return if status {
                    Ok(Response::state(&endpoint, None, "disconnected"))
                } else {
                    Err("SSH_NOT_CONNECTED")
                };
            };
            if link.source_id != source_id
                || link.plan.as_ref().map(|p| p.revision as i64) != preview_revision
            {
                return Err("SSH_STALE_CONNECTION");
            }
            if !opening && !matches!(action, Action::Disconnect {}) && !self.current(link) {
                slot.take();
                return Err("SSH_STALE_CONNECTION");
            }
            let ticket = link.generation.clone();
            if !opening && (!status || generation.is_some()) && generation.as_ref() != Some(&ticket)
            {
                return Err("SSH_STALE_CONNECTION");
            }
            if matches!(action, Action::Disconnect {}) {
                slot.take();
                return Ok(Response::state(&endpoint, None, "disconnected"));
            }
            if !opening && link.starting {
                return if status {
                    Ok(Response::state(&endpoint, Some(ticket), "connecting"))
                } else {
                    Err("SSH_BUSY")
                };
            }
            if scoped && (snapshot_id.is_none() || snapshot_id != link.snapshot_id) {
                return Err("SSH_STALE_SNAPSHOT");
            }
            let (tx, rx) = oneshot::channel();
            link.jobs.try_send((action, tx, progress)).map_err(|_| "SSH_BUSY")?;
            // Revoke old listings immediately. The new opaque ID is disclosed
            // only when this exact refresh succeeds.
            if refresh {
                link.snapshot_id = Some(Uuid::new_v4().to_string());
            }
            (ticket, link.snapshot_id.clone(), rx)
        };
        // No process waits under the registry lock. A disconnect immediately
        // invalidates queued jobs and late replies, including after reconnect.
        let result = response.await.unwrap_or(Err("SSH_WORKER_CLOSED"));
        let mut slot = self.active.lock().map_err(|_| "SSH_INTERNAL")?;
        let Some(current) = slot.as_mut().filter(|s| s.generation == ticket) else {
            return Err("SSH_STALE_CONNECTION");
        };
        if !self.current(current) {
            slot.take();
            return Err("SSH_STALE_CONNECTION");
        }
        current.starting = false;
        let terminal = test || result.as_ref().map_or(true, |r| r.phase != "ready");
        if terminal {
            slot.take();
        } else if (refresh || scoped) && current.snapshot_id != expected_snapshot {
            return Err("SSH_STALE_SNAPSHOT");
        } else if refresh && result.as_ref().is_ok_and(|r| r.error.is_some()) {
            current.snapshot_id = None;
        }
        let reply = result?;
        Ok(Response {
            version: DESKTOP_VERSION,
            capabilities: endpoint.capabilities,
            snapshot_id: if !terminal && (scoped || refresh) && reply.error.is_none() {
                expected_snapshot
            } else {
                None
            },
            source_id,
            generation: (!terminal).then_some(ticket),
            reply,
        })
    }
}

#[tauri::command]
pub(crate) async fn ssh_lab_remote(
    backend: tauri::State<'_, Backend>,
    request: Request,
    progress: Option<tauri::ipc::JavaScriptChannelId>,
    webview: tauri::Webview,
) -> Result<Response> {
    let progress = progress.map(|id| id.channel_on(webview));
    // Backend::request_with_progress checks live-only actions, version digests, snapshot and current plan.
    backend.request_with_progress(request, progress).await
}
