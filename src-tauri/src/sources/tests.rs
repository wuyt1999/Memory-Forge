mod profiles;
mod simulation;
use super::*;
use crate::{database, platforms, session_service as service};
use serde_json::json;
use std::fs;
use std::path::PathBuf;

const KEY: &str = "sessions/garden.jsonl";

struct Fixture {
    sources: Sources,
    root: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("mf-sources-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let local = Arc::new(DbState::new(":memory:").unwrap());
        let sources = Sources::new(&root, local, true).unwrap();
        Self { root, sources }
    }

    fn get(&self, id: &str) -> SessionSource {
        self.sources
            .resolve(
                "session_detail",
                &json!({"sourceId":id,"platform":"codex","sessionKey":KEY}),
                AppSettings::default(),
            )
            .unwrap()
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        self.sources.entries.clear();
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn production_cannot_select_mocks_or_unknown_ids() {
    let db = Arc::new(DbState::new(":memory:").unwrap());
    let sources = Sources::new(Path::new("unused"), db.clone(), false).unwrap();
    let local = sources
        .resolve("session_list", &json!({}), Default::default())
        .unwrap();
    assert!(Arc::ptr_eq(&db, &local.db));
    for id in [
        json!("mock-a"),
        json!(""),
        json!("other"),
        Value::Null,
        json!(1),
    ] {
        assert!(sources
            .resolve("session_list", &json!({"sourceId":id}), Default::default())
            .is_err());
    }
}

#[test]
fn mock_sources_reject_local_paths_other_platforms_and_unsupported_actions() {
    let f = Fixture::new();
    for args in [
        json!({"sourceId":"mock-a","platform":"claude"}),
        json!({"sourceId":"mock-a","sessionKey":"../sessions/garden.jsonl"}),
        json!({"sourceId":"mock-b","sessionKeys":[KEY,"foreign"]}),
    ] {
        assert!(f
            .sources
            .resolve("session_list", &args, Default::default())
            .is_err());
    }
    for command in [
        "session_edit_message",
        "session_restore_message",
        "session_erase_messages",
        "session_clear_edit_logs",
        "session_delete_edit_log",
        "session_erase_tool_call",
        "launch_session_terminal",
        "open_path_in_editor",
        "session_import_raw_jsonl",
        "future",
    ] {
        assert!(
            f.sources
                .resolve(command, &json!({"sourceId":"mock-b"}), Default::default())
                .is_err(),
            "{command}"
        );
    }
    let b = f.get("mock-b");
    let adapter = platforms::get_adapter("codex", &b.settings).unwrap();
    assert!(adapter
        .update_message(&format!("{KEY}::1"), "denied")
        .is_err());
}

#[test]
fn identical_keys_have_independent_contents_backups_logs_and_restore() {
    let f = Fixture::new();
    let a = f.get("mock-a");
    let b = f.get("mock-b");
    let read =
        |s: &SessionSource| service::session_detail(&s.db, &s.settings, "codex", KEY).unwrap();
    let first = read(&a);
    let second = read(&b);
    assert_eq!(first.session_key, second.session_key);
    assert_eq!(first.session_id, second.session_id);
    assert_eq!(first.cwd, second.cwd);
    assert!(first.blocks[0].editable);
    assert!(!second.blocks[0].editable);
    let target = &first.blocks[0];
    assert_eq!(target.edit_target, second.blocks[0].edit_target);
    assert_ne!(target.content, second.blocks[0].content);
    assert!(first.commands.is_empty() && second.commands.is_empty());
    service::session_edit_message(
        &a.db,
        &a.settings,
        "codex",
        &target.edit_target,
        "new 🌱",
        KEY,
        Some(&target.content),
    )
    .unwrap();
    assert_eq!(read(&a).blocks[0].content, "new 🌱");
    assert_eq!(read(&b).blocks[0].content, second.blocks[0].content);
    assert!(service::session_edit_log(&b.db, "codex", KEY)
        .unwrap()
        .is_empty());
    assert!(!f.root.join("mock-b/session-backups").exists());
    assert_eq!(
        fs::read_dir(f.root.join("mock-a/session-backups"))
            .unwrap()
            .count(),
        1
    );
    let id = service::session_edit_log(&a.db, "codex", KEY).unwrap()[0].id;
    service::session_restore_message(&a.db, &a.settings, "codex", id, KEY).unwrap();
    assert_eq!(read(&a).blocks[0].content, target.content);
}

#[test]
fn search_immediately_after_edit_and_restore_uses_the_current_revision() {
    let f = Fixture::new();
    let a = f.get("mock-a");
    let adapter = platforms::get_adapter("codex", &a.settings).unwrap();
    let index = database::SessionContentIndex::new(&a.db.conn);
    let matches = |query: &str| {
        assert!(adapter.has_current_content_index(KEY, Some(&index)));
        index
            .search_platform("codex", query, 5)
            .unwrap()
            .contains_key(KEY)
    };
    assert!(adapter.warm_content_index(KEY, Some(&index)));
    let detail = service::session_detail(&a.db, &a.settings, "codex", KEY).unwrap();
    let answer = &detail.blocks[1];
    assert!(matches("mock a"));
    service::session_edit_message(
        &a.db,
        &a.settings,
        "codex",
        &answer.edit_target,
        "fresh needle",
        KEY,
        Some(&answer.content),
    )
    .unwrap();
    assert!(matches("fresh needle"));
    assert!(!matches("mock a"));
    let id = service::session_edit_log(&a.db, "codex", KEY).unwrap()[0].id;
    service::session_restore_message(&a.db, &a.settings, "codex", id, KEY).unwrap();
    assert!(matches("mock a"));
    assert!(!matches("fresh needle"));
    service::session_erase_messages(
        &a.db,
        &a.settings,
        "codex",
        KEY,
        &[service::EraseTarget {
            edit_target: answer.edit_target.clone(),
            expected_content: answer.content.clone(),
        }],
    )
    .unwrap();
    assert!(!matches("mock a"));
}

#[test]
fn aliases_flags_dashboard_and_content_indexes_are_scoped() {
    let f = Fixture::new();
    let a = f.get("mock-a");
    let b = f.get("mock-b");
    service::session_set_alias(&a.db, "codex", KEY, "only-a").unwrap();
    service::session_toggle_flag(&a.db, "codex", KEY, "favorite").unwrap();
    for (s, expected) in [(&a, true), (&b, false)] {
        let dash = service::dashboard_summary(&s.db, &s.settings).unwrap();
        let item = dash
            .recent_sessions
            .iter()
            .find(|i| i.session_key == KEY)
            .unwrap();
        assert_eq!(item.alias_title == "only-a", expected);
        assert_eq!(item.favorite, expected);
        let adapter = platforms::get_adapter("codex", &s.settings).unwrap();
        let index = database::SessionContentIndex::new(&s.db.conn);
        assert!(adapter.warm_content_index(KEY, Some(&index)));
        assert_eq!(
            index
                .search_platform("codex", "mock a", 5)
                .unwrap()
                .contains_key(KEY),
            expected
        );
    }
    service::session_toggle_flag(&a.db, "codex", KEY, "archived").unwrap();
    assert_eq!(
        service::dashboard_summary(&a.db, &a.settings)
            .unwrap()
            .recent_sessions
            .len(),
        1
    );
    assert_eq!(
        service::dashboard_summary(&b.db, &b.settings)
            .unwrap()
            .recent_sessions
            .len(),
        2
    );
}
