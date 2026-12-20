//! Explicit, fixed-endpoint Lab-B acceptance only. No desktop command registration.
#![cfg(feature = "lab-b")]
#![forbid(unsafe_code)]
use memory_forge_helper_client::{Client, Limits, Output};
use memory_forge_helper_package::{
    digest, Binding, Destination, Error, Handshake, Package, Permission, Release, Result,
    Selection, TARGET,
};
use memory_forge_remote_protocol::{
    Action, Code, Event, Item, Protocol, Request, Versions, MAX_REPLY, VERSION,
};
use memory_forge_session_core::codex;
use memory_forge_ssh::{remote::Inventory, ConnectionManager, LabB};
use std::{
    cell::RefCell,
    collections::BTreeMap,
    fs,
    path::PathBuf,
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::{
    io::{AsyncReadExt, AsyncWriteExt},
    process::Child,
    runtime::{Builder, Runtime},
    time::timeout,
};

const PIN: &str = "3c506b9cd90ec73327c047d254cb757f98e238611f2a1214d587388677a29456";
const SIZE: usize = 1_129_368;
const WAIT: Duration = Duration::from_secs(30);

fn package() -> Result<Package> {
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../remote-helper/target")
        .join(TARGET)
        .join("release/packages")
        .join(format!("mf-helper-0.1.0-{PIN}.mfpack"));
    let meta = path.symlink_metadata()?;
    if !meta.is_file() || meta.len() != 1_129_540 {
        return Err(Error::Invalid);
    }
    let bytes = fs::read(path)?;
    let mut pin = [0; 32];
    for (i, b) in pin.iter_mut().enumerate() {
        *b = u8::from_str_radix(&PIN[2 * i..2 * i + 2], 16).map_err(|_| Error::Invalid)?;
    }
    Package::verify(&bytes, pin)
}

fn binding() -> Result<Binding> {
    let path = PathBuf::from(std::env::var_os("LOCALAPPDATA").ok_or(Error::Unsafe)?)
        .join("MemoryForge-Lab/ssh-b/active.sha256");
    if path.symlink_metadata()?.len() != 195 {
        return Err(Error::Changed);
    }
    let mut parts = b"ssh-lab-b\0mf-helper\0/home/mf-helper/.codex\0".to_vec();
    parts.extend(fs::read(path)?);
    Ok(Binding(digest(&parts)))
}

fn spawn(mode: LabB) -> Child {
    mode.command()
        .expect("inactive Lab-B")
        .kill_on_drop(true)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap()
}

struct Control<'a> {
    runtime: &'a Runtime,
    child: RefCell<Child>,
    installed: Selection,
}
impl Control<'_> {
    fn exchange(&self, op: u8, payload: &[u8], n: usize) -> Result<Vec<u8>> {
        let mut child = self.child.borrow_mut();
        self.runtime.block_on(async {
            timeout(WAIT, async {
                let input = child.stdin.as_mut().ok_or(Error::Storage)?;
                input.write_u8(op).await?;
                input.write_all(payload).await?;
                input.flush().await?;
                let output = child.stdout.as_mut().ok_or(Error::Storage)?;
                let size = if op == b'R' {
                    output.read_u32().await? as usize
                } else {
                    n
                };
                if size > SIZE {
                    return Err(Error::Integrity);
                }
                let mut buf = vec![0; size];
                output.read_exact(&mut buf).await?;
                Ok(buf)
            })
            .await
            .map_err(|_| Error::Storage)?
        })
    }
    fn ack(&self, op: u8) -> Result<()> {
        if self.exchange(op, &[], 1)? != b"+" {
            return Err(Error::Storage);
        }
        Ok(())
    }
}

impl Destination for Control<'_> {
    type Staging = Vec<u8>;
    fn target(&self) -> Result<String> {
        Ok(TARGET.into())
    }
    fn selection(&self) -> Result<Selection> {
        let id = binding()?;
        if id != self.installed.binding {
            return Err(Error::Changed);
        }
        match self.exchange(b'S', &[], 1)?.as_slice() {
            b"0" => Ok(Selection::empty(id)),
            b"1" => Ok(self.installed.clone()),
            _ => Err(Error::Changed),
        }
    }
    fn installed(&self, r: &Release) -> Result<Option<Vec<u8>>> {
        if Some(r) != self.installed.current.as_ref() {
            return Err(Error::Version);
        }
        let data = self.exchange(b'R', &[], 0)?;
        Ok((!data.is_empty()).then_some(data))
    }
    fn stage(&mut self, data: &[u8]) -> Result<Vec<u8>> {
        if data.len() != SIZE {
            return Err(Error::Invalid);
        }
        self.exchange(b'T', data, SIZE)
    }
    fn read_staged(&self, data: &Self::Staging) -> Result<Vec<u8>> {
        Ok(data.clone())
    }
    fn publish(&mut self, _: Self::Staging, _: &Release) -> Result<()> {
        self.ack(b'P')
    }
    fn handshake(&mut self, _: &Release) -> Result<Handshake> {
        self.runtime.block_on(async {
            let cmd = LabB::Trial.command().map_err(|_| Error::Unsafe)?;
            let c = Client::start(cmd, Limits::default())
                .await
                .map_err(|_| Error::Handshake)?;
            let hello = Handshake {
                protocol: VERSION,
                version: c.helper_version.clone(),
                inventory: c.capabilities.inventory
                    && c.capabilities.batch_summary
                    && c.capabilities.read_detail,
            };
            c.disconnect().await.map_err(|_| Error::Handshake)?;
            Ok(hello)
        })
    }
    fn commit(&mut self, before: &Selection, next: &Selection) -> Result<()> {
        if &self.selection()? != before || next != &self.installed {
            return Err(Error::Changed);
        }
        self.ack(b'C')
    }
}

fn deploy(rt: &Runtime, p: &Package) -> Result<()> {
    let id = binding()?;
    let candidate = p
        .plan(Selection::empty(id.clone()), false)?
        .candidate()
        .clone();
    let child = {
        let _enter = rt.enter();
        spawn(LabB::Control)
    };
    let mut control = Control {
        runtime: rt,
        child: RefCell::new(child),
        installed: Selection {
            binding: id,
            current: Some(candidate),
            previous: None,
            generation: 1,
        },
    };
    let plan = p.plan(control.selection()?, false)?;
    let op = plan.operation();
    let selected = plan
        .approve(Permission {
            deploy: true,
            execute: true,
        })?
        .apply(&mut control)?;
    if control.selection()? != selected {
        return Err(Error::Changed);
    }
    control.exchange(b'Q', &[], 0)?;
    let status = rt
        .block_on(async { timeout(WAIT, control.child.into_inner().wait()).await })
        .map_err(|_| Error::Storage)??;
    if !status.success() {
        return Err(Error::Storage);
    }
    println!("Lab-B {op:?} verified, pinned ELF, protocol {VERSION}");
    Ok(())
}

async fn receive(child: &mut Child, p: &mut Protocol) -> Event {
    let reader = child.stdout.as_mut().unwrap();
    let len = reader.read_u32().await.unwrap() as usize;
    assert!((1..=MAX_REPLY).contains(&len));
    let mut frame = vec![0; len + 4];
    frame[..4].copy_from_slice(&(len as u32).to_be_bytes());
    reader.read_exact(&mut frame[4..]).await.unwrap();
    p.read_reply(&frame[..]).unwrap().unwrap().event
}

// Put both frames into one SSH write so cancellation races the actual scan,
// independently of the Windows queue. Then sever the transport without EOF.
async fn interrupt() {
    let mut child = spawn(LabB::Run);
    let mut p = Protocol::default();
    let hello = p
        .encode_request(&Request {
            id: 1,
            action: Action::Hello {
                protocol: Versions { min: 1, max: 1 },
                client_version: "lab-b".into(),
            },
        })
        .unwrap();
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(&hello)
        .await
        .unwrap();
    assert!(matches!(
        receive(&mut child, &mut p).await,
        Event::Hello { .. }
    ));
    let mut cancelled = false;
    for id in 2..=10 {
        let mut frames = p
            .encode_request(&Request {
                id,
                action: Action::ListSessions {
                    snapshot_id: None,
                    offset: 0,
                    limit: 30,
                    summaries: true,
                },
            })
            .unwrap();
        frames.extend(
            p.encode_request(&Request {
                id,
                action: Action::Cancel {},
            })
            .unwrap(),
        );
        child
            .stdin
            .as_mut()
            .unwrap()
            .write_all(&frames)
            .await
            .unwrap();
        match receive(&mut child, &mut p).await {
            Event::Error {
                code: Code::Cancelled,
            } => {
                cancelled = true;
                break;
            }
            Event::Page { .. } => continue,
            _ => panic!("unexpected cancellation result"),
        }
    }
    assert!(cancelled);
    let next = |id| Request {
        id,
        action: Action::ListSessions {
            snapshot_id: None,
            offset: 0,
            limit: 30,
            summaries: true,
        },
    };
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(&p.encode_request(&next(11)).unwrap())
        .await
        .unwrap();
    assert!(matches!(
        receive(&mut child, &mut p).await,
        Event::Page { total: 10, .. }
    ));
    child
        .stdin
        .as_mut()
        .unwrap()
        .write_all(&p.encode_request(&next(12)).unwrap())
        .await
        .unwrap();
    child.kill().await.unwrap();
    println!("remote cancellation acknowledged; lab SSH child interrupted");
}

type Rows = BTreeMap<String, (String, String)>;
async fn helper() -> Rows {
    let start = Instant::now();
    let c = Client::start(LabB::Run.command().unwrap(), Limits::default())
        .await
        .unwrap();
    let connect = start.elapsed();
    assert_eq!(c.helper_version, "0.1.0");
    let mut times = Vec::new();
    let mut rows = Rows::new();
    for _ in 0..5 {
        let start = Instant::now();
        let Output::Page {
            snapshot,
            total: 10,
            skipped_directories: 0,
            items,
        } = c.page(None, 0, 30, true).unwrap().wait().await.unwrap()
        else {
            panic!("invalid page")
        };
        times.push(start.elapsed());
        let mut current = Rows::new();
        let mut keys = vec![];
        for item in &items {
            let Item::Available {
                key,
                summary: Some(s),
                ..
            } = item
            else {
                panic!("incomplete summary")
            };
            keys.push(key.clone());
            current.insert(s.session_id.clone(), (s.cwd.clone(), s.preview.clone()));
        }
        assert_eq!(current.len(), 10);
        if !rows.is_empty() {
            assert!(rows == current);
            continue;
        }
        rows = current;
        let Output::Summaries(batch) = c
            .background(&snapshot, keys.clone())
            .unwrap()
            .wait()
            .await
            .unwrap()
        else {
            panic!()
        };
        assert_eq!(batch.len(), 10);
        for (offset, limit) in [(0, 4), (4, 4), (8, 2)] {
            let Output::Page { items, .. } = c
                .page(Some(&snapshot), offset, limit, false)
                .unwrap()
                .wait()
                .await
                .unwrap()
            else {
                panic!()
            };
            for (i, item) in items.iter().enumerate() {
                assert!(
                    matches!(item, Item::Available { key, summary: None, .. } if *key == keys[offset as usize + i])
                );
            }
        }
        for item in &batch {
            let Item::Available {
                summary: Some(s), ..
            } = item
            else {
                panic!()
            };
            let Output::Detail(bytes) = c.detail(&snapshot, item).unwrap().wait().await.unwrap()
            else {
                panic!()
            };
            let parsed = codex::scan_summary(&bytes[..], "");
            assert!(
                parsed.session_id == s.session_id
                    && parsed.preview == s.preview
                    && parsed.cwd == s.cwd
            );
            assert!(rows.get(&s.session_id) == Some(&(s.cwd.clone(), s.preview.clone())));
            let events = codex::rows(std::str::from_utf8(&bytes).unwrap())
                .collect::<std::result::Result<Vec<_>, _>>()
                .unwrap();
            let detail = codex::detail(&events, "lab", "", String::new());
            assert_eq!(detail.blocks.len(), 2);
            assert!(detail.blocks[1].content.starts_with("Lab-B 只读测试回复"));
        }
    }
    c.disconnect().await.unwrap();
    println!(
        "Helper connect {connect:?}, scan + 10 summaries {times:?}, 3 pages and 10 details OK"
    );
    rows
}

async fn sftp(expected: Rows) {
    let mut pool = ConnectionManager::default();
    let start = Instant::now();
    let c = pool.connect_lab_b().unwrap();
    c.ready().await.unwrap();
    let connect = start.elapsed();
    let mut times = Vec::new();
    for _ in 0..5 {
        let start = Instant::now();
        let mut inv = Inventory::scan(c.clone()).await.unwrap();
        let page = inv.page(0, 30).await.unwrap();
        times.push(start.elapsed());
        assert_eq!(page.total, 10);
        let rows: Rows = page
            .items
            .into_iter()
            .map(|i| (i.session_id, (i.cwd, i.preview)))
            .collect();
        assert!(rows == expected, "SFTP projection mismatch");
    }
    pool.shutdown().await.unwrap();
    println!("SFTP connect {connect:?}, scan + 10 summaries {times:?}, projection matches");
}

#[test]
fn lab_b_local_package() {
    // Rebuild from this checkout's ELF, never trust the supplied package's name.
    // Different checkout paths/toolchains need not match the live lab pin.
    let release = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../remote-helper/target")
        .join(TARGET)
        .join("release");
    let source = fs::File::open(release.join("mf-helper")).unwrap();
    let expected = Package::build("0.1.0", source).unwrap().encode().unwrap();
    let hash = memory_forge_helper_package::fingerprint(&expected);
    let path = release.join(format!("packages/mf-helper-0.1.0-{hash}.mfpack"));
    assert!(path.symlink_metadata().unwrap().is_file());
    let stored = fs::read(path).unwrap();
    Package::verify(&stored, digest(&expected)).unwrap();
    assert!(stored == expected);
}

#[test]
fn lab_b_pinned_package() {
    // The deployment fixture is private to the provisioned lab. If present,
    // a stale/corrupt pin must still fail. live() always requires package().
    let path = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .join("../remote-helper/target")
        .join(TARGET)
        .join(format!("release/packages/mf-helper-0.1.0-{PIN}.mfpack"));
    if matches!(path.symlink_metadata(), Err(e) if e.kind() == std::io::ErrorKind::NotFound) {
        eprintln!("No provisioned Lab-B package; only local build verified");
        return;
    }
    let p = package().unwrap();
    assert_eq!(p.manifest().size, SIZE);
    assert_eq!(
        p.manifest().sha256,
        "68814aa07e86e138e8d93fca4e24c012602d1af718e105fea86e49da1c3f9553"
    );
}

#[test]
#[ignore = "explicit Lab-B only"]
fn live() {
    assert_eq!(
        std::env::var("MF_LAB_B_LIVE").as_deref(),
        Ok("MemoryForge-Lab-B")
    );
    let p = package().unwrap();
    let rt = Builder::new_current_thread().enable_all().build().unwrap();
    deploy(&rt, &p).unwrap();
    rt.block_on(async {
        timeout(WAIT, interrupt()).await.unwrap();
        let rows = timeout(WAIT, helper()).await.unwrap();
        timeout(WAIT, sftp(rows)).await.unwrap();
    });
}
