use super::*;
use crate::{tests::peer, Reader};
use base64::engine::general_purpose::STANDARD;
use memory_forge_remote_cache::{Cache, Error as CacheError};
use std::{process::Stdio, time::Duration};
use tempfile::{tempdir, TempDir};

const ID: &str = "ssh-direct-01234567-0000-4000-8000-000000000001";

fn key(n: u8) -> String {
    let mut raw = b"\0\0\0\x0bssh-ed25519\0\0\0\x20".to_vec();
    raw.extend([n; 32]);
    format!("ssh-ed25519 {}", STANDARD.encode(raw))
}

struct Fixture {
    root: TempDir,
    target: Target,
    approval: Approval,
}

impl Fixture {
    fn new() -> Self {
        let root = tempdir().unwrap();
        let pin = root.path().join("host pin");
        let selector = root.path().join("test identity.pub");
        let target = Target {
            source_id: ID.into(),
            revision: 1,
            binding_epoch: 1,
            host: "test.invalid".into(),
            port: 2222,
            login: "dev".into(),
            codex_home: None,
            credential: Credential::Agent(selector.clone()),
            memory_only: false,
        };
        let approval = Approval {
            approved_target: target.clone(),
            host_record: format!("[test.invalid]:2222 {}", key(7)),
            user_public: key(9),
            pin_file: pin,
        };
        fs::write(&approval.pin_file, &approval.host_record).unwrap();
        fs::write(selector, &approval.user_public).unwrap();
        Self {
            root,
            target,
            approval,
        }
    }
    fn freeze(&self) -> Result<Frozen> {
        Frozen::new(self.target.clone(), self.approval.clone())
    }
    fn approve(&mut self) {
        self.approval.approved_target = self.target.clone();
        let host = if self.target.port == 22 {
            self.target.host.clone()
        } else {
            format!("[{}]:{}", self.target.host, self.target.port)
        };
        self.approval.host_record = format!("{host} {}", key(7));
        fs::write(&self.approval.pin_file, &self.approval.host_record).unwrap();
    }
    fn file_mode(&mut self) {
        let reference = self.root.path().join("test identity");
        fs::write(&reference, b"NOT A KEY").unwrap();
        self.target.credential = Credential::File(reference);
        self.approve();
    }
    async fn session(&self, mode: &str) -> Result<BoundSession> {
        let plan = self.freeze()?;
        plan.recheck(&self.target, Some(&self.approval))?;
        let reader = Reader::start(
            peer(mode),
            self.target.codex_home.as_deref(),
            Duration::from_secs(5),
        )
        .await?;
        Ok(BoundSession { plan, reader })
    }
    async fn identity(&self) -> Identity {
        let s = self.session("normal").await.unwrap();
        let id = s
            .cache_identity(&self.target, Some(&self.approval))
            .unwrap()
            .unwrap();
        s.disconnect().await.unwrap();
        id
    }
}

#[test]
fn exact_pin_only_no_rotation_revocation_or_key_fallback() {
    let mut f = Fixture::new();
    let plan = f.freeze().unwrap();
    assert_eq!(plan.fingerprint().len(), 50);
    assert_eq!(plan.recheck(&f.target, None), Err(Error::HostVerification));
    let record = &f.approval.host_record;
    for text in [
        format!("@revoked {record}"),
        format!("{record}\n{record}"),
        format!("{record}\nother ssh-rsa AAAA"),
        format!("[test.invalid]:2222 {}", key(8)),
        format!("test.invalid {}", key(7)),
        format!("[other]:2222 {}", key(7)),
        String::new(),
    ] {
        fs::write(&f.approval.pin_file, text).unwrap();
        assert!(plan.inspection(&f.target, Some(&f.approval)).is_err());
        assert!(f.freeze().is_err());
    }
    fs::remove_file(&f.approval.pin_file).unwrap();
    assert_eq!(f.freeze().err(), Some(Error::HostUnknown));
    for bad in [
        "ssh-ed25519 AAAA",
        "ssh-rsa AAAA",
        "SHA256:abc",
        "ssh-ed25519-cert-v01@openssh.com AAAA",
        &key(0),
    ] {
        f.approval.host_record = format!("[test.invalid]:2222 {bad}");
        fs::write(&f.approval.pin_file, &f.approval.host_record).unwrap();
        assert_eq!(f.freeze().err(), Some(Error::HostVerification));
    }
}

#[test]
fn only_authorized_normalized_targets_and_selected_credentials() {
    let mut f = Fixture::new();
    let plan = f.freeze().unwrap();
    f.target.login = "other".into();
    assert_eq!(f.freeze().err(), Some(Error::InvalidBinding));
    assert_eq!(
        plan.recheck(&f.target, Some(&f.approval)),
        Err(Error::BindingChanged)
    );
    for host in [
        "-oProxyCommand=x",
        "user@host",
        "127.0.0.999",
        "bad\nhost",
        "*.invalid",
    ] {
        f.target.host = host.into();
        f.approve();
        assert_eq!(f.freeze().err(), Some(Error::InvalidBinding));
    }
    let mut f = Fixture::new();
    let selector = f.target.credential.selector().to_owned();
    fs::write(&selector, key(10)).unwrap();
    assert_eq!(f.freeze().err(), Some(Error::Authentication));
    fs::write(&selector, key(9)).unwrap();
    f.file_mode();
    let p = f.freeze().unwrap();
    fs::remove_file(f.target.credential.selector()).unwrap();
    assert_eq!(
        p.recheck(&f.target, Some(&f.approval)),
        Err(Error::Authentication)
    );
    for name in ["%h", "$HOME", "bad\"path", "../other"] {
        assert_eq!(
            local_path(&f.root.path().join(name)),
            Err(Error::UnsafePath)
        );
    }
}

#[tokio::test]
async fn inspect_effective_openssh_settings_without_network() {
    let mut f = Fixture::new();
    for file in [false, true] {
        if file {
            f.file_mode();
        }
        let mut cmd = f
            .freeze()
            .unwrap()
            .inspection(&f.target, Some(&f.approval))
            .unwrap();
        let args: Vec<_> = cmd
            .as_std()
            .get_args()
            .map(|s| s.to_str().unwrap())
            .collect();
        assert_eq!(&args[..3], ["-G", "-F", "none"]);
        assert_eq!(&args[args.len() - 3..], ["-s", "test.invalid", "sftp"]);
        assert_eq!(args.contains(&"IdentityAgent=none"), file);
        let output = cmd.stdin(Stdio::null()).output().await.unwrap();
        assert!(output.status.success());
        let text = String::from_utf8(output.stdout).unwrap();
        for option in [
            "hostname test.invalid",
            "port 2222",
            "user dev",
            "sessiontype subsystem",
            "hostkeyalgorithms ssh-ed25519",
            "pubkeyacceptedalgorithms ssh-ed25519",
            "identitiesonly yes",
            "batchmode yes",
            "passwordauthentication no",
            "kbdinteractiveauthentication no",
            "forwardagent no",
            "clearallforwardings yes",
            "preferredauthentications publickey",
            "verifyhostkeydns false",
        ] {
            assert!(text.lines().any(|line| line == option), "missing {option}");
        }
        assert!(text.lines().any(|s| matches!(
            s,
            "stricthostkeychecking true" | "stricthostkeychecking yes"
        )));
        assert_eq!(
            text.lines()
                .filter(|s| s.starts_with("identityfile "))
                .count(),
            1
        );
        assert!(text
            .lines()
            .any(|s| s.starts_with("userknownhostsfile ") && s.ends_with("host pin")));
    }
}

#[tokio::test]
async fn failed_probes_and_memory_mode_never_open_a_cache() {
    let mut f = Fixture::new();
    for mode in [
        "auth",
        "unknown",
        "changed-key",
        "verification",
        "missing-root",
        "escape",
        "unclassified",
    ] {
        assert!(f.session(mode).await.is_err(), "{mode}");
    }
    f.target.memory_only = true;
    f.approve();
    let session = f.session("normal").await.unwrap();
    assert!(session
        .cache_identity(&f.target, Some(&f.approval))
        .unwrap()
        .is_none());
    session.disconnect().await.unwrap();
    assert!(!f.root.path().join("remote").exists());
}

#[tokio::test]
async fn late_revocation_and_stale_revision_prevent_cache_handoff() {
    let mut f = Fixture::new();
    let s = f.session("normal").await.unwrap();
    assert_eq!(
        s.cache_identity(&f.target, None).err(),
        Some(Error::HostVerification)
    );
    f.target.revision += 1;
    assert_eq!(
        s.cache_identity(&f.target, Some(&f.approval)).err(),
        Some(Error::BindingChanged)
    );
    f.target.revision -= 1;
    fs::write(&f.approval.pin_file, "changed").unwrap();
    assert_eq!(
        s.cache_identity(&f.target, Some(&f.approval)).err(),
        Some(Error::HostKeyChanged)
    );
    s.disconnect().await.unwrap();
}

#[tokio::test]
async fn cache_survives_rename_but_not_endpoint_or_key_changes() {
    let mut f = Fixture::new();
    let root = tempdir().unwrap();
    Cache::open(root.path(), &f.identity().await).unwrap();
    f.target.revision += 1;
    f.approve();
    Cache::open(root.path(), &f.identity().await).unwrap();
    for i in 0..7 {
        let mut other = Fixture::new();
        match i {
            0 => other.target.host = "2001:db8::1".into(),
            1 => other.target.port = 22,
            2 => other.target.login = "changed".into(),
            3 => other.target.binding_epoch += 1,
            4 => other.file_mode(),
            5 => {
                other.approval.user_public = key(10);
                fs::write(other.target.credential.selector(), key(10)).unwrap();
            }
            _ => {}
        }
        other.approve();
        if i == 6 {
            other.approval.host_record = format!("[test.invalid]:2222 {}", key(11));
            fs::write(&other.approval.pin_file, &other.approval.host_record).unwrap();
        }
        assert_eq!(
            Cache::open(root.path(), &other.identity().await).err(),
            Some(CacheError::IdentityMismatch)
        );
    }
    Cache::open(root.path(), &f.identity().await).unwrap();
}

#[tokio::test]
async fn root_is_taken_from_the_sftp_session_and_must_match_the_approved_home() {
    let f = Fixture::new();
    let root = tempdir().unwrap();
    Cache::open(root.path(), &f.identity().await).unwrap();
    let mut other = Fixture::new();
    other.target.codex_home = Some("/data/测试 空间".into());
    other.approve();
    let s = other.session("custom").await.unwrap();
    let id = s
        .cache_identity(&other.target, Some(&other.approval))
        .unwrap()
        .unwrap();
    assert_eq!(
        Cache::open(root.path(), &id).err(),
        Some(CacheError::IdentityMismatch)
    );
    s.disconnect().await.unwrap();
    let swapped = BoundSession {
        plan: other.freeze().unwrap(),
        reader: Reader::start(peer("normal"), None, Duration::from_secs(5))
            .await
            .unwrap(),
    };
    assert_eq!(
        swapped
            .cache_identity(&other.target, Some(&other.approval))
            .err(),
        Some(Error::BindingChanged)
    );
    swapped.disconnect().await.unwrap();
}

#[test]
fn known_hosts_isolates_ports_normalizes_literals_and_counts_duplicates() {
    use crate::known_hosts::{inspect, Failure};
    let a = key(7);
    let b = key(8);
    let text=format!("# synthetic\r\nexample.invalid {a} comment\r\n[example.invalid]:2222,[192.0.2.2]:2222 {b}\r\n[EXAMPLE.invalid]:2222 {b}\n[2001:db8::1]:2222 {a}");
    let standard = inspect(&text, "example.invalid", 22).unwrap();
    let other = inspect(&text, "EXAMPLE.invalid", 2222).unwrap();
    assert_ne!(standard.digest, other.digest);
    assert_eq!(
        standard.fingerprint,
        "SHA256:gNSIRW+2Iyiuvsdp/bgjy38bvWHw6wQm3tuoXrl3WjQ"
    );
    assert_eq!(other.count, 2);
    assert_eq!(
        inspect(&text, "192.0.2.2", 2222).unwrap().digest,
        other.digest
    );
    assert_eq!(
        inspect(&text, "2001:0db8::1", 2222).unwrap().digest,
        standard.digest
    );
    assert_eq!(
        inspect(&text, "example.invalid", 2200),
        Err(Failure::Unknown)
    );
    assert_eq!(inspect(&text, "192.0.2.2", 22), Err(Failure::Unknown));
}

#[test]
fn known_hosts_rejects_conflicts_revocations_and_unresolved_trust() {
    use crate::known_hosts::{inspect, Failure, MAX_BYTES};
    let a = key(7);
    let b = key(8);
    let check = |line: &str| inspect(&format!("host {a}\n{line}"), "host", 22);
    assert_eq!(check(&format!("host {b}")), Err(Failure::Conflict));
    for pattern in ["host", "other", "[host]:2222", "*"] {
        assert_eq!(
            check(&format!("@revoked {pattern} {a}")),
            Err(Failure::Revoked)
        );
    }
    for rule in [
        "@cert-authority host",
        "@unknown host",
        "*.invalid",
        "!host",
        "|1|salt|digest",
        "[host]:22",
    ] {
        assert_eq!(check(&format!("{rule} {a}")), Err(Failure::Unsupported));
    }
    assert_eq!(check("host ssh-rsa invalid"), Err(Failure::Unsupported));
    for line in [
        "host ssh-ed25519 AAAA",
        "host",
        "host ssh-ed25519 bad\0",
        "[host]:022 ssh-ed25519 bad",
    ] {
        assert_eq!(check(line), Err(Failure::Invalid));
    }
    assert_eq!(check(&"x".repeat(MAX_BYTES)), Err(Failure::Limit));
    assert_eq!(check(&"#\n".repeat(8192)), Err(Failure::Limit));
}

#[tokio::test]
async fn known_hosts_is_an_additional_gate_before_cache_handoff() {
    let f = Fixture::new();
    let source = f.root.path().join("synthetic-hosts");
    let record = &f.approval.host_record;
    fs::write(
        &source,
        format!("test.invalid {}\n{record}\n{record}", key(8)),
    )
    .unwrap();
    let mut session = f.session("normal").await.unwrap();
    session.plan = session.plan.with_known_hosts(source.clone()).unwrap();
    let identity = || session.cache_identity(&f.target, Some(&f.approval));
    let cache = tempdir().unwrap();
    Cache::open(cache.path(), &identity().unwrap().unwrap()).unwrap();
    fs::write(&source, format!("[test.invalid]:2222 {}", key(8))).unwrap();
    assert_eq!(identity().err(), Some(Error::HostKeyChanged));
    fs::write(&source, format!("{record}\n@revoked {record}")).unwrap();
    assert_eq!(identity().err(), Some(Error::HostVerification));
    fs::write(&source, format!("test.invalid {}", key(7))).unwrap();
    assert_eq!(identity().err(), Some(Error::HostUnknown));
    fs::remove_file(&source).unwrap();
    assert_eq!(identity().err(), Some(Error::HostUnknown));
    session.disconnect().await.unwrap();
}

#[test]
fn keepalives_are_bounded_and_cannot_enable_live_commands() {
    let f = Fixture::new();
    let plan = f
        .freeze()
        .unwrap()
        .with_keepalive(Some(0), Some(5))
        .unwrap();
    let command = plan.inspection(&f.target, Some(&f.approval)).unwrap();
    let args: Vec<_> = command
        .as_std()
        .get_args()
        .map(|x| x.to_str().unwrap())
        .collect();
    assert_eq!(args[0], "-G");
    assert!(args.contains(&"ServerAliveInterval=0"));
    assert!(args.contains(&"ServerAliveCountMax=5"));
    assert_eq!(plan.lab_command().err(), Some(Error::InvalidBinding));
    assert!(plan.with_keepalive(Some(u32::MAX), None).is_err());
}

#[cfg(windows)]
mod live_consent {
    use super::super::authorization::{Denied, Grant, Scope};
    use super::*;
    use std::process::Command;

    fn system(name: &str) -> Command {
        Command::new(
            PathBuf::from(std::env::var_os("SystemRoot").unwrap())
                .join("System32")
                .join(name),
        )
    }
    fn acl(f: &Fixture, path: &Path, wide: bool) {
        assert_eq!(path.parent(), Some(f.root.path()));
        let result = system("whoami.exe")
            .args(["/user", "/fo", "csv", "/nh"])
            .output()
            .unwrap();
        assert!(result.status.success());
        let text = String::from_utf8_lossy(&result.stdout);
        let sid = text.trim().rsplit(',').next().unwrap().trim_matches('"');
        assert!(sid.starts_with("S-1-"));
        let mut cmd = system("icacls.exe");
        cmd.arg(path).args([
            "/inheritance:r",
            "/grant:r",
            &format!("*{sid}:{}", if path.is_dir() { "(OI)(CI)F" } else { "F" }),
        ]);
        if wide {
            cmd.args(["/grant", "*S-1-1-0:R"]);
        }
        assert!(cmd.output().unwrap().status.success());
    }
    fn fixture(file: bool) -> Fixture {
        let mut f = Fixture::new();
        f.approval.user_public.push_str(" user@demo.invalid");
        let public = f.target.credential.selector();
        fs::write(public, &f.approval.user_public).unwrap();
        acl(&f, public, false);
        acl(&f, &f.approval.pin_file, false);
        if file {
            f.file_mode();
            acl(&f, f.target.credential.selector(), false);
        }
        f
    }
    use super::super::authorization::trust::{Failure, Store};

    fn trust_root(f: &Fixture) -> PathBuf {
        let root = f.root.path().join("trust-v1");
        fs::create_dir(&root).unwrap();
        acl(f, &root, false);
        root
    }

    #[tokio::test]
    async fn durable_approval_rechecks_pending_and_active_grants() {
        let mut f = fixture(true);
        let root = trust_root(&f);
        let first = Store::open(&root)
            .unwrap()
            .confirm(f.approval.clone(), None)
            .unwrap();
        let db = Store::open(&root).unwrap();
        assert_eq!(db.epoch(ID), Ok(first));
        assert_eq!(db.confirm(f.approval.clone(), None), Err(Failure::Conflict));
        let issue = || db.issue(Scope::Browse, &f.target, &f.approval.pin_file, None);
        let (grant, a) = issue().unwrap();
        let t = &a.approved_target;
        assert_eq!(t.binding_epoch, first);
        let live = grant.consume(Scope::Browse, t, Some(&a)).unwrap();
        let (pending, _) = issue().unwrap();
        Store::open(&root).unwrap().revoke(ID, first).unwrap();
        assert_eq!(live.recheck(t, Some(&a)), Err(Denied::Changed));
        assert_eq!(
            pending.consume(Scope::Browse, t, Some(&a)).err(),
            Some(Denied::Changed)
        );
        assert_eq!(issue().err(), Some(Failure::Missing));
        let second = db.confirm(f.approval.clone(), None).unwrap();
        assert_ne!(first, second);
        assert_eq!(db.revoke(ID, first), Err(Failure::Conflict));
        assert_eq!(live.recheck(t, Some(&a)), Err(Denied::Changed));
        assert_eq!(issue().unwrap().1.approved_target.binding_epoch, second);
        let cache = tempdir().unwrap();
        f.target.binding_epoch = first;
        f.approval.approved_target = f.target.clone();
        Cache::open(cache.path(), &f.identity().await).unwrap();
        f.target.binding_epoch = second;
        f.approval.approved_target = f.target.clone();
        assert_eq!(
            Cache::open(cache.path(), &f.identity().await).err(),
            Some(CacheError::IdentityMismatch)
        );
    }

    #[test]
    fn cannot_drop_or_replace_a_required_trust_source() {
        let f = fixture(false);
        let root = trust_root(&f);
        let db = Store::open(&root).unwrap();
        let path = f.root.path().join("sample hosts");
        fs::write(&path, &f.approval.host_record).unwrap();
        acl(&f, &path, false);
        let epoch = db.confirm(f.approval.clone(), Some(&path)).unwrap();
        let issue = |source| db.issue(Scope::Probe, &f.target, &f.approval.pin_file, source);
        assert_eq!(issue(None).err(), Some(Failure::Changed));
        let (grant, a) = issue(Some(&path)).unwrap();
        let t = &a.approved_target;
        let live = grant.consume(Scope::Probe, t, Some(&a)).unwrap();
        fs::write(&path, format!("@revoked {}", f.approval.host_record)).unwrap();
        assert!(live.recheck(t, Some(&a)).is_err());
        assert_eq!(issue(Some(&path)).err(), Some(Failure::Changed));
        fs::write(&path, format!("[test.invalid]:2222 {}", key(3))).unwrap();
        assert_eq!(issue(Some(&path)).err(), Some(Failure::Changed));
        fs::remove_file(&path).unwrap();
        assert!(issue(Some(&path)).is_err());
        db.revoke(ID, epoch).unwrap();
    }

    #[test]
    fn altered_or_missing_database_cannot_reauthorize() {
        let f = fixture(false);
        let root = trust_root(&f);
        let db = Store::open(&root).unwrap();
        db.confirm(f.approval.clone(), None).unwrap();
        let issue = || db.issue(Scope::Probe, &f.target, &f.approval.pin_file, None);
        let (grant, a) = issue().unwrap();
        let path = root.join("trust.sqlite");
        rusqlite::Connection::open(&path)
            .unwrap()
            .execute("UPDATE trust_v1 SET binding=zeroblob(32)", [])
            .unwrap();
        assert_eq!(
            grant
                .consume(Scope::Probe, &a.approved_target, Some(&a))
                .err(),
            Some(Denied::Changed)
        );
        assert_eq!(issue().err(), Some(Failure::Changed));
        fs::remove_file(&path).unwrap();
        assert_eq!(issue().err(), Some(Failure::Storage));
        assert!(!path.exists());
    }

    #[test]
    fn trust_is_bound_to_endpoint_and_protected_storage() {
        let f = fixture(false);
        let root = trust_root(&f);
        let db = Store::open(&root).unwrap();
        db.confirm(f.approval.clone(), None).unwrap();
        let issue = |t: &Target| db.issue(Scope::Probe, t, &f.approval.pin_file, None);
        let mut t = f.target.clone();
        t.revision += 1;
        assert!(issue(&t).is_ok());
        t.port += 1;
        assert_eq!(issue(&t).err(), Some(Failure::Changed));
        t = f.target.clone();
        t.login = "other".into();
        assert_eq!(issue(&t).err(), Some(Failure::Changed));
        acl(&f, &root, true);
        assert_eq!(issue(&f.target).err(), Some(Failure::Storage));
    }

    fn probe(f: &Fixture) -> std::result::Result<Grant, Denied> {
        Grant::issue(Scope::Probe, f.target.clone(), f.approval.clone())
    }
    #[test]
    fn probe_cannot_browse_or_survive_revocation_or_revision_change() {
        let f = fixture(false);
        let run = |s, t, a| probe(&f).unwrap().consume(s, t, a).err();
        assert_eq!(
            run(Scope::Browse, &f.target, Some(&f.approval)),
            Some(Denied::Scope)
        );
        assert_eq!(run(Scope::Probe, &f.target, None), Some(Denied::Changed));
        let mut t = f.target.clone();
        t.revision += 1;
        assert_eq!(
            run(Scope::Probe, &t, Some(&f.approval)),
            Some(Denied::Changed)
        );
        let session = Grant::issue(Scope::Browse, f.target.clone(), f.approval.clone())
            .unwrap()
            .consume(Scope::Browse, &f.target, Some(&f.approval))
            .unwrap();
        assert!(session.scope() == Scope::Browse);
        assert_eq!(session.recheck(&f.target, None), Err(Denied::Changed));
        acl(&f, &f.approval.pin_file, true);
        assert_eq!(
            session.recheck(&f.target, Some(&f.approval)),
            Err(Denied::Changed)
        );
    }
    #[test]
    fn public_rx_is_allowed_but_write_and_private_rx_are_denied() {
        use super::super::authorization::discovery::discover;
        let f = fixture(true);
        let keyfile = f.target.credential.selector();
        let public = f.root.path().join("test identity.pub");
        let known = f.root.path().join("known_hosts");
        fs::write(&known, &f.approval.host_record).unwrap();
        acl(&f, &known, true);
        let change = |p: &Path, rights: &str| {
            assert_eq!(p.parent(), Some(f.root.path()));
            assert!(system("icacls.exe")
                .arg(p)
                .args(["/grant:r", &format!("*S-1-1-0:{rights}")])
                .output()
                .unwrap()
                .status
                .success());
        };
        let read = || discover(&f.target.host, f.target.port, keyfile, &known);
        change(&public, "RX");
        let pair = read().unwrap();
        assert_eq!(pair.host, key(7));
        assert_eq!(pair.public, f.approval.user_public);
        let store = Store::open(&trust_root(&f)).unwrap();
        store.confirm(f.approval.clone(), Some(&known)).unwrap();
        let issue = || store.issue_profile(Scope::Probe, &f.target, &f.approval.pin_file, &known);
        let (grant, a) = issue().unwrap();
        let active = grant
            .consume(Scope::Probe, &a.approved_target, Some(&a))
            .unwrap();
        change(&public, "M");
        assert!(active.recheck(&a.approved_target, Some(&a)).is_err());
        assert!(read().is_err());
        change(&public, "RX");
        change(&known, "W");
        assert!(issue().is_err());
        assert!(read().is_err());
        change(&known, "R");
        fs::write(&known, format!("@revoked {}", f.approval.host_record)).unwrap();
        assert_eq!(read().err(), Some(Error::TrustRevoked));
        assert!(issue().is_err());
        fs::write(&known, &f.approval.host_record).unwrap();
        change(keyfile, "RX");
        assert_eq!(read().err(), Some(Error::UnsafePath));
        assert!(issue().is_err());
    }

    #[test]
    fn approved_public_key_and_sidecar_are_required() {
        let mut f = fixture(true);
        let session = probe(&f)
            .unwrap()
            .consume(Scope::Probe, &f.target, Some(&f.approval))
            .unwrap();
        assert!(session.scope() == Scope::Probe);
        drop(session);
        f.approval.user_public = key(3);
        assert_eq!(probe(&f).err(), Some(Denied::Evidence));
        fs::remove_file(f.root.path().join("test identity.pub")).unwrap();
        assert_eq!(probe(&f).err(), Some(Denied::FilePolicy));
    }

    #[test]
    fn file_reference_is_metadata_only_and_rechecks_acl() {
        let f = fixture(true);
        let plan = probe(&f).unwrap();
        acl(&f, f.target.credential.selector(), true);
        assert_eq!(
            plan.consume(Scope::Probe, &f.target, Some(&f.approval))
                .err(),
            Some(Denied::Changed)
        );
        assert_eq!(probe(&f).err(), Some(Denied::FilePolicy));
    }
    #[test]
    fn rejects_hard_links_missing_files_and_case_aliases() {
        let mut f = fixture(true);
        let path = f.target.credential.selector().to_owned();
        f.approval.pin_file = path.with_file_name("TEST IDENTITY");
        assert_eq!(probe(&f).err(), Some(Denied::Path));
        f.approval.pin_file = f.root.path().join("host pin");
        let alias = f.root.path().join("extra");
        fs::hard_link(&path, &alias).unwrap();
        assert_eq!(probe(&f).err(), Some(Denied::FilePolicy));
        fs::remove_file(alias).unwrap();
        fs::remove_file(path).unwrap();
        assert_eq!(probe(&f).err(), Some(Denied::FilePolicy));
    }
}
