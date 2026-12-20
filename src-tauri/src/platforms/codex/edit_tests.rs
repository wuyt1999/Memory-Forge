use super::*;
use crate::{database, session_service as service, settings::AppSettings};
use serde_json::json;

struct Home(PathBuf);

impl Home {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("mf-p55-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        fs::create_dir(path.join("sessions")).unwrap();
        Self(path)
    }

    fn settings(&self) -> AppSettings {
        AppSettings {
            codex_home: Some(self.0.to_string_lossy().into_owned()),
            ..Default::default()
        }
    }
}

impl Drop for Home {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn db() -> database::DbState {
    let db = database::DbState::new(":memory:").unwrap();
    database::init_tables(&db.conn.lock().unwrap()).unwrap();
    db
}

fn pair(text: &str) -> String {
    let primary = json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":text}]}});
    let event = json!({"type":"event_msg","payload":{"type":"user_message","message":text}});
    format!("{primary}\r\n{event}\r\n")
}

#[test]
fn older_restore_cannot_overwrite_a_later_edit_and_erasure_is_reversible() {
    let h = Home::new();
    let db = db();
    let settings = h.settings();
    let path = h.0.join("sessions/test.jsonl");
    let key = encode_path_key(&path);
    let target = format!("{key}::0::0::text");
    let original = pair("original");
    fs::write(&path, &original).unwrap();
    let edit = |old: &str, new: &str| {
        service::session_edit_message(&db, &settings, "codex", &target, new, &key, Some(old))
    };
    let restore = |id| service::session_restore_message(&db, &settings, "codex", id, &key);
    let logs = || service::session_edit_log(&db, "codex", &key).unwrap();
    edit("original", "second").unwrap();
    let first = logs()[0].id;
    edit("second", "third").unwrap();
    let second = logs()[0].id;
    assert!(restore(first).is_err());
    assert_eq!(logs().len(), 2);
    assert_eq!(fs::read_to_string(&path).unwrap(), pair("third"));
    restore(second).unwrap();
    restore(first).unwrap();
    edit("original", "").unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), pair(""));
    restore(logs()[0].id).unwrap();
    assert_eq!(fs::read_to_string(&path).unwrap(), original);
}

#[test]
fn repeated_questions_and_long_unrelated_lines_survive_a_variable_width_edit() {
    let h = Home::new();
    let path = h.0.join("sessions/test.jsonl");
    let suffix = format!(
        "bad json\r\n\r\n{}",
        json!({"payload":{"type":"other","data":"长".repeat(300_000)}})
    );
    let old = pair("继续");
    let second = old.lines().next().unwrap();
    let unpaired = format!("{old}{second}");
    fs::write(&path, &unpaired).unwrap();
    let target = format!("{}::2::0::text", encode_path_key(&path));
    CodexPlatform::new(h.0.clone(), None)
        .update_message(&target, "new")
        .unwrap();
    assert_eq!(
        fs::read_to_string(&path).unwrap(),
        format!("{old}{}", second.replace("继续", "new"))
    );
    let new = pair("改成更长的内容 🌱\n第二行");
    let platform = CodexPlatform::new(h.0.clone(), None);
    let key = encode_path_key(&path);
    for (line, expected) in [
        (0, format!("{new}{old}{suffix}")),
        (2, format!("{old}{new}{suffix}")),
    ] {
        let input = format!("{old}{old}{suffix}");
        fs::write(&path, &input).unwrap();
        let target = format!("{key}::{line}::0::text");
        assert!(platform
            .update_message_checked(&target, "invalid", Some("stale"))
            .is_err());
        assert_eq!(fs::read_to_string(&path).unwrap(), input);
        platform
            .update_message_checked(&target, "改成更长的内容 🌱\n第二行", Some("继续"))
            .unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), expected);
        platform.update_message(&target, "继续").unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), input);
    }
}

#[test]
fn archive_and_invalid_targets_cannot_be_modified_even_from_a_log() {
    let h = Home::new();
    let db = db();
    let settings = h.settings();
    let platform = CodexPlatform::new(h.0.clone(), None);
    let path = h.0.join("sessions/thread.jsonl");
    let raw = pair("archived");
    fs::write(&path, &raw).unwrap();
    let key = encode_path_key(&path);
    for suffix in ["0", "0::0::type", "0::0::content", "1::0::text"] {
        assert!(platform
            .update_message(&format!("{key}::{suffix}"), "bad")
            .is_err());
    }
    let archive = h.0.join("archived_sessions");
    fs::create_dir(&archive).unwrap();
    let moved = archive.join("thread.jsonl");
    fs::rename(&path, &moved).unwrap();
    assert!(platform
        .update_message(&format!("{key}::0::0::text"), "bad")
        .is_err());
    let key = encode_path_key(&moved);
    let target = format!("{key}::0::0::text");
    assert!(platform.update_message(&target, "bad").is_err());
    database::insert_edit_log(&db.conn, "codex", &key, &target, "old", "archived").unwrap();
    let id = db.conn.lock().unwrap().last_insert_rowid();
    assert!(service::session_restore_message(&db, &settings, "codex", id, &key).is_err());
    assert_eq!(fs::read_to_string(moved).unwrap(), raw);
}

#[test]
fn missing_precondition_and_failed_log_insert_leave_original_bytes() {
    let h = Home::new();
    let db = db();
    let settings = h.settings();
    let path = h.0.join("sessions/failure.jsonl");
    let key = encode_path_key(&path);
    let target = format!("{key}::0::0::text");
    let original = pair("before");
    fs::write(&path, &original).unwrap();
    let edit = |expected| {
        service::session_edit_message(&db, &settings, "codex", &target, "after", &key, expected)
    };
    assert!(edit(None).is_err());
    db.conn.lock().unwrap().execute_batch(
        "CREATE TRIGGER deny_log BEFORE INSERT ON edit_log BEGIN SELECT RAISE(ABORT, 'test denial'); END;"
    ).unwrap();
    assert!(edit(Some("before")).unwrap_err().contains("test denial"));
    assert_eq!(fs::read_to_string(path).unwrap(), original);
    assert!(service::session_edit_log(&db, "codex", &key)
        .unwrap()
        .is_empty());
}

#[test]
fn summary_cannot_cross_a_turn_boundary() {
    let h = Home::new();
    let path = h.0.join("sessions/turn.jsonl");
    let rows = [
        json!({"payload":{"type":"message","role":"assistant","content":"ok"}}),
        json!({"payload":{"type":"task_started"}}),
        json!({"payload":{"type":"agent_message","message":"ok"}}),
        json!({"payload":{"type":"task_complete","last_agent_message":"ok"}}),
    ];
    let text = rows
        .iter()
        .map(Value::to_string)
        .collect::<Vec<_>>()
        .join("\n");
    fs::write(&path, &text).unwrap();
    let target = format!("{}::0::0::content", encode_path_key(&path));
    CodexPlatform::new(h.0.clone(), None)
        .update_message(&target, "changed")
        .unwrap();
    assert_eq!(
        fs::read_to_string(path).unwrap(),
        text.replacen("\"ok\"", "\"changed\"", 1)
    );
}

#[test]
fn only_messages_before_compaction_are_marked() {
    let h = Home::new();
    let path = h.0.join("sessions/context.jsonl");
    let boundary = json!({"type":"compacted","payload":{"message":"private summary"}});
    fs::write(
        &path,
        format!("{}{boundary}\n{}", pair("old"), pair("recent")),
    )
    .unwrap();
    let detail = CodexPlatform::new(h.0.clone(), None)
        .get_session_detail(&encode_path_key(&path), &HashMap::new())
        .unwrap();
    assert_eq!(detail.blocks.len(), 2);
    assert_eq!(detail.blocks[0].source_meta["beforeCompaction"], true);
    assert!(detail.blocks[1]
        .source_meta
        .get("beforeCompaction")
        .is_none());
    assert!(!detail.blocks[0]
        .source_meta
        .to_string()
        .contains("private summary"));
}
