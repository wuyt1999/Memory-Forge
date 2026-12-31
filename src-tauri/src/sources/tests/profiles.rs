use super::*;
use rusqlite::Connection;

fn input(label: &str, alias: &str) -> ProfileInput {
    ProfileInput {
        label: label.into(),
        ssh_alias: alias.into(),
        codex_home: None,
    }
}

#[test]
fn crud_persists_reregisters_and_isolates_cache_directories() {
    let f = Fixture::new();
    let store = f.sources.store().unwrap();
    let root = f.root.join("remote");
    assert!(store.list().unwrap().is_empty());
    assert!(!root.exists());
    let a = store.save(None, input("主机 A", "lab-a")).unwrap();
    let b = store.save(None, input("主机 B", "lab-b")).unwrap();
    assert_ne!(a.id, b.id);
    assert_eq!(a.revision, 1);
    assert!(a.id.starts_with("ssh-"));
    assert_eq!(
        uuid::Uuid::parse_str(&a.id[4..]).unwrap().get_version_num(),
        4
    );
    let marker = root.join(&a.id).join("fixture.txt");
    fs::write(&marker, "only A").unwrap();
    assert!(root.join(&b.id).is_dir());
    assert!(!root.join(&b.id).join("fixture.txt").exists());
    let renamed = store
        .save(Some((&a.id, 1)), input("改名", "lab-a"))
        .unwrap();
    assert_eq!(renamed.id, a.id);
    assert_eq!(renamed.revision, 2);
    let again = Sources::new(&f.root, Arc::new(DbState::new(":memory:").unwrap()), true).unwrap();
    assert_eq!(again.store().unwrap().list().unwrap(), [renamed, b.clone()]);
    let (catalog, failed) = again.catalog();
    assert!(!failed);
    assert_eq!(catalog.len(), 5);
    assert_eq!(catalog[3].label, "改名");
    assert_eq!(fs::read_to_string(&marker).unwrap(), "only A");
    store.delete(&a.id, 2).unwrap();
    assert_eq!(again.store().unwrap().list().unwrap(), [b]);
    assert!(again
        .resolve(
            "session_list",
            &json!({"sourceId":a.id}),
            Default::default()
        )
        .is_err());
    assert!(marker.exists());
    let other = store.save(None, input("主机 A", "lab-a")).unwrap();
    assert_ne!(a.id, other.id);
}

#[test]
fn changing_target_revokes_previous_id_even_when_names_match() {
    let f = Fixture::new();
    let store = f.sources.store().unwrap();
    let a = store.save(None, input("A", "lab-a")).unwrap();
    let b = store.save(Some((&a.id, 1)), input("A", "lab-b")).unwrap();
    let mut new = input("A", "lab-b");
    new.codex_home = Some("/data/用户 甲/.codex".into());
    let c = store.save(Some((&b.id, 1)), new).unwrap();
    for old in [&a, &b] {
        assert_ne!(c.id, old.id);
        assert!(store.delete(&old.id, old.revision).is_err());
        assert!(store.save(Some((&old.id, 1)), input("A", "lab-c")).is_err());
        assert_eq!(
            f.sources
                .resolve(
                    "session_detail",
                    &json!({"sourceId":old.id}),
                    Default::default()
                )
                .err()
                .unwrap(),
            "Unknown session source"
        );
    }
    assert_eq!(store.list().unwrap(), [c]);
}

#[test]
fn stale_and_duplicate_updates_leave_the_old_bindings_intact() {
    let f = Fixture::new();
    let store = f.sources.store().unwrap();
    let a = store.save(None, input("A", "lab-a")).unwrap();
    let b = store.save(None, input("B", "lab-b")).unwrap();
    for dup in [input("Other", "LAB-B"), input("b", "new")] {
        assert!(store.save(None, dup.clone()).is_err());
        assert!(store.save(Some((&a.id, 1)), dup).is_err());
    }
    let updated = store.save(Some((&a.id, 1)), input("New", "lab-a")).unwrap();
    assert!(store.delete(&a.id, 1).is_err());
    assert!(store
        .save(Some((&a.id, 1)), input("Overwrite", "lab-b"))
        .is_err());
    assert_eq!(store.list().unwrap(), [updated, b]);
}

#[test]
fn untrusted_input_cannot_choose_ids_paths_permissions_or_credentials() {
    let f = Fixture::new();
    let store = f.sources.store().unwrap();
    for key in [
        "id",
        "password",
        "privateKey",
        "canEdit",
        "localTools",
        "command",
        "revision",
    ] {
        let mut args = json!({"label":"A", "sshAlias":"lab-a"});
        args[key] = json!("injected");
        assert!(serde_json::from_value::<ProfileInput>(args).is_err());
    }
    for bad in ["", "bad host", "-v", "a@host", "..\n", "../x", "a;id"] {
        assert!(store.save(None, input("name", bad)).is_err());
    }
    for label in ["", " too", "abc\nxyz", &"长".repeat(81)] {
        assert!(store.save(None, input(label, "lab")).is_err());
    }
    for path in [
        "", ".", "/", "~/.codex", "/a/../b", "C:/lab", "/a\\b", "/a//b", "/a\0b",
    ] {
        let mut new = input("A", "lab-a");
        new.codex_home = Some(path.to_string());
        assert!(store.save(None, new).is_err());
    }
    for id in ["local", "mock-a", "ssh-../../x", "ssh-other"] {
        assert!(store.delete(id, 1).is_err());
        assert!(store.save(Some((id, 1)), input("A", "lab")).is_err());
    }
    assert!(!f.root.join("remote").exists());
}

#[test]
fn offline_sources_never_return_local_bindings_or_publish_connection_details() {
    let f = Fixture::new();
    let profile = f
        .sources
        .store()
        .unwrap()
        .save(None, input("测试", "hidden-alias"))
        .unwrap();
    let (catalog, failed) = f.sources.catalog();
    assert!(!failed);
    let item = catalog.last().unwrap();
    assert_eq!(item.kind, "ssh");
    assert!(!item.can_edit && !item.local_tools && !item.can_browse && !item.can_manage_metadata);
    assert!(!serde_json::to_string(&catalog)
        .unwrap()
        .contains("hidden-alias"));
    let args = json!({"sourceId":profile.id,"sessionKey":KEY,"platform":"codex","canEdit":true,"localTools":true});
    for command in [
        "session_list",
        "dashboard_summary",
        "session_detail",
        "session_edit_log",
    ] {
        assert_eq!(
            f.sources
                .resolve(command, &args, Default::default())
                .err()
                .unwrap(),
            "SSH_NOT_CONNECTED"
        );
    }
    for command in [
        "session_edit_message",
        "session_erase_messages",
        "session_restore_message",
        "session_toggle_flag",
        "session_batch_set_flag",
        "session_set_alias",
        "session_clear_edit_logs",
        "open_path_in_editor",
        "launch_session_terminal",
        "session_export_raw_jsonl",
        "future_command",
    ] {
        assert!(item.authorize(command).is_err());
        assert!(f
            .sources
            .resolve(command, &args, Default::default())
            .is_err());
    }
    let release =
        Sources::new(&f.root, Arc::new(DbState::new(":memory:").unwrap()), false).unwrap();
    assert!(release.store().is_err());
    assert_eq!(release.catalog().0.len(), 1);
    assert!(release
        .resolve("session_list", &args, Default::default())
        .is_err());
}

#[test]
fn unknown_schema_and_corrupt_records_do_not_break_local_sources_or_reset_storage() {
    let f = Fixture::new();
    let store = f.sources.store().unwrap();
    store.save(None, input("A", "lab-a")).unwrap();
    let db = Connection::open(f.root.join("remote/profiles.sqlite")).unwrap();
    db.execute_batch("PRAGMA user_version=999").unwrap();
    assert!(store.save(None, input("B", "lab-b")).is_err());
    assert_eq!(
        db.query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0))
            .unwrap(),
        999
    );
    assert!(f.sources.catalog().1);
    db.execute_batch("PRAGMA user_version=1; UPDATE profiles SET id='../bad'")
        .unwrap();
    let (catalog, failed) = f.sources.catalog();
    assert!(failed);
    assert_eq!(catalog.len(), 3);
    assert!(store.list().is_err());
    // A broken SSH catalog must not prevent browsing the initialized lab.
    let lab = f.local_lab();
    let local = f.sources
        .resolve("session_list", &json!({}), lab.settings(&AppSettings::default()))
        .unwrap();
    assert_eq!(local.settings.lab.as_ref().unwrap().home, lab.home);
    assert!(Arc::ptr_eq(&local.db, &f.sources.entries[0].db));
    #[cfg(feature = "ssh-lab")]
    assert!(f.sources.resolve("session_list", &json!({}), Default::default()).is_err());
}

#[test]
fn linked_database_or_cache_files_fail_closed() {
    let f = Fixture::new();
    let store = f.sources.store().unwrap();
    let a = store.save(None, input("A", "lab-a")).unwrap();
    let root = f.root.join("remote");
    let link = root.join(&a.id).join("foreign");
    let outside = f.root.join("unrelated");
    fs::write(&outside, "untouched").unwrap();
    fs::hard_link(&outside, &link).unwrap();
    assert!(store.list().is_err());
    assert!(store.save(Some((&a.id, 1)), input("B", "lab-a")).is_err());
    fs::remove_file(&link).unwrap();
    assert_eq!(store.list().unwrap(), [a]);
    fs::hard_link(root.join("profiles.sqlite"), f.root.join("linked-db")).unwrap();
    assert!(store.list().is_err());
    assert_eq!(fs::read_to_string(outside).unwrap(), "untouched");
}

#[test]
fn concurrent_creation_and_updates_have_one_winner_per_binding() {
    let f = Fixture::new();
    let store = f.sources.store().unwrap();
    let start = std::sync::Barrier::new(2);
    std::thread::scope(|scope| {
        let create = |name| {
            start.wait();
            store.save(None, input(name, "shared"))
        };
        let first = scope.spawn(move || create("One"));
        let second = create("Two");
        let mut results = [first.join().unwrap(), second];
        results.sort_by_key(|r| r.is_err());
        assert!(results[0].is_ok());
        assert_eq!(results[1].as_ref().unwrap_err(), "SSH_PROFILE_DUPLICATE");
    });
    let a = store.list().unwrap().remove(0);
    std::thread::scope(|scope| {
        let update = |name| {
            start.wait();
            store.save(Some((&a.id, a.revision)), input(name, "shared"))
        };
        let first = scope.spawn(move || update("Three"));
        let second = update("Four");
        let mut results = [first.join().unwrap(), second];
        results.sort_by_key(|r| r.is_err());
        assert_eq!(results[0].as_ref().unwrap().revision, 2);
        assert_eq!(results[1].as_ref().unwrap_err(), "SSH_PROFILE_CONFLICT");
    });
    let saved = store.list().unwrap();
    assert_eq!(saved.len(), 1);
    assert_eq!(saved[0].id, a.id);
    assert_eq!(saved[0].revision, 2);
}

#[test]
fn profile_contract_round_trips_without_exporting_cache_paths() {
    let f = Fixture::new();
    let input = json!({"label":"实验","sshAlias":"lab-a","codexHome":"/home/test/.codex"});
    let saved = f
        .sources
        .store()
        .unwrap()
        .save(None, serde_json::from_value(input.clone()).unwrap())
        .unwrap();
    let mut expected = input;
    expected["id"] = json!(saved.id);
    expected["revision"] = json!(1);
    assert_eq!(serde_json::to_value(&saved).unwrap(), expected);
    assert_eq!(
        serde_json::to_value(f.sources.catalog().0.last().unwrap()).unwrap(),
        json!({"id":saved.id,"kind":"ssh","label":"实验","canEdit":false,"localTools":false,"canBrowse":false,"canManageMetadata":false})
    );
}
