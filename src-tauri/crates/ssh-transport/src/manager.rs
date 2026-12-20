//! One worker per registered SSH source. Handles belong to a single attempt:
//! replacing a failed connection cannot redirect queued work to its successor.
use crate::{openssh, Entry, Error, Reader, Result};
use std::{collections::HashMap, time::Duration};
use tokio::{
    process::Command,
    sync::{mpsc, oneshot, watch},
    time::{sleep, timeout},
};

#[cfg(test)]
mod tests;

const QUEUE: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Phase {
    Connecting,
    CheckingDirectory,
    Ready,
    Failed(Error),
    Lost(Error),
    Disconnected,
    IdleExpired,
}

impl Phase {
    fn terminal(self) -> bool {
        !matches!(
            self,
            Self::Connecting | Self::CheckingDirectory | Self::Ready
        )
    }

    fn error(self) -> Error {
        match self {
            Self::Failed(e) | Self::Lost(e) => e,
            Self::Connecting | Self::CheckingDirectory => Error::Busy,
            _ => Error::Closed,
        }
    }
}

#[derive(Clone, Copy)]
struct Limits {
    connect: Duration,
    operation: Duration,
    queue: Duration,
    idle: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            connect: Duration::from_secs(15),
            operation: Duration::from_secs(15),
            queue: Duration::from_secs(5),
            idle: Duration::from_secs(300),
        }
    }
}

struct Binding {
    alias: String,
    home: Option<String>,
    connection: Connection,
}

#[derive(Default)]
pub struct ConnectionManager {
    bindings: HashMap<String, Binding>,
    limits: Limits,
}

impl ConnectionManager {
    /// Inputs must come from the registered profile, never directly from IPC.
    /// Repeating the same call shares an in-progress or ready connection.
    pub fn connect(&mut self, id: &str, alias: &str, home: Option<&str>) -> Result<Connection> {
        self.begin(id, alias, home, || openssh::command(alias, false))
    }

    /// Fixed WSL lab endpoint. Never called with an IPC-supplied directory.
    pub fn connect_lab(&mut self, id: &str, dir: &std::path::Path) -> Result<Connection> {
        self.begin(id, "MF-Lab-A", Some("/home/mf-test/.codex"), || {
            openssh::lab_command(dir)
        })
    }

    #[cfg(feature = "lab-b")]
    pub fn connect_lab_b(&mut self) -> Result<Connection> {
        self.begin(
            "ssh-lab-b",
            "MF-Lab-B",
            Some("/home/mf-helper/.codex"),
            || crate::LabB::Sftp.command(),
        )
    }

    /// Only a frozen Lab-A plan can issue a live command.
    pub fn lab_direct(&mut self, plan: &crate::direct::Frozen) -> Result<Connection> {
        if self.bindings.contains_key(plan.source_id()) {
            return Err(Error::Busy);
        }
        self.begin(
            plan.source_id(),
            "lab-direct",
            Some("/home/mf-test/.codex"),
            || plan.lab_command(),
        )
    }
    #[cfg(windows)]
    pub fn live(
        &mut self,
        id: &str,
        plan: &crate::direct::Frozen,
        grant: &crate::direct::authorization::Authorized,
    ) -> Result<Connection> {
        if !id.starts_with("ssh-live-")
            || id.replacen("ssh-live-", "ssh-direct-", 1) != plan.source_id()
            || self.bindings.contains_key(id)
        {
            return Err(Error::InvalidBinding);
        }
        self.begin(id, "live-profile", plan.home(), || {
            let cmd = grant.command(plan)?;
            #[cfg(not(feature = "offline-tests"))]
            {
                Ok(cmd)
            }
            #[cfg(feature = "offline-tests")]
            {
                drop(cmd);
                let mut child = Command::new(std::env::current_exe().map_err(|_| Error::Launch)?);
                child
                    .arg("--synthetic-sftp")
                    .env("MF_SAMPLE_HOME", plan.home().unwrap_or("/preview/.codex"))
                    .creation_flags(0x08000000);
                Ok(child)
            }
        })
    }

    pub fn preview(&mut self, id: &str, plan: &crate::direct::Frozen) -> Result<Connection> {
        if plan.lab.is_some()
            || !(id.starts_with("ssh-preview-") || id.starts_with("ssh-plan-"))
            || id
                .replacen("ssh-preview-", "ssh-direct-", 1)
                .replacen("ssh-plan-", "ssh-direct-", 1)
                != plan.source_id()
        {
            return Err(Error::InvalidBinding);
        }
        plan.verify_material()?;
        let home = plan.home().ok_or(Error::UnsafePath)?;
        self.begin(id, "preview", Some(home), || {
            let mut child = Command::new(std::env::current_exe().map_err(|_| Error::Launch)?);
            child.arg("--synthetic-sftp").env("MF_SAMPLE_HOME", home);
            #[cfg(windows)]
            child.creation_flags(0x08000000);
            Ok(child)
        })
    }

    #[cfg(feature = "offline-tests")]
    pub fn offline_fixture(&mut self, id: &str, mode: &str) -> Result<Connection> {
        let mut child = Command::new(std::env::var_os("MF_TEST_NODE").ok_or(Error::Launch)?);
        child
            .arg(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/peer.cjs"))
            .arg(mode)
            .env_remove("NODE_OPTIONS");
        self.simulated(id, child)
    }

    #[cfg(any(test, feature = "offline-tests"))]
    pub(crate) fn simulated(&mut self, id: &str, command: Command) -> Result<Connection> {
        self.begin(id, "synthetic", None, || Ok(command))
    }

    fn begin(
        &mut self,
        id: &str,
        alias: &str,
        home: Option<&str>,
        command: impl FnOnce() -> Result<Command>,
    ) -> Result<Connection> {
        if !id.starts_with("ssh-")
            || id.len() <= 4
            || id.len() > 128
            || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            return Err(Error::InvalidBinding);
        }
        if !memory_forge_ssh_profile::valid_alias(alias) {
            return Err(Error::InvalidAlias);
        }
        if home.is_some_and(|p| !memory_forge_ssh_profile::valid_home(p)) {
            return Err(Error::UnsafePath);
        }
        if let Some(old) = self.bindings.get(id) {
            if old.alias != alias || old.home.as_deref() != home {
                return Err(Error::BindingChanged);
            }
            if !old.connection.phase().terminal() {
                if *old.connection.stop.borrow() {
                    return Err(Error::Busy);
                }
                return Ok(old.connection.clone());
            }
        }
        let home = home.map(str::to_owned);
        let connection = Connection::spawn(id.to_owned(), command()?, home.clone(), self.limits);
        self.bindings.insert(
            id.to_owned(),
            Binding {
                alias: alias.to_owned(),
                home,
                connection: connection.clone(),
            },
        );
        Ok(connection)
    }

    pub fn get(&self, id: &str) -> Option<Connection> {
        self.bindings.get(id).map(|b| b.connection.clone())
    }

    /// Revoke all outstanding handles before deleting or rebinding a profile.
    pub async fn disconnect(&mut self, id: &str) -> Result<()> {
        if let Some(binding) = self.bindings.remove(id) {
            binding.connection.disconnect().await?;
        }
        Ok(())
    }

    pub async fn shutdown(&mut self) -> Result<()> {
        self.signal_all();
        let mut result = Ok(());
        for (_, binding) in self.bindings.drain() {
            if let Err(error) = binding.connection.disconnect().await {
                result = Err(error);
            }
        }
        result
    }

    fn signal_all(&self) {
        for binding in self.bindings.values() {
            binding.connection.cancel();
        }
    }
}

impl Drop for ConnectionManager {
    fn drop(&mut self) {
        self.signal_all();
    }
}

enum Operation {
    BeginBrowsing,
    BoundIdentity(std::sync::Arc<crate::direct::Frozen>),
    List(String),
    Read(String, u64, u32),
    TitleIndex,
    Snapshot(String, crate::sftp::ReadPlan),
}

enum Reply {
    Browsing,
    Identity(Option<memory_forge_remote_cache::Identity>),
    Entries(Vec<Entry>),
    Bytes(Vec<u8>),
}

struct Job {
    operation: Operation,
    started: oneshot::Sender<()>,
    reply: oneshot::Sender<Result<Reply>>,
}

/// Cloneable, source-bound client. The worker owns the only Reader.
#[derive(Clone)]
pub struct Connection {
    pub(crate) source_id: String,
    jobs: mpsc::Sender<Job>,
    phase: watch::Receiver<Phase>,
    stop: watch::Sender<bool>,
    queue_timeout: Duration,
}

impl Connection {
    fn spawn(source_id: String, command: Command, home: Option<String>, limits: Limits) -> Self {
        let (jobs, queue) = mpsc::channel(QUEUE);
        let (state, phase) = watch::channel(Phase::Connecting);
        let (stop, mut stopping) = watch::channel(false);
        tokio::spawn(async move {
            let terminal = run(command, home, limits, queue, &state, &mut stopping).await;
            state.send_replace(terminal);
        });
        Self {
            source_id,
            jobs,
            phase,
            stop,
            queue_timeout: limits.queue,
        }
    }

    pub fn subscribe(&self) -> watch::Receiver<Phase> {
        self.phase.clone()
    }

    pub fn phase(&self) -> Phase {
        *self.phase.borrow()
    }

    pub async fn ready(&self) -> Result<()> {
        let mut state = self.subscribe();
        let phase = *state
            .wait_for(|p| *p == Phase::Ready || p.terminal())
            .await
            .map_err(|_| Error::Closed)?;
        if phase != Phase::Ready {
            return Err(phase.error());
        }
        if *self.stop.borrow() {
            return Err(Error::Cancelled);
        }
        Ok(())
    }

    fn cancel(&self) {
        self.stop.send_replace(true);
    }

    pub async fn disconnect(&self) -> Result<()> {
        self.cancel();
        let mut state = self.subscribe();
        let phase = *state
            .wait_for(|p| p.terminal())
            .await
            .map_err(|_| Error::Closed)?;
        match phase {
            Phase::Failed(Error::Cleanup) | Phase::Lost(Error::Cleanup) => Err(Error::Cleanup),
            _ => Ok(()),
        }
    }

    async fn submit(&self, operation: Operation) -> Result<Reply> {
        let phase = self.phase();
        if phase != Phase::Ready {
            return Err(phase.error());
        }
        if *self.stop.borrow() {
            return Err(Error::Cancelled);
        }
        let (reply, response) = oneshot::channel();
        let (started, mut ack) = oneshot::channel();
        self.jobs
            .try_send(Job {
                operation,
                started,
                reply,
            })
            .map_err(|e| match e {
                mpsc::error::TrySendError::Full(_) => Error::Busy,
                mpsc::error::TrySendError::Closed(_) => Error::Closed,
            })?;
        if timeout(self.queue_timeout, &mut ack).await.is_err() {
            // Close first: either the worker already acknowledged the job, or it
            // cannot start it after we report a queue timeout.
            ack.close();
            if ack.try_recv().is_err() {
                return Err(Error::QueueTimeout);
            }
        }
        response.await.unwrap_or_else(|_| {
            Err(if *self.stop.borrow() {
                Error::Cancelled
            } else {
                Error::Closed
            })
        })
    }

    pub(crate) async fn bound_identity(
        &self,
        plan: std::sync::Arc<crate::direct::Frozen>,
    ) -> Result<Option<memory_forge_remote_cache::Identity>> {
        if (plan.lab.is_some() && self.source_id != plan.source_id())
            || (plan.lab.is_none()
                && !self.source_id.starts_with("ssh-preview-")
                && !self.source_id.starts_with("ssh-plan-")
                && !self.source_id.starts_with("ssh-live-"))
            || self
                .source_id
                .replacen("ssh-live-", "ssh-direct-", 1)
                .replacen("ssh-preview-", "ssh-direct-", 1)
                .replacen("ssh-plan-", "ssh-direct-", 1)
                != plan.source_id()
        {
            return Err(Error::InvalidBinding);
        }
        match self.submit(Operation::BoundIdentity(plan)).await? {
            Reply::Identity(id) => Ok(id),
            _ => Err(Error::Protocol),
        }
    }

    /// The desktop owns one live reader until source switch, disconnect or exit.
    /// Do not generate SFTP traffic just to reset a local timer.
    pub(crate) async fn begin_browsing(&self) -> Result<()> {
        if self.source_id.starts_with("ssh-live-") {
            match self.submit(Operation::BeginBrowsing).await? {
                Reply::Browsing => (),
                _ => return Err(Error::Protocol),
            }
        }
        Ok(())
    }

    pub async fn list(&self, path: &str) -> Result<Vec<Entry>> {
        if path.len() > 4096 {
            return Err(Error::UnsafePath);
        }
        match self.submit(Operation::List(path.to_owned())).await? {
            Reply::Entries(items) => Ok(items),
            _ => Err(Error::Protocol),
        }
    }

    pub(crate) async fn titles(&self) -> Result<Vec<u8>> {
        match self.submit(Operation::TitleIndex).await? {
            Reply::Bytes(bytes) => Ok(bytes),
            _ => Err(Error::Protocol),
        }
    }

    pub(crate) async fn snapshot(
        &self,
        path: &str,
        plan: crate::sftp::ReadPlan,
    ) -> Result<Vec<u8>> {
        match self
            .submit(Operation::Snapshot(path.to_owned(), plan))
            .await?
        {
            Reply::Bytes(bytes) => Ok(bytes),
            _ => Err(Error::Protocol),
        }
    }

    pub async fn read_chunk(&self, path: &str, offset: u64, len: u32) -> Result<Vec<u8>> {
        if path.len() > 4096 {
            return Err(Error::UnsafePath);
        }
        match self
            .submit(Operation::Read(path.to_owned(), offset, len))
            .await?
        {
            Reply::Bytes(bytes) => Ok(bytes),
            _ => Err(Error::Protocol),
        }
    }
}

async fn run(
    command: Command,
    home: Option<String>,
    limits: Limits,
    mut queue: mpsc::Receiver<Job>,
    state: &watch::Sender<Phase>,
    stop: &mut watch::Receiver<bool>,
) -> Phase {
    let opening = Reader::start_notifying(command, home.as_deref(), limits.connect, || {
        state.send_replace(Phase::CheckingDirectory);
    });
    let mut reader = tokio::select! {
        biased;
        _ = stop.changed() => return Phase::Disconnected,
        result = timeout(limits.connect, opening) => match result {
            Ok(Ok(reader)) => reader,
            Ok(Err(error)) => return Phase::Failed(error),
            Err(_) => return Phase::Failed(Error::Timeout),
        }
    };
    reader.deadline = limits.operation;
    state.send_replace(Phase::Ready);
    let mut browsing = false;
    let terminal = loop {
        let Some(session) = reader.session.as_mut() else {
            break Phase::Lost(Error::Closed);
        };
        let job = tokio::select! {
            biased;
            _ = stop.changed() => break Phase::Disconnected,
            _ = session.child.wait() => break Phase::Lost(Error::Closed),
            job = queue.recv() => job,
            _ = sleep(limits.idle), if !browsing => break Phase::IdleExpired,
        };
        let Some(Job {
            operation,
            started,
            mut reply,
        }) = job
        else {
            break Phase::Disconnected;
        };
        if reply.is_closed() || started.send(()).is_err() {
            continue;
        }
        browsing |= matches!(operation, Operation::BeginBrowsing);
        let result = tokio::select! {
            biased;
            _ = stop.changed() => {
                let _ = reply.send(Err(Error::Cancelled));
                break Phase::Disconnected;
            }
            // A cancelled queued request was skipped above. Once on the wire,
            // retire this connection to avoid leaking the open remote handle.
            _ = reply.closed() => break Phase::Disconnected,
            result = execute(&mut reader, operation) => result,
        };
        let error = result.as_ref().err().copied();
        let _ = reply.send(result);
        if reader.session.is_none() {
            break Phase::Lost(error.unwrap_or(Error::Closed));
        }
    };
    if reader.disconnect().await.is_err() {
        return Phase::Lost(Error::Cleanup);
    }
    terminal
}

async fn execute(reader: &mut Reader, operation: Operation) -> Result<Reply> {
    match operation {
        Operation::BeginBrowsing => Ok(Reply::Browsing),
        Operation::BoundIdentity(plan) => plan.bound_identity(reader).map(Reply::Identity),
        Operation::TitleIndex => {
            let root = reader.root.clone();
            reader
                .request_with_deadline(std::time::Duration::from_secs(60), async |wire| {
                    crate::sftp::title_index(wire, &root).await
                })
                .await
                .map(Reply::Bytes)
        }
        Operation::Snapshot(path, plan) => reader.read_plan(&path, plan).await.map(Reply::Bytes),
        Operation::List(path) => reader.list(&path).await.map(Reply::Entries),
        Operation::Read(path, offset, len) => reader
            .read_chunk(&path, offset, len)
            .await
            .map(Reply::Bytes),
    }
}
