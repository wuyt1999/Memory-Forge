use crate::storage::{failure, identity, Root};
use base64::{engine::general_purpose::STANDARD, Engine};
use memory_forge_remote_protocol::*;
use memory_forge_session_core::codex;
use sha2::{Digest, Sha256};
use std::{
    collections::HashMap,
    fs::Metadata,
    io::Read,
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::{Instant, UNIX_EPOCH},
};

pub type Result<T> = std::result::Result<T, Code>;
pub struct Task {
    pub cancel: Arc<AtomicBool>,
    pub deadline: Instant,
}
impl Task {
    fn check(&self) -> Result<()> {
        if self.cancel.load(Ordering::Acquire) {
            Err(Code::Cancelled)
        } else if Instant::now() >= self.deadline {
            Err(Code::Timeout)
        } else {
            Ok(())
        }
    }
}

fn digest(data: impl AsRef<[u8]>) -> String {
    format!("{:x}", Sha256::digest(data))
}
#[derive(PartialEq)]
struct Version {
    size: u64,
    ns: i64,
    tag: String,
}
fn version(m: &Metadata) -> Result<Version> {
    if !m.is_file() {
        return Err(Code::UnsafePath);
    }
    let ns = i64::try_from(
        m.modified()
            .map_err(failure)?
            .duration_since(UNIX_EPOCH)
            .map_err(|_| Code::Limit)?
            .as_nanos(),
    )
    .map_err(|_| Code::Limit)?;
    let size = m.len();
    if size > i64::MAX as u64 {
        return Err(Code::Limit);
    }
    let tag = digest(format!("{}:{size}:{ns}", identity(m)));
    Ok(Version { size, ns, tag })
}

struct Entry {
    path: String,
    key: String,
    v: Version,
}
impl Entry {
    fn verify(&self, m: &Metadata) -> Result<()> {
        if self.v != version(m)? {
            return Err(Code::SessionChanged);
        }
        Ok(())
    }
    fn read(&self, root: &Root, task: &Task, limit: usize) -> Result<Vec<u8>> {
        task.check()?;
        let mut file = root.open(&self.path)?;
        self.verify(&file.metadata().map_err(failure)?)?;
        let mut data = vec![0; self.v.size.min(limit as u64) as usize];
        for buf in data.chunks_mut(32768) {
            task.check()?;
            file.read_exact(buf).map_err(|_| Code::SessionChanged)?;
        }
        self.verify(&file.metadata().map_err(failure)?)?;
        self.verify(&root.stat(&self.path)?)?;
        task.check()?;
        Ok(data)
    }
    fn item(&self, root: &Root, task: &Task, summary: bool) -> Result<Item> {
        let data = self.read(root, task, if summary { 256 * 1024 } else { 0 })?;
        let summary = if summary {
            let prefix = if (data.len() as u64) < self.v.size {
                &data[..data.iter().rposition(|b| *b == b'\n').map_or(0, |n| n + 1)]
            } else {
                &data
            };
            if prefix.is_empty() {
                return Err(Code::InvalidRecording);
            }
            let name = self
                .path
                .rsplit('/')
                .next()
                .unwrap_or_default()
                .trim_end_matches(".jsonl");
            let s = codex::scan_summary(prefix, name);
            let agent = s.agent.map(|a| {
                Box::new(Agent {
                    parent_session_id: a.parent_session_id,
                    depth: a.depth,
                    nickname: a.nickname,
                    path: a.path,
                    role: a.role,
                })
            });
            if agent.as_deref().is_some_and(|a| !a.valid())
                || s.session_id.is_empty()
                || s.session_id.len() > 512
                || s.cwd.len() > 4096
                || s.session_id
                    .chars()
                    .chain(s.cwd.chars())
                    .any(char::is_control)
                || s.preview.contains('\0')
            {
                return Err(Code::InvalidRecording);
            }
            Some(Summary {
                agent,
                session_id: s.session_id,
                cwd: s.cwd,
                preview: s.preview,
                prefix_length: data.len() as u32,
                prefix_sha256: digest(data),
            })
        } else {
            None
        };
        Ok(Item::Available {
            key: self.key.clone(),
            relative_path: self.path.clone(),
            revision: self.v.tag.clone(),
            size: self.v.size,
            modified_ns: self.v.ns,
            summary,
        })
    }
}

#[derive(Default)]
struct Snapshot {
    id: String,
    files: Vec<Entry>,
    by_key: HashMap<String, usize>,
    skipped: u32,
}

pub struct Helper {
    root: Root,
    snapshot: Option<Snapshot>,
}
impl Helper {
    pub fn new(root: Root) -> Self {
        Self {
            root,
            snapshot: None,
        }
    }

    fn scan(&self, id: u32, task: &Task) -> Result<Snapshot> {
        let mut snapshot = Snapshot {
            id: format!("s{id}"),
            ..Default::default()
        };
        let mut dirs = vec![(String::new(), 0)];
        let (mut entries, mut bytes, mut folders) = (0, 0, 1);
        while let Some((dir, depth)) = dirs.pop() {
            task.check()?;
            let mut names = Vec::new();
            let result = self.root.names(&dir, |name| {
                task.check()?;
                entries += 1;
                bytes += dir.len() + name.len() + 1;
                if entries > MAX_FILES || bytes > 16 * 1024 * 1024 {
                    return Err(Code::Limit);
                }
                if name.is_empty()
                    || name.len() > 255
                    || name.contains(['/', ':', '\\'])
                    || matches!(name, "." | "..")
                    || name.chars().any(char::is_control)
                {
                    return Err(Code::UnsafePath);
                }
                names.push(name.to_owned());
                Ok(())
            });
            if depth > 0 && matches!(result, Err(Code::PermissionDenied | Code::SessionChanged)) {
                snapshot.skipped += 1;
                continue;
            }
            result?;
            for name in names {
                task.check()?;
                let path = if dir.is_empty() {
                    name
                } else {
                    format!("{dir}/{name}")
                };
                if path.len() > 4096 {
                    return Err(Code::Limit);
                }
                let m = self.root.stat(&path)?;
                if m.is_dir() {
                    folders += 1;
                    if depth >= 16 || folders > 4096 {
                        return Err(Code::Limit);
                    }
                    dirs.push((path, depth + 1));
                } else if path.ends_with(".jsonl") {
                    let v = version(&m)?;
                    snapshot.files.push(Entry {
                        key: digest(path.as_bytes()),
                        path,
                        v,
                    });
                }
            }
        }
        snapshot
            .files
            .sort_unstable_by(|a, b| b.v.ns.cmp(&a.v.ns).then(a.path.cmp(&b.path)));
        for (i, f) in snapshot.files.iter().enumerate() {
            if snapshot.by_key.insert(f.key.clone(), i).is_some() {
                return Err(Code::SessionChanged);
            }
        }
        task.check()?;
        Ok(snapshot)
    }

    fn current(&self, id: &str) -> Result<&Snapshot> {
        self.snapshot
            .as_ref()
            .filter(|s| s.id == id)
            .ok_or(Code::StaleSnapshot)
    }

    fn item(&self, entry: &Entry, task: &Task, summary: bool) -> Result<Item> {
        match entry.item(&self.root, task, summary) {
            Err(
                code @ (Code::PermissionDenied
                | Code::UnsafePath
                | Code::InvalidRecording
                | Code::SessionChanged
                | Code::Limit),
            ) => Ok(Item::Unavailable {
                key: entry.key.clone(),
                code,
            }),
            other => other,
        }
    }

    pub fn run(
        &mut self,
        r: Request,
        task: &Task,
        mut send: impl FnMut(Event) -> Result<()>,
    ) -> Result<Event> {
        task.check()?;
        let event = match r.action {
            Action::Hello { protocol, .. } => {
                protocol.negotiate().map_err(|_| Code::UnsupportedVersion)?;
                Event::Hello {
                    protocol: VERSION,
                    helper_version: env!("CARGO_PKG_VERSION").into(),
                    capabilities: Capabilities {
                        inventory: true,
                        batch_summary: true,
                        read_detail: true,
                    },
                }
            }
            Action::ListSessions {
                snapshot_id,
                offset,
                limit,
                summaries,
            } => {
                let snap = if let Some(ref id) = snapshot_id {
                    self.current(id)?
                } else {
                    self.snapshot = None;
                    let fresh = self.scan(r.id, task)?;
                    self.snapshot = Some(fresh);
                    self.snapshot.as_ref().ok_or(Code::StaleSnapshot)?
                };
                let start = offset as usize;
                let slice = snap.files.get(start..).ok_or(Code::InvalidRequest)?;
                let items = slice
                    .iter()
                    .take(limit as usize)
                    .map(|e| self.item(e, task, summaries))
                    .collect::<Result<Vec<_>>>()?;
                Event::Page {
                    snapshot_id: snap.id.clone(),
                    total: snap.files.len() as u32,
                    skipped_directories: snap.skipped,
                    items,
                }
            }
            Action::BatchSummary { snapshot_id, keys } => {
                let snap = self.current(&snapshot_id)?;
                let items = keys
                    .into_iter()
                    .map(|key| match snap.by_key.get(&key) {
                        Some(i) => self.item(&snap.files[*i], task, true),
                        None => Ok(Item::Unavailable {
                            key,
                            code: Code::UnknownSession,
                        }),
                    })
                    .collect::<Result<Vec<_>>>()?;
                Event::Summaries { snapshot_id, items }
            }
            Action::ReadSession {
                snapshot_id,
                session_key,
                expected_revision,
            } => {
                let snap = self.current(&snapshot_id)?;
                let e = &snap.files[*snap.by_key.get(&session_key).ok_or(Code::UnknownSession)?];
                if expected_revision != e.v.tag {
                    return Err(Code::SessionChanged);
                }
                if e.v.size > MAX_DETAIL.into() {
                    return Err(Code::Limit);
                }
                let data = e.read(&self.root, task, MAX_DETAIL as usize)?;
                let raw = std::str::from_utf8(&data).map_err(|_| Code::InvalidRecording)?;
                let mut valid = false;
                for (i, row) in codex::rows(raw).enumerate() {
                    task.check()?;
                    if i >= 100_000 {
                        return Err(Code::Limit);
                    }
                    valid |= row
                        .map_err(|_| Code::InvalidRecording)?
                        .get("payload")
                        .is_some_and(|p| p.is_object());
                }
                if !valid {
                    return Err(Code::InvalidRecording);
                }
                for (i, block) in data.chunks(MAX_CHUNK).enumerate() {
                    task.check()?;
                    send(Event::Chunk {
                        offset: (i * MAX_CHUNK) as u32,
                        data: STANDARD.encode(block),
                    })?;
                }
                e.verify(&self.root.stat(&e.path)?)?;
                Event::Complete {
                    size: data.len() as u32,
                    revision: expected_revision,
                }
            }
            Action::Cancel {} => return Err(Code::InvalidRequest),
        };
        task.check()?;
        Ok(event)
    }
}
