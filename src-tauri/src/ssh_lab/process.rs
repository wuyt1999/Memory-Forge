use super::{
    protocol::{Action, Reply, MAX_REPLY, MAX_REQUEST},
    Job, Result,
};
use sha2::{Digest, Sha256};
use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::Stdio,
    time::Duration,
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, Command},
    sync::mpsc,
    time::timeout,
};

// No PATH search, runtime download or mutable sidecar path. The build script
// validates the embedded image's identity before invoking Cargo.
const IMAGE: &[u8] = include_bytes!(env!("MF_SSH_WORKER"));

fn materialize(dir: &Path) -> Result<PathBuf> {
    let denied = "SSH_WORKER_STORAGE";
    crate::lab::check_profile(dir).map_err(|_| denied)?;
    fs::create_dir_all(dir).map_err(|_| denied)?;
    let digest = Sha256::digest(IMAGE);
    let path = dir.join(format!("worker-{digest:x}.exe"));
    if !path.exists() {
        let pending = dir.join(format!("{}.tmp", uuid::Uuid::new_v4()));
        let mut file = fs::OpenOptions::new()
            .create_new(true)
            .write(true)
            .open(&pending)
            .map_err(|_| denied)?;
        let written = file.write_all(IMAGE);
        drop(file);
        if written.and_then(|_| fs::rename(&pending, &path)).is_err() {
            let _ = fs::remove_file(&pending);
            if !path.exists() {
                return Err(denied);
            }
        }
    }
    let meta = path.symlink_metadata().map_err(|_| denied)?;
    if !meta.is_file()
        || meta.len() != IMAGE.len() as u64
        || Sha256::digest(fs::read(&path).map_err(|_| denied)?) != digest
    {
        return Err("SSH_WORKER_INTEGRITY");
    }
    Ok(path)
}

struct Process(Option<Child>);

impl Drop for Process {
    fn drop(&mut self) {
        if let Some(mut child) = self.0.take() {
            drop(child.stdin.take());
            // Closing the pipe cancels the SFTP operation. Give the worker a
            // chance to reap its child; kill_on_drop also covers runtime exit.
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    if timeout(Duration::from_secs(4), child.wait()).await.is_err() {
                        let _ = child.kill().await;
                    }
                });
            }
        }
    }
}

async fn exchange(child: &mut Child, action: &Action, progress: super::Progress) -> Result<Reply> {
    let protocol = "SSH_WORKER_PROTOCOL";
    let closed = "SSH_WORKER_CLOSED";
    let input = child.stdin.as_mut().ok_or(closed)?;
    let output = child.stdout.as_mut().ok_or(closed)?;
    let bytes = serde_json::to_vec(action).map_err(|_| protocol)?;
    if bytes.len() > MAX_REQUEST {
        return Err(protocol);
    }
    input
        .write_u32(bytes.len() as u32)
        .await
        .map_err(|_| closed)?;
    input.write_all(&bytes).await.map_err(|_| closed)?;
    let writing = matches!(
        action,
        Action::Edit { .. } | Action::Restore { .. } | Action::DeleteTurns { .. }
    );
    read_reply(output, writing, |stage| {
        if let Some(channel) = &progress {
            // The view may be gone. Still finish reading the receipt.
            let _ = channel.send(stage.to_owned());
        }
    })
    .await
}

async fn read_reply(
    output: &mut (impl tokio::io::AsyncRead + Unpin),
    writing: bool,
    mut progress: impl FnMut(&str),
) -> Result<Reply> {
    let protocol = "SSH_WORKER_PROTOCOL";
    let closed = "SSH_WORKER_CLOSED";
    let mut remaining = super::protocol::STAGES.len();
    let size = loop {
        let frame = output.read_u32().await.map_err(|_| closed)?;
        let Some(index) = frame.checked_sub(super::protocol::PROGRESS) else {
            break frame as usize;
        };
        if remaining == 0 || !writing {
            return Err(protocol);
        }
        remaining -= 1;
        let stage = super::protocol::STAGES
            .get(index as usize)
            .ok_or(protocol)?;
        progress(stage);
    };
    if size == 0 || size > MAX_REPLY {
        return Err(protocol);
    }
    let mut bytes = vec![0; size];
    output.read_exact(&mut bytes).await.map_err(|_| closed)?;
    serde_json::from_slice(&bytes).map_err(|_| protocol)
}

pub(super) async fn run(
    dir: PathBuf,
    dynamic: Option<super::protocol::DynamicPlan>,
    mut requests: mpsc::Receiver<Job>,
    #[cfg(test)] fixture: Option<&'static str>,
) {
    let Some((first, reply, progress)) = requests.recv().await else {
        return;
    };
    if cfg!(feature = "ssh-live") && !dynamic.as_ref().is_some_and(|plan| plan.live_only()) {
        let _ = reply.send(Err("SSH_INVALID_REQUEST"));
        return;
    }
    let path = tokio::task::spawn_blocking(move || materialize(&dir))
        .await
        .unwrap_or(Err("SSH_WORKER_STORAGE"));
    let path = match path {
        Ok(path) => path,
        Err(error) => {
            let _ = reply.send(Err(error));
            return;
        }
    };
    let mut cmd = Command::new(&path);
    #[cfg(test)]
    let offline = fixture != Some("direct-live");
    #[cfg(not(test))]
    let offline = false;
    cmd.arg(if offline {
        "--stdio-offline"
    } else {
        "--stdio"
    })
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::null())
    .kill_on_drop(true);
    if let Some(spec) = &dynamic {
        cmd.arg(if spec.live.is_some() {
            "--profile-live"
        } else if spec.source.starts_with("ssh-direct-") {
            "--direct-lab-a"
        } else if spec.source.starts_with("ssh-plan-") {
            "--profile-offline"
        } else {
            "--preview"
        });
    }
    #[cfg(windows)]
    cmd.creation_flags(0x08000000);
    #[cfg(test)]
    if let Some(mode) = fixture {
        cmd.env("MF_PEER_MODE", mode)
            .env("MF_OFFLINE_CACHE", path.parent().unwrap());
    }
    let Ok(child) = cmd.spawn() else {
        let _ = reply.send(Err("SSH_WORKER_LAUNCH"));
        return;
    };
    let mut process = Process(Some(child));
    if let Some(plan) = dynamic {
        let send = async {
            let bytes = serde_json::to_vec(&plan).map_err(|_| ())?;
            if bytes.len() > super::protocol::MAX_PLAN {
                return Err(());
            }
            let input = process
                .0
                .as_mut()
                .and_then(|c| c.stdin.as_mut())
                .ok_or(())?;
            input.write_u32(bytes.len() as u32).await.map_err(|_| ())?;
            input.write_all(&bytes).await.map_err(|_| ())
        };
        if !matches!(timeout(Duration::from_secs(3), send).await, Ok(Ok(()))) {
            let _ = reply.send(Err("SSH_WORKER_CLOSED"));
            return;
        }
    }
    let mut job = (first, reply, progress);
    loop {
        let (action, tx, progress) = job;
        if tx.is_closed() {
            break;
        }
        let seconds = if matches!(action, Action::Connect { .. } | Action::Test { .. }) {
            20
        } else if matches!(action, Action::DeleteTurns { recompact: true, .. }) {
            750
        } else if matches!(
            action,
            Action::Edit { release: true, .. } | Action::DeleteTurns { release: true, .. }
        ) {
            180
        } else {
            130
        };
        let result = timeout(
            Duration::from_secs(seconds),
            exchange(process.0.as_mut().unwrap(), &action, progress),
        )
        .await
        .unwrap_or(Err("SSH_WORKER_TIMEOUT"));
        let terminal = result.as_ref().map_or(true, |r| r.phase != "ready");
        if tx.send(result).is_err() || terminal {
            break;
        }
        let Some(next) = requests.recv().await else {
            break;
        };
        job = next;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn progress_is_bounded_write_only_and_never_finishes_a_request() {
        tauri::async_runtime::block_on(async {
            use super::super::protocol::{PROGRESS, STAGES};
            let mut stream = PROGRESS.to_be_bytes().to_vec();
            assert!(read_reply(&mut &stream[..], true, |_| {}).await.is_err());
            assert!(read_reply(&mut &stream[..], false, |_| panic!())
                .await
                .is_err());
            let mut invalid = u32::MAX.to_be_bytes().to_vec();
            let mut overflow = stream.repeat(STAGES.len() + 1);
            let receipt = br#"{"phase":"ready","error":null,"data":{}}"#;
            for buf in [&mut stream, &mut invalid, &mut overflow] {
                buf.extend_from_slice(&(receipt.len() as u32).to_be_bytes());
                buf.extend_from_slice(receipt);
            }
            let mut stages = Vec::new();
            let reply = read_reply(&mut &stream[..], true, |s| stages.push(s.to_owned()))
                .await
                .unwrap();
            assert_eq!(stages, ["checking"]);
            assert_eq!(reply.phase, "ready");
            for bad in [invalid, overflow] {
                let err = read_reply(&mut &bad[..], true, |_| {}).await.unwrap_err();
                assert_eq!(err, "SSH_WORKER_PROTOCOL");
            }
        });
    }

    #[test]
    fn corrupt_cached_image_is_not_executed_or_overwritten() {
        let root = std::env::temp_dir().join(format!("mf-image-{}", uuid::Uuid::new_v4()));
        let file = materialize(&root).unwrap();
        fs::write(&file, b"corrupt").unwrap();
        assert_eq!(materialize(&root).unwrap_err(), "SSH_WORKER_INTEGRITY");
        assert_eq!(fs::read(&file).unwrap(), b"corrupt");
        fs::remove_dir_all(root).unwrap();
    }
}

#[cfg(all(test, feature = "ssh-live"))]
#[test]
fn candidate_rejects_corrupted_worker() {
    let root = PathBuf::from(env!("MF_CANDIDATE_ROOT")).join("integrity");
    let path = materialize(&root).unwrap();
    fs::write(path, b"wrong").unwrap();
    assert_eq!(materialize(&root).unwrap_err(), "SSH_WORKER_INTEGRITY");
}
