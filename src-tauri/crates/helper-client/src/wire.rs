use super::{Error, Job, Output, Result, Snapshot};
use base64::{engine::general_purpose::STANDARD, Engine};
use memory_forge_remote_protocol::{
    Action, Capabilities, Code, Event, Protocol, Request, Versions, MAX_REPLY, VERSION,
};
use sha2::{Digest, Sha256};
use std::{sync::Arc, time::Duration};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::{Child, ChildStdin, ChildStdout},
    sync::watch,
    time::{timeout, timeout_at, Instant},
};

pub(super) struct Wire {
    protocol: Protocol,
    id: u32,
    input: ChildStdin,
    output: ChildStdout,
}

impl Wire {
    pub fn new(child: &mut Child) -> Result<Self> {
        Ok(Self {
            protocol: Protocol::default(),
            id: 1,
            input: child.stdin.take().ok_or(Error::Launch)?,
            output: child.stdout.take().ok_or(Error::Launch)?,
        })
    }

    pub async fn hello(&mut self) -> Result<(Capabilities, String)> {
        let msg = self
            .protocol
            .encode_request(&Request {
                id: self.id,
                action: Action::Hello {
                    protocol: Versions {
                        min: VERSION,
                        max: VERSION,
                    },
                    client_version: env!("CARGO_PKG_VERSION").into(),
                },
            })
            .map_err(|_| Error::Invalid)?;
        self.input
            .write_all(&msg)
            .await
            .map_err(|_| Error::Closed)?;
        match read(&mut self.output, &mut self.protocol).await? {
            Event::Hello {
                capabilities,
                helper_version,
                ..
            } => Ok((capabilities, helper_version)),
            Event::Error {
                code: Code::UnsupportedVersion,
            } => Err(Error::Incompatible),
            Event::Error { code } => Err(Error::Remote(code)),
            _ => Err(Error::Protocol),
        }
    }

    /// Only a validated terminal frame lets us reuse the stream. Never restart
    /// a partial frame read when a cancellation arrives.
    pub async fn execute(&mut self, job: Job, owner: &Arc<()>, grace: Duration) -> bool {
        let Job {
            expected,
            action,
            deadline,
            progress,
            mut done,
        } = job;
        if done.is_closed() {
            return true;
        }
        if Instant::now() >= deadline {
            let _ = done.send(Err(Error::Timeout));
            return true;
        }
        let Some(id) = self.id.checked_add(1) else {
            return false;
        };
        self.id = id;
        let Ok(msg) = self.protocol.encode_request(&Request { id, action }) else {
            let _ = done.send(Err(Error::Invalid));
            return true;
        };
        let Ok(cancel) = self.protocol.encode_request(&Request {
            id,
            action: Action::Cancel {},
        }) else {
            return false;
        };
        match timeout_at(deadline, self.input.write_all(&msg)).await {
            Ok(Ok(())) => {}
            Ok(Err(_)) => return false,
            Err(_) => {
                let _ = done.send(Err(Error::Timeout));
                return false;
            }
        }
        let receive = collect(&mut self.output, &mut self.protocol, owner, progress);
        tokio::pin!(receive);
        let result = tokio::select! {
            biased;
            _ = done.closed() => {
                // The caller's deadline can expire on the same tick as ours.
                // Do not mistake deadline expiry for voluntary cancellation.
                if Instant::now() >= deadline { return false; }
                return matches!(timeout(grace,async {
                    self.input.write_all(&cancel).await.map_err(|_|Error::Closed)?;
                    receive.await
                }).await,Ok(Ok(_) | Err(Error::Remote(_))));
            }
            result = timeout_at(deadline, &mut receive) => result.unwrap_or(Err(Error::Timeout)),
        };
        if let Ok(Output::Detail(bytes)) = &result {
            let valid = expected.is_some_and(|e| {
                e.size == bytes.len() as u64
                    && e.prefix.is_none_or(|(len, hash)| {
                        bytes
                            .get(..len as usize)
                            .is_some_and(|prefix| format!("{:x}", Sha256::digest(prefix)) == hash)
                    })
            });
            if !valid {
                let _ = done.send(Err(Error::Protocol));
                return false;
            }
        }
        let reuse = matches!(result, Ok(_) | Err(Error::Remote(_)));
        let _ = done.send(result);
        reuse
    }
}

async fn read(output: &mut ChildStdout, protocol: &mut Protocol) -> Result<Event> {
    let len = output.read_u32().await.map_err(|_| Error::Closed)? as usize;
    if !(1..=MAX_REPLY).contains(&len) {
        return Err(Error::Protocol);
    }
    let mut frame = vec![0; 4 + len];
    frame[..4].copy_from_slice(&(len as u32).to_be_bytes());
    output
        .read_exact(&mut frame[4..])
        .await
        .map_err(|_| Error::Closed)?;
    protocol
        .read_reply(frame.as_slice())
        .map_err(|e| match e {
            memory_forge_remote_protocol::Error::Version
            | memory_forge_remote_protocol::Error::Unsupported => Error::Incompatible,
            _ => Error::Protocol,
        })?
        .map(|r| r.event)
        .ok_or(Error::Protocol)
}

async fn collect(
    output: &mut ChildStdout,
    protocol: &mut Protocol,
    owner: &Arc<()>,
    progress: watch::Sender<Option<(u32, u32)>>,
) -> Result<Output> {
    let mut bytes = Vec::new();
    loop {
        match read(output, protocol).await? {
            Event::Progress { done, total } => {
                progress.send_replace(Some((done, total)));
            }
            Event::Page {
                snapshot_id,
                total,
                skipped_directories,
                items,
            } => {
                return Ok(Output::Page {
                    snapshot: Snapshot {
                        id: snapshot_id,
                        owner: owner.clone(),
                    },
                    total,
                    skipped_directories,
                    items,
                })
            }
            Event::Summaries { items, .. } => return Ok(Output::Summaries(items)),
            Event::Chunk { data, .. } => {
                // Protocol already verified the decoded size, cumulative cap and offset.
                STANDARD
                    .decode_vec(data, &mut bytes)
                    .map_err(|_| Error::Protocol)?;
            }
            Event::Complete { .. } => return Ok(Output::Detail(bytes)),
            Event::Error { code } => return Err(Error::Remote(code)),
            Event::Hello { .. } => return Err(Error::Protocol),
        }
    }
}
