//! Shared by the isolated desktop build and its local stdio worker.
//! Keep the two Cargo dependency graphs independent.
use serde::{Deserialize, Serialize};
use serde_json::Value;

pub const LAB_A_IDENTITY: &str = "MemoryForge-Lab-A (dedicated key)";
pub const SOURCE: &str = "ssh-lab-a";
pub const SOURCE_B: &str = "ssh-lab-b";
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub enum Mode {
    #[default]
    Auto,
    Sftp,
    Helper,
}
/// Private first frame for a dynamic worker, never a WebView action.
/// Live material is sent over private stdin only, never via process arguments.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DynamicPlan {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub live: Option<LiveTarget>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub offline: Option<OfflineTarget>,
    pub source: String,
    pub revision: u64,
    pub port: u16,
    pub endpoint: [u8; 32],
    pub key_file: bool,
    pub memory_only: bool,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LiveTarget {
    pub host: String,
    pub login: String,
    pub home: Option<String>,
    pub identity: Option<String>,
    pub interval: Option<u32>,
    pub count: Option<u32>,
    pub control: Option<TrustControl>,
}

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", deny_unknown_fields)]
pub enum TrustControl {
    LabKeys {},
    Discover {},
    ConfirmLocal { host: String, user: String },
    Inspect {},
    Confirm { host: String, public: String },
    Revoke { epoch: String },
}

/// Offline plans carry only a synthetic identity selector.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OfflineTarget {
    pub host: String,
    pub login: String,
    pub home: Option<String>,
    pub selector: Option<[u8; 32]>,
    pub pin: [u8; 32],
    pub interval: Option<u32>,
    pub count: Option<u32>,
}
impl DynamicPlan {
    pub fn live_only(&self) -> bool {
        self.source.starts_with("ssh-live-")
            && self.offline.is_none()
            && self.live.as_ref().is_some_and(|live| {
                live.identity.as_deref() != Some(LAB_A_IDENTITY)
                    && !matches!(live.control, Some(TrustControl::LabKeys {}))
            })
    }
}

// Lengths never set the high bit. A progress frame is exactly one u32,
// sent before the one and only length-prefixed JSON response.
pub const PROGRESS: u32 = 1 << 31;
pub const STAGES: [&str; 9] = [
    "checking", "backup", "archive", "unarchive", "recheck", "prepare", "database", "write", "verify",
];

pub const MAX_PLAN: usize = 32 * 1024;
pub const MAX_REQUEST: usize = 208 * 1024;
pub const MAX_REPLY: usize = 64 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "camelCase", deny_unknown_fields)]
pub enum Action {
    Test {
        #[serde(default)]
        b: Option<bool>,
        #[serde(default)]
        mode: Mode,
        #[serde(default)]
        execute: bool,
    },
    Connect {
        #[serde(default)]
        b: Option<bool>,
        #[serde(default)]
        mode: Mode,
        #[serde(default)]
        execute: bool,
        #[serde(default)]
        standard: bool,
    },
    Status {},
    Refresh {},
    RefreshTitles {},
    IndexStep {},
    Project {
        key: String,
    },
    Page {
        offset: usize,
        limit: usize,
    },
    Window {
        key: String,
        page: u32,
        search: bool,
        #[serde(default)]
        reverse: bool,
    },
    Edit {
        key: String,
        digest: Option<String>,
        role: String,
        old: String,
        text: String,
        #[serde(default)]
        clear: bool,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        additional: Vec<(String, String)>,
        #[serde(default)]
        release: bool,
    },
    Restore {
        key: String,
        digest: String,
        backup: String,
    },
    Probe {
        key: String,
        #[serde(default)]
        editing: bool,
    },
    TurnPlan { key: String },
    DeleteTurns {
        key: String,
        digest: String,
        turns: Vec<u32>,
        #[serde(default)]
        recompact: bool,
        #[serde(default)]
        release: bool,
    },
    Inspect {
        key: String,
    },
    Detail {
        key: String,
    },
    Disconnect {},
}

impl Action {
    pub fn target(&self) -> Option<&'static str> {
        match self {
            Self::Test { b, .. } | Self::Connect { b, .. } => {
                Some(if b.unwrap_or(false) { SOURCE_B } else { SOURCE })
            }
            _ => None,
        }
    }
    pub fn valid(&self) -> bool {
        let hash = |s: &str| s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit());
        match self {
            Self::Test { b, mode, execute }
            | Self::Connect {
                b, mode, execute, ..
            } => !execute || (b.unwrap_or(false) && *mode != Mode::Sftp),
            Self::Edit {
                key,
                digest,
                role,
                old,
                text,
                clear,
                additional,
                release,
            } => {
                hash(key)
                    && (!*release || *clear || digest.is_none())
                    && digest.as_deref().map_or(!*clear, hash)
                    && matches!(role.as_str(), "user" | "assistant")
                    && !old.is_empty()
                    && if *clear { text.is_empty() } else { !text.trim().is_empty() }
                    && text != old
                    && (additional.is_empty() || (*clear && additional.len() < 64
                        && additional.iter().all(|(r, s)| {
                            matches!(r.as_str(), "user" | "assistant")
                                && !s.trim().is_empty() && s.len() <= 16384
                        })
                        && serde_json::to_vec(&(role, old, additional))
                            .is_ok_and(|data| data.len() <= 192 * 1024)))
                    && old.len() <= 16384
                    && text.len() <= 16384
            }
            Self::TurnPlan { key } => hash(key),
            Self::DeleteTurns { key, digest, turns, .. } => hash(key) && hash(digest)
                && (1..=64).contains(&turns.len()) && turns.iter().all(|n| *n < 2000)
                && turns.windows(2).all(|w| w[0] < w[1]),
            Self::Restore {
                key,
                digest,
                backup,
            } => hash(key) && hash(digest) && hash(backup) && digest != backup,
            Self::Page { limit, .. } => (1..=100).contains(limit),
            Self::Window {
                search: true,
                reverse: true,
                ..
            } => false,
            Self::Project { key }
            | Self::Probe { key, .. }
            | Self::Inspect { key }
            | Self::Window { key, .. }
            | Self::Detail { key } => key.len() == 64 && key.bytes().all(|b| b.is_ascii_hexdigit()),
            _ => true,
        }
    }
}

#[derive(Serialize, Deserialize, Debug)]
#[serde(deny_unknown_fields)]
pub struct Reply {
    pub phase: String,
    pub error: Option<String>,
    pub data: Value,
}
