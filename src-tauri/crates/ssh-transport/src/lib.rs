//! Read-only SFTP and separately confirmed Linux transactions. No Tauri commands or application state.
#![forbid(unsafe_code)]

mod diagnostics;
pub mod direct;
pub mod helper_index;
mod known_hosts;
mod lab_direct;
mod manager;
mod openssh;
pub mod session_identity;
#[cfg(feature = "lab-b")]
pub use openssh::LabB;
pub mod remote;
mod sftp;

use russh_sftp::client::{error::Error as WireError, RawSftpSession};
use russh_sftp::protocol::StatusCode;
use std::{process::Stdio, time::Duration};
use tokio::{
    io,
    process::{Child, Command},
    time::timeout,
};

pub use manager::{Connection, ConnectionManager, Phase};
pub use sftp::{Entry, MAX_CHUNK};
pub type Result<T> = std::result::Result<T, Error>;

/// Do not return server-provided error text, file contents or SSH diagnostics to the UI.
#[derive(Clone, Copy, Debug, thiserror::Error, PartialEq, Eq)]
pub enum Error {
    #[error("The SSH user does not own the session directory or file.")]
    SessionOwner,
    #[error("The session directory is writable by the group or others. Check its sharing settings.")]
    DirectoryMode,
    #[error("The session file is group or world writable, or has special permission bits.")]
    FileMode,
    #[error("Expected a regular session file without additional hard links.")]
    FileLinks,
    #[error("Use the non-root account that owns this session.")]
    SessionRoot,
    #[error("The SSH user cannot access the session directory, file or backups.")]
    SessionAccess,
    #[error("The session path is missing, linked or invalid. Refresh and check the Codex directory.")]
    SessionPath,
    #[error("Remote Python or the filesystem lacks required safety checks.")]
    SessionUnsupported,
    #[error("Remote Zstandard support is unavailable.")]
    ZstdUnavailable,
    #[error("Compressed session exceeds the remote write limits.")]
    ZstdLimit,
    #[error("Unsafe turn boundaries or subsequent context compaction.")]
    TurnBoundary,
    #[error("Replay size exceeds the permitted budget.")]
    ReplayLimit,
    #[error("Could not verify Codex compaction.")]
    RecompactFailed,
    #[error("Native encrypted summary cannot be transferred safely. No model call or deletion.")]
    ReplayOpaque,
    #[error("Cannot split retained records safely. Check record sizes and tool pairs. No model call or deletion.")]
    ReplaySegment,
    #[error("Codex or its default profile is unavailable. Check the installation and permissions. Nothing deleted.")]
    ReplayEnvironment,
    #[error("Compaction timed out. Nothing deleted. Requests may have consumed tokens.")]
    ReplayTimeout,
    #[error("Codex compaction request failed. Check sign-in, provider and network. Nothing deleted. Usage may apply.")]
    ReplayRequest,
    #[error("Codex returned no verifiable text summary. Nothing deleted. Requests may have consumed tokens.")]
    ReplaySummary,
    #[error("Codex returned an encrypted summary that cannot be transferred safely. Nothing deleted. Usage may apply.")]
    ReplayNativeResult,
    #[error("Unsupported history database trigger.")]
    TurnSchema,
    #[error("This thread includes realtime items.")]
    TurnRealtime,
    #[error("History positions do not match this rollout.")]
    TurnCoordinates,
    #[error("Turn preview or history exceeds its limit ({0}).")]
    TurnBytes(u64),
    #[error("Turn preview or history exceeds its limit ({0}).")]
    TurnRows(u64),
    #[error("Turn preview or history exceeds its limit ({0}).")]
    TurnLine(u64),
    #[error("Turn preview or history exceeds its limit ({0}).")]
    TurnCount(u64),
    #[error("Turn preview or history exceeds its limit ({0}).")]
    TurnHashes(u64),
    #[error("Turn preview or history exceeds its limit ({0}).")]
    TurnHistory(u64),
    #[error("Codex projection is busy, incompatible or inconsistent.")]
    ProjectionConflict,
    #[error("A previous Codex update needs reconciliation.")]
    ProjectionPending,
    #[error("Remote file operation failed. Recheck the file and backups.")]
    SessionIO,
    #[error("File is not writable, has extended attributes or a different group.")]
    SessionMetadata,
    #[error("The backup directory must be private to its owner.")]
    BackupMode,
    #[error("ReleaseUnavailable")]
    ReleaseUnavailable,
    #[error("ReleaseBusy")]
    ReleaseBusy,
    #[error("ReleaseRelated")]
    ReleaseRelated,
    #[error("ReleasePending")]
    ReleasePending,
    #[error("ReleaseStopped")]
    ReleaseStopped,
    #[error("active writer or recent changes")]
    Active,
    #[error("message occurs more than once")]
    Ambiguous,
    #[error("External trust material was revoked")]
    TrustRevoked,
    #[error("Unsupported host trust policy")]
    TrustUnsupported,
    #[error("Matching public identity is unavailable")]
    PublicMissing,
    #[error("Helper unavailable for this lab")]
    HelperUnsupported,
    #[error("Helper execution not authorized")]
    HelperConsent,
    #[error("Helper startup or verification failed")]
    HelperFailed,
    #[error("Helper cache unavailable")]
    HelperCache,
    #[error("unknown session key for this source")]
    UnknownSession,
    #[error("invalid or incomplete Codex JSONL")]
    InvalidRecording,
    #[error("invalid Codex JSONL at line {0}")]
    InvalidRecordingAt(u32),
    #[error("invalid SSH source binding")]
    InvalidBinding,
    #[error("dedicated WSL endpoint is not active")]
    LabInactive,
    #[error("SSH source target changed")]
    BindingChanged,
    #[error("SSH connection busy")]
    Busy,
    #[error("SSH request expired in queue")]
    QueueTimeout,
    #[error("SSH request cancelled")]
    Cancelled,
    #[error("SSH host identity has changed")]
    HostKeyChanged,
    #[error("SSH host is not trusted")]
    HostUnknown,
    #[error("SSH host identity verification failed")]
    HostVerification,
    #[error("SSH authentication failed")]
    Authentication,
    #[error("SFTP subsystem unavailable")]
    SftpUnavailable,
    #[error("SSH host name resolution failed")]
    Resolution,
    #[error("SSH connection refused")]
    Refused,
    #[error("Codex sessions directory not found")]
    MissingSessions,
    #[error("invalid SSH alias")]
    InvalidAlias,
    #[error("OpenSSH client not found")]
    MissingClient,
    #[error("unable to start SSH client")]
    Launch,
    #[error("SSH process cleanup failed")]
    Cleanup,
    #[error("SFTP operation timed out")]
    Timeout,
    #[error("SFTP connection closed")]
    Closed,
    #[error("unsupported SFTP version")]
    Version,
    #[error("unexpected SFTP response")]
    Protocol,
    #[error("invalid session path or file type")]
    UnsafePath,
    #[error("SFTP read limit exceeded")]
    Limit,
    #[error("file or directory not found")]
    NotFound,
    #[error("access denied")]
    Denied,
    #[error("file changed during read")]
    Changed,
}

impl From<WireError> for Error {
    fn from(error: WireError) -> Self {
        match error {
            WireError::Timeout => Self::Timeout,
            WireError::Status(s) => match s.status_code {
                StatusCode::PermissionDenied => Self::Denied,
                StatusCode::NoSuchFile => Self::NotFound,
                StatusCode::ConnectionLost | StatusCode::NoConnection => Self::Closed,
                _ => Self::Protocol,
            },
            WireError::IO(_) | WireError::UnexpectedBehavior(_) => Self::Closed,
            _ => Self::Protocol,
        }
    }
}

struct Session {
    wire: RawSftpSession,
    child: Child,
    diagnostics: diagnostics::Diagnostics,
}

impl Session {
    fn spawn(mut command: Command) -> Result<Self> {
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .map_err(|e| match e.kind() {
                io::ErrorKind::NotFound => Error::MissingClient,
                _ => Error::Launch,
            })?;
        let stream = io::join(
            child.stdout.take().ok_or(Error::Launch)?,
            child.stdin.take().ok_or(Error::Launch)?,
        );
        Ok(Self {
            wire: RawSftpSession::new(stream),
            diagnostics: diagnostics::Diagnostics::start(child.stderr.take().ok_or(Error::Launch)?),
            child,
        })
    }

    async fn stop(mut self) -> Result<Option<Error>> {
        let _ = self.wire.close_session();
        match timeout(Duration::from_millis(500), self.child.wait()).await {
            Ok(Ok(_)) => Ok(()),
            Ok(Err(_)) => Err(Error::Cleanup),
            Err(_) => self.child.kill().await.map_err(|_| Error::Cleanup),
        }?;
        Ok(self.diagnostics.finish().await)
    }
}

/// A single source with a bounded, serialized SFTP request stream.
/// Only the host process owns this object. Never pass an IPC-supplied path as home.
pub struct Reader {
    session: Option<Session>,
    root: String,
    deadline: Duration,
}

impl Reader {
    /// Uses the system client's trusted SSH config. No automatic connection on startup.
    pub async fn connect(alias: &str, codex_home: Option<&str>) -> Result<Self> {
        Self::start(
            openssh::command(alias, false)?,
            codex_home,
            Duration::from_secs(15),
        )
        .await
    }

    async fn start(command: Command, home: Option<&str>, deadline: Duration) -> Result<Self> {
        Self::start_notifying(command, home, deadline, || {}).await
    }

    async fn start_notifying(
        command: Command,
        home: Option<&str>,
        deadline: Duration,
        validating: impl FnOnce(),
    ) -> Result<Self> {
        if let Some(path) = home {
            if !memory_forge_ssh_profile::valid_home(path) {
                return Err(Error::UnsafePath);
            }
        }
        let mut reader = Self {
            session: Some(Session::spawn(command)?),
            root: String::new(),
            deadline,
        };
        reader
            .request(async |wire| {
                if wire.init().await?.version != 3 {
                    return Err(Error::Version);
                }
                Ok(())
            })
            .await?;
        validating();
        reader.root = reader
            .request(async |wire| sftp::sessions_root(wire, home).await)
            .await
            .map_err(|e| {
                if e == Error::NotFound {
                    Error::MissingSessions
                } else {
                    e
                }
            })?;
        Ok(reader)
    }

    async fn request<T>(
        &mut self,
        op: impl AsyncFnOnce(&RawSftpSession) -> Result<T>,
    ) -> Result<T> {
        self.request_with_deadline(self.deadline, op).await
    }

    async fn request_with_deadline<T>(
        &mut self,
        deadline: Duration,
        op: impl AsyncFnOnce(&RawSftpSession) -> Result<T>,
    ) -> Result<T> {
        // Cancellation drops the process guard, never reuses a possibly open remote handle.
        let session = self.session.take().ok_or(Error::Closed)?;
        let result = timeout(deadline, op(&session.wire))
            .await
            .unwrap_or(Err(Error::Timeout));
        match result {
            Ok(_) | Err(Error::NotFound | Error::Denied | Error::Changed | Error::UnsafePath) => {
                self.session = Some(session);
            }
            _ => {
                let diagnostic = session.stop().await?;
                if let (Err(Error::Closed), Some(reason)) = (&result, diagnostic) {
                    return Err(reason);
                }
            }
        }
        result
    }

    /// List one directory relative to sessions/. Empty means the root itself.
    pub async fn list(&mut self, relative: &str) -> Result<Vec<Entry>> {
        let path = sftp::resolve(&self.root, relative, true)?;
        self.request(async |wire| sftp::list(wire, &path).await)
            .await
    }

    /// Return up to MAX_CHUNK bytes. UTF-8 decoding belongs above the byte stream.
    pub async fn read_chunk(&mut self, relative: &str, offset: u64, len: u32) -> Result<Vec<u8>> {
        if len == 0 || len > MAX_CHUNK || offset.checked_add(u64::from(len)).is_none() {
            return Err(Error::Limit);
        }
        self.read_plan(relative, sftp::ReadPlan::Chunk { offset, len })
            .await
    }

    async fn read_plan(&mut self, relative: &str, plan: sftp::ReadPlan) -> Result<Vec<u8>> {
        let path = sftp::resolve(&self.root, relative, false)?;
        // A detail consists of many bounded packets over the same open handle.
        let deadline = if matches!(plan, sftp::ReadPlan::Whole(_) | sftp::ReadPlan::Window(..)) {
            Duration::from_secs(120)
        } else {
            self.deadline
        };
        self.request_with_deadline(deadline, async |wire| sftp::read(wire, &path, plan).await)
            .await
    }

    pub async fn disconnect(mut self) -> Result<()> {
        if let Some(session) = self.session.take() {
            session.stop().await?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests;
