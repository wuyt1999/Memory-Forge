use crate::{Error, Identity, Result};
use std::{
    fs::{self, File, OpenOptions, TryLockError},
    io::ErrorKind,
    path::{Component, Path, PathBuf},
};

const DATABASE: &str = "metadata.sqlite";
const SIDECARS: [&str; 3] = [
    "metadata.sqlite-journal",
    "metadata.sqlite-wal",
    "metadata.sqlite-shm",
];

fn metadata(path: &Path) -> Result<Option<fs::Metadata>> {
    let meta = match fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(Error::Storage),
    };
    if meta.is_symlink() {
        return Err(Error::UnsafePath);
    }
    #[cfg(windows)]
    if std::os::windows::fs::MetadataExt::file_attributes(&meta) & 0x400 != 0 {
        return Err(Error::UnsafePath); // Includes NTFS junctions.
    }
    Ok(Some(meta))
}

fn regular_file(path: &Path) -> Result<Option<u64>> {
    let Some(meta) = metadata(path)? else {
        return Ok(None);
    };
    if !meta.is_file() {
        return Err(Error::UnsafePath);
    }
    #[cfg(unix)]
    let links = std::os::unix::fs::MetadataExt::nlink(&meta);
    #[cfg(windows)]
    let links = File::open(path)
        .and_then(|file| winapi_util::file::information(&file))
        .map_err(|_| Error::Storage)?
        .number_of_links();
    #[cfg(any(unix, windows))]
    if links != 1 {
        return Err(Error::UnsafePath);
    }
    Ok(Some(meta.len()))
}

fn check_root(root: &Path) -> Result<()> {
    if !root.is_absolute() || root.parent().is_none() {
        return Err(Error::UnsafePath);
    }
    #[cfg(windows)]
    if !matches!(root.components().next(), Some(Component::Prefix(prefix))
        if matches!(prefix.kind(), std::path::Prefix::Disk(_) | std::path::Prefix::VerbatimDisk(_)))
    {
        return Err(Error::UnsafePath);
    }
    let mut current = PathBuf::new();
    for component in root.components() {
        match component {
            Component::ParentDir | Component::CurDir => return Err(Error::UnsafePath),
            Component::Normal(_) => {
                current.push(component);
                if !metadata(&current)?.is_some_and(|meta| meta.is_dir()) {
                    return Err(Error::UnsafePath);
                }
            }
            _ => current.push(component),
        }
    }
    Ok(())
}

fn directory(path: &Path) -> Result<()> {
    #[cfg(unix)]
    use std::os::unix::fs::DirBuilderExt;
    #[cfg(unix)]
    let created = fs::DirBuilder::new().mode(0o700).create(path);
    #[cfg(not(unix))]
    let created = fs::create_dir(path);
    if let Err(e) = created {
        if e.kind() != ErrorKind::AlreadyExists {
            return Err(Error::Storage);
        }
    }
    if !metadata(path)?.is_some_and(|meta| meta.is_dir()) {
        return Err(Error::UnsafePath);
    }
    Ok(())
}

fn options() -> OpenOptions {
    let mut options = OpenOptions::new();
    options.read(true).write(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options
}

/// The existing app data root is selected by the host, never by a webview.
/// One cooperating writer per source. A separate lease avoids interfering
/// with SQLite's own byte-range locks and survives a process crash unlocked.
pub(crate) fn acquire(root: &Path, identity: &Identity) -> Result<(File, PathBuf, bool)> {
    check_root(root)?;
    let mut dir = root.to_owned();
    for segment in ["remote", &identity.source_id, "cache"] {
        dir.push(segment);
        directory(&dir)?;
    }
    let lock = dir.join("metadata.lock");
    if regular_file(&lock)?.is_some_and(|len| len != 0) {
        return Err(Error::UnsafePath);
    }
    let lease = options()
        .create(true)
        .open(lock)
        .map_err(|_| Error::Storage)?;
    lease.try_lock().map_err(|e| match e {
        TryLockError::WouldBlock => Error::Busy,
        TryLockError::Error(_) => Error::Storage,
    })?;

    let path = dir.join(DATABASE);
    let fresh = match regular_file(&path)? {
        None => true,
        Some(0) => return Err(Error::Corrupt),
        Some(_) => false,
    };
    for name in SIDECARS {
        if regular_file(&dir.join(name))?.is_some() && fresh {
            return Err(Error::UnsafePath);
        }
    }
    if fresh {
        options()
            .create_new(true)
            .open(&path)
            .map_err(|_| Error::Storage)?;
    }
    Ok((lease, path, fresh))
}
