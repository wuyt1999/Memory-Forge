use super::helper::Result;
use memory_forge_remote_protocol::Code;
use std::{
    fs::{File, Metadata},
    io,
    path::PathBuf,
};

pub fn failure(e: io::Error) -> Code {
    match e.kind() {
        io::ErrorKind::NotFound => Code::SessionChanged,
        io::ErrorKind::PermissionDenied => Code::PermissionDenied,
        _ => Code::UnsafePath,
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::*;
    use rustix::fs::{openat2, Dir, Mode, OFlags as O, ResolveFlags as R, CWD};
    use std::os::{fd::AsRawFd, unix::fs::MetadataExt};

    pub struct Root(File);

    fn err(e: rustix::io::Errno) -> Code {
        failure(e.into())
    }

    impl Root {
        pub fn new(path: PathBuf) -> Result<Self> {
            if !path.is_absolute()
                || path.parent().is_none()
                || path
                    .components()
                    .any(|p| matches!(p, std::path::Component::ParentDir))
            {
                return Err(Code::UnsafePath);
            }
            let root = openat2(
                CWD,
                path,
                O::DIRECTORY | O::RDONLY | O::CLOEXEC,
                Mode::empty(),
                R::NO_SYMLINKS,
            )
            .map_err(err)?;
            Ok(Self(root.into()))
        }

        fn pin(&self, path: &str, flags: O) -> Result<File> {
            openat2(
                &self.0,
                path,
                flags | O::CLOEXEC,
                Mode::empty(),
                R::BENEATH | R::NO_SYMLINKS | R::NO_XDEV,
            )
            .map(File::from)
            .map_err(err)
        }

        pub fn names(&self, path: &str, mut visit: impl FnMut(&str) -> Result<()>) -> Result<()> {
            let dir = self.pin(
                if path.is_empty() { "." } else { path },
                O::RDONLY | O::DIRECTORY,
            )?;
            for item in Dir::read_from(&dir).map_err(err)? {
                let item = item.map_err(err)?;
                let name = item.file_name().to_str().map_err(|_| Code::UnsafePath)?;
                if !matches!(name, "." | "..") {
                    visit(name)?;
                }
            }
            Ok(())
        }

        pub fn stat(&self, path: &str) -> Result<Metadata> {
            self.pin(path, O::PATH)?.metadata().map_err(failure)
        }

        pub fn open(&self, path: &str) -> Result<File> {
            // Pin without opening a device or FIFO. Reopen only this verified
            // descriptor, never a second lookup of the untrusted name.
            let pinned = self.pin(path, O::PATH)?;
            let m = pinned.metadata().map_err(failure)?;
            if !m.is_file() || m.nlink() != 1 {
                return Err(Code::UnsafePath);
            }
            File::open(format!("/proc/self/fd/{}", pinned.as_raw_fd())).map_err(failure)
        }
    }

    pub fn identity(m: &Metadata) -> String {
        format!(
            "{}:{}:{}:{}:{}",
            m.dev(),
            m.ino(),
            m.ctime(),
            m.ctime_nsec(),
            m.nlink()
        )
    }
}

// Only private synthetic directories are exercised on Windows. This adapter
// is never included in a deployed helper.
#[cfg(all(test, not(target_os = "linux")))]
mod platform {
    use super::*;
    pub struct Root(PathBuf);
    impl Root {
        pub fn new(path: PathBuf) -> Result<Self> {
            if !path.is_absolute() || !path.is_dir() || path.is_symlink() {
                return Err(Code::UnsafePath);
            }
            Ok(Self(path))
        }
        pub fn names(&self, path: &str, mut visit: impl FnMut(&str) -> Result<()>) -> Result<()> {
            for entry in std::fs::read_dir(self.0.join(path)).map_err(failure)? {
                visit(
                    entry
                        .map_err(failure)?
                        .file_name()
                        .to_str()
                        .ok_or(Code::UnsafePath)?,
                )?;
            }
            Ok(())
        }
        pub fn stat(&self, path: &str) -> Result<Metadata> {
            let m = self.0.join(path).symlink_metadata().map_err(failure)?;
            if m.is_symlink() {
                return Err(Code::UnsafePath);
            }
            Ok(m)
        }
        pub fn open(&self, path: &str) -> Result<File> {
            if !self.stat(path)?.is_file() {
                return Err(Code::UnsafePath);
            }
            File::open(self.0.join(path)).map_err(failure)
        }
    }
    pub fn identity(m: &Metadata) -> String {
        format!("{:?}", m.created())
    }
}
pub use platform::*;
