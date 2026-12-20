//! Trusted local packages and an offline-testable deployment transaction.
//! No SSH commands, network access, or user-supplied installation paths.
#![forbid(unsafe_code)]

mod deploy;
mod elf;
#[cfg(test)]
mod tests;
pub use deploy::*;
use memory_forge_remote_protocol::VERSION;
use semver::Version;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{Read, Write};

pub const TARGET: &str = "x86_64-unknown-linux-musl";
const MAGIC: &[u8; 8] = b"MFPACK\0\x01";
const MAX_MANIFEST: usize = 4096;
pub const MAX_IMAGE: usize = 16 * 1024 * 1024;
pub type Result<T> = std::result::Result<T, Error>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum Error {
    #[error("invalid helper package")]
    Invalid,
    #[error("helper integrity mismatch")]
    Integrity,
    #[error("unsupported helper platform")]
    Platform,
    #[error("unsupported helper protocol")]
    Protocol,
    #[error("approval required")]
    Approval,
    #[error("binding or installation changed")]
    Changed,
    #[error("version conflict")]
    Version,
    #[error("unsafe destination")]
    Unsafe,
    #[error("helper handshake failed")]
    Handshake,
    #[error("storage failure")]
    Storage,
}
impl From<std::io::Error> for Error {
    fn from(_: std::io::Error) -> Self {
        Self::Storage
    }
}

pub fn digest(data: &[u8]) -> [u8; 32] {
    Sha256::digest(data).into()
}
pub fn fingerprint(data: &[u8]) -> String {
    format!("{:x}", Sha256::digest(data))
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct Manifest {
    pub version: Version,
    pub target: String,
    pub protocol: u16,
    pub size: usize,
    pub sha256: String,
}

pub struct Package {
    manifest: Manifest,
    image: Vec<u8>,
}

impl Package {
    /// Build input must come directly from the trusted, locked Cargo build.
    pub fn build(version: &str, mut source: impl Read) -> Result<Self> {
        let version = Version::parse(version).map_err(|_| Error::Version)?;
        if version.to_string().len() > 96 || !version.build.is_empty() {
            return Err(Error::Version);
        }
        let mut image = Vec::new();
        source
            .by_ref()
            .take(MAX_IMAGE as u64 + 1)
            .read_to_end(&mut image)?;
        if image.len() > MAX_IMAGE {
            return Err(Error::Invalid);
        }
        elf::check(&image)?;
        let manifest = Manifest {
            version,
            target: TARGET.into(),
            protocol: VERSION,
            size: image.len(),
            sha256: fingerprint(&image),
        };
        Ok(Self { manifest, image })
    }

    pub fn manifest(&self) -> &Manifest {
        &self.manifest
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        let json = serde_json::to_vec(&self.manifest).map_err(|_| Error::Invalid)?;
        if json.len() > MAX_MANIFEST {
            return Err(Error::Invalid);
        }
        let mut buffer = Vec::with_capacity(12 + json.len() + self.image.len());
        buffer.write_all(MAGIC)?;
        buffer.write_all(&(json.len() as u32).to_be_bytes())?;
        buffer.write_all(&json)?;
        buffer.write_all(&self.image)?;
        Ok(buffer)
    }

    /// The expected digest must come from a trusted source outside the package.
    pub fn verify(bytes: &[u8], expected: [u8; 32]) -> Result<Self> {
        if bytes.len() > MAX_IMAGE + MAX_MANIFEST + 12
            || bytes.len() < 12
            || !bytes.starts_with(MAGIC)
        {
            return Err(Error::Invalid);
        }
        if digest(bytes) != expected {
            return Err(Error::Integrity);
        }
        let len = u32::from_be_bytes(bytes[8..12].try_into().unwrap()) as usize;
        if len == 0 || len > MAX_MANIFEST || bytes.len() <= 12 + len {
            return Err(Error::Invalid);
        }
        let manifest: Manifest =
            serde_json::from_slice(&bytes[12..12 + len]).map_err(|_| Error::Invalid)?;
        if manifest.target != TARGET {
            return Err(Error::Platform);
        }
        if manifest.protocol != VERSION {
            return Err(Error::Protocol);
        }
        let package = Self::build(&manifest.version.to_string(), &bytes[12 + len..])?;
        if manifest != package.manifest {
            return Err(Error::Integrity);
        }
        Ok(package)
    }
}
