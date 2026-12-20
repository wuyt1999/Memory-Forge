//! Synthetic evidence only. Never resolve aliases, user files, or network destinations.
use crate::protocol::DynamicPlan;
use base64::{engine::general_purpose::STANDARD, Engine};
use memory_forge_ssh::{
    direct::{Approval, Credential, Frozen, Target},
    Error, Result,
};
use std::{fs, io::Write, path::Path, sync::Arc};

fn public_key(byte: u8) -> String {
    let mut bytes = b"\0\0\0\x0bssh-ed25519\0\0\0\x20".to_vec();
    bytes.extend([byte; 32]);
    format!("ssh-ed25519 {}", STANDARD.encode(bytes))
}

fn directory(path: &Path) -> Result<bool> {
    let created = match fs::create_dir(path) {
        Ok(()) => true,
        Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => false,
        Err(_) => return Err(Error::Denied),
    };
    let meta = path.symlink_metadata().map_err(|_| Error::Denied)?;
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
    Ok(created)
}

pub fn freeze(spec: &DynamicPlan) -> Result<Arc<Frozen>> {
    use sha2::{Digest, Sha256};
    let planned = spec.offline.is_some();
    let prefix = if planned { "ssh-plan-" } else { "ssh-preview-" };
    let id = spec.source.replacen(prefix, "ssh-direct-", 1);
    if !spec.source.starts_with(prefix)
        || !memory_forge_remote_cache::Identity::valid_direct_source(&id)
        || spec.port == 0
        || spec.revision == 0
        || spec.endpoint == [0; 32]
    {
        return Err(Error::InvalidBinding);
    }
    let mut user_public = public_key(9);
    if let Some(opts) = &spec.offline {
        let mut hash = Sha256::new();
        for part in [
            opts.host.as_str(),
            opts.login.as_str(),
            opts.home.as_deref().unwrap_or(""),
        ] {
            hash.update(part.as_bytes());
            hash.update([0]);
        }
        let endpoint: [u8; 32] = hash.finalize().into();
        if endpoint != spec.endpoint || opts.selector.is_some() != spec.key_file {
            return Err(Error::InvalidBinding);
        }
        if let Some(selector) = opts.selector {
            let mut blob = b"\0\0\0\x0bssh-ed25519\0\0\0\x20".to_vec();
            blob.extend(selector);
            user_public = format!("ssh-ed25519 {}", STANDARD.encode(blob));
        }
    }
    let exe = std::env::current_exe().map_err(|_| Error::Denied)?;
    let root =
        exe.parent()
            .ok_or(Error::Denied)?
            .join(if planned { "profile-v1" } else { "preview-v1" });
    directory(&root)?;
    let evidence = if planned {
        let selector = Sha256::digest(user_public.as_bytes());
        root.join(format!("{}-{selector:x}", spec.source))
    } else {
        root.join(&spec.source)
    };
    let pin = evidence.join("pin");
    let public = evidence.join("identity.pub");
    let reference = evidence.join("identity");
    // Encode the normalized endpoint digest in a reserved, non-routable name.
    let hex = spec
        .endpoint
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    let host = spec
        .offline
        .as_ref()
        .map(|x| x.host.clone())
        .unwrap_or_else(|| format!("{}.{}.invalid", &hex[..32], &hex[32..]));
    let name = if spec.port == 22 {
        host.clone()
    } else {
        format!("[{host}]:{}", spec.port)
    };
    let host_record = format!("{name} {}", public_key(7));
    if memory_forge_ssh_profile::normalize_host(&host).as_ref() != Some(&host) {
        return Err(Error::InvalidBinding);
    }
    // Only provision a new source. Never repair an existing, revoked or altered pin.
    if directory(&evidence)? {
        for (path, text) in [
            (&pin, host_record.as_str()),
            (&public, user_public.as_str()),
            (&reference, "OFFLINE PLACEHOLDER"),
        ] {
            fs::File::create_new(path)
                .and_then(|mut file| file.write_all(text.as_bytes()))
                .map_err(|_| Error::Denied)?;
        }
    }
    let target = Target {
        source_id: id,
        revision: spec.revision,
        binding_epoch: 1,
        host,
        port: spec.port,
        login: spec
            .offline
            .as_ref()
            .map(|x| x.login.clone())
            .unwrap_or_else(|| "preview".into()),
        codex_home: Some(
            spec.offline
                .as_ref()
                .and_then(|x| x.home.clone())
                .unwrap_or_else(|| "/preview/.codex".into()),
        ),
        memory_only: spec.memory_only,
        credential: if spec.key_file {
            Credential::File(reference)
        } else {
            Credential::Agent(public)
        },
    };
    let approval = Approval {
        approved_target: target.clone(),
        host_record,
        user_public,
        pin_file: pin.clone(),
    };
    let mut plan = Frozen::new(target.clone(), approval.clone())?;
    if let Some(opts) = &spec.offline {
        if plan.fingerprint()
            != format!(
                "SHA256:{}",
                base64::engine::general_purpose::STANDARD_NO_PAD.encode(opts.pin)
            )
        {
            return Err(Error::HostKeyChanged);
        }
        plan = plan
            .with_known_hosts(pin)?
            .with_keepalive(opts.interval, opts.count)?;
    }
    // Exercise exactly the same authentication option builder, but never spawn SSH.
    let _inspection = plan.inspection(&target, Some(&approval))?;
    Ok(Arc::new(plan))
}
