use super::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use std::io::{self, Read};

const ALL: Capabilities = Capabilities {
    inventory: true,
    batch_summary: true,
    read_detail: true,
};
fn hello() -> Request {
    Request {
        id: 1,
        action: Action::Hello {
            protocol: Versions { min: 1, max: 2 },
            client_version: "4.0.0-beta.1".into(),
        },
    }
}
fn welcome(capabilities: Capabilities) -> Reply {
    Reply {
        id: 1,
        event: Event::Hello {
            protocol: 1,
            helper_version: "0.1.0".into(),
            capabilities,
        },
    }
}
fn ready() -> Protocol {
    let mut p = Protocol::default();
    p.encode_request(&hello()).unwrap();
    p.encode_reply(&welcome(ALL)).unwrap();
    p
}
fn list(id: u32) -> Request {
    Request {
        id,
        action: Action::ListSessions {
            snapshot_id: None,
            offset: 0,
            limit: 30,
            summaries: true,
        },
    }
}
fn detail(id: u32) -> Request {
    Request {
        id,
        action: Action::ReadSession {
            snapshot_id: "s1".into(),
            session_key: "a".repeat(64),
            expected_revision: "r1".into(),
        },
    }
}
fn wire(bytes: &[u8]) -> Vec<u8> {
    [(bytes.len() as u32).to_be_bytes().as_slice(), bytes].concat()
}
fn reply(id: u32, event: Event) -> Reply {
    Reply { id, event }
}
fn chunk(offset: u32, data: &[u8]) -> Reply {
    reply(
        2,
        Event::Chunk {
            offset,
            data: STANDARD.encode(data),
        },
    )
}
fn complete(size: u32, revision: &str) -> Reply {
    reply(
        2,
        Event::Complete {
            size,
            revision: revision.into(),
        },
    )
}
fn row() -> Item {
    Item::Available {
        key: "a".repeat(64),
        revision: "r1".into(),
        relative_path: "2026/示例.jsonl".into(),
        size: 100,
        modified_ns: 42,
        summary: Some(Summary {
            session_id: "one".into(),
            cwd: "/工作/🚀".into(),
            preview: "你好".into(),
            agent: None,
            prefix_length: 100,
            prefix_sha256: "0".repeat(64),
        }),
    }
}
fn page(rows: Vec<Item>) -> Reply {
    reply(
        2,
        Event::Page {
            snapshot_id: "s1".into(),
            total: rows.len() as u32,
            skipped_directories: 0,
            items: rows,
        },
    )
}

struct Slow<'a>(&'a [u8]);
impl Read for Slow<'_> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        self.0.read(&mut buf[..1])
    }
}

#[test]
fn golden_handshake_and_fragmented_frames() {
    let mut client = Protocol::default();
    let mut helper = Protocol::default();
    let first = client.encode_request(&hello()).unwrap();
    assert_eq!(first,wire(br#"{"id":1,"action":{"op":"hello","protocol":{"min":1,"max":2},"clientVersion":"4.0.0-beta.1"}}"#));
    helper.read_request(Slow(&first)).unwrap().unwrap();
    let second = helper.encode_reply(&welcome(ALL)).unwrap();
    client.read_reply(Slow(&second)).unwrap().unwrap();
    assert_eq!(client.capabilities(), Some(ALL));
    let request = client.encode_request(&list(2)).unwrap();
    helper.read_request(request.as_slice()).unwrap().unwrap();
    let response = helper.encode_reply(&page(vec![row()])).unwrap();
    let data = client.read_reply(Slow(&response)).unwrap().unwrap();
    assert_eq!(
        serde_json::to_value(data).unwrap()["event"]["items"][0]["summary"]["preview"],
        "你好"
    );
}

#[test]
fn reads_coalesced_frames_without_consuming_next_header() {
    let mut p = ready();
    let mut peer = ready();
    let data = [
        p.encode_request(&list(2)).unwrap(),
        p.encode_request(&detail(3)).unwrap(),
    ]
    .concat();
    let mut input = data.as_slice();
    for id in [2, 3] {
        assert_eq!(peer.read_request(&mut input).unwrap().unwrap().id, id);
    }
    assert!(peer.read_request(input).unwrap().is_none());
    assert_eq!(p.read_reply(input).err(), Some(Error::Truncated));
}

#[test]
fn rejects_any_truncation_and_oversized_headers() {
    let msg = Protocol::default().encode_request(&hello()).unwrap();
    for end in 1..msg.len() {
        assert_eq!(
            Protocol::default().read_request(&msg[..end]).err(),
            Some(Error::Truncated)
        );
    }
    for n in [0, MAX_REQUEST as u32 + 1, u32::MAX] {
        assert_eq!(
            ready().read_request(n.to_be_bytes().as_slice()).err(),
            Some(Error::Length)
        );
    }
    assert_eq!(
        ready()
            .read_reply(((MAX_REPLY + 1) as u32).to_be_bytes().as_slice())
            .err(),
        Some(Error::Length)
    );
}

#[test]
fn malformed_or_privileged_input_never_exposes_payload() {
    for payload in [
        r#"{"id":2,"action":{"op":"exec","command":"secret"}}"#,
        r#"{"id":2,"action":{"op":"edit"}}"#,
        r#"{"id":2,"action":{"op":"listSessions","offset":0,"limit":1,"summaries":true,"path":"secret"}}"#,
        r#"{"id":1,"action":{"op":"cancel","path":"secret"}}"#,
        r#"{"id":2,"id":3,"action":{"op":"cancel"}}"#,
        r#"{"id":2,"action":{"op":"hello","op":"cancel"}}"#,
        r#"{"id":1,"action":{"op":"cancel"}}{}"#,
        "secret",
    ] {
        let err = ready()
            .read_request(wire(payload.as_bytes()).as_slice())
            .err()
            .expect("rejected");
        assert!(!err.to_string().contains("secret"));
    }
    assert_eq!(
        ready().read_request(wire(&[0xff]).as_slice()).err(),
        Some(Error::Invalid)
    );
}

#[test]
fn bounded_serialization_is_atomic() {
    let mut p = ready();
    let mut req = detail(2);
    if let Action::ReadSession { session_key, .. } = &mut req.action {
        *session_key = "x".repeat(MAX_REQUEST);
    }
    assert_eq!(p.encode_request(&req), Err(Error::Length));
    p.encode_request(&detail(2)).unwrap();
    assert_eq!(
        p.encode_reply(&chunk(0, &vec![0; MAX_REPLY])),
        Err(Error::Length)
    );
    p.encode_reply(&chunk(0, b"ok")).unwrap();
}

#[test]
fn hello_is_mandatory_unique_and_versioned() {
    let mut p = Protocol::default();
    assert_eq!(p.encode_request(&list(1)), Err(Error::State));
    assert_eq!(Versions { min: 2, max: 3 }.negotiate(), Err(Error::Version));
    assert_eq!(Versions { min: 2, max: 1 }.negotiate(), Err(Error::Invalid));
    p.encode_request(&hello()).unwrap();
    assert_eq!(p.encode_request(&list(2)), Err(Error::State));
    let mut bad = welcome(ALL);
    if let Event::Hello { protocol, .. } = &mut bad.event {
        *protocol = 2;
    }
    assert_eq!(p.encode_reply(&bad), Err(Error::Version));
    p.encode_reply(&welcome(ALL)).unwrap();
    assert_eq!(
        p.encode_request(&Request { id: 2, ..hello() }),
        Err(Error::State)
    );
}

#[test]
fn capabilities_gate_reads() {
    let mut p = Protocol::default();
    p.encode_request(&hello()).unwrap();
    p.encode_reply(&welcome(Capabilities {
        read_detail: false,
        batch_summary: false,
        ..ALL
    }))
    .unwrap();
    assert_eq!(p.encode_request(&detail(2)), Err(Error::Unsupported));
    assert_eq!(p.encode_request(&list(2)), Err(Error::Unsupported));
    let mut inventory = list(2);
    if let Action::ListSessions { summaries, .. } = &mut inventory.action {
        *summaries = false;
    }
    p.encode_request(&inventory).unwrap();
}

#[test]
fn pages_reject_invalid_limits_offsets_and_stale_snapshots() {
    for (offset, limit) in [(0, 0), (0, 101), (1, 1), (MAX_FILES, 1)] {
        let req = Request {
            id: 2,
            action: Action::ListSessions {
                snapshot_id: None,
                offset,
                limit,
                summaries: false,
            },
        };
        assert_eq!(ready().encode_request(&req), Err(Error::Invalid));
    }
    let mut p = ready();
    p.encode_request(&Request {
        id: 2,
        action: Action::ListSessions {
            snapshot_id: Some("s2".into()),
            offset: 0,
            limit: 1,
            summaries: true,
        },
    })
    .unwrap();
    assert_eq!(p.encode_reply(&page(vec![row()])), Err(Error::Invalid));
}

#[test]
fn rejects_unsafe_paths_and_duplicate_keys() {
    let mut p = ready();
    p.encode_request(&list(2)).unwrap();
    for path in [
        "../x.jsonl",
        "/x.jsonl",
        "a//x.jsonl",
        "a\\x.jsonl",
        "C:x.jsonl",
        "a/\0x.jsonl",
        "x.db",
    ] {
        let mut item = row();
        if let Item::Available { relative_path, .. } = &mut item {
            *relative_path = path.into();
        }
        assert_eq!(p.encode_reply(&page(vec![item])), Err(Error::Invalid));
    }
    assert_eq!(
        p.encode_reply(&page(vec![row(), row()])),
        Err(Error::Invalid)
    );
    p.encode_reply(&page(vec![])).unwrap();
}

#[test]
fn batch_requires_exact_order_even_for_denied_items() {
    let batch = |keys| Request {
        id: 2,
        action: Action::BatchSummary {
            keys,
            snapshot_id: "s1".into(),
        },
    };
    let a = "a".repeat(64);
    let b = "b".repeat(64);
    let mut p = ready();
    for bad in [vec![], vec![a.clone(), a.clone()], vec!["../x".into()]] {
        assert_eq!(p.encode_request(&batch(bad)), Err(Error::Invalid));
    }
    p.encode_request(&batch(vec![a, b.clone()])).unwrap();
    let denied = || Item::Unavailable {
        key: b.clone(),
        code: Code::PermissionDenied,
    };
    let batch_reply = |items| {
        reply(
            2,
            Event::Summaries {
                snapshot_id: "s1".into(),
                items,
            },
        )
    };
    assert_eq!(
        p.encode_reply(&batch_reply(vec![denied(), row()])),
        Err(Error::Invalid)
    );
    p.encode_reply(&batch_reply(vec![row(), denied()])).unwrap();
}

#[test]
fn interleaving_and_cancel_races_do_not_reuse_ids() {
    let mut p = ready();
    p.encode_request(&detail(2)).unwrap();
    p.encode_request(&list(3)).unwrap();
    assert_eq!(p.encode_request(&list(4)), Err(Error::Busy));
    let cancel = Request {
        id: 2,
        action: Action::Cancel {},
    };
    p.encode_request(&cancel).unwrap();
    p.encode_reply(&reply(3, Event::Progress { done: 1, total: 3 }))
        .unwrap();
    assert_eq!(
        p.encode_reply(&reply(3, Event::Progress { done: 0, total: 3 })),
        Err(Error::Invalid)
    );
    let terminal = reply(
        2,
        Event::Error {
            code: Code::Cancelled,
        },
    );
    p.encode_reply(&terminal).unwrap();
    p.encode_request(&cancel).unwrap();
    assert_eq!(p.encode_reply(&terminal), Err(Error::State));
    assert_eq!(p.encode_request(&detail(2)), Err(Error::State));
    p.encode_request(&list(4)).unwrap();
}

#[test]
fn stream_requires_contiguous_bytes_and_matching_revision() {
    let mut p = ready();
    p.encode_request(&detail(2)).unwrap();
    assert_eq!(p.encode_reply(&page(vec![])), Err(Error::State));
    assert_eq!(p.encode_reply(&chunk(1, b"x")), Err(Error::Invalid));
    p.encode_reply(&chunk(0, &[0xf0, 0x9f])).unwrap();
    p.encode_reply(&chunk(2, &[0x9a, 0x80])).unwrap();
    assert_eq!(p.encode_reply(&complete(3, "r1")), Err(Error::Invalid));
    assert_eq!(p.encode_reply(&complete(4, "r2")), Err(Error::Invalid));
    p.encode_reply(&complete(4, "r1")).unwrap();
    assert_eq!(p.encode_reply(&chunk(4, b"x")), Err(Error::State));
}

#[test]
fn stream_limits_apply_to_decoded_size() {
    let mut p = ready();
    p.encode_request(&detail(2)).unwrap();
    assert_eq!(
        p.encode_reply(&chunk(0, &vec![0; MAX_CHUNK + 1])),
        Err(Error::Invalid)
    );
    let bytes = vec![42; MAX_CHUNK];
    for offset in (0..MAX_DETAIL).step_by(MAX_CHUNK) {
        p.encode_reply(&chunk(offset, &bytes)).unwrap();
    }
    assert_eq!(
        p.encode_reply(&chunk(MAX_DETAIL, b"x")),
        Err(Error::Invalid)
    );
    p.encode_reply(&complete(MAX_DETAIL, "r1")).unwrap();
}

#[test]
fn incompatible_peer_can_receive_only_version_refusal() {
    let mut client = Protocol::default();
    let mut helper = Protocol::default();
    let mut req = hello();
    if let Action::Hello { protocol, .. } = &mut req.action {
        *protocol = Versions { min: 2, max: 3 };
    }
    let encoded = client.encode_request(&req).unwrap();
    helper.read_request(encoded.as_slice()).unwrap();
    assert_eq!(helper.encode_reply(&welcome(ALL)), Err(Error::Version));
    let refusal = helper
        .encode_reply(&reply(
            1,
            Event::Error {
                code: Code::UnsupportedVersion,
            },
        ))
        .unwrap();
    client.read_reply(refusal.as_slice()).unwrap();
    assert!(client.capabilities().is_none());
    assert_eq!(client.encode_request(&list(2)), Err(Error::State));
}

#[test]
fn invalid_summary_cannot_enter_cache() {
    for (cwd, id, len) in [
        ("x\n", "id", 1),
        ("x", "", 1),
        ("x", "id", 0),
        ("x", "id", 101),
    ] {
        let mut item = row();
        if let Item::Available {
            summary: Some(s), ..
        } = &mut item
        {
            s.cwd = cwd.into();
            s.session_id = id.into();
            s.prefix_length = len;
        }
        let mut p = ready();
        p.encode_request(&list(2)).unwrap();
        let data = frame::encode(&page(vec![item]), MAX_REPLY).unwrap();
        assert_eq!(p.read_reply(data.as_slice()).err(), Some(Error::Invalid));
    }
}

#[test]
fn rejects_untrusted_event_fields_and_invalid_base64() {
    let mut p = ready();
    p.encode_request(&detail(2)).unwrap();
    for input in [
        r#"{"id":2,"event":{"type":"error","code":"INTERNAL","message":"secret"}}"#,
        r#"{"id":2,"event":{"type":"chunk","offset":0,"data":"!"}}"#,
        r#"{"id":2,"event":{"type":"chunk","offset":0,"data":""}}"#,
        r#"[2,{"type":"complete","size":0,"revision":"r1"}]"#,
    ] {
        assert_eq!(
            p.read_reply(wire(input.as_bytes()).as_slice()).err(),
            Some(Error::Invalid)
        );
    }
}

#[test]
fn aborted_stream_cannot_be_completed() {
    let mut client = ready();
    let mut helper = ready();
    let request = client.encode_request(&detail(2)).unwrap();
    helper.read_request(request.as_slice()).unwrap();
    let part = helper.encode_reply(&chunk(0, b"partial")).unwrap();
    client.read_reply(part.as_slice()).unwrap();
    let cancel = client
        .encode_request(&Request {
            id: 2,
            action: Action::Cancel {},
        })
        .unwrap();
    helper.read_request(cancel.as_slice()).unwrap();
    let error = helper
        .encode_reply(&reply(
            2,
            Event::Error {
                code: Code::Cancelled,
            },
        ))
        .unwrap();
    client.read_reply(error.as_slice()).unwrap();
    assert_eq!(helper.encode_reply(&complete(7, "r1")), Err(Error::State));
    assert_eq!(client.read_reply(part.as_slice()).err(), Some(Error::State));
}
