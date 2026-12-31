use super::*;
use crate::{database, session_service, settings::AppSettings};
use std::io::Write;

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("mf-zstd-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        fs::create_dir(root.join("sessions")).unwrap();
        Self(root)
    }
    fn path(&self) -> PathBuf {
        self.0.join("sessions/a.jsonl.zst")
    }
    fn platform(&self) -> CodexPlatform {
        CodexPlatform::new(self.0.clone(), None)
    }
    fn write(&self, text: &str) -> String {
        fs::write(
            self.path(),
            zstd::stream::encode_all(text.as_bytes(), 1).unwrap(),
        )
        .unwrap();
        encode_path_key(&self.path())
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn packed_projection_preserves_cross_frame_mirrors_and_tools() {
    let f = Fixture::new();
    let raw = contract::RECORD.as_bytes();
    let cut = raw.iter().position(|b| *b >= 128).unwrap() + 1;
    let mut bytes = zstd::stream::encode_all(&raw[..cut], 1).unwrap();
    bytes.extend(zstd::stream::encode_all(&raw[cut..], 1).unwrap());
    fs::write(f.path(), &bytes).unwrap();
    let platform = f.platform();
    let item = platform
        .list_sessions(&HashMap::new(), None, 0)
        .items
        .remove(0);
    let detail = platform
        .get_session_detail(&item.session_key, &HashMap::new())
        .unwrap();
    contract::assert_projection(&item, &detail);
    assert!(item.session_key.ends_with("/a.jsonl"));
    assert!(!platform.indexable_session(&item.session_key));
    assert_eq!(detail.blocks[0].source_meta["compressed"], true);
    assert_eq!(item.source_label, "Zstd");
    assert!(item.editable && detail.commands.is_empty());
    assert!(detail.blocks.iter().any(|b| b.editable && packed_write::is_target(&b.edit_target)));
    assert!(platform.matches_query(&item.session_key, "检查盆土"));
    assert!(platform
        .update_message(&format!("{}::1::0::text", item.session_key), "bad")
        .is_err());
    assert_eq!(fs::read(f.path()).unwrap(), bytes);
    assert_eq!(fs::read_dir(f.path().parent().unwrap()).unwrap().count(), 1);
}

#[test]
fn plain_wins_and_stale_keys_cannot_switch_format() {
    let f = Fixture::new();
    let packed = f.write(contract::RECORD);
    let plain = f.path().with_extension("");
    fs::write(&plain, contract::RECORD).unwrap();
    let adapter = f.platform();
    let entries = adapter.list_sessions(&HashMap::new(), None, 0);
    assert_eq!(entries.total, 1);
    assert!(entries.items[0].editable);
    assert!(adapter
        .get_session_detail(&packed, &HashMap::new())
        .is_err());
    fs::remove_file(plain).unwrap();
    assert!(adapter
        .update_message(
            &format!("{}::1::0::text", entries.items[0].session_key),
            "bad"
        )
        .is_err());
    assert!(adapter.get_session_detail(&packed, &HashMap::new()).is_ok());
}

#[test]
fn stable_key_survives_compression_and_refuses_stale_plain_writes() {
    let f = Fixture::new();
    let plain = f.path().with_extension("");
    fs::write(&plain, contract::RECORD).unwrap();
    let platform = f.platform();
    let key = platform.list_session_keys().unwrap()[0].key.clone();
    let aliases = HashMap::from([(key.clone(), "Pinned".to_owned())]);
    let old = platform.get_session_detail(&key, &aliases).unwrap();
    let target = &old.blocks.iter().find(|b| b.editable).unwrap().edit_target;
    f.write(contract::RECORD);
    fs::remove_file(&plain).unwrap();
    let bytes = fs::read(f.path()).unwrap();
    assert_eq!(platform.list_session_keys().unwrap()[0].key, key);
    assert_eq!(platform.get_session_detail(&key, &aliases).unwrap().alias_title, "Pinned");
    assert!(platform.update_message(target, "bad").is_err());
    assert_eq!(fs::read(f.path()).unwrap(), bytes);
    fs::write(&plain, contract::RECORD).unwrap();
    assert!(platform.indexable_session(&key));
    assert_eq!(platform.list_session_keys().unwrap().len(), 1);
}

#[test]
fn empty_probe_keeps_unknown_corrupt_and_nonempty_sessions() {
    let f = Fixture::new();
    let a = f.platform();
    for (name, data, empty) in [
        ("meta", r#"{"type":"session_meta","payload":{"id":"a"}}"#, true),
        ("broken", "{", false),
        ("unknown", r#"{"type":"new_event"}"#, false),
        ("normal", contract::RECORD, false),
    ] {
        let path = f.0.join("sessions").join(format!("{name}.jsonl"));
        fs::write(&path, data).unwrap();
        assert_eq!(a.is_empty_session(&encode_path_key(&path)), empty);
    }
}

#[test]
fn damaged_frame_and_oversize_line_never_return_partial_detail() {
    let f = Fixture::new();
    let key = f.write(contract::RECORD);
    let mut bytes = fs::read(f.path()).unwrap();
    bytes.pop();
    fs::write(f.path(), bytes).unwrap();
    let adapter = f.platform();
    assert!(adapter.get_session_detail(&key, &HashMap::new()).is_err());
    assert!(!adapter.matches_query(&key, "薄荷"));
    let mut writer = zstd::stream::write::Encoder::new(File::create(f.path()).unwrap(), 1).unwrap();
    for _ in 0..17 {
        writer.write_all(&vec![b'x'; 1024 * 1024]).unwrap();
    }
    writer.finish().unwrap();
    assert!(adapter
        .get_session_detail(&key, &HashMap::new())
        .unwrap_err()
        .contains("limit"));
}

#[test]
fn service_search_archive_and_write_guards() {
    let f = Fixture::new();
    let text = |i: &str| {
        format!(
            r#"{{"type":"event_msg","payload":{{"type":"user_message","message":"{}"}}}}"#,
            i
        )
    };
    let key = f.write(&[text("head"), text(&"x".repeat(300000)), text("late-hit")].join("\n"));
    let saved = fs::read(f.path()).unwrap();
    let archive = f.0.join("archived_sessions");
    fs::create_dir(&archive).unwrap();
    fs::write(archive.join("a.jsonl.zst"), &saved).unwrap();
    let path = f.0.join("db.sqlite");
    let db = database::DbState::new(path.to_str().unwrap()).unwrap();
    database::init_tables(&db.conn.lock().unwrap()).unwrap();
    let settings = AppSettings {
        codex_home: Some(f.0.to_string_lossy().into_owned()),
        ..Default::default()
    };

    for archived in [false, true] {
        let page = session_service::session_list(
            &db,
            &settings,
            "codex",
            Some("late-hit"),
            None,
            0,
            archived,
        )
        .unwrap();
        assert_eq!(page.total, 1);
        assert_eq!(
            page.items[0].session_key.contains("archived_sessions"),
            archived
        );
        assert_eq!(page.items[0].editable, !archived);
    }
    let target = format!("{key}::0");
    assert!(session_service::session_edit_message(
        &db, &settings, "codex", &target, "new", &key, None
    )
    .is_err());
    let erase = session_service::EraseTarget {
        edit_target: target.clone(),
        expected_content: "head".into(),
    };
    assert!(
        session_service::session_erase_messages(&db, &settings, "codex", &key, &[erase]).is_err()
    );
    database::insert_edit_log(&db.conn, "codex", &key, &target, "old", "head").unwrap();
    let id = db.conn.lock().unwrap().last_insert_rowid();
    assert!(session_service::session_restore_message(&db, &settings, "codex", id, &key).is_err());
    assert_eq!(fs::read(f.path()).unwrap(), saved);
}

#[test]
fn cancellation_and_replacement_stop_both_passes() {
    let f = Fixture::new();
    let key = f.write(contract::RECORD);
    let adapter = f.platform();
    let calls = std::cell::Cell::new(0);
    let cancelled = || {
        calls.set(calls.get() + 1);
        calls.get() > contract::RECORD.lines().count()
    };
    assert!(adapter
        .read_selection(&key, &HashMap::new(), &cancelled)
        .unwrap_err()
        .contains("Selection changed"));
    let replaced = std::cell::Cell::new(false);
    let change = || {
        if !replaced.replace(true) {
            fs::write(f.path().with_extension(""), contract::RECORD).unwrap();
        }
        false
    };
    assert!(adapter
        .read_selection(&key, &HashMap::new(), &change)
        .is_err());
}

#[test]
#[ignore = "explicit local 350 MiB streaming stress test"]
fn large_packed_recording() {
    let f = Fixture::new();
    let mut writer = zstd::stream::write::Encoder::new(File::create(f.path()).unwrap(), 1).unwrap();
    let pad = format!(
        "{{\"type\":\"turn_context\",\"payload\":{{\"padding\":\"{}\"}}}}\n",
        "x".repeat(1024 * 1024)
    );
    for _ in 0..350 {
        writer.write_all(pad.as_bytes()).unwrap();
    }
    writer.write_all(contract::RECORD.as_bytes()).unwrap();
    writer.finish().unwrap();
    let adapter = f.platform();
    let key = encode_path_key(&f.path());
    let detail = adapter.get_session_detail(&key, &HashMap::new()).unwrap();
    assert_eq!(detail.blocks.len(), 3);
    assert!(adapter.matches_query(&key, "检查盆土"));
}
