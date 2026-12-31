use super::*;
use crate::{
    database::{self, DbState},
    session_service as service,
    settings::AppSettings,
};

struct Case {
    home: PathBuf,
    path: PathBuf,
    key: String,
    db: DbState,
    settings: AppSettings,
}
impl Drop for Case {
    fn drop(&mut self) {
        let db = std::mem::replace(&mut self.db, DbState::new(":memory:").unwrap());
        drop(db);
        let _ = fs::remove_dir_all(&self.home);
    }
}
impl Case {
    fn new() -> Self {
        let home = std::env::temp_dir().join(format!("mf-packed-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(home.join("sessions")).unwrap();
        let path = home.join("sessions/thread.jsonl.zst");
        let raw=concat!(
        "{\"type\":\"session_meta\",\"payload\":{\"id\":\"t\"}}\r\n",
        "{\"ordinal\":1,\"type\":\"response_item\",\"payload\":{\"type\":\"message\",\"role\":\"user\",\"content\":[{\"type\":\"input_text\",\"text\":\"old\\n\"}]}}\r\n",
        "{\"ordinal\":2,\"type\":\"event_msg\",\"payload\":{\"type\":\"user_message\",\"message\":\"old\\n\"}}\r\n",
        "{\"ordinal\":3,\"type\":\"event_msg\",\"payload\":{\"type\":\"agent_message\",\"message\":\"answer\"}}\r\n",
        "{\"ordinal\":4,\"type\":\"event_msg\",\"payload\":{\"type\":\"user_message\",\"message\":\"old\\n\"}}\r\n"
    );
        fs::write(&path, zstd::stream::encode_all(raw.as_bytes(), 1).unwrap()).unwrap();
        let key = encode_path_key(&path).trim_end_matches(".zst").to_owned();
        let db = DbState::new(home.join("forge.db").to_str().unwrap()).unwrap();
        database::init_tables(&db.conn.lock().unwrap()).unwrap();
        let settings = AppSettings {
            codex_home: Some(home.to_string_lossy().into_owned()),
            ..Default::default()
        };
        Self {
            home,
            path,
            key,
            db,
            settings,
        }
    }
    fn open(&self, name: &str) -> Connection {
        Connection::open(self.home.join(format!("{name}_1.sqlite"))).unwrap()
    }
    fn read(&self) -> SessionDetail {
        service::session_detail(&self.db, &self.settings, "codex", &self.key).unwrap()
    }
    fn edit(&self, index: usize, text: &str) -> Result<(), String> {
        let block = &self.read().blocks[index];
        service::session_edit_message(
            &self.db,
            &self.settings,
            "codex",
            &block.edit_target,
            text,
            &self.key,
            Some(&block.content),
        )
    }
    fn undo(&self, id: i64) -> Result<(), String> {
        service::session_restore_message(&self.db, &self.settings, "codex", id, &self.key)
    }
    fn logs(&self) -> Vec<database::EditLog> {
        service::session_edit_log(&self.db, "codex", &self.key).unwrap()
    }
    fn bytes(&self) -> Vec<u8> {
        fs::read(&self.path).unwrap()
    }
    fn raw(&self) -> String {
        let bytes = self.bytes();
        String::from_utf8(if is_packed(&self.path) {
            zstd::stream::decode_all(bytes.as_slice()).unwrap()
        } else { bytes }).unwrap()
    }
    fn recording(packed: bool) -> Self {
        let mut f = Self::new();
        if !packed {
            let raw = f.raw();
            fs::remove_file(&f.path).unwrap();
            f.path = f.path.with_extension("");
            fs::write(&f.path, raw).unwrap();
        }
        f
    }
    fn projections(&self) {
        let h = self.open("thread_history");
        h.execute_batch(r#"CREATE TABLE thread_items(thread_id TEXT,turn_id TEXT,item_id TEXT,rollout_ordinal INTEGER,item_type TEXT,item_json TEXT);
    INSERT INTO thread_items VALUES('t','a','1',2,'userMessage','{"content":[{"text":"old\n"}]}');
    INSERT INTO thread_items VALUES('t','b','2',4,'userMessage','{"content":[{"text":"old\n"}]}');
    CREATE TABLE thread_turns(thread_id TEXT,turn_id TEXT,rollout_byte_offset INTEGER,rollout_end_byte_offset INTEGER);
    CREATE TABLE thread_history_projection_state(thread_id TEXT,next_rollout_byte_offset INTEGER);"#).unwrap();
        h.execute(
            "INSERT INTO thread_turns VALUES('t','a',0,?1)",
            [self.raw().len()],
        )
        .unwrap();
        h.execute(
            "INSERT INTO thread_history_projection_state VALUES('t',?1)",
            [self.raw().len()],
        )
        .unwrap();
        let s = self.open("state");
        s.execute_batch("CREATE TABLE threads(id TEXT,rollout_path TEXT,title TEXT,preview TEXT,first_user_message TEXT,name TEXT)").unwrap();
        s.execute(
            "INSERT INTO threads VALUES('t',?1,'custom','old','old','manual')",
            [&self.key],
        )
        .unwrap();
    }
    fn summary(&self) -> String {
        self.open("state").query_row("SELECT preview FROM threads WHERE name='manual' AND title='custom' AND preview=first_user_message",[],|r|r.get(0)).unwrap()
    }
    fn verify_offsets(&self) {
        let h = self.open("thread_history");
        for sql in [
            "SELECT next_rollout_byte_offset FROM thread_history_projection_state",
            "SELECT rollout_end_byte_offset FROM thread_turns",
        ] {
            assert_eq!(
                h.query_row(sql, [], |r| r.get::<_, usize>(0)).unwrap(),
                self.raw().len()
            );
        }
    }
}

#[test]
fn packed_history_summary_and_byte_exact_undo() {
    let f = Case::new();
    f.projections();
    let original = f.bytes();
    f.edit(0, "新问题🌱\r\n").unwrap();
    assert_eq!(f.summary(), "新问题🌱");
    assert_eq!(f.raw().matches("新问题🌱").count(), 2);
    assert_eq!(f.raw().matches("old").count(), 1);
    assert!(!Path::new(&f.key).exists());
    f.verify_offsets();
    let h = f.open("thread_history");
    let item = |id| {
        h.query_row(
            "SELECT item_json FROM thread_items WHERE rollout_ordinal=?1",
            [id],
            |r| r.get::<_, String>(0),
        )
        .unwrap()
    };
    assert!(item(2).contains("新问题"));
    assert!(item(4).contains("old"));
    let saved = f.bytes();
    f.undo(f.logs()[0].id).unwrap();
    assert_eq!(f.summary(), "old");
    f.verify_offsets();
    assert!(item(2).contains("old"));
    assert_eq!(f.bytes(), original);
    f.undo(f.logs()[0].id).unwrap();
    assert_eq!(f.bytes(), saved);
}

#[test]
fn packed_distinct_reply_rejects_stale_and_format_change() {
    let f = Case::new();
    let initial = f.read();
    let target = &initial.blocks[0].edit_target;
    let stale = || {
        service::session_edit_message(
            &f.db,
            &f.settings,
            "codex",
            target,
            "later",
            &f.key,
            Some("old\n"),
        )
    };
    f.edit(1, "new answer").unwrap();
    assert_eq!(f.read().blocks[1].content, "new answer");
    assert!(stale().is_err());
    let saved = f.bytes();
    let id = f.logs()[0].id;
    fs::write(&f.key, f.raw()).unwrap();
    assert!(f.undo(id).is_err());
    assert!(stale().is_err());
    assert_eq!(f.bytes(), saved);
    assert!(fs::read_to_string(&f.key).unwrap().contains("new answer"));
}

#[test]
fn packed_db_conflict_backup_and_log_failures_leave_original() {
    let f = Case::new();
    f.projections();
    let bytes = f.bytes();
    let s = f.open("state");
    s.execute("UPDATE threads SET rollout_path='wrong'", [])
        .unwrap();
    assert!(f.edit(0, "bad").is_err());
    s.execute("UPDATE threads SET rollout_path=?1", [&f.key])
        .unwrap();
    s.execute_batch("BEGIN IMMEDIATE").unwrap();
    assert!(f.edit(0, "bad").is_err());
    s.execute_batch("ROLLBACK").unwrap();
    fs::remove_dir(f.home.join("session-backups")).unwrap();
    fs::write(f.home.join("session-backups"), "not a directory").unwrap();
    assert!(f.edit(0, "bad").is_err());
    fs::remove_file(f.home.join("session-backups")).unwrap();
    f.db.conn
        .lock()
        .unwrap()
        .execute_batch(
            "CREATE TRIGGER deny BEFORE INSERT ON edit_log BEGIN SELECT RAISE(ABORT,'full'); END",
        )
        .unwrap();
    assert!(f.edit(0, "bad").is_err());
    assert_eq!(f.bytes(), bytes);
    assert_eq!(f.summary(), "old");
    f.verify_offsets();
    assert!(f.logs().is_empty());
}

#[test]
fn packed_undo_cannot_clobber_database_edits_or_use_corrupt_backup() {
    let f = Case::new();
    f.projections();
    f.edit(0, "updated").unwrap();
    let saved = f.bytes();
    let id = f.logs()[0].id;
    let db = f.open("state");
    db.execute("UPDATE threads SET preview='external'", [])
        .unwrap();
    assert!(f.undo(id).is_err());
    db.execute("UPDATE threads SET preview='updated'", [])
        .unwrap();
    let backup = fs::read_dir(f.home.join("session-backups"))
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    fs::write(backup, b"damaged").unwrap();
    assert!(f.undo(id).is_err());
    assert_eq!(f.bytes(), saved);
    assert_eq!(f.logs().len(), 1);
}

#[test]
fn packed_occupied_erase_and_pending_operations_rejected() {
    let f = Case::new();
    let bytes = f.bytes();
    let block = f.read().blocks.remove(0);
    let targets = [service::EraseTarget {
        edit_target: block.edit_target,
        expected_content: block.content,
    }];
    let erase = || service::session_erase_messages(&f.db, &f.settings, "codex", &f.key, &targets);
    assert!(f.edit(0, "").is_err());
    let handle = fs::OpenOptions::new().write(true).open(&f.path).unwrap();
    #[cfg(not(windows))]
    handle.try_lock().unwrap();
    assert!(erase().is_err());
    assert!(f.edit(0, "blocked").is_err());
    drop(handle);
    let root = f.home.join("session-backups");
    fs::create_dir_all(&root).unwrap();
    use sha2::{Digest, Sha256};
    fs::write(
        root.join(format!("{:x}.pending", Sha256::digest(f.key.as_bytes()))),
        "unfinished",
    )
    .unwrap();
    assert!(erase().is_err());
    assert!(f.edit(0, "blocked").is_err());
    assert_eq!(f.bytes(), bytes);
    assert!(f.logs().is_empty());
}

#[test]
fn packed_short_write_rolls_back_file_history_and_summary() {
    let f = Case::new();
    f.projections();
    let before = f.bytes();
    assert!(f.edit(0, &"x".repeat(1024 * 1024 + 1)).is_err());
    packed_write::INTERRUPT.with(|flag| flag.set(true));
    assert_eq!(
        f.edit(0, "longer question").unwrap_err(),
        "injected short write"
    );
    assert_eq!(f.bytes(), before);
    assert!(f.logs().is_empty());
    assert_eq!(f.summary(), "old");
    f.verify_offsets();
    f.edit(0, "retry").unwrap();
    let id = f.logs()[0].id;
    let saved = f.bytes();
    packed_write::INTERRUPT.with(|flag| flag.set(true));
    assert_eq!(f.undo(id).unwrap_err(), "injected short write");
    assert_eq!(f.bytes(), saved);
    assert_eq!(f.summary(), "retry");
    assert_eq!(f.logs().len(), 1);
    f.verify_offsets();
    f.undo(id).unwrap();
    assert_eq!(f.bytes(), before);
}

fn check_missing_mirror(packed: bool) {
    use serde_json::json;
    for (role, kind) in [("user", "user_message"), ("assistant", "agent_message")] {
        let f = Case::new();
        let response =
            json!({"type":"response_item","payload":{"type":"message","role":role,"content":"ok"}});
        let event = json!({"type":"event_msg","payload":{"type":kind,"message":"ok"}});
        let mut rows = [
            json!({"type":"session_meta","payload":{"id":"t"}}),
            response.clone(),
            event,
            response,
        ];
        let render = |rows: &[Value]| {
            rows.iter()
                .map(Value::to_string)
                .collect::<Vec<_>>()
                .join("\n")
        };
        let body = render(&rows);
        let path = if packed {
            f.path.clone()
        } else {
            PathBuf::from(&f.key)
        };
        if packed {
            fs::write(&path, zstd::bulk::compress(body.as_bytes(), 3).unwrap()).unwrap();
        } else {
            fs::write(&path, body).unwrap();
        }
        let original = fs::read(&path).unwrap();
        f.edit(0, "longer").unwrap();
        rows[1]["payload"]["content"] = json!("longer");
        let actual = if packed {
            f.raw()
        } else {
            fs::read_to_string(&path).unwrap()
        };
        assert_eq!(actual, render(&rows));
        f.undo(f.logs()[0].id).unwrap();
        assert_eq!(fs::read(path).unwrap(), original);
    }
}

#[test]
fn missing_mirror_plain_preserves_ambiguous_event() {
    check_missing_mirror(false);
}

#[test]
fn missing_mirror_zstd_preserves_ambiguous_event() {
    check_missing_mirror(true);
}

fn title_case(packed: bool) -> Case {
    let f = Case::new();
    let body = concat!(
        "{\"type\":\"session_meta\",\"payload\":{\"id\":\"t\"}}\n",
        "{\"type\":\"event_msg\",\"payload\":{\"type\":\"user_message\",\"message\":\"same text\"}}\n"
    );
    if packed {
        fs::write(&f.path, zstd::bulk::compress(body.as_bytes(), 3).unwrap()).unwrap();
    } else {
        fs::write(&f.key, body).unwrap();
    }
    f.open("state").execute_batch(
        "CREATE TABLE threads(id TEXT PRIMARY KEY, first_user_message TEXT, preview TEXT, title TEXT);
         INSERT INTO threads VALUES('t','same text','same text','same text');"
    ).unwrap();
    f
}

fn check_title(f: &Case, first: &str, title: &str) {
    let stored: (String, String, String) = f
        .open("state")
        .query_row(
            "SELECT first_user_message, preview, title FROM threads WHERE id='t'",
            [],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .unwrap();
    assert_eq!(stored, (first.into(), first.into(), title.into()));
}

fn check_same_title(packed: bool) {
    let f = title_case(packed);
    let index = f.home.join("session_index.jsonl");
    let original = b"{\"id\":\"t\",\"thread_name\":\"same text\"}\n";
    fs::write(&index, original).unwrap();
    f.edit(0, "new text").unwrap();
    check_title(&f, "new text", "same text");
    f.undo(f.logs()[0].id).unwrap();
    check_title(&f, "same text", "same text");
    assert_eq!(fs::read(index).unwrap(), original);
}

#[test]
fn first_prompt_clear_preserves_explicit_title() {
    for packed in [false, true] {
        let f = title_case(packed);
        fs::write(f.home.join("session_index.jsonl"), b"{\"id\":\"t\",\"thread_name\":\"same text\"}\n").unwrap();
        let block = &f.read().blocks[0];
        let target = service::EraseTarget {
            edit_target: block.edit_target.clone(),
            expected_content: block.content.clone(),
        };
        let result = service::session_erase_messages(&f.db, &f.settings, "codex", &f.key, &[target]).unwrap();
        assert_eq!(result.erased, 1);
        check_title(&f, "", "same text");
    }
}

#[test]
fn same_title_plain() {
    check_same_title(false);
}

#[test]
fn same_title_zstd() {
    check_same_title(true);
}

#[test]
fn same_title_after_save_is_protected_on_undo() {
    for packed in [false, true] {
        let f = title_case(packed);
        let index = f.home.join("session_index.jsonl");
        fs::write(
            &index,
            concat!(
                "{\"id\":\"t\",\"thread_name\":\"same text\"}\n",
                "{\"id\":\"t\",\"thread_name\":\"\"}\n",
                "{\"id\":\"other\",\"thread_name\":\"same text\"}\n"
            ),
        )
        .unwrap();
        f.edit(0, "new text").unwrap();
        check_title(&f, "new text", "new text");
        fs::write(index, r#"{"id":"t","thread_name":"new text"}"#).unwrap();
        f.undo(f.logs()[0].id).unwrap();
        check_title(&f, "same text", "new text");
    }
}

#[test]
fn same_title_uncertain_index_still_syncs_preview() {
    for packed in [false, true] {
        let f = title_case(packed);
        fs::write(f.home.join("session_index.jsonl"), b"{\"id\":\"t\",").unwrap();
        f.edit(0, "new text").unwrap();
        check_title(&f, "new text", "same text");
    }
}

fn batch(f: &Case) -> Vec<service::EraseTarget> {
    f.read().blocks.into_iter().map(|b| service::EraseTarget {
        edit_target: b.edit_target, expected_content: b.content
    }).collect()
}

#[test]
fn packed_batch_has_one_log_and_restores_exact_file_and_projected_offsets() {
    for packed in [false, true] {
        check_batch(Case::recording(packed));
    }
}

fn check_batch(f: Case) {
    f.projections();
    let original = f.bytes();
    let targets = batch(&f);
    assert_eq!(targets.len(), 2);
    let run = || service::session_erase_messages(&f.db, &f.settings, "codex", &f.key, &targets);
    assert_eq!(run().unwrap().erased, 2);
    let cleared = f.bytes();
    assert_eq!(f.logs().len(), 1);
    assert!(!f.raw().contains("answer"));
    assert_eq!(f.raw().matches("old").count(), 1);
    assert_eq!(f.summary(), "");
    f.verify_offsets();
    assert!(run().is_err());
    assert_eq!(f.bytes(), cleared);
    f.undo(f.logs()[0].id).unwrap();
    assert_eq!(f.bytes(), original);
    assert_eq!(f.summary(), "old");
    f.verify_offsets();
    f.undo(f.logs()[0].id).unwrap();
    assert_eq!(f.bytes(), cleared);
    f.verify_offsets();
}

#[test]
fn packed_batch_fails_closed_on_stale_mixed_duplicate_and_short_write() {
    for packed in [false, true] {
        check_rejected_batch(Case::recording(packed));
    }
}

fn check_rejected_batch(f: Case) {
    f.projections();
    let original = f.bytes();
    let reject = |targets: &[service::EraseTarget]| {
        assert!(service::session_erase_messages(&f.db, &f.settings, "codex", &f.key, targets).is_err());
        assert_eq!(f.bytes(), original);
        assert!(f.logs().is_empty());
        assert_eq!(f.summary(), "old");
        f.verify_offsets();
    };
    let mut targets = batch(&f);
    targets[1].expected_content.push('x');
    reject(&targets);
    targets = batch(&f);
    targets[1].edit_target = if is_packed(&f.path) { format!("{}::3", f.key) }
        else { format!("{}::zst:{}::3", f.key, "b".repeat(64)) };
    reject(&targets);
    targets[1] = targets[0].clone();
    reject(&targets);
    packed_write::INTERRUPT.with(|flag| flag.set(true));
    reject(&batch(&f));
    assert!(!packed_write::INTERRUPT.with(|flag| flag.replace(false)));
}

#[test]
fn plain_batch_refuses_stale_undo_and_never_commits_a_partial_log() {
    let f = Case::recording(false);
    f.projections();
    let original = f.bytes();
    let rows = batch(&f);
    let erase = || service::session_erase_messages(&f.db, &f.settings, "codex", &f.key, &rows);
    f.db.conn.lock().unwrap().execute_batch(
        "CREATE TRIGGER deny BEFORE INSERT ON codex_packed_edits BEGIN SELECT RAISE(ABORT,'full'); END"
    ).unwrap();
    assert!(erase().is_err());
    assert_eq!(f.bytes(), original);
    assert_eq!(f.summary(), "old");
    assert!(f.logs().is_empty());
    f.verify_offsets();
    f.db.conn.lock().unwrap().execute_batch("DROP TRIGGER deny").unwrap();
    erase().unwrap();
    let log = &f.logs()[0];
    assert!(log.edit_target.starts_with(&format!("{}::jsonl:", f.key)));
    let cleared = f.bytes();
    let changed = [cleared.as_slice(), b"\n"].concat();
    fs::write(&f.path, &changed).unwrap();
    assert!(f.undo(log.id).is_err());
    assert_eq!(f.bytes(), changed);
    fs::write(&f.path, &cleared).unwrap();
    let backup = fs::read_dir(f.home.join("session-backups")).unwrap().next().unwrap().unwrap().path();
    assert_eq!(fs::read(&backup).unwrap(), original);
    fs::write(backup, b"damaged").unwrap();
    assert!(f.undo(log.id).is_err());
    assert_eq!(f.bytes(), cleared);
    assert_eq!(f.logs().len(), 1);
    f.verify_offsets();
}

#[path = "packed_write/turn_tests.rs"]
mod turn_tests;

#[test]
fn shared_editor_contract_covers_turn_gaps_mirrors_and_titles() {
    for packed in [false, true] {
        let mut f = Case::new();
        let raw = include_str!("parity.jsonl").replace("\r\n", "\n");
        if packed {
            fs::write(&f.path, zstd::bulk::compress(raw.as_bytes(), 3).unwrap()).unwrap();
        } else {
            fs::remove_file(&f.path).unwrap();
            f.path = PathBuf::from(&f.key);
            fs::write(&f.path, &raw).unwrap();
        }
        let plan = packed_write::turns::plan(&f.settings, &f.key).unwrap();
        let prompts: Vec<_> = plan["turns"]
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["prompt"].as_str().unwrap())
            .collect();
        assert_eq!(prompts, ["alpha", "下一轮", "first"]);
        let h = f.open("thread_history");
        h.execute_batch(r#"CREATE TABLE thread_items(thread_id,turn_id,item_id,rollout_ordinal,item_type,item_json);
            INSERT INTO thread_items VALUES('t','a','q',41,'userMessage','{"text":"alpha"}'),
                                          ('t','a','r',44,'agentMessage','{"text":"beta"}');
            CREATE TABLE thread_turns(thread_id,turn_id,rollout_ordinal,rollout_byte_offset,rollout_end_byte_offset);
            CREATE TABLE thread_history_projection_state(thread_id,next_rollout_byte_offset,items_revision,items_revision_byte_offset);"#).unwrap();
        h.execute(
            "INSERT INTO thread_turns VALUES('t','a',38,?1,?2)",
            params![raw.find('\n').unwrap() + 1, raw.len()],
        )
        .unwrap();
        h.execute(
            "INSERT INTO thread_history_projection_state VALUES('t',?1,'before',?1)",
            [raw.len()],
        )
        .unwrap();
        let s = f.open("state");
        s.execute_batch("CREATE TABLE threads(id,rollout_path,first_user_message,preview,title)")
            .unwrap();
        s.execute(
            "INSERT INTO threads VALUES('t',?1,'alpha','alpha','alpha')",
            [&f.key],
        )
        .unwrap();
        fs::write(
            f.home.join("session_index.jsonl"),
            r#"{"id":"t","thread_name":"alpha"}"#,
        )
        .unwrap();
        let read = || {
            if packed {
                f.raw()
            } else {
                fs::read_to_string(&f.path).unwrap()
            }
        };
        for (n, old, id) in [(0, "alpha", "q"), (1, "beta", "r")] {
            let item = || {
                h.query_row(
                    "SELECT item_json FROM thread_items WHERE item_id=?1",
                    [id],
                    |r| r.get::<_, String>(0),
                )
                .unwrap()
            };
            let revision = || {
                h.query_row("SELECT items_revision,items_revision_byte_offset FROM thread_history_projection_state",[],|r|Ok((r.get::<_,String>(0)?,r.get::<_,usize>(1)?))).unwrap()
            };
            let before = item();
            f.edit(n, "新内容").unwrap();
            assert_eq!(read(), raw.replace(old, "新内容"));
            assert_ne!(revision().0, "before");
            assert_eq!(revision().1, read().len());
            assert_eq!(item(), before.replace(old, "新内容"));
            check_title(&f, if n == 0 { "新内容" } else { "alpha" }, "alpha");
            assert_eq!(
                h.query_row(
                    "SELECT next_rollout_byte_offset FROM thread_history_projection_state",
                    [],
                    |r| r.get::<_, usize>(0)
                )
                .unwrap(),
                read().len()
            );
            f.undo(f.logs()[0].id).unwrap();
            assert_eq!(read(), raw);
            assert_eq!(item(), before);
            assert_eq!(revision().1, raw.len());
            if packed {
                assert_eq!(revision().0, "before");
            }
            check_title(&f, "alpha", "alpha");
        }
        h.execute(
            "UPDATE thread_items SET item_json=?1 WHERE item_id='q'",
            [r#"{"text":"alpha","text_elements":[{}]}"#],
        )
        .unwrap();
        assert!(f.edit(0, "wrong").is_err());
        assert_eq!(read(), raw);
        h.execute(
            "UPDATE thread_items SET item_json=?1 WHERE item_id='q'",
            [r#"{"text":"alpha"}"#],
        )
        .unwrap();
        h.execute("UPDATE thread_turns SET rollout_byte_offset=1", [])
            .unwrap();
        assert!(f.edit(0, "wrong").is_err());
        assert_eq!(read(), raw);
    }
}
