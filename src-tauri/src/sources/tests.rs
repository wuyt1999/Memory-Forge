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

    fn local_lab(&self) -> Lab {
        let mut lab = Lab::mock(&self.root.join("lab"), self.sources.entries[0].info.clone()).unwrap();
        lab.mock_info = None;
        lab.validate().unwrap();
        lab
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

#[cfg(feature = "ssh-lab")]
#[test]
fn dev_local_separates_default_folder_fixtures_backups_and_history() {
    use crate::personal::{dev_snapshot, DEV_LOCAL};
    use crate::platforms::codex::encode_path_key;
    let mut f = Fixture::new();
    let data = f.root.join("dev");
    fs::create_dir(&data).unwrap();
    let base = Arc::new(DbState::new(data.join("memory-forge.db").to_str().unwrap()).unwrap());
    f.sources.entries[0].db = base.clone();
    let lab = f.local_lab();
    let fixture = lab.home.join(KEY);
    let original = fs::read(&fixture).unwrap();
    let home = f.root.join("device");
    fs::create_dir_all(home.join("sessions")).unwrap();
    let file = home.join(KEY);
    fs::write(&file, &original).unwrap();
    let key = encode_path_key(&file);
    let args = json!({"sourceId": DEV_LOCAL, "platform": "codex", "sessionKey": key});
    let mut saved = lab.settings(&AppSettings::default());
    let grant = |path: &Path, writable: bool| {
        Some(serde_json::from_value(json!({"home":path,"writable":writable})).unwrap())
    };
    let resolve = |cmd, value: &Value, s: &AppSettings| f.sources.resolve(cmd, value, s.clone());
    let catalog = |s: &AppSettings| dev_snapshot(s, f.sources.catalog().0, &data).1;
    assert!(!catalog(&saved)[0].can_browse);
    assert!(resolve("session_list", &args, &saved).is_err());
    crate::personal::default_local(&mut saved, &f.root.join("missing"));
    assert!(saved.local_access.is_none());
    crate::personal::default_local(&mut saved, &home);
    assert!(catalog(&saved)[0].can_edit);
    let default_source = resolve("session_detail", &args, &saved).unwrap();
    assert_eq!(default_source.settings.codex_home.as_deref(), home.to_str());
    assert_eq!(saved.lab.as_ref().unwrap().home, lab.home);
    saved.local_access = Some(serde_json::from_value(json!({"home": null, "writable": false})).unwrap());
    crate::personal::default_local(&mut saved, &home);
    assert!(!catalog(&saved)[0].can_browse);
    for path in [&lab.home, &data, &f.root.join("missing")] {
        saved.local_access = grant(path, true);
        assert!(resolve("session_detail", &args, &saved).is_err());
    }
    saved.local_access = grant(&home, false);
    crate::personal::default_local(&mut saved, &home);
    let sources = catalog(&saved);
    assert!(sources[0].can_browse && !sources[0].can_edit && sources[1].can_edit);
    let device = resolve("session_detail", &args, &saved).unwrap();
    assert!(!Arc::ptr_eq(&base, &device.db));
    assert!(!service::session_detail(&device.db, &device.settings, "codex", &key)
        .unwrap().blocks[0].editable);
    assert!(resolve("session_edit_message", &args, &saved).is_err());
    assert!(resolve("session_restore_message", &args, &saved).is_err());
    saved.local_access = grant(&home, true);
    let mut foreign = args.clone();
    foreign["sessionKey"] = json!(encode_path_key(&fixture));
    assert!(resolve("session_detail", &foreign, &saved).is_err());
    foreign["sessionKey"] = json!(key);
    foreign["sourceId"] = json!("local");
    assert!(resolve("session_detail", &foreign, &saved).is_err());
    assert!(resolve("session_list", &json!({}), &saved).unwrap().settings.lab.is_some());
    let device = resolve("session_edit_message", &args, &saved).unwrap();
    let read = |key| service::session_detail(&device.db, &device.settings, "codex", key).unwrap();
    let packed = home.join("sessions/other.jsonl.zst");
    let compressed = zstd::stream::encode_all(&original[..], 1).unwrap();
    fs::write(&packed, &compressed).unwrap();
    let logical = encode_path_key(&packed).trim_end_matches(".zst").to_owned();
    let list = service::session_list(&device.db, &device.settings, "codex", None, None, 0, false).unwrap();
    assert_eq!(list.items.len(), 2);
    for session in [&key, &logical] {
        let block = &read(session).blocks[0];
        assert!(block.editable);
        let write = json!({"sourceId":DEV_LOCAL,"platform":"codex","sessionKey":session,
                           "messageId":block.edit_target});
        resolve("session_edit_message", &write, &saved).unwrap();
        service::session_edit_message(&device.db, &device.settings, "codex", &block.edit_target,
            "updated", session, Some(&block.content)).unwrap();
        assert_eq!(read(session).blocks[0].content, "updated");
        let log = service::session_edit_log(&device.db, "codex", session).unwrap();
        service::session_restore_message(&device.db, &device.settings, "codex", log[0].id, session).unwrap();
    }
    assert_eq!(fs::read_dir(data.join("local-codex-backups")).unwrap().count(), 4);
    assert_eq!(fs::read(&file).unwrap(), original);
    assert_eq!(fs::read(&packed).unwrap(), compressed);
    let b = &read(&logical).blocks[0];
    let mut request = json!({"sourceId":DEV_LOCAL, "platform":"codex", "sessionKey":logical,
        "targets":[{"editTarget":b.edit_target, "expectedContent":b.content}]});
    resolve("session_erase_messages", &request, &saved).unwrap();
    request["targets"][0]["editTarget"] = json!("bad");
    assert!(resolve("session_erase_messages", &request, &saved).is_err());
    let targets = [service::EraseTarget {
        edit_target: b.edit_target.clone(),
        expected_content: b.content.clone(),
    }];
    service::session_erase_messages(&device.db, &device.settings, "codex", &logical, &targets).unwrap();
    let log = service::session_edit_log(&device.db, "codex", &logical).unwrap();
    service::session_restore_message(&device.db, &device.settings, "codex", log[0].id, &logical).unwrap();
    assert_eq!(fs::read(&packed).unwrap(), compressed);
    assert_eq!(fs::read(&fixture).unwrap(), original);
    saved.revoked.store(true, std::sync::atomic::Ordering::Release);
    assert!(service::session_detail(&device.db, &device.settings, "codex", &key).is_err());
    assert!(resolve("session_detail", &args, &saved).is_err());
}
