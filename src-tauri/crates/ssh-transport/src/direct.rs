//! Backend-only direct connection policy. No deserialization, alias resolution,
//! implicit trust or arbitrary host launch. Live use requires a managed Lab-A lease.
use crate::{openssh, Error, Result};
use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine};
use memory_forge_remote_cache::Identity;
use memory_forge_ssh_profile::{normalize_host, valid_home, valid_login};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Read,
    path::{Component, Path, PathBuf},
};
use tokio::process::Command;

#[derive(Clone, PartialEq, Eq)]
pub enum Credential {
    /// Public identity selector for an already running agent.
    Agent(PathBuf),
    /// Explicit private key reference; only the adjacent .pub is read.
    File(PathBuf),
}

#[derive(Clone, PartialEq, Eq)]
pub struct Target {
    pub source_id: String,
    pub revision: u64,
    pub binding_epoch: u64,
    pub host: String,
    pub port: u16,
    pub login: String,
    pub codex_home: Option<String>,
    pub credential: Credential,
    pub memory_only: bool,
}

/// Independent administrator evidence. Both records are complete public keys;
/// the on-disk pin is checked against this evidence, never used to create it.
#[derive(Clone, PartialEq, Eq)]
pub struct Approval {
    pub approved_target: Target,
    pub host_record: String,
    pub user_public: String,
    pub pin_file: PathBuf,
}

pub struct Frozen {
    target: Target,
    pub(crate) approval: Approval,
    pub(crate) lab: Option<crate::lab_direct::Lease>,
    trust_source: Option<PathBuf>,
    keepalive: [Option<u32>; 2],
    host_hash: [u8; 32],
    endpoint: [u8; 32],
}

fn key_hash(text: &str) -> Result<[u8; 32]> {
    crate::known_hosts::key_hash(text).map_err(|_| Error::HostVerification)
}

fn local_path(path: &Path) -> Result<String> {
    let text = path.to_str().ok_or(Error::UnsafePath)?;
    if !path.is_absolute()
        || text.contains(['"', '%', '$', '\r', '\n', '\0', '*', '?'])
        || text.starts_with('\\')
        || text.starts_with("//")
        || path
            .components()
            .any(|p| matches!(p, Component::ParentDir | Component::CurDir))
    {
        return Err(Error::UnsafePath);
    }
    #[cfg(windows)]
    {
        if !text.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
            || text.get(1..2) != Some(":")
            || text[2..].contains(':')
        {
            return Err(Error::UnsafePath);
        }
    }
    #[cfg(not(windows))]
    if text.contains('\\') {
        return Err(Error::UnsafePath);
    }
    for ancestor in path
        .ancestors()
        .skip(1)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
    {
        let meta = ancestor.symlink_metadata().map_err(|_| Error::UnsafePath)?;
        if !meta.is_dir() {
            return Err(Error::UnsafePath);
        }
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt;
            if meta.file_attributes() & 0x400 != 0 {
                return Err(Error::UnsafePath);
            }
        }
    }
    Ok(text.replace('\\', "/"))
}

fn public_record(path: &Path) -> Result<String> {
    local_path(path)?;
    let meta = path.symlink_metadata().map_err(|_| Error::HostUnknown)?;
    if !meta.is_file() || !(1..=1024).contains(&meta.len()) {
        return Err(Error::HostVerification);
    }
    let mut text = String::new();
    fs::File::open(path)
        .and_then(|file| file.take(1025).read_to_string(&mut text))
        .map_err(|_| Error::HostVerification)?;
    if text.len() > 1024 {
        return Err(Error::HostVerification);
    }
    let record = text
        .strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(&text);
    if record.contains(['\r', '\n']) || record.starts_with('@') {
        return Err(Error::HostVerification);
    }
    Ok(record.to_owned())
}

impl Credential {
    fn selector(&self) -> &Path {
        match self {
            Self::Agent(p) | Self::File(p) => p,
        }
    }
    fn verify(&self, expected: &str) -> Result<[u8; 32]> {
        let selector = self.selector();
        local_path(selector)?;
        let public = match self {
            Self::Agent(path)
                if path
                    .extension()
                    .is_some_and(|s| s.eq_ignore_ascii_case("pub")) =>
            {
                path.clone()
            }
            Self::File(path)
                if path
                    .extension()
                    .is_none_or(|s| !s.eq_ignore_ascii_case("pub")) =>
            {
                if !path
                    .symlink_metadata()
                    .is_ok_and(|m| m.is_file() && m.len() > 0)
                {
                    return Err(Error::Authentication);
                }
                let mut sidecar = path.as_os_str().to_owned();
                sidecar.push(".pub");
                PathBuf::from(sidecar)
            }
            _ => return Err(Error::Authentication),
        };
        let actual = public_record(&public).map_err(|_| Error::Authentication)?;
        if actual != expected {
            return Err(Error::Authentication);
        }
        // A .pub comment is not part of the identity. The full record still
        // has to match the approved snapshot above.
        let mut fields = expected.splitn(3, ' ');
        let algorithm = fields.next().ok_or(Error::Authentication)?;
        let blob = fields.next().ok_or(Error::Authentication)?;
        key_hash(&format!("{algorithm} {blob}")).map_err(|_| Error::Authentication)
    }
}

impl Frozen {
    /// Caller must supply an approved endpoint and private, ACL-protected local
    /// material. The approval is a snapshot, never an instruction to scan files.
    pub fn new(target: Target, approval: Approval) -> Result<Self> {
        if target != approval.approved_target
            || !Identity::valid_direct_source(&target.source_id)
            || target.binding_epoch == 0
            || target.revision == 0
            || target.port == 0
            || normalize_host(&target.host).as_ref() != Some(&target.host)
            || !valid_login(&target.login)
            || target.codex_home.as_deref().is_some_and(|p| !valid_home(p))
        {
            return Err(Error::InvalidBinding);
        }
        if approval.pin_file == target.credential.selector() {
            return Err(Error::UnsafePath);
        }
        let name = if target.port == 22 {
            target.host.clone()
        } else {
            format!("[{}]:{}", target.host, target.port)
        };
        let key = approval
            .host_record
            .strip_prefix(&format!("{name} "))
            .ok_or(Error::HostUnknown)?;
        let host_hash = key_hash(key)?;
        if public_record(&approval.pin_file)? != approval.host_record {
            return Err(Error::HostKeyChanged);
        }
        let user_hash = target.credential.verify(&approval.user_public)?;
        if user_hash == host_hash {
            return Err(Error::Authentication);
        }
        let mut digest = Sha256::new();
        digest.update(b"mf-direct-endpoint-v1\0");
        digest.update(host_hash);
        digest.update(user_hash);
        digest.update([u8::from(matches!(target.credential, Credential::File(_)))]);
        digest.update(target.port.to_be_bytes());
        digest.update(target.host.as_bytes());
        let endpoint = digest.finalize().into();
        Ok(Self {
            target,
            approval,
            lab: None,
            trust_source: None,
            keepalive: [None, None],
            host_hash,
            endpoint,
        })
    }

    pub(crate) fn identity_for(
        &self,
        reader: &crate::Reader,
        current: &Target,
        approval: Option<&Approval>,
    ) -> Result<Option<Identity>> {
        self.recheck(current, approval)?;
        let verified_root = &reader.root;
        if reader.session.is_none() {
            return Err(Error::Closed);
        }
        let home = verified_root
            .strip_suffix("/sessions")
            .filter(|h| valid_home(h))
            .ok_or(Error::UnsafePath)?;
        if current.codex_home.as_deref().is_some_and(|h| h != home) {
            return Err(Error::BindingChanged);
        }
        if current.memory_only {
            return Ok(None);
        }
        Identity::direct(
            &current.source_id,
            self.endpoint,
            &current.login,
            home,
            current.binding_epoch,
        )
        .map(Some)
        .map_err(|_| Error::InvalidBinding)
    }

    pub(crate) fn live_partition(&self) -> String {
        format!("{}-{}", self.cache_partition(), self.target.binding_epoch)
    }
    pub(crate) fn auth_namespace(&self) -> &'static str {
        match self.target.credential {
            Credential::File(_) => "key-file",
            Credential::Agent(_) => "agent",
        }
    }

    pub fn with_keepalive(mut self, interval: Option<u32>, count: Option<u32>) -> Result<Self> {
        if self.lab.is_some()
            || [interval, count]
                .into_iter()
                .flatten()
                .any(|v| v > i32::MAX as u32)
        {
            return Err(Error::InvalidBinding);
        }
        self.keepalive = [interval, count];
        Ok(self)
    }
    pub fn home(&self) -> Option<&str> {
        self.target.codex_home.as_deref()
    }
    pub(crate) fn cache_partition(&self) -> String {
        format!("{:x}", Sha256::digest(self.endpoint))
    }

    pub fn source_id(&self) -> &str {
        &self.target.source_id
    }

    pub fn verify_material(&self) -> Result<()> {
        self.recheck(&self.target, Some(&self.approval))
    }

    pub(crate) fn bound_identity(&self, reader: &crate::Reader) -> Result<Option<Identity>> {
        self.identity_for(reader, &self.target, Some(&self.approval))
    }

    /// An additional, independently authorized trust source. It must agree
    /// with the approved pin; it cannot create an approval or change the pin.
    pub fn with_known_hosts(mut self, path: PathBuf) -> Result<Self> {
        self.trust_source = Some(path);
        self.verify_material()?;
        Ok(self)
    }

    fn check_source(&self, path: &Path) -> Result<()> {
        use crate::known_hosts::{inspect, Failure, MAX_BYTES};
        local_path(path)?;
        let meta = path.symlink_metadata().map_err(|_| Error::HostUnknown)?;
        if !meta.is_file() || meta.len() > MAX_BYTES as u64 {
            return Err(Error::HostVerification);
        }
        let mut text = String::new();
        fs::File::open(path)
            .and_then(|f| f.take(MAX_BYTES as u64 + 1).read_to_string(&mut text))
            .map_err(|_| Error::HostVerification)?;
        let matched = inspect(&text, &self.target.host, self.target.port).map_err(|e| match e {
            Failure::Unknown => Error::HostUnknown,
            Failure::Conflict => Error::HostKeyChanged,
            _ => Error::HostVerification,
        })?;
        if matched.digest != self.host_hash {
            return Err(Error::HostKeyChanged);
        }
        Ok(())
    }

    pub fn fingerprint(&self) -> String {
        format!("SHA256:{}", STANDARD_NO_PAD.encode(self.host_hash))
    }

    /// None means revoked. Check again when completing a request, even if
    /// authentication succeeded while the settings window was still open.
    pub fn recheck(&self, current: &Target, approval: Option<&Approval>) -> Result<()> {
        if let Some(lab) = &self.lab {
            lab.verify()?;
        }
        if let Some(path) = &self.trust_source {
            self.check_source(path)?;
        }
        if current != &self.target {
            return Err(Error::BindingChanged);
        }
        if approval != Some(&self.approval) {
            return Err(Error::HostVerification);
        }
        if public_record(&self.approval.pin_file)? != self.approval.host_record {
            return Err(Error::HostKeyChanged);
        }
        self.target.credential.verify(&self.approval.user_public)?;
        Ok(())
    }

    /// Always returns an offline parameter inspection command. A caller must
    /// never treat its output or exit status as proof of authentication.
    pub fn inspection(&self, current: &Target, approval: Option<&Approval>) -> Result<Command> {
        self.recheck(current, approval)?;
        self.command(true)
    }
    pub(crate) fn lab_command(&self) -> Result<Command> {
        if self.lab.is_none() {
            return Err(Error::InvalidBinding);
        }
        self.verify_material()?;
        self.command(false)
    }
    fn command(&self, inspect: bool) -> Result<Command> {
        Ok(openssh::subsystem(
            self.base_command(inspect)?,
            &self.target.host,
        ))
    }
    fn base_command(&self, inspect: bool) -> Result<Command> {
        let t = &self.target;
        let mut cmd = Command::new(openssh::executable()?);
        if inspect {
            cmd.arg("-G");
        }
        cmd.args(["-F", "none", "-p", &t.port.to_string(), "-l", &t.login]);
        let pin = local_path(&self.approval.pin_file)?;
        let selector = local_path(t.credential.selector())?;
        cmd.arg("-o").arg(format!("UserKnownHostsFile=\"{pin}\""));
        cmd.arg("-o").arg(format!("IdentityFile=\"{selector}\""));
        if matches!(t.credential, Credential::File(_)) {
            cmd.args(["-o", "IdentityAgent=none"]);
            cmd.env_remove("SSH_AUTH_SOCK");
        }
        for option in [
            "HostKeyAlgorithms=ssh-ed25519",
            "PubkeyAcceptedAlgorithms=ssh-ed25519",
            "IdentitiesOnly=yes",
            "CertificateFile=none",
            "AddKeysToAgent=no",
            "PreferredAuthentications=publickey",
            "PasswordAuthentication=no",
            "KbdInteractiveAuthentication=no",
            "HostbasedAuthentication=no",
            "NumberOfPasswordPrompts=0",
            "GlobalKnownHostsFile=none",
            "VerifyHostKeyDNS=no",
            "CanonicalizeHostname=no",
            "ProxyCommand=none",
            "ControlMaster=no",
            "ControlPersist=no",
        ] {
            cmd.args(["-o", option]);
        }
        for (name, value) in ["ServerAliveInterval", "ServerAliveCountMax"]
            .into_iter()
            .zip(self.keepalive)
        {
            if let Some(n) = value {
                cmd.arg("-o").arg(format!("{name}={n}"));
            }
        }
        Ok(cmd)
    }
}

/// Only the transport can pair a frozen policy and its SFTP reader. The
/// offline peer is the sole constructor until live worker integration.
pub struct BoundSession {
    plan: Frozen,
    reader: crate::Reader,
}

impl BoundSession {
    /// Derive the root from this reader, never a UI path or stderr text.
    /// No cache is opened here. Probes never request this handoff.
    pub fn cache_identity(
        &self,
        current: &Target,
        approval: Option<&Approval>,
    ) -> Result<Option<Identity>> {
        self.plan.identity_for(&self.reader, current, approval)
    }

    pub async fn disconnect(self) -> Result<()> {
        self.reader.disconnect().await
    }
}

#[cfg(windows)]
pub mod authorization;

#[cfg(test)]
mod tests;
