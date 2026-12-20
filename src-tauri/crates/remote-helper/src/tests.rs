#[path = "../../session-core/fixtures/contract.rs"]
mod contract;
use super::{
    helper::{Helper, Task},
    server,
    storage::Root,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use memory_forge_remote_protocol::*;
use memory_forge_session_core::codex;
use std::{
    fs,
    io::{self, Read, Write},
    sync::{
        atomic::{AtomicBool, Ordering},
        mpsc, Arc,
    },
    time::{Duration, Instant},
};
use tempfile::{tempdir, TempDir};

fn task() -> Task {
    Task {
        deadline: Instant::now() + Duration::from_secs(10),
        cancel: Arc::new(AtomicBool::new(false)),
    }
}
fn fixture() -> (TempDir, Helper) {
    let d = tempdir().unwrap();
    fs::write(d.path().join("合成.jsonl"), contract::RECORD).unwrap();
    let h = Helper::new(Root::new(d.path().to_owned()).unwrap());
    (d, h)
}
fn req(id: u32, action: Action) -> Request {
    Request { id, action }
}
fn list() -> Action {
    Action::ListSessions {
        snapshot_id: None,
        offset: 0,
        limit: 30,
        summaries: true,
    }
}
fn run(h: &mut Helper, action: Action) -> std::result::Result<Event, Code> {
    h.run(req(2, action), &task(), |_| panic!("unexpected chunk"))
}
fn first(h: &mut Helper) -> (String, String, Summary) {
    let Event::Page {
        total: 1, items, ..
    } = run(h, list()).unwrap()
    else {
        panic!()
    };
    let Item::Available {
        key,
        revision,
        summary: Some(s),
        ..
    } = items.into_iter().next().unwrap()
    else {
        panic!()
    };
    (key, revision, s)
}
fn read(key: String, revision: String) -> Request {
    req(
        3,
        Action::ReadSession {
            snapshot_id: "s2".into(),
            session_key: key,
            expected_revision: revision,
        },
    )
}

#[test]
fn shared_projection_and_byte_exact_detail() {
    let (_d, mut h) = fixture();
    let (key, rev, s) = first(&mut h);
    let mut bytes = Vec::new();
    let result = h
        .run(read(key.clone(), rev), &task(), |event| {
            let Event::Chunk { offset, data } = event else {
                panic!()
            };
            assert_eq!(offset as usize, bytes.len());
            bytes.extend(STANDARD.decode(data).unwrap());
            Ok(())
        })
        .unwrap();
    assert!(matches!(result, Event::Complete { .. }));
    assert_eq!(bytes, contract::RECORD.as_bytes());
    let summary = codex::scan_summary(bytes.as_slice(), "");
    let agent = s.agent.as_ref().unwrap();
    assert_eq!(agent.parent_session_id.as_deref(), Some("parent"));
    assert_eq!(agent.nickname.as_deref(), Some("Mint"));
    assert_eq!(
        (&s.session_id, &s.cwd, &s.preview),
        (&summary.session_id, &summary.cwd, &summary.preview)
    );
    let item = codex::list_item(summary, key.clone(), String::new(), "0".into(), false);
    let rows = codex::rows(contract::RECORD)
        .collect::<std::result::Result<Vec<_>, _>>()
        .unwrap();
    contract::assert_projection(&item, &codex::detail(&rows, &key, "", String::new()));
}

#[test]
fn batch_preserves_order_and_reports_unknown_and_changed() {
    let (d, mut h) = fixture();
    let (key, _, _) = first(&mut h);
    fs::remove_file(d.path().join("合成.jsonl")).unwrap();
    let result = run(
        &mut h,
        Action::BatchSummary {
            snapshot_id: "s2".into(),
            keys: vec!["0".repeat(64), key],
        },
    )
    .unwrap();
    let Event::Summaries { items, .. } = result else {
        panic!()
    };
    assert!(matches!(
        items.as_slice(),
        [
            Item::Unavailable {
                code: Code::UnknownSession,
                ..
            },
            Item::Unavailable {
                code: Code::SessionChanged,
                ..
            }
        ]
    ));
}

#[test]
fn new_scan_expires_old_keys() {
    let (_d, mut h) = fixture();
    let (key, rev, _) = first(&mut h);
    h.run(req(4, list()), &task(), |_| unreachable!()).unwrap();
    assert_eq!(
        h.run(read(key, rev), &task(), |_| unreachable!()).err(),
        Some(Code::StaleSnapshot)
    );
}

#[test]
fn detects_replacement_before_and_during_read() {
    let (d, mut h) = fixture();
    let path = d.path().join("合成.jsonl");
    let (key, rev, _) = first(&mut h);
    assert_eq!(
        h.run(
            read(key.clone(), "wrong".into()),
            &task(),
            |_| unreachable!()
        )
        .err(),
        Some(Code::SessionChanged)
    );
    let change = h.run(read(key.clone(), rev.clone()), &task(), |_| {
        fs::write(&path, b"replaced").unwrap();
        Ok(())
    });
    assert_eq!(change.err(), Some(Code::SessionChanged));
    assert_eq!(
        h.run(read(key, rev), &task(), |_| unreachable!()).err(),
        Some(Code::SessionChanged)
    );
}

#[test]
fn ignores_non_recordings_and_paginates_stably() {
    let (d, mut h) = fixture();
    fs::create_dir(d.path().join("目录")).unwrap();
    fs::write(d.path().join("other.db"), b"ignored").unwrap();
    for n in 0..35 {
        fs::write(d.path().join(format!("目录/{n}.jsonl")), contract::RECORD).unwrap();
    }
    let mut keys = std::collections::HashSet::new();
    for offset in [0, 30] {
        let action = Action::ListSessions {
            snapshot_id: (offset != 0).then(|| "s2".into()),
            offset,
            limit: 30,
            summaries: false,
        };
        let Event::Page {
            total: 36, items, ..
        } = run(&mut h, action).unwrap()
        else {
            panic!()
        };
        for item in items {
            let Item::Available {
                key, summary: None, ..
            } = item
            else {
                panic!()
            };
            assert!(keys.insert(key));
        }
    }
    assert_eq!(keys.len(), 36);
}

#[test]
fn oversized_detail_rejected_before_loading() {
    let (d, mut h) = fixture();
    fs::File::create(d.path().join("合成.jsonl"))
        .unwrap()
        .set_len(MAX_DETAIL as u64 + 1)
        .unwrap();
    let Event::Page { items, .. } = run(
        &mut h,
        Action::ListSessions {
            snapshot_id: None,
            offset: 0,
            limit: 1,
            summaries: false,
        },
    )
    .unwrap() else {
        panic!()
    };
    let Item::Available { key, revision, .. } = items.into_iter().next().unwrap() else {
        panic!()
    };
    assert_eq!(
        h.run(read(key, revision), &task(), |_| unreachable!())
            .err(),
        Some(Code::Limit)
    );
}

#[test]
fn malformed_tail_never_completes() {
    let (d, mut h) = fixture();
    fs::write(
        d.path().join("合成.jsonl"),
        format!("{}\n{{", contract::RECORD),
    )
    .unwrap();
    let (key, rev, _) = first(&mut h);
    assert_eq!(
        h.run(read(key, rev), &task(), |_| unreachable!()).err(),
        Some(Code::InvalidRecording)
    );
}

#[test]
fn deadline_and_cancel_interrupt_work() {
    let (d, mut h) = fixture();
    let mut t = task();
    t.deadline = Instant::now();
    assert_eq!(
        h.run(req(1, list()), &t, |_| unreachable!()).err(),
        Some(Code::Timeout)
    );
    fs::write(
        d.path().join("合成.jsonl"),
        format!("{}\n{}", contract::RECORD, " ".repeat(MAX_CHUNK)),
    )
    .unwrap();
    let (key, rev, _) = first(&mut h);
    let t = task();
    let mut sent = 0;
    let result = h.run(read(key, rev), &t, |_| {
        sent += 1;
        t.cancel.store(true, Ordering::Release);
        Ok(())
    });
    assert_eq!(result.err(), Some(Code::Cancelled));
    assert_eq!(sent, 1);
}

#[test]
fn rejects_relative_root_and_deep_tree() {
    assert!(Root::new(".".into()).is_err());
    let (d, mut h) = fixture();
    let nested = d.path().join("x/".repeat(17));
    fs::create_dir_all(nested).unwrap();
    assert_eq!(run(&mut h, list()).err(), Some(Code::Limit));
}

struct Pipe(mpsc::Receiver<Vec<u8>>, io::Cursor<Vec<u8>>);
impl Read for Pipe {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        if self.1.position() == self.1.get_ref().len() as u64 {
            let Ok(data) = self.0.recv_timeout(Duration::from_secs(5)) else {
                return Ok(0);
            };
            self.1 = io::Cursor::new(data);
        }
        self.1.read(buf)
    }
}
struct Sink(mpsc::Sender<Vec<u8>>);
impl Write for Sink {
    fn write(&mut self, b: &[u8]) -> io::Result<usize> {
        self.0.send(b.to_vec()).unwrap();
        Ok(b.len())
    }
    fn flush(&mut self) -> io::Result<()> {
        Ok(())
    }
}

#[test]
fn stdio_round_trip_and_clean_eof() {
    let (d, _) = fixture();
    let root = d.path().to_owned();
    let (tx, rx) = mpsc::channel();
    let (out, mut incoming) = {
        let (a, b) = mpsc::channel();
        (Sink(a), Pipe(b, Default::default()))
    };
    let server = std::thread::spawn(move || server::serve(root, Pipe(rx, Default::default()), out));
    let mut p = Protocol::default();
    let mut call = |request| {
        tx.send(p.encode_request(&request).unwrap()).unwrap();
        p.read_reply(&mut incoming).unwrap().unwrap().event
    };
    assert!(matches!(
        call(req(
            1,
            Action::Hello {
                protocol: Versions { min: 1, max: 1 },
                client_version: "test".into()
            }
        )),
        Event::Hello { .. }
    ));
    let Event::Page { items, .. } = call(req(2, list())) else {
        panic!()
    };
    let Item::Available { key, revision, .. } = items.into_iter().next().unwrap() else {
        panic!()
    };
    assert!(matches!(call(read(key, revision)), Event::Chunk { .. }));
    assert!(matches!(
        p.read_reply(&mut incoming).unwrap().unwrap().event,
        Event::Complete { .. }
    ));
    drop(tx);
    server.join().unwrap().unwrap();
}

#[cfg(target_os = "linux")]
#[test]
fn refuses_symlink_hardlink_and_revoked_permissions() {
    use std::os::unix::fs::{symlink, PermissionsExt};
    let (d, mut h) = fixture();
    let path = d.path().join("合成.jsonl");
    let link = d.path().join("link.jsonl");
    symlink(&path, &link).unwrap();
    assert_eq!(run(&mut h, list()).err(), Some(Code::UnsafePath));
    fs::remove_file(&link).unwrap();
    fs::hard_link(&path, &link).unwrap();
    let Event::Page { items, .. } = run(&mut h, list()).unwrap() else {
        panic!()
    };
    assert!(items.iter().all(|item| matches!(
        item,
        Item::Unavailable {
            code: Code::UnsafePath,
            ..
        }
    )));
    fs::remove_file(&link).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o000)).unwrap();
    if fs::File::open(&path).is_err() {
        let Event::Page { items, .. } = run(&mut h, list()).unwrap() else {
            panic!()
        };
        assert!(matches!(
            items[0],
            Item::Unavailable {
                code: Code::PermissionDenied,
                ..
            }
        ));
    }
}
