//! Dedicated lease for the managed, read-only Lab-A.
//! No webview path, alias, raw command line or personal SSH config is accepted.
use crate::{
    direct::{Approval, Credential, Frozen, Target},
    Error, Result,
};
use sha2::{Digest, Sha256};
use std::{fs, path::PathBuf};

pub(crate) struct Lease {
    dir: PathBuf,
    binding: String,
    _locks: Vec<fs::File>,
}

impl Lease {
    pub(crate) fn verify(&self) -> Result<()> {
        let path = self.dir.join("active.sha256");
        if !path
            .symlink_metadata()
            .is_ok_and(|m| m.is_file() && m.len() == 195)
        {
            return Err(Error::LabInactive);
        }
        if fs::read_to_string(path).map_err(|_| Error::LabInactive)? != self.binding
            || crate::openssh::lab_binding(&self.dir, "keys/mf-lab-a.pub")? != self.binding
        {
            return Err(Error::HostVerification);
        }
        Ok(())
    }

    #[cfg(windows)]
    fn acquire() -> Result<Self> {
        use std::os::windows::{
            fs::{MetadataExt, OpenOptionsExt},
            process::CommandExt,
        };
        let dir = PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or(Error::Denied)?)
            .join("MemoryForge-Lab/ssh");
        if !dir.is_absolute() || !dir.join("active.sha256").is_file() {
            return Err(Error::LabInactive);
        }
        let mut locks = Vec::new();
        for name in [
            "",
            "keys",
            "known_hosts",
            "keys/mf-lab-a.pub",
            "keys/mf-lab-a",
            "config",
        ] {
            let path = dir.join(name);
            let meta = path.symlink_metadata().map_err(|_| Error::Denied)?;
            let directory = matches!(name, "" | "keys");
            if meta.file_attributes() & 0x400 != 0 || directory != meta.is_dir() {
                return Err(Error::UnsafePath);
            }
            // Metadata-only handles deny replacement while OpenSSH opens its files.
            let mut opts = fs::OpenOptions::new();
            opts.access_mode(0).share_mode(1);
            if directory {
                opts.custom_flags(0x02000000);
            }
            locks.push(opts.open(path).map_err(|_| Error::Denied)?);
        }
        let shell = PathBuf::from(std::env::var_os("SystemRoot").ok_or(Error::Denied)?)
            .join("System32/WindowsPowerShell/v1.0/powershell.exe");
        let acl = concat!(
            "$directory='ssh'; $key='mf-lab-a'\n",
            include_str!("../../../../scripts/ssh_lab_acl.ps1")
        );
        let output = std::process::Command::new(shell)
            .creation_flags(0x08000000)
            .args(["-NoProfile", "-NonInteractive", "-Command", acl])
            .output()
            .map_err(|_| Error::Denied)?;
        if !output.status.success() {
            return Err(Error::Denied);
        }
        let binding = crate::openssh::lab_binding(&dir, "keys/mf-lab-a.pub")?;
        let lease = Self {
            dir,
            binding,
            _locks: locks,
        };
        lease.verify()?;
        Ok(lease)
    }
    #[cfg(not(windows))]
    fn acquire() -> Result<Self> {
        Err(Error::Denied)
    }
}

impl Frozen {
    /// Obtain only the managed fixture's public approval and key reference.
    /// Retain the lease separately while the generic transport is active.
    pub fn fixture_approval(&self) -> Result<Approval> {
        self.lab.as_ref().ok_or(Error::InvalidBinding)?.verify()?;
        self.verify_material()?;
        Ok(self.approval.clone())
    }

    pub fn managed_lab_a(
        source: &str,
        revision: u64,
        port: u16,
        endpoint: [u8; 32],
        key_file: bool,
        memory_only: bool,
    ) -> Result<Self> {
        let expected: [u8; 32] =
            Sha256::digest(b"127.0.0.1\0mf-test\0/home/mf-test/.codex\0").into();
        if cfg!(feature = "offline-tests")
            || !memory_forge_remote_cache::Identity::valid_direct_source(source)
            || revision == 0
            || port != 22222
            || !key_file
            || endpoint != expected
        {
            return Err(Error::InvalidBinding);
        }
        let lease = Lease::acquire()?;
        let target = Target {
            source_id: source.into(),
            revision,
            binding_epoch: 1,
            host: "127.0.0.1".into(),
            port,
            login: "mf-test".into(),
            codex_home: Some("/home/mf-test/.codex".into()),
            credential: Credential::File(lease.dir.join("keys/mf-lab-a")),
            memory_only,
        };
        let pin_file = lease.dir.join("known_hosts");
        let host_record = fs::read_to_string(&pin_file)
            .map_err(|_| Error::HostUnknown)?
            .trim_end()
            .to_owned();
        let public = fs::read_to_string(lease.dir.join("keys/mf-lab-a.pub"))
            .map_err(|_| Error::Authentication)?;
        let user_public = public.trim_end().to_owned();
        if !user_public.ends_with(" memory-forge-lab-a") {
            return Err(Error::Authentication);
        }
        let lease_pin = pin_file.clone();
        let approval = Approval {
            approved_target: target.clone(),
            pin_file,
            host_record,
            user_public,
        };
        let mut plan = Self::new(target, approval)?;
        plan.lab = Some(lease);
        plan.with_known_hosts(lease_pin)
    }
}
