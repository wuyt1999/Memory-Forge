//! Read-only helper wire contract. No process, SSH, filesystem or desktop dependencies.
#![forbid(unsafe_code)]

mod frame;
mod session;
#[cfg(test)]
mod tests;

use serde::{Deserialize, Serialize};
pub use session::{Incoming, Protocol};

pub const VERSION: u16 = 1;
pub const MAX_REQUEST: usize = 64 * 1024;
pub const MAX_REPLY: usize = 1024 * 1024;
pub const MAX_DETAIL: u32 = 32 * 1024 * 1024;
pub const MAX_PAGE: usize = 100;
pub const MAX_FILES: u32 = 100_000;
pub const MAX_CHUNK: usize = 512 * 1024;

pub type Result<T> = std::result::Result<T, Error>;

/// Never include raw payloads, stderr or paths in diagnostics.
#[derive(Clone, Copy, Debug, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("channel unavailable")]
    Io,
    #[error("incomplete frame")]
    Truncated,
    #[error("invalid frame length")]
    Length,
    #[error("invalid protocol message")]
    Invalid,
    #[error("unexpected protocol state")]
    State,
    #[error("incompatible protocol version")]
    Version,
    #[error("capability unavailable")]
    Unsupported,
    #[error("too many active requests")]
    Busy,
}

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum Code {
    UnsupportedVersion,
    UnsupportedOperation,
    InvalidRequest,
    Limit,
    Busy,
    PermissionDenied,
    UnsafePath,
    UnknownSession,
    SessionChanged,
    StaleSnapshot,
    InvalidRecording,
    Cancelled,
    Timeout,
    Internal,
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug)]
#[serde(deny_unknown_fields)]
pub struct Versions {
    pub min: u16,
    pub max: u16,
}

impl Versions {
    pub fn negotiate(self) -> Result<u16> {
        if self.min == 0 || self.max < self.min {
            return Err(Error::Invalid);
        }
        if !(self.min..=self.max).contains(&VERSION) {
            return Err(Error::Version);
        }
        Ok(VERSION)
    }
}

#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Capabilities {
    pub inventory: bool,
    pub batch_summary: bool,
    pub read_detail: bool,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub id: u32,
    pub action: Action,
}

#[derive(Serialize, Deserialize)]
#[serde(
    tag = "op",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Action {
    Hello {
        protocol: Versions,
        client_version: String,
    },
    ListSessions {
        snapshot_id: Option<String>,
        offset: u32,
        limit: u16,
        summaries: bool,
    },
    BatchSummary {
        snapshot_id: String,
        keys: Vec<String>,
    },
    ReadSession {
        snapshot_id: String,
        session_key: String,
        expected_revision: String,
    },
    /// Shares the target id. A completed request wins a cancellation race.
    Cancel {},
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Reply {
    pub id: u32,
    pub event: Event,
}

#[derive(Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Event {
    Hello {
        protocol: u16,
        helper_version: String,
        capabilities: Capabilities,
    },
    Page {
        snapshot_id: String,
        total: u32,
        skipped_directories: u32,
        items: Vec<Item>,
    },
    Summaries {
        snapshot_id: String,
        items: Vec<Item>,
    },
    Progress {
        done: u32,
        total: u32,
    },
    Chunk {
        offset: u32,
        data: String,
    },
    Complete {
        size: u32,
        revision: String,
    },
    Error {
        code: Code,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(
    tag = "status",
    rename_all = "camelCase",
    rename_all_fields = "camelCase",
    deny_unknown_fields
)]
pub enum Item {
    Available {
        key: String,
        revision: String,
        relative_path: String,
        size: u64,
        modified_ns: i64,
        summary: Option<Summary>,
    },
    Unavailable {
        key: String,
        code: Code,
    },
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Summary {
    pub session_id: String,
    pub cwd: String,
    pub preview: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<Box<Agent>>,
    pub prefix_length: u32,
    pub prefix_sha256: String,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Agent {
    pub parent_session_id: Option<String>,
    pub depth: Option<i32>,
    pub nickname: Option<String>,
    pub path: Option<String>,
    pub role: Option<String>,
}

impl Agent {
    pub fn valid(&self) -> bool {
        [
            &self.parent_session_id,
            &self.nickname,
            &self.path,
            &self.role,
        ]
        .into_iter()
        .flatten()
        .all(|s| s.len() <= 4096 && !s.chars().any(char::is_control))
    }
}
