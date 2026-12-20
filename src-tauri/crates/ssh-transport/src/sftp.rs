use crate::{Error, Result, WireError};
use memory_forge_ssh_profile::{valid_absolute, valid_component};
use russh_sftp::{
    client::RawSftpSession as Wire,
    protocol::{FileAttributes, OpenFlags, SftpHandle, StatusCode},
};

pub const MAX_CHUNK: u32 = 32 * 1024;
const MAX_ENTRIES: usize = 4096;
pub(crate) const MAX_SNAPSHOT: u64 = 32 * 1024 * 1024;

#[derive(Debug, PartialEq, Eq)]
pub struct Entry {
    pub name: String,
    pub directory: bool,
    pub size: Option<u64>,
    pub modified: Option<u32>,
}

fn recording(path: &str) -> bool {
    path.ends_with(".jsonl") || path.ends_with(".jsonl.zst")
}

pub(super) fn resolve(root: &str, relative: &str, directory: bool) -> Result<String> {
    if directory && relative.is_empty() {
        return Ok(root.to_owned());
    }
    if relative.len() > 4096 || (!directory && !recording(relative)) {
        return Err(Error::UnsafePath);
    }
    let path = format!("{root}/{relative}");
    if !valid_absolute(&path) {
        return Err(Error::UnsafePath);
    }
    Ok(path)
}

async fn canonical(wire: &Wire, path: &str) -> Result<String> {
    let mut files = wire.realpath(path).await?.files;
    if files.len() != 1 {
        return Err(Error::Protocol);
    }
    Ok(files.remove(0).filename)
}

pub(super) async fn sessions_root(wire: &Wire, home: Option<&str>) -> Result<String> {
    let home = match home {
        Some(path) => path.to_owned(),
        None => format!(
            "{}/.codex",
            canonical(wire, ".").await?.trim_end_matches('/')
        ),
    };
    let path = format!("{home}/sessions");
    if !valid_absolute(&path) {
        return Err(Error::UnsafePath);
    }
    check(wire, &path, true).await?;
    Ok(path)
}

// Linux paths must not pass through Windows path normalization. Refuse links
// and missing file types. SFTP v3 cannot make check + open atomic.
async fn check(wire: &Wire, path: &str, directory: bool) -> Result<FileAttributes> {
    for (end, _) in path.match_indices('/').skip(1) {
        if !wire.lstat(&path[..end]).await?.attrs.is_dir() {
            return Err(Error::UnsafePath);
        }
    }
    let attrs = wire.lstat(path).await?.attrs;
    let right_type = if directory {
        attrs.is_dir()
    } else {
        attrs.is_regular()
    };
    if !right_type || canonical(wire, path).await? != path {
        return Err(Error::UnsafePath);
    }
    Ok(attrs)
}

async fn finish<T>(wire: &Wire, handle: SftpHandle, result: Result<T>) -> Result<T> {
    // A failed CLOSE invalidates the connection even if the preceding read succeeded.
    wire.close(handle).await.map_err(|_| Error::Closed)?;
    result
}

pub(super) async fn list(wire: &Wire, path: &str) -> Result<Vec<Entry>> {
    check(wire, path, true).await?;
    let handle = wire.opendir(path).await?.handle;
    let result = entries(wire, &handle).await;
    finish(wire, handle, result).await
}

async fn entries(wire: &Wire, handle: &SftpHandle) -> Result<Vec<Entry>> {
    let mut entries = Vec::new();
    let mut seen = 0;
    loop {
        let batch = match wire.readdir(handle).await {
            Ok(batch) if batch.files.is_empty() => return Err(Error::Protocol),
            Ok(batch) => batch.files,
            Err(WireError::Status(s)) if s.status_code == StatusCode::Eof => return Ok(entries),
            Err(err) => return Err(err.into()),
        };
        seen += batch.len();
        if seen > MAX_ENTRIES {
            return Err(Error::Limit);
        }
        for file in batch {
            let name = file.filename;
            let attrs = file.attrs;
            if valid_component(&name)
                && (attrs.is_dir() || (attrs.is_regular() && recording(&name)))
            {
                entries.push(Entry {
                    name,
                    directory: attrs.is_dir(),
                    size: attrs.size,
                    modified: attrs.mtime,
                });
            }
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Revision {
    pub size: u64,
    pub modified: u32,
}

impl Revision {
    fn from_attrs(attrs: &FileAttributes) -> Result<Self> {
        if !attrs.is_regular() {
            return Err(Error::UnsafePath);
        }
        Ok(Self {
            size: attrs.size.ok_or(Error::Protocol)?,
            modified: attrs.mtime.ok_or(Error::Protocol)?,
        })
    }

    fn verify(self, attrs: &FileAttributes) -> Result<()> {
        if Self::from_attrs(attrs)? != self {
            return Err(Error::Changed);
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
pub(crate) enum ReadPlan {
    Chunk {
        offset: u64,
        len: u32,
    },
    Prefix {
        revision: Revision,
        limit: u64,
        initial: u32,
        complete: fn(&[u8]) -> bool,
    },
    // Revalidate path, read access and version without downloading content.
    Verify(Revision),
    Whole(Revision),
    Window(Revision, u64, u64),
}

pub(super) async fn read(wire: &Wire, path: &str, plan: ReadPlan) -> Result<Vec<u8>> {
    let attrs = check(wire, path, false).await?;
    let (expected, offset, len, complete) = match plan {
        ReadPlan::Chunk { offset, len } => {
            (Revision::from_attrs(&attrs)?, offset, u64::from(len), None)
        }
        ReadPlan::Prefix {
            revision,
            limit,
            initial,
            complete,
        } => (revision, 0, limit, Some((initial, complete))),
        ReadPlan::Verify(revision) => (revision, 0, 0, None),
        ReadPlan::Window(revision, offset, len) => (revision, offset, len, None),
        ReadPlan::Whole(revision) => (revision, 0, revision.size, None),
    };
    expected.verify(&attrs)?;
    if len > MAX_SNAPSHOT {
        return Err(Error::Limit);
    }
    let handle = wire
        .open(path, OpenFlags::READ, FileAttributes::empty())
        .await?
        .handle;
    let result = read_handle(wire, &handle, expected, offset, len, complete).await;
    let bytes = finish(wire, handle, result).await?;
    if !matches!(plan, ReadPlan::Chunk { .. }) {
        // Also check the pathname in case the file was replaced while the old handle was open.
        expected.verify(&wire.lstat(path).await?.attrs)?;
    }
    Ok(bytes)
}

type PrefixCheck = (u32, fn(&[u8]) -> bool);

async fn read_handle(
    wire: &Wire,
    handle: &SftpHandle,
    expected: Revision,
    offset: u64,
    len: u64,
    complete: Option<PrefixCheck>,
) -> Result<Vec<u8>> {
    expected.verify(&wire.fstat(handle).await?.attrs)?;
    let count = expected.size.saturating_sub(offset).min(len) as usize;
    let mut bytes = Vec::with_capacity(count.min(MAX_CHUNK as usize));
    // Four independent SFTP request IDs in flight, joined in offset order.
    // Keep prefixes lazy. Short replies are completed before appending.
    if complete.is_none() && len == 512 * 1024 {
        while count - bytes.len() >= 4 * MAX_CHUNK as usize {
            let pos = offset + bytes.len() as u64;
            let step = u64::from(MAX_CHUNK);
            let (a, b, c, d) = tokio::join!(
                packet(wire, handle, pos),
                packet(wire, handle, pos + step),
                packet(wire, handle, pos + step * 2),
                packet(wire, handle, pos + step * 3)
            );
            for chunk in [a, b, c, d] {
                bytes.extend(chunk?);
            }
        }
    }
    while bytes.len() < count {
        let chunk = match complete {
            Some((initial, _)) if bytes.is_empty() => initial.clamp(1, MAX_CHUNK),
            _ => MAX_CHUNK,
        };
        let end = (bytes.len() + chunk as usize).min(count);
        while bytes.len() < end {
            let remaining = end - bytes.len();
            let packet = match wire
                .read(handle, offset + bytes.len() as u64, remaining as u32)
                .await
            {
                Err(WireError::Status(s)) if s.status_code == StatusCode::Eof => {
                    return Err(Error::Changed)
                }
                result => result?,
            };
            if packet.data.is_empty() || packet.data.len() > remaining {
                return Err(Error::Protocol);
            }
            bytes.extend_from_slice(&packet.data);
        }
        if bytes.len() < count && complete.is_some_and(|(_, ready)| ready(&bytes)) {
            break;
        }
    }
    expected.verify(&wire.fstat(handle).await?.attrs)?;
    Ok(bytes)
}

/// The only optional sibling of sessions/ we permit. No user-selected paths.
pub(super) async fn title_index(wire: &Wire, root: &str) -> Result<Vec<u8>> {
    let parent = root.strip_suffix("/sessions").ok_or(Error::UnsafePath)?;
    let path = format!("{parent}/session_index.jsonl");
    let rev = Revision::from_attrs(&check(wire, &path, false).await?)?;
    if rev.size > 4 * 1024 * 1024 {
        return Ok(Vec::new());
    }
    read(wire, &path, ReadPlan::Whole(rev)).await
}

async fn packet(wire: &Wire, handle: &SftpHandle, offset: u64) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(MAX_CHUNK as usize);
    while out.len() < MAX_CHUNK as usize {
        let len = MAX_CHUNK - out.len() as u32;
        let data = match wire.read(handle, offset + out.len() as u64, len).await {
            Err(WireError::Status(s)) if s.status_code == StatusCode::Eof => {
                return Err(Error::Changed)
            }
            res => res?.data,
        };
        if data.is_empty() || data.len() > len as usize {
            return Err(Error::Protocol);
        }
        out.extend(data);
    }
    Ok(out)
}
