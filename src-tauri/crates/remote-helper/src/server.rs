use crate::{
    helper::{Helper, Task},
    storage::Root,
};
use memory_forge_remote_protocol::*;
use std::{
    collections::HashMap,
    io::{Read, Write},
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    thread,
    time::{Duration, Instant},
};

enum Message {
    Input(Result<Option<Incoming>>),
    Output(Reply),
}

pub fn serve(
    root: PathBuf,
    input: impl Read + Send + 'static,
    mut output: impl Write,
) -> Result<()> {
    let mut helper = Helper::new(Root::new(root).map_err(|_| Error::Io)?);
    let mut protocol = Protocol::default();
    let (tx, rx) = mpsc::sync_channel(2);
    let reader = tx.clone();
    thread::spawn(move || {
        let mut input = input;
        loop {
            let frame = Incoming::read(&mut input);
            let last = !matches!(frame, Ok(Some(_)));
            if reader.send(Message::Input(frame)).is_err() || last {
                break;
            }
        }
    });

    let (jobs, queue) = mpsc::sync_channel::<(Request, Task)>(2);
    thread::spawn(move || {
        for (request, task) in queue {
            let id = request.id;
            let send = |event| {
                tx.send(Message::Output(Reply { id, event }))
                    .map_err(|_| Code::Cancelled)
            };
            let event = helper
                .run(request, &task, send)
                .unwrap_or_else(|code| Event::Error { code });
            if send(event).is_err() {
                break;
            }
        }
    });
    let mut active = CancelOnExit(HashMap::new());
    loop {
        match rx.recv_timeout(Duration::from_secs(300)) {
            Ok(Message::Input(frame)) => {
                let Some(frame) = frame? else { return Ok(()) };
                let r = protocol.accept(frame)?;
                if matches!(r.action, Action::Cancel {}) {
                    if let Some(flag) = active.0.get(&r.id) {
                        flag.store(true, Ordering::Release);
                    }
                    continue;
                }
                let cancel = Arc::new(AtomicBool::new(false));
                active.0.insert(r.id, cancel.clone());
                let task = Task {
                    cancel,
                    deadline: Instant::now() + Duration::from_secs(120),
                };
                jobs.try_send((r, task)).map_err(|_| Error::Busy)?;
            }
            Ok(Message::Output(reply)) => {
                let id = reply.id;
                let terminal = !matches!(reply.event, Event::Chunk { .. } | Event::Progress { .. });
                let data = match protocol.encode_reply(&reply) {
                    Err(Error::Length) if terminal => protocol.encode_reply(&Reply {
                        id,
                        event: Event::Error { code: Code::Limit },
                    })?,
                    other => other?,
                };
                output
                    .write_all(&data)
                    .and_then(|_| output.flush())
                    .map_err(|_| Error::Io)?;
                if terminal {
                    active.0.remove(&id);
                    if protocol.capabilities().is_none() {
                        return Ok(());
                    }
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => return Ok(()),
            Err(_) => return Err(Error::Io),
        }
    }
}

struct CancelOnExit(HashMap<u32, Arc<AtomicBool>>);
impl Drop for CancelOnExit {
    fn drop(&mut self) {
        for flag in self.0.values() {
            flag.store(true, Ordering::Release);
        }
    }
}
