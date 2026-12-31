//! Guarded writes and temporary archive for the explicitly writable, local Windows source in Dev and personal builds.
mod evidence;
mod host;
mod rpc;
#[cfg(test)]
mod tests;

use crate::{lab, personal, session_service, sources::SessionSource};
use evidence::{digest, state, turn_guard};
use rpc::Client;
use serde::Serialize;
use std::{
    fs::{self, File, OpenOptions},
    io::{self, Write},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::Mutex,
    thread::sleep,
    time::Duration,
};

type Result<T> = std::result::Result<T, String>;
const BUSY: &str = "这条对话有任务正在运行或未确认结束，请完成后重新检查。";
const UNSUPPORTED: &str =
    "无法安全释放这条对话。请检查文件权限、其他占用程序、置顶或关联子对话，解除占用后重试。";
const STALE: &str = "会话或占用状态已变化，未保存。请重新检查并核对原文。";
const PENDING:&str="未确认对话已恢复，已停止写入。请保留 local-codex-backups 下的归档前备份，先在 Codex 核对归档状态，切勿重复保存。";
static WRITER: Mutex<()> = Mutex::new(());

fn require(ok: bool) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(UNSUPPORTED.into())
    }
}
fn absent(path: &Path) -> bool {
    path.symlink_metadata()
        .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
}
fn same_file(raw: &str, path: &Path) -> bool {
    fn normalize(raw: &str) -> &str {
        raw.strip_prefix(r"\\?\").unwrap_or(raw)
    }
    path.to_str().is_some_and(|p| {
        normalize(raw)
            .replace('/', "\\")
            .eq_ignore_ascii_case(&normalize(p).replace('/', "\\"))
    })
}

fn locked(path: &Path) -> Result<bool> {
    match OpenOptions::new()
        .read(true)
        .write(true)
        .share_mode(1)
        .open(path)
    {
        Ok(_) => Ok(false),
        Err(e) if matches!(e.raw_os_error(), Some(32 | 33)) => Ok(true),
        Err(_) => Err(UNSUPPORTED.into()),
    }
}

#[derive(Serialize)]
pub(crate) struct Probe {
    state: &'static str,
    token: Option<String>,
    reason: Option<String>,
}
pub(crate) fn enabled(source: &SessionSource) -> bool {
    #[cfg(feature = "ssh-lab")]
    { source.settings.dev_backup.is_some() }
    #[cfg(not(feature = "ssh-lab"))]
    { source.settings.lab.is_none() }
}

struct Target<'a> {
    source: &'a SessionSource,
    home: &'a Path,
    path: PathBuf,
    backup: PathBuf,
}
struct Held {
    client: Client,
    id: String,
    hash: String,
    state: String,
    archived: PathBuf,
}
impl Held {
    fn token(&self) -> String {
        format!(
            "{}:{}:{}:{}",
            self.id, self.client.pid, self.hash, self.state
        )
    }
}
impl<'a> Target<'a> {
    fn new(source: &'a SessionSource, key: &str) -> Result<Self> {
        let settings = &source.settings;
        personal::require_root(settings, "codex")?;
        require(settings.local_access.as_ref().is_some_and(|g| g.writable))?;
        let home = Path::new(settings.codex_home.as_deref().ok_or(UNSUPPORTED)?);
        require(enabled(source))?;
        #[cfg(feature = "ssh-lab")]
        let backup = settings.dev_backup.clone().ok_or(UNSUPPORTED)?;
        #[cfg(not(feature = "ssh-lab"))]
        let backup = Path::new(&source.db.db_path).parent()
            .filter(|p| p.is_absolute()).ok_or(UNSUPPORTED)?.join("local-codex-backups");
        let path = personal::record_path(home, Path::new(key), false)?;
        require(
            path.starts_with(
                home.canonicalize()
                    .map_err(|_| UNSUPPORTED)?
                    .join("sessions"),
            ),
        )?;
        Ok(Self {
            source,
            home,
            path,
            backup,
        })
    }

    fn free(&self) -> Result<()> {
        if let Some(id) = self
            .path
            .file_name()
            .and_then(|s| s.to_str())
            .and_then(|s| {
                s.strip_suffix(".jsonl")
                    .or_else(|| s.strip_suffix(".jsonl.zst"))
            })
            .and_then(|s| s.strip_prefix("rollout-"))
            .and_then(|s| s.get(20..))
            .and_then(|s| uuid::Uuid::parse_str(s).ok())
        {
            if !absent(&self.backup.join(format!("{id}.release"))) {
                return Err(PENDING.into());
            }
        }
        turn_guard(&self.path, None)
    }

    fn check(&self) -> Result<Option<Held>> {
        let path = &self.path;
        if !locked(path)? {
            self.free()?;
            return Ok(None);
        }
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .ok_or(UNSUPPORTED)?;
        if name.ends_with(".jsonl.zst") {
            return Err(
                "压缩文件仍被占用。Codex 加载后可能转换为普通记录，请刷新并重新选择。".into(),
            );
        }
        let stem = name
            .strip_prefix("rollout-")
            .and_then(|s| s.strip_suffix(".jsonl"))
            .ok_or(UNSUPPORTED)?;
        let id = stem.get(20..).ok_or(UNSUPPORTED)?;
        require(
            stem.as_bytes().get(19) == Some(&b'-')
                && uuid::Uuid::parse_str(id).is_ok_and(|v| v.to_string() == id),
        )?;
        let archived = self.home.join("archived_sessions").join(name);
        require(
            absent(&archived)
                && absent(&archived.with_extension("jsonl.zst"))
                && absent(&path.with_extension("jsonl.zst")),
        )?;
        turn_guard(path, Some(id))?;
        let mut client = Client::open(self.home, None)?;
        if client.status(id, path)? != "idle" {
            return Err(BUSY.into());
        }
        host::sole_holder(path, client.pid)?;
        let state = state(self.home, id, path)?;
        let hash = digest(path)?;
        Ok(Some(Held {
            client,
            id: id.to_owned(),
            hash,
            state,
            archived,
        }))
    }

    fn backup(&self, h: &Held) -> Result<PathBuf> {
        lab::check_profile(&self.backup)?;
        fs::create_dir_all(&self.backup).map_err(|_| UNSUPPORTED)?;
        lab::check_profile(&self.backup)?;
        let base = self.backup.join(format!("{}.{}", h.id, h.hash));
        let backup = base.with_added_extension("pre-release");
        if absent(&backup) {
            let mut input = File::open(&self.path).map_err(|_| UNSUPPORTED)?;
            let mut out = File::create_new(&backup).map_err(|_| UNSUPPORTED)?;
            io::copy(&mut input, &mut out)
                .and_then(|_| out.sync_all())
                .map_err(|_| UNSUPPORTED)?;
        }
        require(digest(&backup)? == h.hash)?;
        let marker = self.backup.join(format!("{}.release", h.id));
        if !absent(&marker) {
            // A previous attempt may have lost its acknowledgement. Only retire
            // a matching marker after all checks. Never retry in the same call.
            if personal::regular(&marker)
                && fs::read_to_string(&marker).ok().as_deref()
                    == Some(&format!("{}:{}", h.hash, h.state))
            {
                fs::remove_file(marker).map_err(|_| PENDING)?;
                return Err(STALE.into());
            }
            return Err(PENDING.into());
        }
        let mut file = File::create_new(&marker).map_err(|_| PENDING)?;
        write!(file, "{}:{}", h.hash, h.state)
            .and_then(|_| file.sync_all())
            .map_err(|_| PENDING)?;
        Ok(marker)
    }

    fn restore(&self, h: &mut Held, ack: bool) -> Result<()> {
        // Even if an RPC times out, the server may have moved the recording.
        // Never repeat archive. Only recover the exact file through the same host.
        for attempt in 0..3 {
            if attempt > 0 {
                sleep(Duration::from_millis(250));
            }
            if absent(&self.path)
                && lab::plain_metadata(&self.home.join("archived_sessions"))
                    .is_ok_and(|m| m.is_dir())
                && digest(&h.archived).is_ok_and(|d| d == h.hash)
            {
                if attempt > 0 || !ack {
                    let Ok(next) = Client::open(self.home, Some(h.client.pid)) else {
                        continue;
                    };
                    h.client = next;
                }
                let _ = h.client.unarchive(&h.id);
            }
            if absent(&h.archived)
                && !locked(&self.path).unwrap_or(true)
                && digest(&self.path).is_ok_and(|d| d == h.hash)
                && state(self.home, &h.id, &self.path).is_ok_and(|s| s == h.state)
                && h.client
                    .status(&h.id, &self.path)
                    .is_ok_and(|s| s == "notLoaded")
            {
                return Ok(());
            }
        }
        Err(PENDING.into())
    }

    fn release(&self, h: &mut Held) -> Result<()> {
        let path = &self.path;
        let marker = self.backup(h)?;
        let ready = (|| {
            personal::require_root(&self.source.settings, "codex")?;
            host::sole_holder(path, h.client.pid)?;
            require(
                absent(&h.archived)
                    && absent(&h.archived.with_extension("jsonl.zst"))
                    && absent(&path.with_extension("jsonl.zst"))
                    && locked(path)?
                    && digest(path)? == h.hash
                    && state(self.home, &h.id, path)? == h.state,
            )?;
            if h.client.status(&h.id, path)? != "idle" {
                return Err(BUSY.to_owned());
            }
            Ok(())
        })();
        if let Err(e) = ready {
            fs::remove_file(marker).map_err(|_| PENDING)?;
            return Err(e);
        }
        // A timeout is ambiguous. Preserve the marker until recovery is verified.
        personal::require_root(&self.source.settings, "codex")?;
        let ack = h.client.archive(&h.id).is_ok();
        let moved = absent(path) && digest(&h.archived).is_ok_and(|d| d == h.hash);
        self.restore(h, ack)?;
        fs::remove_file(marker).map_err(|_| PENDING)?;
        if !ack
            || !moved
            || locked(path)?
            || digest(path)? != h.hash
            || !absent(&path.with_extension("jsonl.zst"))
            || !absent(&h.archived.with_extension("jsonl.zst"))
        {
            return Err(STALE.into());
        }
        personal::require_root(&self.source.settings, "codex")
    }
}

pub(crate) fn probe(source: &SessionSource, key: &str) -> Result<Probe> {
    let target = Target::new(source, key)?;
    Ok(match target.check() {
        Ok(None) => Probe {
            state: "free",
            token: None,
            reason: None,
        },
        Ok(Some(h)) => Probe {
            state: "release",
            token: Some(h.token()),
            reason: None,
        },
        Err(reason) => Probe {
            state: if reason == BUSY { "busy" } else { "blocked" },
            token: None,
            reason: Some(reason),
        },
    })
}

pub(crate) fn direct<T>(
    source: &SessionSource,
    key: &str,
    write: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let _guard = WRITER.try_lock().map_err(|_| STALE)?;
    let target = Target::new(source, key)?;
    if locked(&target.path)? {
        return Err(STALE.into());
    }
    target.free()?;
    write()
}

// Only an explicit release action may enter this path. Re-probe under the
// same writer mutex used by direct saves. Each caller validates its complete
// selection before archive and repeats normal write checks after restoration.
fn guarded<T>(
    source: &SessionSource,
    key: &str,
    token: Option<&str>,
    preflight: impl FnOnce(&Held) -> Result<()>,
    write: impl FnOnce() -> Result<T>,
) -> Result<T> {
    let Some(token) = token else {
        return direct(source, key, write);
    };
    let _guard = WRITER.try_lock().map_err(|_| STALE)?;
    let target = Target::new(source, key)?;
    let mut held = target.check()?.ok_or(STALE)?;
    if held.token() != token {
        return Err(STALE.into());
    }
    preflight(&held)?;
    target.release(&mut held)?;
    target.free()?;
    let result = write()?;
    // Status reads do not force the client to resume or open a new writer.
    let _ = held.client.status(&held.id, &target.path);
    Ok(result)
}

fn validate_messages<'a>(
    source: &SessionSource,
    key: &str,
    entries: impl Iterator<Item = (&'a str, &'a str)>,
) -> Result<()> {
    let detail = session_service::session_detail(&source.db, &source.settings, "codex", key)?;
    let mut seen = std::collections::HashSet::new();
    for (message, expected) in entries {
        if expected.is_empty()
            || !seen.insert(message)
            || message.split_once("::").map(|(k, _)| k) != Some(key)
            || !detail.blocks.iter().any(|b| {
                b.editable
                    && matches!(b.role.as_str(), "user" | "assistant")
                    && b.edit_target == message
                    && b.content == expected
            })
        {
            return Err(STALE.into());
        }
    }
    require(!seen.is_empty())
}

pub(crate) fn erase(
    source: &SessionSource,
    key: &str,
    rows: &[session_service::EraseTarget],
    token: Option<&str>,
) -> Result<session_service::BatchEraseResult> {
    guarded(
        source,
        key,
        token,
        |_| {
            // A release changes the host's state. Reject invalid batches before
            // starting it, even if the UI was stale or supplied duplicate rows.
            let mut lines = std::collections::HashSet::new();
            require(!rows.is_empty() && rows.len() <= 64 && rows.iter().all(|row| {
                !row.expected_content.trim().is_empty()
                    && row.edit_target.split("::").nth(1).and_then(|s| s.parse::<usize>().ok())
                        .is_some_and(|index| lines.insert(index))
            }))?;
            validate_messages(
                source,
                key,
                rows.iter()
                    .map(|r| (r.edit_target.as_str(), r.expected_content.as_str())),
            )
        },
        || {
            session_service::session_erase_messages(
                &source.db,
                &source.settings,
                "codex",
                key,
                rows,
            )
        },
    )
}

#[cfg(test)]
pub(crate) fn delete_turns(source: &SessionSource,key: &str,version:&str,turns:&[usize],token:Option<&str>)->Result<()> {
    delete_with_context(source,key,version,turns,token,false)
}

pub(crate) fn delete_with_context(
    source: &SessionSource,
    key: &str,
    version: &str,
    turns: &[usize],
    token: Option<&str>,
    consent: bool,
) -> Result<()> {
    use crate::platforms::codex::packed_write::turns as recording;
    guarded(
        source,
        key,
        token,
        |held| {
            if version != held.hash {
                return Err(STALE.into());
            }
            recording::check_release(&source.settings, key, version, &held.id, turns, consent)
        },
        || recording::save_with_context(&source.db, &source.settings, key, version, turns, None, consent),
    )
}

pub(crate) fn edit(
    source: &SessionSource,
    key: &str,
    message: &str,
    expected: &str,
    content: &str,
    token: Option<&str>,
) -> Result<()> {
    let save = || {
        session_service::session_edit_message(
            &source.db,
            &source.settings,
            "codex",
            message,
            content,
            key,
            Some(expected),
        )
    };
    guarded(
        source,
        key,
        token,
        |_| {
            require(content != expected)?;
            validate_messages(source, key, std::iter::once((message, expected)))
        },
        save,
    )
}
