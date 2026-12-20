use super::*;
use std::{
    fs,
    io::{Read, Write},
    path::PathBuf,
};
use tempfile::{NamedTempFile, TempDir};

fn image() -> Vec<u8> {
    let mut b = vec![0; 192];
    b[..7].copy_from_slice(b"\x7fELF\x02\x01\x01");
    for (i, v) in [
        (16, 3),
        (18, 62),
        (20, 1),
        (24, 128),
        (32, 64),
        (52, 64),
        (54, 56),
        (56, 1),
        (64, 1),
        (68, 5),
        (96, 192),
        (104, 192),
    ] {
        b[i] = v;
    }
    b
}
fn pack(version: &str) -> Package {
    let mut data = image();
    data[180] = digest(version.as_bytes())[0];
    let bytes = Package::build(version, &data[..])
        .unwrap()
        .encode()
        .unwrap();
    Package::verify(&bytes, digest(&bytes)).unwrap()
}
#[test]
fn deterministic_and_bounded() {
    let a = pack("0.1.0").encode().unwrap();
    assert_eq!(a, pack("0.1.0").encode().unwrap());
    assert_eq!(Package::verify(&a, [0; 32]).err(), Some(Error::Integrity));
    for i in 0..a.len() {
        assert!(Package::verify(&a[..i], digest(&a[..i])).is_err());
    }
    let mut bad = a;
    bad[8..12].copy_from_slice(&u32::MAX.to_be_bytes());
    assert_eq!(
        Package::verify(&bad, digest(&bad)).err(),
        Some(Error::Invalid)
    );
    assert_eq!(
        Package::build("1.0.0", std::io::repeat(0)).err(),
        Some(Error::Invalid)
    );
}
#[test]
fn payload_corruption_detected_even_with_recomputed_package_pin() {
    let mut bytes = pack("0.1.0").encode().unwrap();
    *bytes.last_mut().unwrap() ^= 1;
    assert_eq!(
        Package::verify(&bytes, digest(&bytes)).err(),
        Some(Error::Integrity)
    );
    bytes.push(42);
    assert_eq!(
        Package::verify(&bytes, digest(&bytes)).err(),
        Some(Error::Integrity)
    );
}
#[test]
fn rejects_wrong_architecture_dynamic_or_malformed_elf() {
    for (pos, value) in [
        (18, 183),
        (4, 1),
        (5, 2),
        (56, 0),
        (64, 3),
        (68, 4),
        (24, 255),
        (96, 255),
    ] {
        let mut b = image();
        b[pos] = value;
        assert!(Package::build("0.1.0", &b[..]).is_err());
    }
    let mut b = image();
    b[56] = 2;
    b[120] = 2;
    b[128] = 176;
    b[152] = 16;
    b[176] = 1;
    assert_eq!(Package::build("0.1.0", &b[..]).err(), Some(Error::Platform));
}
#[test]
fn rejects_unsupported_manifests_and_version_paths() {
    let mut p = pack("0.1.0");
    p.manifest.target = "other".into();
    let bad = p.encode().unwrap();
    assert_eq!(
        Package::verify(&bad, digest(&bad)).err(),
        Some(Error::Platform)
    );
    p.manifest.target = TARGET.into();
    p.manifest.protocol = 999;
    let bad = p.encode().unwrap();
    assert_eq!(
        Package::verify(&bad, digest(&bad)).err(),
        Some(Error::Protocol)
    );
    for v in ["../1.0.0", "1.0.0+build", "1/2", ""] {
        assert_eq!(Package::build(v, &image()[..]).err(), Some(Error::Version));
    }
}

// All IO stays under a unique empty directory. Never execute the test bytes.
struct Lab {
    dir: TempDir,
    binding: Binding,
    fault: &'static str,
    uploads: usize,
    probes: usize,
}
impl Lab {
    fn new() -> Self {
        Self {
            dir: tempfile::tempdir().unwrap(),
            binding: Binding([1; 32]),
            fault: "",
            uploads: 0,
            probes: 0,
        }
    }
    fn path(&self, r: &Release) -> PathBuf {
        self.dir
            .path()
            .join(r.version().to_string())
            .join("mf-helper")
    }
    fn state(&self) -> PathBuf {
        self.dir.path().join("selected.json")
    }
    fn apply(&mut self, p: &Package, rollback: bool) -> Result<Selection> {
        p.plan(self.selection()?, rollback)?
            .approve(ALLOW)?
            .apply(self)
    }
}
const ALLOW: Permission = Permission {
    deploy: true,
    execute: true,
};
impl Destination for Lab {
    type Staging = NamedTempFile;
    fn target(&self) -> Result<String> {
        Ok(if self.fault == "arch" {
            "aarch64"
        } else {
            TARGET
        }
        .into())
    }
    fn selection(&self) -> Result<Selection> {
        if !self.state().try_exists()? {
            return Ok(Selection::empty(self.binding.clone()));
        }
        let state: Selection =
            serde_json::from_slice(&fs::read(self.state())?).map_err(|_| Error::Changed)?;
        if state.binding != self.binding {
            return Err(Error::Changed);
        }
        Ok(state)
    }
    fn installed(&self, r: &Release) -> Result<Option<Vec<u8>>> {
        if self.fault == "owner" {
            return Err(Error::Unsafe);
        }
        let path = self.path(r);
        if !path.try_exists()? {
            return Ok(None);
        }
        let mut data = Vec::new();
        fs::File::open(path)?
            .take(MAX_IMAGE as u64 + 1)
            .read_to_end(&mut data)?;
        Ok(Some(data))
    }
    fn stage(&mut self, data: &[u8]) -> Result<NamedTempFile> {
        if self.fault == "denied" {
            return Err(Error::Unsafe);
        }
        self.uploads += 1;
        let mut tmp = NamedTempFile::new_in(self.dir.path())?;
        if self.fault == "interrupted" {
            tmp.write_all(&data[..1])?;
            return Err(Error::Storage);
        }
        tmp.write_all(data)?;
        tmp.as_file().sync_all()?;
        Ok(tmp)
    }
    fn read_staged(&self, tmp: &NamedTempFile) -> Result<Vec<u8>> {
        if self.fault == "corrupt" {
            return Ok(vec![0]);
        }
        Ok(fs::read(tmp.path())?)
    }
    fn publish(&mut self, tmp: NamedTempFile, r: &Release) -> Result<()> {
        let path = self.path(r);
        fs::create_dir_all(path.parent().unwrap())?;
        if self.fault == "collision" {
            fs::write(&path, b"existing")?;
        }
        tmp.persist_noclobber(&path).map_err(|_| Error::Storage)?;
        if self.fault == "replace" {
            fs::write(path, b"changed")?;
        }
        Ok(())
    }
    fn handshake(&mut self, r: &Release) -> Result<Handshake> {
        self.probes += 1;
        if self.fault == "crash" {
            return Err(Error::Handshake);
        }
        if self.fault == "raced" {
            fs::write(self.path(r), b"changed")?;
        }
        Ok(Handshake {
            version: if self.fault == "version" {
                "0.0.0".into()
            } else {
                r.version().to_string()
            },
            protocol: if self.fault == "protocol" { 0 } else { VERSION },
            inventory: self.fault != "inventory",
        })
    }
    fn commit(&mut self, expected: &Selection, next: &Selection) -> Result<()> {
        if &self.selection()? != expected {
            return Err(Error::Changed);
        }
        let mut tmp = NamedTempFile::new_in(self.dir.path())?;
        tmp.write_all(&serde_json::to_vec(next).unwrap())?;
        tmp.as_file().sync_all()?;
        if self.fault == "commit" {
            return Err(Error::Storage);
        }
        tmp.persist(self.state()).map_err(|_| Error::Storage)?;
        Ok(())
    }
}

#[test]
fn approval_requires_both_permissions_and_is_bound_to_identity() {
    let mut lab = Lab::new();
    let p = pack("1.0.0");
    let state = lab.selection().unwrap();
    for permission in [
        Permission::default(),
        Permission {
            deploy: true,
            execute: false,
        },
        Permission {
            deploy: false,
            execute: true,
        },
    ] {
        assert_eq!(
            p.plan(state.clone(), false)
                .unwrap()
                .approve(permission)
                .err(),
            Some(Error::Approval)
        );
    }
    let grant = p.plan(state, false).unwrap().approve(ALLOW).unwrap();
    lab.binding = Binding([2; 32]);
    assert_eq!(grant.apply(&mut lab), Err(Error::Changed));
    assert_eq!((lab.uploads, lab.probes), (0, 0));
}
#[test]
fn install_reuse_upgrade_and_explicit_rollback() {
    let mut lab = Lab::new();
    let old = pack("1.9.0");
    let new = pack("1.10.0");
    let first = lab.apply(&old, false).unwrap();
    let reuse = old.plan(first.clone(), false).unwrap();
    assert_eq!(reuse.operation(), Operation::Reuse);
    assert_eq!(
        reuse
            .approve(Permission {
                execute: true,
                deploy: false
            })
            .unwrap()
            .apply(&mut lab)
            .unwrap(),
        first
    );
    let second = lab.apply(&new, false).unwrap();
    assert_eq!(second.previous, first.current);
    assert_eq!(lab.apply(&old, false), Err(Error::Version));
    assert_eq!(lab.apply(&pack("1.8.0"), true), Err(Error::Version));
    let restored = lab.apply(&old, true).unwrap();
    assert_eq!(restored.current, first.current);
    assert_eq!(restored.previous, second.current);
    assert_eq!((restored.generation, lab.uploads), (3, 2));
}
#[test]
fn stale_approval_and_same_version_rebuild_are_rejected() {
    let mut lab = Lab::new();
    let p = pack("1.0.0");
    let grant = p
        .plan(lab.selection().unwrap(), false)
        .unwrap()
        .approve(ALLOW)
        .unwrap();
    lab.apply(&p, false).unwrap();
    assert_eq!(grant.apply(&mut lab), Err(Error::Changed));
    let mut other = image();
    other[179] = 9;
    let rebuilt = Package::build("1.0.0", &other[..]).unwrap();
    assert_eq!(lab.apply(&rebuilt, false), Err(Error::Version));
}
#[test]
fn faulty_upgrade_never_changes_active_release() {
    for fault in [
        "arch",
        "owner",
        "denied",
        "interrupted",
        "corrupt",
        "collision",
        "replace",
        "crash",
        "raced",
        "version",
        "protocol",
        "inventory",
        "commit",
    ] {
        let mut lab = Lab::new();
        let old = pack("1.0.0");
        let active = lab.apply(&old, false).unwrap();
        lab.fault = fault;
        let next = pack("2.0.0");
        assert!(lab.apply(&next, false).is_err(), "{fault}");
        assert_eq!(lab.selection().unwrap(), active);
        assert_eq!(
            fs::read(lab.path(active.current.as_ref().unwrap())).unwrap(),
            old.image
        );
        if fault == "collision" {
            assert_eq!(
                fs::read(lab.path(next.plan(active, false).unwrap().candidate())).unwrap(),
                b"existing"
            );
        }
        if matches!(
            fault,
            "arch" | "owner" | "denied" | "interrupted" | "corrupt" | "collision" | "replace"
        ) {
            assert_eq!(lab.probes, 1);
        }
        if matches!(fault, "interrupted" | "corrupt") {
            assert_eq!(fs::read_dir(lab.dir.path()).unwrap().count(), 2);
        }
    }
}
#[test]
fn failed_first_handshake_leaves_no_selection_and_retry_uses_verified_bytes() {
    let mut lab = Lab::new();
    let p = pack("1.0.0");
    lab.fault = "crash";
    assert_eq!(lab.apply(&p, false), Err(Error::Handshake));
    assert!(!lab.state().exists());
    lab.fault = "";
    assert_eq!(lab.apply(&p, false).unwrap().generation, 1);
    assert_eq!(lab.uploads, 1);
}
#[test]
fn tampered_rollback_is_not_executed() {
    let mut lab = Lab::new();
    let old = pack("1.0.0");
    let new = pack("2.0.0");
    let first = lab.apply(&old, false).unwrap();
    let second = lab.apply(&new, false).unwrap();
    fs::write(lab.path(first.current.as_ref().unwrap()), b"wrong").unwrap();
    assert_eq!(lab.apply(&old, true), Err(Error::Integrity));
    assert_eq!(lab.selection().unwrap(), second);
    assert_eq!(lab.probes, 2);
}

#[test]
fn missing_prior_release_is_never_silently_reinstalled() {
    let mut lab = Lab::new();
    let old = pack("0.1.0");
    let new = pack("0.2.0");
    let first = lab.apply(&old, false).unwrap();
    let active = lab.apply(&new, false).unwrap();
    fs::remove_file(lab.path(first.current.as_ref().unwrap())).unwrap();
    assert_eq!(lab.apply(&old, true), Err(Error::Integrity));
    assert_eq!(lab.selection().unwrap(), active);
    assert_eq!(lab.uploads, 2);
}

#[test]
fn corrupted_selection_blocks_execution_and_upload() {
    let mut lab = Lab::new();
    let p = pack("1.0.0");
    let initial = lab.apply(&p, false).unwrap();
    let approved = p.plan(initial, false).unwrap().approve(ALLOW).unwrap();
    fs::write(lab.state(), b"{").unwrap();
    assert_eq!(approved.apply(&mut lab), Err(Error::Changed));
    assert_eq!((lab.probes, lab.uploads), (1, 1));
    assert_eq!(fs::read(lab.state()).unwrap(), b"{");
}

#[test]
fn changing_binding_between_planning_and_reuse_is_rejected() {
    let mut lab = Lab::new();
    let p = pack("1.0.0");
    let first = lab.apply(&p, false).unwrap();
    let grant = p.plan(first, false).unwrap().approve(ALLOW).unwrap();
    lab.binding = Binding([3; 32]);
    assert_eq!(grant.apply(&mut lab), Err(Error::Changed));
    assert_eq!(lab.probes, 1);
}
