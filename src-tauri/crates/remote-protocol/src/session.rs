use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use std::{
    collections::{HashMap, HashSet},
    io::Read,
};

/// One instance per endpoint per channel. Feed both directions in wire order.
/// Drop the channel after malformed input, an I/O failure or an incompatible hello.
#[derive(Default)]
pub struct Protocol {
    last: u32,
    capabilities: Option<Capabilities>,
    active: HashMap<u32, Pending>,
}

struct Pending {
    operation: Operation,
    progress: Option<(u32, u32)>,
}

enum Operation {
    Hello { compatible: bool },
    List(Option<String>, u32, usize, bool),
    Batch(String, Vec<String>),
    Detail(String, u32),
}

fn check(ok: bool) -> Result<()> {
    ok.then_some(()).ok_or(Error::Invalid)
}

fn token(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._-".contains(&b))
        && value != "."
        && value != ".."
}

fn hash(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn items(rows: &[Item], summaries: bool, keys: Option<&[String]>) -> Result<()> {
    let mut seen = HashSet::new();
    for (i, row) in rows.iter().enumerate() {
        let key = match row {
            Item::Available {
                key,
                relative_path,
                revision,
                summary,
                size,
                ..
            } => {
                check(
                    token(revision)
                        && *size <= i64::MAX as u64
                        && relative_path.len() <= 4096
                        && !relative_path.chars().any(char::is_control)
                        && relative_path.ends_with(".jsonl")
                        && !relative_path.contains(['\\', '\0', ':'])
                        && relative_path
                            .split('/')
                            .all(|part| part.len() <= 255 && !matches!(part, "" | "." | "..")),
                )?;
                check(summaries == summary.is_some())?;
                if let Some(s) = summary {
                    check(
                        s.agent.as_deref().is_none_or(Agent::valid)
                            && s.preview.chars().count() <= 120
                            && !s.preview.contains('\0')
                            && (1..=512).contains(&s.session_id.len())
                            && !s.session_id.chars().any(char::is_control)
                            && !s.cwd.chars().any(char::is_control)
                            && s.cwd.len() <= 4096
                            && (1..=256 * 1024).contains(&s.prefix_length)
                            && u64::from(s.prefix_length) <= *size
                            && hash(&s.prefix_sha256),
                    )?;
                }
                key
            }
            Item::Unavailable { key, code } => {
                check(matches!(
                    code,
                    Code::UnknownSession
                        | Code::PermissionDenied
                        | Code::SessionChanged
                        | Code::InvalidRecording
                        | Code::UnsafePath
                        | Code::Limit
                ))?;
                key
            }
        };
        check(hash(key) && seen.insert(key) && keys.is_none_or(|k| k.get(i) == Some(key)))?;
    }
    Ok(())
}

/// Bounded input for an independent reader. Only Protocol::accept releases
/// the request after validating it against the shared channel state.
pub struct Incoming(Request);

impl Incoming {
    pub fn read(input: impl Read) -> Result<Option<Self>> {
        Ok(frame::read(input, MAX_REQUEST)?.map(Self))
    }
}

impl Protocol {
    pub fn accept(&mut self, frame: Incoming) -> Result<Request> {
        self.request(&frame.0)?;
        Ok(frame.0)
    }

    pub fn capabilities(&self) -> Option<Capabilities> {
        self.capabilities
    }

    pub fn encode_request(&mut self, request: &Request) -> Result<Vec<u8>> {
        let frame = frame::encode(request, MAX_REQUEST)?;
        self.request(request)?;
        Ok(frame)
    }

    pub fn encode_reply(&mut self, reply: &Reply) -> Result<Vec<u8>> {
        let frame = frame::encode(reply, MAX_REPLY)?;
        self.reply(reply)?;
        Ok(frame)
    }

    pub fn read_request(&mut self, input: impl Read) -> Result<Option<Request>> {
        Incoming::read(input)?
            .map(|frame| self.accept(frame))
            .transpose()
    }

    pub fn read_reply(&mut self, input: impl Read) -> Result<Option<Reply>> {
        let reply = frame::read(input, MAX_REPLY)?;
        if let Some(r) = &reply {
            self.reply(r)?;
        } else if !self.active.is_empty() {
            return Err(Error::Truncated);
        }
        Ok(reply)
    }

    fn request(&mut self, r: &Request) -> Result<()> {
        check(r.id != 0)?;
        if matches!(r.action, Action::Cancel {}) {
            // A late cancellation never affects a newer task. No separate ACK.
            if self.capabilities.is_none() || r.id > self.last {
                return Err(Error::State);
            }
            return Ok(());
        }
        if r.id <= self.last {
            return Err(Error::State);
        }
        if self.active.len() >= 2 {
            return Err(Error::Busy);
        }
        let op = match (&r.action, self.capabilities) {
            (
                Action::Hello {
                    protocol,
                    client_version,
                },
                None,
            ) if self.last == 0 => {
                check(token(client_version))?;
                let compatible = match protocol.negotiate() {
                    Ok(_) => true,
                    Err(Error::Version) => false,
                    Err(err) => return Err(err),
                };
                Operation::Hello { compatible }
            }
            (Action::Hello { .. }, _) | (_, None) => return Err(Error::State),
            (
                Action::ListSessions {
                    snapshot_id,
                    offset,
                    limit,
                    summaries,
                },
                Some(c),
            ) => {
                if !c.inventory || (*summaries && !c.batch_summary) {
                    return Err(Error::Unsupported);
                }
                check(
                    (1..=MAX_PAGE).contains(&usize::from(*limit))
                        && *offset < MAX_FILES
                        && snapshot_id.as_deref().map_or(*offset == 0, token),
                )?;
                Operation::List(
                    snapshot_id.clone(),
                    *offset,
                    usize::from(*limit),
                    *summaries,
                )
            }
            (Action::BatchSummary { snapshot_id, keys }, Some(c)) => {
                if !c.batch_summary {
                    return Err(Error::Unsupported);
                }
                let mut seen = HashSet::new();
                check(
                    token(snapshot_id)
                        && (1..=MAX_PAGE).contains(&keys.len())
                        && keys.iter().all(|k| hash(k) && seen.insert(k)),
                )?;
                Operation::Batch(snapshot_id.clone(), keys.clone())
            }
            (
                Action::ReadSession {
                    snapshot_id,
                    session_key,
                    expected_revision,
                },
                Some(c),
            ) => {
                if !c.read_detail {
                    return Err(Error::Unsupported);
                }
                check(token(snapshot_id) && hash(session_key) && token(expected_revision))?;
                Operation::Detail(expected_revision.clone(), 0)
            }
            (Action::Cancel {}, _) => unreachable!(),
        };
        self.last = r.id;
        self.active.insert(
            r.id,
            Pending {
                operation: op,
                progress: None,
            },
        );
        Ok(())
    }

    fn reply(&mut self, r: &Reply) -> Result<()> {
        let task = self.active.get_mut(&r.id).ok_or(Error::State)?;
        match (&mut task.operation, &r.event) {
            (
                Operation::Hello { compatible: false },
                Event::Error {
                    code: Code::UnsupportedVersion,
                },
            ) => {}
            (Operation::Hello { compatible: false }, _) => return Err(Error::Version),
            (_, Event::Error { .. }) => {}
            (
                Operation::Hello { .. },
                Event::Hello {
                    protocol,
                    helper_version,
                    capabilities,
                },
            ) => {
                if *protocol != VERSION {
                    return Err(Error::Version);
                }
                check(token(helper_version))?;
                if !capabilities.inventory {
                    return Err(Error::Unsupported);
                }
                self.capabilities = Some(*capabilities);
            }
            (Operation::Hello { .. }, _) => return Err(Error::State),
            (_, Event::Progress { done, total }) => {
                check(
                    *total > 0
                        && done <= total
                        && task
                            .progress
                            .is_none_or(|(prev, n)| *total == n && *done > prev),
                )?;
                task.progress = Some((*done, *total));
                return Ok(());
            }
            (
                Operation::List(snapshot, offset, limit, summaries),
                Event::Page {
                    snapshot_id,
                    total,
                    skipped_directories,
                    items: rows,
                },
            ) => {
                check(
                    token(snapshot_id)
                        && snapshot.as_ref().is_none_or(|s| s == snapshot_id)
                        && *total <= MAX_FILES
                        && *skipped_directories <= 4096
                        && *offset <= *total
                        && rows.len() == (*limit).min((*total - *offset) as usize),
                )?;
                items(rows, *summaries, None)?;
            }
            (
                Operation::Batch(snapshot, keys),
                Event::Summaries {
                    snapshot_id,
                    items: rows,
                },
            ) => {
                check(snapshot == snapshot_id && keys.len() == rows.len())?;
                items(rows, true, Some(keys))?;
            }
            (Operation::Detail(_, next), Event::Chunk { offset, data }) => {
                check(next == offset && !data.is_empty())?;
                let decoded = STANDARD.decode(data).map_err(|_| Error::Invalid)?;
                check(
                    decoded.len() <= MAX_CHUNK && decoded.len() <= (MAX_DETAIL - *next) as usize,
                )?;
                *next += decoded.len() as u32;
                return Ok(());
            }
            (Operation::Detail(expected, next), Event::Complete { size, revision }) => {
                check(size == next && expected == revision)?;
            }
            _ => return Err(Error::State),
        }
        self.active.remove(&r.id);
        Ok(())
    }
}
