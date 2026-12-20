use crate::{Error, Result};
use memory_forge_ssh_profile::{valid_component, valid_home};
use sha2::{Digest, Sha256};

/// Construct only from a backend-verified endpoint. A profile label and the
/// ephemeral connection generation are deliberately not part of this identity.
pub struct Identity {
    pub(crate) source_id: String,
    pub(crate) binding: [u8; 32],
}

impl Identity {
    pub fn valid_direct_source(source_id: &str) -> bool {
        source_id.strip_prefix("ssh-direct-").is_some_and(|uuid| {
            uuid::Uuid::parse_str(uuid)
                .is_ok_and(|id| id.get_version_num() == 4 && id.to_string() == uuid)
        })
    }

    /// Separate namespace: the legacy constructor cannot mint a direct identity.
    /// endpoint_digest commits to the canonical host, port and both public keys.
    pub fn direct(
        source_id: &str,
        endpoint_digest: [u8; 32],
        remote_user: &str,
        codex_home: &str,
        binding_epoch: u64,
    ) -> Result<Self> {
        if !Self::valid_direct_source(source_id)
            || endpoint_digest == [0; 32]
            || !memory_forge_ssh_profile::valid_login(remote_user)
            || !valid_home(codex_home)
            || binding_epoch == 0
        {
            return Err(Error::InvalidInput);
        }
        let mut hash = Sha256::new();
        hash.update(b"mf-direct-cache-v1\0");
        hash.update(endpoint_digest);
        hash.update(binding_epoch.to_be_bytes());
        for s in [source_id, remote_user, codex_home] {
            hash.update(s);
            hash.update([0]);
        }
        Ok(Self {
            source_id: source_id.to_owned(),
            binding: hash.finalize().into(),
        })
    }

    pub fn new(
        source_id: &str,
        host_key_sha256: [u8; 32],
        remote_user: &str,
        codex_home: &str,
        binding_epoch: u64,
    ) -> Result<Self> {
        let profile = source_id.strip_prefix("ssh-").is_some_and(|id| {
            uuid::Uuid::parse_str(id).is_ok_and(|v| v.get_version_num() == 4 && v.to_string() == id)
        });
        if !(profile || matches!(source_id, "ssh-lab-a" | "ssh-lab-b"))
            || host_key_sha256 == [0; 32]
            || !valid_component(remote_user)
            || !valid_home(codex_home)
            || binding_epoch == 0
        {
            return Err(Error::InvalidInput);
        }
        // Fixed-width values and NUL-delimited validated strings. The binding
        // epoch changes on rebind, not on display-name edits or reconnect.
        let mut hash = Sha256::new();
        hash.update(b"mf-remote-cache-v1\0");
        hash.update(host_key_sha256);
        hash.update(binding_epoch.to_be_bytes());
        for s in [source_id, remote_user, codex_home] {
            hash.update(s);
            hash.update([0]);
        }
        Ok(Self {
            source_id: source_id.to_owned(),
            binding: hash.finalize().into(),
        })
    }
}

/// Linux path relative to sessions/. It must never be joined to a local path.
#[derive(Clone, PartialEq, Eq)]
pub struct Record {
    pub relative_path: String,
    pub file_size: u64,
    pub modified_at: u32,
    pub metadata: Option<Metadata>,
}

/// Structural fields plus an optional preview subject to the per-source policy.
#[derive(Clone, PartialEq, Eq)]
pub struct Metadata {
    pub parser_version: u32,
    pub session_id: String,
    pub project_path: String,
    pub prefix_length: u32,
    pub prefix_sha256: [u8; 32],
    pub preview: Option<String>,
}

pub(crate) fn validate_path(path: &str) -> Result<()> {
    if path.len() > 4096
        || !(path.ends_with(".jsonl") || path.ends_with(".jsonl.zst"))
        || !path.split('/').all(valid_component)
    {
        return Err(Error::InvalidInput);
    }
    Ok(())
}

impl Record {
    pub(crate) fn validate(&self) -> Result<()> {
        validate_path(&self.relative_path)?;
        if self.file_size > i64::MAX as u64 {
            return Err(Error::InvalidInput);
        }
        if let Some(m) = &self.metadata {
            if m.parser_version == 0
                || m.session_id.is_empty()
                || m.session_id.len() > 512
                || m.session_id.chars().any(char::is_control)
                || m.project_path.len() > 4096
                || m.project_path.chars().any(char::is_control)
                || !(1..=256 * 1024).contains(&m.prefix_length)
                || u64::from(m.prefix_length) > self.file_size
            {
                return Err(Error::InvalidInput);
            }
        }
        Ok(())
    }
}
