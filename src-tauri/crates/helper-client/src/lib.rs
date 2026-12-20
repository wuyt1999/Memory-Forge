//! One trusted backend-supplied stdio process per connection. No shell or IPC input.
#![forbid(unsafe_code)]

#[cfg(test)]
mod tests;
mod wire;

use memory_forge_remote_protocol::{Action, Capabilities, Code, Item, MAX_PAGE};
use std::{process::Stdio, sync::Arc, time::Duration};
use tokio::{
    process::{Child, Command},
    sync::{mpsc, oneshot, watch},
    time::{timeout, timeout_at, Instant},
};

type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("helper launch failed")]
    Launch,
    #[error("helper process cleanup failed")]
    Cleanup,
    #[error("helper connection closed")]
    Closed,
    #[error("helper deadline exceeded")]
    Timeout,
    #[error("helper queue full")]
    Busy,
    #[error("invalid helper request")]
    Invalid,
    #[error("incompatible helper")]
    Incompatible,
    #[error("malformed helper response")]
    Protocol,
    #[error("snapshot belongs to another connection")]
    Stale,
    #[error("helper rejected operation: {0:?}")]
    Remote(Code),
}

#[derive(Clone, Copy)]
pub struct Limits {
    pub handshake: Duration,
    pub request: Duration,
    pub cancellation: Duration,
}
impl Default for Limits {
    fn default() -> Self {
        Self {
            handshake: Duration::from_secs(20),
            request: Duration::from_secs(130),
            cancellation: Duration::from_secs(2),
        }
    }
}

#[derive(Clone)]
pub struct Snapshot {
    id: String,
    owner: Arc<()>,
}
pub enum Output {
    Page {
        snapshot: Snapshot,
        total: u32,
        skipped_directories: u32,
        items: Vec<Item>,
    },
    Summaries(Vec<Item>),
    Detail(Vec<u8>),
}

struct Expected {
    size: u64,
    prefix: Option<(u32, String)>,
}

struct Job {
    expected: Option<Expected>,
    action: Action,
    deadline: Instant,
    progress: watch::Sender<Option<(u32, u32)>>,
    done: oneshot::Sender<Result<Output>>,
}

/// Drop to cancel. A pending result is invalidated even if buffered before disconnect.
pub struct Pending {
    done: oneshot::Receiver<Result<Output>>,
    progress: watch::Receiver<Option<(u32, u32)>>,
    stop: watch::Receiver<bool>,
    channel: mpsc::WeakSender<Job>,
    deadline: Instant,
}
impl Pending {
    pub fn progress(&self) -> watch::Receiver<Option<(u32, u32)>> {
        self.progress.clone()
    }
    pub fn cancel(self) {
        drop(self);
    }
    pub async fn wait(mut self) -> Result<Output> {
        tokio::select! {
            biased;
            _ = self.stop.changed() => Err(Error::Closed),
            result = timeout_at(self.deadline, self.done) => {
                let output = result.map_err(|_| Error::Timeout)?.map_err(|_| Error::Closed)??;
                if self.channel.upgrade().is_none_or(|s| s.is_closed()) {
                    return Err(Error::Closed);
                }
                Ok(output)
            },
        }
    }
}

pub struct Client {
    owner: Arc<()>,
    front: mpsc::Sender<Job>,
    back: mpsc::Sender<Job>,
    limits: Limits,
    stop: watch::Sender<bool>,
    finished: watch::Receiver<bool>,
    pub capabilities: Capabilities,
    pub helper_version: String,
}

impl Client {
    /// The caller must construct the command from trusted local policy and verify
    /// the executable. Never expose the command or arguments to the webview.
    pub async fn start(mut command: Command, limits: Limits) -> Result<Self> {
        #[cfg(windows)]
        command.creation_flags(0x08000000);
        let mut child = command
            .kill_on_drop(true)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|_| Error::Launch)?;
        let mut wire = wire::Wire::new(&mut child)?;
        let hello = timeout(limits.handshake, wire.hello())
            .await
            .unwrap_or(Err(Error::Timeout));
        let (capabilities, helper_version) = match hello {
            Ok(info) => info,
            Err(e) => {
                drop(wire);
                reap(child).await?;
                return Err(e);
            }
        };
        let (front, mut foreground) = mpsc::channel(8);
        let (back, mut background) = mpsc::channel(1);
        let (stop, mut stopping) = watch::channel(false);
        let (finish, finished) = watch::channel(false);
        let owner = Arc::new(());
        let generation = owner.clone();
        tokio::spawn(async move {
            loop {
                let job = tokio::select! {
                    biased;
                    _ = stopping.changed() => break,
                    _ = child.wait() => break,
                    job = foreground.recv() => job,
                    job = background.recv() => job,
                };
                let Some(job) = job else { break };
                tokio::select! {
                    biased;
                    _ = stopping.changed() => break,
                    keep = wire.execute(job, &generation, limits.cancellation) => if !keep { break; },
                }
            }
            drop(foreground);
            drop(background);
            drop(wire);
            if reap(child).await.is_ok() {
                finish.send_replace(true);
            }
        });
        Ok(Self {
            owner,
            front,
            back,
            limits,
            stop,
            finished,
            capabilities,
            helper_version,
        })
    }

    pub fn is_closed(&self) -> bool {
        *self.stop.borrow() || self.front.is_closed()
    }

    pub async fn disconnect(&self) -> Result<()> {
        self.stop.send_replace(true);
        let mut finished = self.finished.clone();
        finished
            .wait_for(|v| *v)
            .await
            .map_err(|_| Error::Cleanup)?;
        Ok(())
    }

    fn check(&self, s: &Snapshot) -> Result<String> {
        if !Arc::ptr_eq(&self.owner, &s.owner) {
            return Err(Error::Stale);
        }
        Ok(s.id.clone())
    }

    pub fn page(
        &self,
        snapshot: Option<&Snapshot>,
        offset: u32,
        limit: u16,
        summaries: bool,
    ) -> Result<Pending> {
        if !(1..=MAX_PAGE).contains(&usize::from(limit)) || (snapshot.is_none() && offset != 0) {
            return Err(Error::Invalid);
        }
        if summaries && !self.capabilities.batch_summary {
            return Err(Error::Incompatible);
        }
        self.submit(
            Action::ListSessions {
                snapshot_id: snapshot.map(|s| self.check(s)).transpose()?,
                offset,
                limit,
                summaries,
            },
            None,
            &self.front,
        )
    }

    pub fn background(&self, snapshot: &Snapshot, keys: Vec<String>) -> Result<Pending> {
        self.summaries(snapshot, keys, &self.back)
    }

    /// Visible rows take priority over the next background batch.
    pub fn visible(&self, snapshot: &Snapshot, keys: Vec<String>) -> Result<Pending> {
        self.summaries(snapshot, keys, &self.front)
    }

    fn summaries(
        &self,
        snapshot: &Snapshot,
        keys: Vec<String>,
        queue: &mpsc::Sender<Job>,
    ) -> Result<Pending> {
        if !self.capabilities.batch_summary {
            return Err(Error::Incompatible);
        }
        if !(1..=MAX_PAGE).contains(&keys.len()) || keys.iter().any(|k| k.len() != 64) {
            return Err(Error::Invalid);
        }
        self.submit(
            Action::BatchSummary {
                snapshot_id: self.check(snapshot)?,
                keys,
            },
            None,
            queue,
        )
    }

    pub fn detail(&self, snapshot: &Snapshot, item: &Item) -> Result<Pending> {
        let Item::Available {
            key,
            revision,
            size,
            summary,
            ..
        } = item
        else {
            return Err(Error::Invalid);
        };
        if *size > memory_forge_remote_protocol::MAX_DETAIL as u64 {
            return Err(Error::Remote(Code::Limit));
        }
        if !self.capabilities.read_detail {
            return Err(Error::Incompatible);
        }
        if key.len() != 64 || revision.len() > 128 {
            return Err(Error::Invalid);
        }
        self.submit(
            Action::ReadSession {
                snapshot_id: self.check(snapshot)?,
                session_key: key.clone(),
                expected_revision: revision.clone(),
            },
            Some(Expected {
                size: *size,
                prefix: summary
                    .as_ref()
                    .map(|s| (s.prefix_length, s.prefix_sha256.clone())),
            }),
            &self.front,
        )
    }

    fn submit(
        &self,
        action: Action,
        expected: Option<Expected>,
        queue: &mpsc::Sender<Job>,
    ) -> Result<Pending> {
        let stop = self.stop.subscribe();
        if *stop.borrow() {
            return Err(Error::Closed);
        }
        let (tx, done) = oneshot::channel();
        let (updates, progress) = watch::channel(None);
        let deadline = Instant::now()
            .checked_add(self.limits.request)
            .ok_or(Error::Invalid)?;
        queue
            .try_send(Job {
                expected,
                action,
                deadline,
                progress: updates,
                done: tx,
            })
            .map_err(|e| match e {
                mpsc::error::TrySendError::Closed(_) => Error::Closed,
                mpsc::error::TrySendError::Full(_) => Error::Busy,
            })?;
        Ok(Pending {
            channel: queue.downgrade(),
            done,
            progress,
            stop,
            deadline,
        })
    }
}

impl Drop for Client {
    fn drop(&mut self) {
        self.stop.send_replace(true);
    }
}

async fn reap(mut child: Child) -> Result<()> {
    if !matches!(
        timeout(Duration::from_millis(500), child.wait()).await,
        Ok(Ok(_))
    ) {
        timeout(Duration::from_secs(4), child.kill())
            .await
            .map_err(|_| Error::Cleanup)?
            .map_err(|_| Error::Cleanup)?;
    }
    Ok(())
}
