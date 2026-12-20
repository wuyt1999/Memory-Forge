use super::{digest, Error, Package, Result, TARGET};
use memory_forge_remote_protocol::VERSION;
use semver::Version;
use serde::{Deserialize, Serialize};

/// Fingerprint of the verified source, account, host key, root and binding epoch.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Binding(pub [u8; 32]);

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Release {
    version: Version,
    hash: [u8; 32],
}

impl Release {
    pub fn version(&self) -> &Version {
        &self.version
    }
    pub fn hash(&self) -> [u8; 32] {
        self.hash
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub binding: Binding,
    pub generation: u64,
    pub current: Option<Release>,
    pub previous: Option<Release>,
}

impl Selection {
    pub fn empty(binding: Binding) -> Self {
        Self {
            binding,
            generation: 0,
            current: None,
            previous: None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Operation {
    Install,
    Upgrade,
    Reuse,
    Rollback,
}

pub struct Handshake {
    pub version: String,
    pub protocol: u16,
    pub inventory: bool,
}

/// Adapter contract for a single exclusive transaction. All reads must be
/// bounded. Reject links, foreign owners and unsafe modes before any access.
/// stage must use a private temporary file with cleanup on drop. publish must
/// atomically install without overwriting an existing release. commit must
/// compare the old state and atomically replace the selection, or do neither.
pub trait Destination {
    type Staging;
    fn target(&self) -> Result<String>;
    fn selection(&self) -> Result<Selection>;
    fn installed(&self, release: &Release) -> Result<Option<Vec<u8>>>;
    fn stage(&mut self, bytes: &[u8]) -> Result<Self::Staging>;
    fn read_staged(&self, file: &Self::Staging) -> Result<Vec<u8>>;
    fn publish(&mut self, file: Self::Staging, release: &Release) -> Result<()>;
    fn handshake(&mut self, release: &Release) -> Result<Handshake>;
    fn commit(&mut self, expected: &Selection, next: &Selection) -> Result<()>;
}

/// Immutable preview. Creating it never contacts a server.
pub struct Plan<'a> {
    before: Selection,
    release: Release,
    package: &'a Package,
    operation: Operation,
}

impl Package {
    pub fn plan(&self, before: Selection, rollback: bool) -> Result<Plan<'_>> {
        let release = Release {
            version: self.manifest.version.clone(),
            hash: digest(&self.image),
        };
        if before.current.is_none() && (before.previous.is_some() || before.generation != 0) {
            return Err(Error::Changed);
        }
        let operation = match &before.current {
            Some(current)
                if rollback
                    && before.previous.as_ref() == Some(&release)
                    && release.version < current.version =>
            {
                Operation::Rollback
            }
            _ if rollback => return Err(Error::Version),
            None => Operation::Install,
            Some(current) if *current == release => Operation::Reuse,
            Some(current) if release.version > current.version => Operation::Upgrade,
            _ => return Err(Error::Version),
        };
        Ok(Plan {
            before,
            release,
            package: self,
            operation,
        })
    }
}

/// Permissions are supplied by the trusted backend after user review.
/// Execution and deployment are never inferred from read access.
#[derive(Default, Clone, Copy)]
pub struct Permission {
    pub deploy: bool,
    pub execute: bool,
}

impl<'a> Plan<'a> {
    pub fn operation(&self) -> Operation {
        self.operation
    }
    pub fn candidate(&self) -> &Release {
        &self.release
    }
    pub fn before(&self) -> &Selection {
        &self.before
    }
    pub fn approve(self, permission: Permission) -> Result<Approved<'a>> {
        if !permission.execute || (self.operation != Operation::Reuse && !permission.deploy) {
            return Err(Error::Approval);
        }
        Ok(Approved(self))
    }
}

pub struct Approved<'a>(Plan<'a>);

impl Approved<'_> {
    /// Consumes this grant. Failed probes leave the previous selection intact.
    /// A verified but inactive release may be reused by a later approved retry.
    pub fn apply(self, dest: &mut impl Destination) -> Result<Selection> {
        let Plan {
            before,
            release,
            package,
            operation,
        } = self.0;
        let check = |data: &[u8]| {
            if data.len() != package.image.len() || digest(data) != release.hash {
                return Err(Error::Integrity);
            }
            Ok(())
        };
        if dest.target()? != TARGET {
            return Err(Error::Platform);
        }
        if dest.selection()? != before {
            return Err(Error::Changed);
        }
        if operation == Operation::Upgrade {
            let current = before.current.as_ref().ok_or(Error::Changed)?;
            let old = dest.installed(current)?.ok_or(Error::Integrity)?;
            if digest(&old) != current.hash {
                return Err(Error::Integrity);
            }
        }
        let generation = before.generation.checked_add(1).ok_or(Error::Changed)?;
        match dest.installed(&release)? {
            Some(data) => check(&data)?,
            None if matches!(operation, Operation::Reuse | Operation::Rollback) => {
                return Err(Error::Integrity)
            }
            None => {
                let staged = dest.stage(&package.image)?;
                check(&dest.read_staged(&staged)?)?;
                if dest.selection()? != before {
                    return Err(Error::Changed);
                }
                dest.publish(staged, &release)?;
                check(&dest.installed(&release)?.ok_or(Error::Integrity)?)?;
            }
        }
        if dest.selection()? != before {
            return Err(Error::Changed);
        }
        let hello = dest.handshake(&release)?;
        if hello.version != release.version.to_string()
            || hello.protocol != VERSION
            || !hello.inventory
        {
            return Err(Error::Handshake);
        }
        if dest.selection()? != before {
            return Err(Error::Changed);
        }
        check(&dest.installed(&release)?.ok_or(Error::Integrity)?)?;
        if operation == Operation::Reuse {
            return Ok(before);
        }
        let next = Selection {
            binding: before.binding.clone(),
            generation,
            current: Some(release),
            previous: before.current.clone(),
        };
        dest.commit(&before, &next)?;
        Ok(next)
    }
}
