//! One Windows-side worker per connection. Its only client is the desktop parent.
//! Live target material is confined to the desktop-provided initial frame.
#![forbid(unsafe_code)]
#[path = "../lab_helper.rs"]
mod helper;
#[cfg(windows)]
#[path = "../live_profile.rs"]
mod live_profile;
#[path = "../preview_peer.rs"]
mod preview_peer;
#[path = "../preview_policy.rs"]
mod preview_policy;
#[path = "../lab_protocol.rs"]
mod protocol;
use memory_forge_ssh::session_identity::Catalog;
use protocol::{Mode, SOURCE_B};

use memory_forge_ssh::{remote::Inventory, ConnectionManager, Error, Phase, Result};
use protocol::{Action, Reply, MAX_REPLY, MAX_REQUEST, SOURCE};
use serde_json::{json, Value};
use std::{io, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

#[cfg(windows)]
fn publish_progress(stage: &str) -> io::Result<()> {
    use std::io::Write;
    let index = protocol::STAGES
        .iter()
        .position(|&name| name == stage)
        .ok_or(io::ErrorKind::InvalidData)?;
    let mut out = io::stdout().lock();
    out.write_all(&(protocol::PROGRESS | index as u32).to_be_bytes())?;
    out.flush()
}

#[derive(Default)]
struct Worker {
    dynamic: Option<protocol::DynamicPlan>,
    #[cfg(windows)]
    consent: Option<memory_forge_ssh::direct::authorization::Authorized>,
    #[cfg(windows)]
    fixture_lease: Option<memory_forge_ssh::direct::Frozen>,
    policy: Option<std::sync::Arc<memory_forge_ssh::direct::Frozen>>,
    pool: ConnectionManager,
    b: bool,
    helper: Option<helper::Link>,
    route: Value,
    inventory: Option<Inventory>,
    sessions: Catalog<String>,
    cache: Option<memory_forge_ssh::remote::LabCache>,
}

impl Worker {
    fn id(&self) -> &str {
        if let Some(id) = &self.dynamic {
            return &id.source;
        }
        if self.b {
            SOURCE_B
        } else {
            SOURCE
        }
    }
    fn state(&self) -> (&'static str, Option<Error>) {
        if self.helper.is_some() {
            return ("ready", None);
        }
        match self.pool.get(self.id()).map(|c| c.phase()) {
            Some(Phase::Connecting) => ("connecting", None),
            Some(Phase::CheckingDirectory) => ("checkingDirectory", None),
            Some(Phase::Ready) => ("ready", None),
            Some(Phase::Failed(e)) => ("failed", Some(e)),
            Some(Phase::Lost(e)) => ("lost", Some(e)),
            Some(Phase::IdleExpired) => ("idleExpired", None),
            _ => ("disconnected", None),
        }
    }

    async fn execute(&mut self, action: Action) -> Result<Value> {
        if !action.valid() {
            return Err(Error::InvalidBinding);
        }
        if action.target().is_none() && !matches!(action, Action::Disconnect { .. }) {
            if let Some(link) = &self.helper {
                let result = link.send(action).await;
                if matches!(
                    result,
                    Err(Error::Closed | Error::HelperFailed | Error::Timeout)
                ) {
                    self.helper = None;
                }
                return result;
            }
        }
        match action {
            Action::Test { b, mode, execute }
            | Action::Connect {
                b, mode, execute, ..
            } => {
                let test = matches!(action, Action::Test { .. });
                let standard = matches!(action, Action::Connect { standard: true, .. });
                if let Some(spec) = &self.dynamic {
                    if b.is_some() || execute || standard || mode != Mode::Sftp {
                        return Err(Error::InvalidBinding);
                    }
                    #[cfg(windows)]
                    if spec.live.is_some() {
                        return live_profile::open(self, spec.clone(), test).await;
                    }
                    let live = spec.source.starts_with("ssh-direct-");
                    let frozen = if live {
                        std::sync::Arc::new(memory_forge_ssh::direct::Frozen::managed_lab_a(
                            &spec.source,
                            spec.revision,
                            spec.port,
                            spec.endpoint,
                            spec.key_file,
                            spec.memory_only,
                        )?)
                    } else {
                        preview_policy::freeze(spec)?
                    };
                    let id = &spec.source;
                    let connection = if live {
                        self.pool.lab_direct(&frozen)?
                    } else {
                        self.pool.preview(id, &frozen)?
                    };
                    connection.ready().await?;
                    frozen.verify_material()?;
                    let cache_mode = if test {
                        self.pool.disconnect(id).await?;
                        "probe"
                    } else {
                        self.cache = memory_forge_ssh::remote::LabCache::dynamic(
                            &connection,
                            frozen.clone(),
                        )
                        .await?;
                        match &self.cache {
                            None => "memory",
                            Some(cache) if cache.available() => "strict",
                            Some(_) => "unavailable",
                        }
                    };
                    let fingerprint = frozen.fingerprint();
                    self.policy = Some(frozen);
                    return Ok(
                        json!({"transport":"sftp","synthetic":!live,"fingerprint":fingerprint,
                        "credential":if spec.key_file{"keyFile"}else{"agent"},"cacheMode":cache_mode}),
                    );
                }
                let b = b.unwrap_or(false);
                self.b = b;
                if mode == Mode::Helper && !b {
                    return Err(Error::HelperUnsupported);
                }
                if mode == Mode::Helper && !execute {
                    return Err(Error::HelperConsent);
                }
                if b && execute && mode != Mode::Sftp {
                    self.helper = helper::Link::start(SOURCE_B, standard, test).await?;
                    return Ok(json!({"transport":"helper"}));
                }
                let id = if b { SOURCE_B } else { SOURCE };
                #[cfg(feature = "offline-tests")]
                let connection = self.pool.offline_fixture(
                    id,
                    &std::env::var("MF_PEER_MODE").map_err(|_| Error::Launch)?,
                )?;
                #[cfg(not(feature = "offline-tests"))]
                let dir = {
                    let base = std::env::var_os("LOCALAPPDATA").ok_or(Error::Denied)?;
                    std::path::PathBuf::from(base)
                        .join("MemoryForge-Lab")
                        .join(if b { "ssh-b" } else { "ssh" })
                };
                #[cfg(not(feature = "offline-tests"))]
                let connection = if b {
                    #[cfg(feature = "lab-b")]
                    {
                        self.pool.connect_lab_b()?
                    }
                    #[cfg(not(feature = "lab-b"))]
                    {
                        return Err(Error::HelperUnsupported);
                    }
                } else {
                    self.pool.connect_lab(id, &dir)?
                };
                connection.ready().await?;
                #[cfg(not(feature = "offline-tests"))]
                if !test {
                    match memory_forge_ssh::remote::LabCache::open_at(&dir, standard, b).await {
                        Ok(cache) => self.cache = Some(cache),
                        Err(err) => {
                            self.pool.disconnect(id).await?;
                            return Err(err);
                        }
                    }
                }
                if test {
                    self.pool.disconnect(id).await?;
                }
                Ok(
                    json!({"transport":"sftp","fallback":if mode==Mode::Auto{Some(if b{"consent"}else{"unsupported"})}else{None}}),
                )
            }
            Action::Status {} => Ok(Value::Null),
            Action::Disconnect {} => {
                self.cache = None;
                self.inventory = None;
                let id = self.id().to_owned();
                self.pool.disconnect(&id).await?;
                Ok(Value::Null)
            }
            Action::Refresh {} | Action::RefreshTitles {} => {
                self.sessions = Catalog::default();
                if let Some(mut old) = self.inventory.take() {
                    self.cache = old.take_cache();
                }
                let connection = self.pool.get(self.id()).ok_or(Error::Closed)?;
                let mut inventory = Inventory::scan(connection).await?;
                if let Some(cache) = self.cache.take() {
                    inventory.attach_cache(cache).await;
                }
                let titled = if self.id().starts_with("ssh-live-") {
                    inventory.start_listing().await?
                } else if matches!(action, Action::RefreshTitles {}) {
                    return Err(Error::Denied);
                } else {
                    false
                };
                let total = inventory.total();
                let skipped = inventory.skipped_directories();
                self.inventory = Some(inventory);
                Ok(json!({ "total": total, "skippedDirectories": skipped,"titled":titled }))
            }
            Action::Project { key } => {
                if !self.id().starts_with("ssh-live-") {
                    return Err(Error::Denied);
                }
                let native = self.sessions.resolve(&key)?.clone();
                let item = self
                    .inventory
                    .as_mut()
                    .ok_or(Error::UnknownSession)?
                    .project_header(&native)
                    .await?;
                self.sessions.verify_read(&key, &item.session_id)?;
                Ok(json!({"cwd":item.cwd}))
            }
            Action::IndexStep {} => {
                let inventory = self.inventory.as_mut().ok_or(Error::UnknownSession)?;
                inventory.index_step().await?;
                Ok(inventory.cache_status())
            }
            Action::Page { offset, limit } => {
                let mut page = self
                    .inventory
                    .as_mut()
                    .ok_or(Error::UnknownSession)?
                    .page(offset, limit)
                    .await?;
                for (locator, _) in &page.unavailable {
                    self.sessions.revoke(locator);
                }
                for item in &mut page.items {
                    let locator = std::mem::take(&mut item.session_key);
                    let deferred = self
                        .inventory
                        .as_ref()
                        .is_some_and(|inv| inv.deferred_identity(&locator));
                    item.session_key =
                        self.sessions
                            .register(locator.clone(), &item.session_id, locator);
                    if deferred {
                        self.sessions.defer(&item.session_key);
                    }
                }
                let unavailable: Vec<_> = page
                    .unavailable
                    .into_iter()
                    .map(|(key, e)| json!({"key":key, "error":format!("{e:?}")}))
                    .collect();
                let groups: Vec<_> = page
                    .groups
                    .into_iter()
                    .map(|g| json!({"cwd":g.cwd, "positions":g.positions}))
                    .collect();
                Ok(json!({"total":page.total,"nextOffset":page.next_offset,
                    "windowed":true,"items":page.items,"unavailable":unavailable,"groups":groups,
                    "cache":self.inventory.as_ref().map(Inventory::cache_status)}))
            }
            Action::Window {
                key,
                page,
                search,
                reverse,
            } => {
                let native = self.sessions.resolve(&key)?.clone();
                let (mut detail, more) = self
                    .inventory
                    .as_mut()
                    .ok_or(Error::UnknownSession)?
                    .read_window(&native, page, search, reverse)
                    .await?;
                self.sessions.verify_read(&key, &detail.session_id)?;
                detail.session_key = key;
                Ok(json!({"detail":detail,"more":more}))
            }
            Action::Probe { ref key, .. }
            | Action::Inspect { ref key }
            | Action::TurnPlan { ref key }
            | Action::DeleteTurns { ref key, .. }
            | Action::Edit { ref key, .. }
            | Action::Restore { ref key, .. } => {
                #[cfg(windows)]
                {
                    use memory_forge_ssh::remote::Change;
                    let native = self.sessions.resolve(key)?.clone();
                    let change = match action {
                        Action::TurnPlan { .. } => Change::TurnPlan,
                        Action::DeleteTurns { digest, turns, release, recompact, .. } => {
                            Change::DeleteTurns { digest, turns, release, recompact }
                        }
                        Action::Edit {
                            digest,
                            role,
                            additional,
                            old,
                            text,
                            release,
                            ..
                        } => Change::Edit {
                            digest,
                            role,
                            additional,
                            old,
                            text,
                            release,
                        },
                        Action::Restore { digest, backup, .. } => {
                            Change::Restore { digest, backup }
                        }
                        Action::Probe { editing, .. } => Change::Probe { editing },
                        _ => Change::Inspect,
                    };
                    self.inventory
                        .as_mut()
                        .ok_or(Error::UnknownSession)?
                        .transaction(
                            &native,
                            change,
                            self.policy.as_deref().ok_or(Error::Denied)?,
                            self.consent.as_ref().ok_or(Error::Denied)?,
                            publish_progress,
                        )
                        .await
                }
                #[cfg(not(windows))]
                {
                    let _ = key;
                    Err(Error::Denied)
                }
            }
            Action::Detail { key } => {
                let native = self.sessions.resolve(&key)?.clone();
                let mut detail = self
                    .inventory
                    .as_mut()
                    .ok_or(Error::UnknownSession)?
                    .detail(&native)
                    .await?;
                self.sessions.verify_read(&key, &detail.session_id)?;
                detail.session_key = key;
                serde_json::to_value(detail).map_err(|_| Error::Protocol)
            }
        }
    }

    fn verify(&self) -> Result<()> {
        #[cfg(windows)]
        if let Some(lease) = &self.fixture_lease {
            lease.verify_material()?;
        }
        #[cfg(windows)]
        if let Some(consent) = &self.consent {
            consent.verify()?;
        }
        if let Some(policy) = &self.policy {
            policy.verify_material()?;
        }
        Ok(())
    }
    async fn reply(&mut self, action: Action) -> Reply {
        let opening = action.target().is_some();
        let status = matches!(action, Action::Status {});
        let mut result = match self.verify() {
            Err(e) => Err(e),
            Ok(()) => self.execute(action).await,
        };
        if let Err(e) = self.verify() {
            result = Err(e);
        }
        if self.dynamic.is_some()
            && result.as_ref().is_err_and(|e| {
                opening
                    || matches!(
                        e,
                        Error::HostVerification
                            | Error::LabInactive
                            | Error::HostUnknown
                            | Error::HostKeyChanged
                            | Error::Authentication
                            | Error::InvalidBinding
                            | Error::BindingChanged
                    )
            })
        {
            self.inventory = None;
            self.cache = None;
            self.policy = None;
            let _ = self.pool.shutdown().await;
            return Reply {
                phase: "failed".into(),
                error: result.err().map(|e| format!("{e:?}")),
                data: Value::Null,
            };
        }
        if opening {
            if let Ok(data) = &result {
                self.route = data.clone();
            }
        }
        if status && result.is_ok() {
            result = Ok(self.route.clone());
        }
        let (phase, cause) = self.state();
        // Transport errors contain only closed, data-free enum variants.
        let error = result
            .as_ref()
            .err()
            .copied()
            .or(cause)
            .map(|e| format!("{e:?}"));
        Reply {
            phase: phase.into(),
            error,
            data: result.unwrap_or(Value::Null),
        }
    }
}

async fn serve(worker: &mut Worker, prefix: Option<&str>) -> io::Result<()> {
    let mut first = true;
    let mut input = tokio::io::stdin();
    let mut output = tokio::io::stdout();
    if let Some(prefix) = prefix {
        let n = input.read_u32().await? as usize;
        if !(1..=protocol::MAX_PLAN).contains(&n) {
            return Ok(());
        }
        let mut bytes = vec![0; n];
        input.read_exact(&mut bytes).await?;
        let spec: protocol::DynamicPlan = serde_json::from_slice(&bytes)?;
        if spec.live.is_some() != (prefix == "ssh-live-")
            || !spec.source.starts_with(prefix)
            || spec.offline.is_some() != (prefix == "ssh-plan-")
        {
            return Ok(());
        }
        if cfg!(feature = "live-only") && !spec.live_only() {
            return Ok(());
        }
        worker.dynamic = Some(spec);
    }
    loop {
        let size = input.read_u32().await? as usize;
        if size == 0 || size > MAX_REQUEST {
            return Ok(());
        }
        let mut bytes = vec![0; size];
        input.read_exact(&mut bytes).await?;
        let action: Action = serde_json::from_slice(&bytes)?;
        if action.target().is_some() != first {
            return Ok(());
        }
        first = false;
        let close = matches!(action, Action::Test { .. } | Action::Disconnect {});
        // The parent sends exactly one request at a time. EOF also cancels a
        // stalled handshake or scan when the user disconnects mid-request.
        let reply = tokio::select! {
            reply = worker.reply(action) => reply,
            _ = input.read_u8() => return Ok(()),
        };
        let bytes = serde_json::to_vec(&reply)?;
        if bytes.len() > MAX_REPLY {
            return Ok(());
        }
        output.write_u32(bytes.len() as u32).await?;
        output.write_all(&bytes).await?;
        output.flush().await?;
        if close {
            return Ok(());
        }
    }
}

#[tokio::main(flavor = "current_thread")]
async fn main() {
    let mode = std::env::args_os().nth(1);
    #[cfg(all(feature = "live-only", any(feature = "offline-tests", feature = "lab-b")))]
    compile_error!("The live worker cannot contain a laboratory profile");
    if mode.as_deref() == Some(std::ffi::OsStr::new("--identity")) {
        if cfg!(feature = "live-only") {
            std::process::exit(46);
        }
        std::process::exit(if cfg!(feature = "offline-tests") {
            45
        } else {
            44
        });
    }
    if cfg!(feature = "live-only")
        && !std::env::args_os().skip(1).eq(["--stdio", "--profile-live"].map(std::ffi::OsString::from))
    {
        std::process::exit(47);
    }
    if mode.as_deref() == Some(std::ffi::OsStr::new("--synthetic-sftp")) {
        let _ = preview_peer::serve();
        return;
    }
    let expected = if cfg!(feature = "offline-tests") {
        "--stdio-offline"
    } else {
        "--stdio"
    };
    if mode.as_deref() != Some(std::ffi::OsStr::new(expected)) {
        return;
    }
    let mut worker = Worker::default();
    let mut args = std::env::args().skip(2);
    let prefix = match args.next().as_deref() {
        #[cfg(windows)]
        Some("--profile-live") if args.next().is_none() => Some("ssh-live-"),
        Some("--profile-offline") if args.next().is_none() => Some("ssh-plan-"),
        Some("--preview") if args.next().is_none() => Some("ssh-preview-"),
        Some("--direct-lab-a") if !cfg!(feature = "offline-tests") && args.next().is_none() => {
            Some("ssh-direct-")
        }
        None => None,
        _ => return,
    };
    let _ = serve(&mut worker, prefix).await;
    let _ = tokio::time::timeout(Duration::from_secs(3), worker.pool.shutdown()).await;
}
