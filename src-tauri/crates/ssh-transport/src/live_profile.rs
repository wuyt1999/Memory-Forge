//! Windows-only, direct SFTP. Management requests cannot reach the launcher.
use super::{
    protocol::{DynamicPlan, LiveTarget, TrustControl},
    Worker,
};
use memory_forge_ssh::{
    direct::{
        authorization::{
            trust::{Failure, Store},
            Scope,
        },
        Approval, Credential, Target,
    },
    remote::LabCache,
    Error, Result,
};
use memory_forge_windows_file_guard::ensure_private_directory;
use serde_json::{json, Value};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};

fn publish(path: &Path, text: &str) -> Result<()> {
    if text.len() > 1022
        || !text.starts_with("ssh-ed25519 ") && !text.contains(" ssh-ed25519 ")
        || text.chars().any(char::is_control)
    {
        return Err(Error::HostVerification);
    }
    // Only inside our private directory, while holding its management lock.
    if path.symlink_metadata().is_ok() {
        fs::remove_file(path).map_err(|_| Error::Denied)?;
    }
    let mut file = fs::File::create_new(path).map_err(|_| Error::Denied)?;
    writeln!(file, "{text}")
        .and_then(|_| file.sync_all())
        .map_err(|_| Error::Denied)
}

fn private_key(reference: &str) -> Result<PathBuf> {
    if let Some(name) = reference.strip_prefix("~/.ssh/") {
        return Ok(ssh_directory()?.join(name));
    }
    Ok(reference.into())
}

fn ssh_directory() -> Result<PathBuf> {
    #[cfg(feature = "offline-tests")]
    let root = std::env::current_exe()
        .map_err(|_| Error::Denied)?
        .parent()
        .ok_or(Error::Denied)?
        .to_owned();
    #[cfg(feature = "offline-tests")]
    let root = root.join("trust-v1");
    #[cfg(not(feature = "offline-tests"))]
    let root = PathBuf::from(std::env::var_os("USERPROFILE").ok_or(Error::Denied)?);
    Ok(root.join(".ssh"))
}
fn known_hosts() -> Result<PathBuf> {
    Ok(ssh_directory()?.join("known_hosts"))
}

fn problem(e: Failure) -> Error {
    use memory_forge_ssh::direct::authorization::Denied;
    match e {
        Failure::Missing => Error::HostUnknown,
        Failure::Changed | Failure::Conflict => Error::HostKeyChanged,
        Failure::Policy(Denied::Path | Denied::FilePolicy) => Error::UnsafePath,
        Failure::Policy(_) => Error::Authentication,
        Failure::Storage => Error::Denied,
    }
}

#[cfg(not(feature = "offline-tests"))]
async fn agent_listing() -> Result<String> {
    use std::process::Stdio;
    use tokio::{
        io::AsyncReadExt,
        process::Command,
        time::{timeout, Duration},
    };
    let system = std::env::var_os("SystemRoot").ok_or(Error::MissingClient)?;
    let exe = PathBuf::from(&system).join(r"System32\OpenSSH\ssh-add.exe");
    let mut child = Command::new(exe)
        .arg("-L")
        .env_clear()
        .env("SystemRoot", &system)
        .creation_flags(0x08000000)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .stdout(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|_| Error::MissingClient)?;
    timeout(Duration::from_secs(4), async {
        let mut bytes = Vec::new();
        child
            .stdout
            .take()
            .ok_or(Error::Authentication)?
            .take(65537)
            .read_to_end(&mut bytes)
            .await
            .map_err(|_| Error::Authentication)?;
        if bytes.len() > 65536 || !child.wait().await.is_ok_and(|s| s.success()) {
            return Err(Error::Authentication);
        }
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    })
    .await
    .map_err(|_| Error::Authentication)?
}

#[cfg(feature = "offline-tests")]
async fn agent_listing() -> Result<String> {
    // Synthetic worker fixtures must never query the operator's agent.
    fs::read_to_string(ssh_directory()?.join("agent.pub")).map_err(|_| Error::Authentication)
}

pub(super) async fn open(worker: &mut Worker, spec: DynamicPlan, test: bool) -> Result<Value> {
    let mut live = spec.live.ok_or(Error::InvalidBinding)?;
    let id = spec.source.replacen("ssh-live-", "ssh-direct-", 1);
    if !memory_forge_remote_cache::Identity::valid_direct_source(&id)
        || spec.key_file != live.identity.is_some()
    {
        return Err(Error::InvalidBinding);
    }
    let mut source = None;
    if matches!(
        live.control,
        Some(TrustControl::Discover {} | TrustControl::ConfirmLocal { .. })
    ) {
        use memory_forge_ssh::direct::authorization::discovery;
        if !test || live.identity.as_deref() == Some(super::protocol::LAB_A_IDENTITY) {
            return Err(Error::InvalidBinding);
        }
        let path = known_hosts()?;
        let mut pairs = match live.identity.as_deref() {
            Some(reference) => vec![discovery::discover(
                &live.host,
                spec.port,
                &private_key(reference)?,
                &path,
            )?],
            None => discovery::agent_keys(&live.host, spec.port, &path, &agent_listing().await?)?,
        };
        if let Some(TrustControl::ConfirmLocal { host, user }) = &live.control {
            let pair = pairs
                .into_iter()
                .find(|p| user == &p.user_fingerprint)
                .ok_or(Error::HostKeyChanged)?;
            if host != &pair.host_fingerprint || user != &pair.user_fingerprint {
                return Err(Error::HostKeyChanged);
            }
            source = Some(path);
            live.control = Some(TrustControl::Confirm {
                host: pair.host,
                public: pair.public,
            });
        } else {
            if pairs.len() > 1 {
                let users: Vec<_> = pairs.iter().map(|p| &p.user_fingerprint).collect();
                return Ok(json!({"host":pairs[0].host_fingerprint,"users":users}));
            }
            let pair = pairs.pop().ok_or(Error::Authentication)?;
            return Ok(json!({"host":pair.host_fingerprint,"user":pair.user_fingerprint}));
        }
    }
    let exe = std::env::current_exe().map_err(|_| Error::Denied)?;
    let dir = exe.parent().ok_or(Error::Denied)?;
    let root = dir.join("trust-v1");
    if !ensure_private_directory(&root) {
        return Err(Error::Denied);
    }
    let store = Store::open(&root).map_err(problem)?;
    let pin = root.join(format!("{id}.host"));
    let public_path = root.join(format!("{id}.pub"));
    let managed = live.identity.as_deref() == Some(super::protocol::LAB_A_IDENTITY);
    if matches!(live.control, Some(TrustControl::LabKeys {})) && !managed {
        return Err(Error::InvalidBinding);
    }
    if managed
        && !matches!(
            live.control,
            Some(TrustControl::Inspect {} | TrustControl::Revoke { .. })
        )
    {
        use sha2::{Digest, Sha256};
        if live.host != "127.0.0.1"
            || live.login != "mf-test"
            || spec.port != 22222
            || live
                .home
                .as_deref()
                .is_some_and(|h| h != "/home/mf-test/.codex")
        {
            return Err(Error::InvalidBinding);
        }
        let endpoint = Sha256::digest(b"127.0.0.1\0mf-test\0/home/mf-test/.codex\0").into();
        let lease = memory_forge_ssh::direct::Frozen::managed_lab_a(
            &id,
            spec.revision,
            spec.port,
            endpoint,
            true,
            spec.memory_only,
        )?;
        let approved = lease.fixture_approval()?;
        if let Some(TrustControl::LabKeys {}) = &live.control {
            if !test {
                return Err(Error::InvalidBinding);
            }
            let host = approved
                .host_record
                .strip_prefix("[127.0.0.1]:22222 ")
                .ok_or(Error::HostVerification)?;
            return Ok(json!({"host":host,"public":approved.user_public}));
        }
        if let Some(TrustControl::Confirm { host, public }) = &live.control {
            if approved.host_record != format!("[127.0.0.1]:22222 {host}")
                || approved.user_public != *public
            {
                return Err(Error::HostVerification);
            }
        }
        let Credential::File(path) = approved.approved_target.credential else {
            return Err(Error::InvalidBinding);
        };
        live.identity = Some(path.to_str().ok_or(Error::UnsafePath)?.to_owned());
        worker.fixture_lease = Some(lease);
    }
    if let Some(op) = &live.control {
        if !test {
            return Err(Error::InvalidBinding);
        }
        let lock = fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(false)
            .open(root.join("control.lock"))
            .map_err(|_| Error::Denied)?;
        lock.try_lock().map_err(|_| Error::Busy)?;
        match op {
            TrustControl::Inspect {} => {
                return match store.epoch(&id) {
                    Ok(epoch) => Ok(json!({"epoch":epoch.to_string()})),
                    Err(Failure::Missing) => Ok(json!({"epoch":null})),
                    Err(e) => Err(problem(e)),
                }
            }
            TrustControl::Revoke { epoch } => {
                store
                    .revoke(&id, epoch.parse().map_err(|_| Error::InvalidBinding)?)
                    .map_err(problem)?;
                return Ok(json!({"epoch":null}));
            }
            TrustControl::Discover {}
            | TrustControl::ConfirmLocal { .. }
            | TrustControl::LabKeys {} => return Err(Error::InvalidBinding),
            TrustControl::Confirm { .. } => {}
        }
        if !matches!(store.epoch(&id), Err(Failure::Missing)) {
            return Err(Error::HostKeyChanged);
        }
        return confirm(
            &store,
            &spec.source,
            spec.revision,
            spec.port,
            spec.memory_only,
            &live,
            &pin,
            &public_path,
            source.as_deref(),
        );
    }
    let target = target(
        id,
        spec.revision,
        spec.port,
        spec.memory_only,
        &live,
        &public_path,
    )?;
    let scope = if test { Scope::Probe } else { Scope::Browse };
    let (grant, a) = store
        .issue_profile(scope, &target, &pin, &known_hosts()?)
        .map_err(problem)?;
    let consent = grant
        .consume(scope, &a.approved_target, Some(&a))
        .map_err(|_| Error::HostVerification)?;
    let frozen = Arc::new(consent.policy(live.interval, live.count)?);
    let connection = worker.pool.live(&spec.source, &frozen, &consent)?;
    connection.ready().await?;
    consent.verify()?;
    let cache_mode = if test {
        worker.pool.disconnect(&spec.source).await?;
        "probe"
    } else {
        if !spec.memory_only && !ensure_private_directory(&dir.join("live-v1")) {
            return Err(Error::Denied);
        }
        worker.cache = LabCache::dynamic(&connection, frozen.clone()).await?;
        match &worker.cache {
            None => "memory",
            Some(c) if c.available() => "strict",
            _ => "unavailable",
        }
    };
    let fingerprint = frozen.fingerprint();
    worker.consent = Some(consent);
    worker.policy = Some(frozen);
    Ok(
        json!({"transport":"sftp","synthetic":cfg!(feature="offline-tests"),"fingerprint":fingerprint,
        "credential":if spec.key_file{"keyFile"}else{"agent"},"cacheMode":cache_mode}),
    )
}

fn target(
    id: String,
    revision: u64,
    port: u16,
    memory_only: bool,
    live: &LiveTarget,
    public: &Path,
) -> Result<Target> {
    let credential = match &live.identity {
        None => Credential::Agent(public.into()),
        Some(path) => Credential::File(private_key(path)?),
    };
    Ok(Target {
        source_id: id,
        revision,
        binding_epoch: 1,
        host: live.host.clone(),
        login: live.login.clone(),
        port,
        codex_home: live.home.clone(),
        credential,
        memory_only,
    })
}

fn confirm(
    store: &Store,
    source: &str,
    revision: u64,
    port: u16,
    memory: bool,
    live: &LiveTarget,
    pin: &Path,
    public_path: &Path,
    source_path: Option<&Path>,
) -> Result<Value> {
    let Some(TrustControl::Confirm { host, public }) = &live.control else {
        return Err(Error::InvalidBinding);
    };
    let name = if port == 22 {
        live.host.clone()
    } else {
        format!("[{}]:{}", live.host, port)
    };
    let host_record = format!("{name} {host}");
    publish(pin, &host_record)?;
    if live.identity.is_none() {
        publish(public_path, public)?;
    }
    let approved_target = target(
        source.replacen("ssh-live-", "ssh-direct-", 1),
        revision,
        port,
        memory,
        live,
        public_path,
    )?;
    let a = Approval {
        approved_target,
        host_record,
        user_public: public.clone(),
        pin_file: pin.into(),
    };
    let epoch = store.confirm(a, source_path).map_err(problem)?;
    Ok(json!({"epoch":epoch.to_string()}))
}
