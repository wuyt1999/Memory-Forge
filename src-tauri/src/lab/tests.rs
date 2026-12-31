use super::*;
use crate::{database, platforms, session_service as service};

struct Fixture {
    root: PathBuf,
    lab: Lab,
}

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!("mf-lab-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&root).unwrap();
        let lab = Lab {
            home: root.join("fixtures"),
            mock_info: None,
        };
        let sessions = lab.home.join("sessions");
        fs::create_dir_all(&sessions).unwrap();
        for name in FILES {
            fs::write(sessions.join(name), format!(
                "{{\"type\":\"session_meta\",\"payload\":{{\"id\":\"{name}\",\"cwd\":\"/lab\"}}}}\n\
                 {{\"type\":\"event_msg\",\"payload\":{{\"type\":\"user_message\",\"message\":\"before\"}}}}\n"
            )).unwrap();
        }
        Self { root, lab }
    }

    fn key(&self, i: usize) -> String {
        platforms::codex::encode_path_key(&self.lab.home.join("sessions").join(FILES[i]))
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn development_requires_a_dedicated_identity() {
    #[cfg(any(debug_assertions, feature = "lab-standalone"))]
    assert!(Lab::for_launch("com.voidcraft.memoryforge", Some("Memory Forge")).is_err());
    assert!(Lab::for_launch(PROFILE.identifier(), Some("Memory Forge")).is_err());
}

#[test]
fn offline_debug_and_unified_dev_keep_distinct_storage_and_self_checks() {
    let dev = Profile::Dev;
    let ssh = Profile::SshLab;
    assert_eq!(ssh.title(), "Memory Forge Dev");
    assert_eq!(ssh.identifier(), "dev.memoryforge.sshlab");
    assert_eq!(ssh.fixtures(), ".memory-forge-ssh-lab-v1");
    assert_ne!(dev.identifier(), ssh.identifier());
    assert_ne!(dev.title(), ssh.title());
    assert_ne!(dev.fixtures(), ssh.fixtures());
    assert_ne!(dev.verify_arg(), ssh.verify_arg());
    for (profile, other) in [(dev, ssh), (ssh, dev)] {
        assert!(profile.matches(profile.identifier(), Some(profile.title())));
        assert!(!profile.matches(other.identifier(), Some(profile.title())));
        assert!(!profile.matches(profile.identifier(), Some(other.title())));
        assert!(!profile.matches(other.identifier(), Some(other.title())));
        assert!(!profile.matches(profile.identifier(), None));
    }
    let wrong = if PROFILE == ssh { dev } else { ssh };
    assert!(Lab::for_launch(wrong.identifier(), Some(wrong.title())).is_err());
}

#[test]
fn disabled_commands_and_unknown_commands_are_rejected() {
    assert_eq!(allowed("personal_access"), cfg!(any(feature = "ssh-lab", feature = "personal")));
    assert_eq!(allowed("ssh_lab_remote"), live_ssh(true));
    assert_eq!(allowed("ssh_personal_config"), live_ssh(true));
    assert_eq!(allowed("ssh_live_trust"), live_ssh(true));
    assert_eq!(allowed("ssh_prepare_offline"),cfg!(feature="ssh-lab"));
    assert_eq!(allowed("ssh_inspect_host"),cfg!(feature="ssh-lab"));
    assert_eq!(allowed("ssh_direct_profiles"), live_ssh(true));
    for command in [
        "ssh_lab_control",
        "ssh_profile_list",
        "ssh_profile_create",
        "ssh_profile_update",
        "ssh_profile_delete",
    ] {
        assert_eq!(allowed(command), simulations(true));
    }
    for command in [
        "session_edit_message",
        "session_detail",
        "dashboard_summary",
    ] {
        assert!(allowed(command));
    }
    for command in [
        "ssh_connect",
        "ssh_test_connection",
        "ssh_disconnect",
        "ssh_exec",
        "check_update",
        "start_embedded_terminal",
        "launch_session_terminal",
        "open_path_in_editor",
        "session_probe_jsonl_import",
        "session_import_raw_jsonl",
        "session_export_raw_jsonl",
        "session_export_markdown",
        "prompt_import",
        "session_execution_output",
        "future_command",
    ] {
        assert!(!allowed(command), "{command}");
    }
}

#[test]
fn saved_paths_and_other_platforms_are_ignored() {
    let f = Fixture::new();
    let saved = AppSettings {
        codex_home: Some("wrong".into()),
        claude_home: Some("wrong".into()),
        launch_on_startup: true,
        theme: "linen".into(),
        ..Default::default()
    };
    let settings = f.lab.settings(&saved);
    assert_eq!(settings.theme, "linen");
    assert!(!settings.launch_on_startup);
    assert!(settings.claude_home.is_none());
    assert_eq!(settings.visible_platforms, ["codex"]);
    assert!(platforms::get_adapter("claude", &settings).is_err());
    let adapter = platforms::get_adapter("codex", &settings).unwrap();
    assert_eq!(adapter.list_session_keys().unwrap().len(), 3);
    let item = adapter.session_list_item(PACKED_SAMPLE, &Default::default(), None).unwrap();
    assert!(!item.editable);
    assert_eq!(item.source_label, "Zstd");
    let demo = adapter.get_session_detail(PACKED_SAMPLE, &Default::default()).unwrap();
    assert_eq!(demo.blocks.len(), 4);
    assert!(demo.blocks.iter().all(|b| !b.editable && b.edit_target.is_empty()));
    assert!(adapter.matches_query(PACKED_SAMPLE, "北极星"));
    assert!(adapter.update_message(&format!("{PACKED_SAMPLE}::1"), "changed").is_err());
    let detail = adapter
        .get_session_detail(&f.key(0), &Default::default())
        .unwrap();
    assert_eq!(detail.blocks[0].content, "before");
    assert!(detail.commands.is_empty());
}

#[test]
fn missing_root_unknown_files_and_linked_files_fail_closed() {
    let f = Fixture::new();
    let sessions = f.lab.home.join("sessions");
    f.lab.validate().unwrap();
    let extra = f.lab.home.join("state_5.sqlite");
    fs::write(&extra, "unexpected").unwrap();
    assert!(f.lab.validate().is_err());
    fs::remove_file(extra).unwrap();
    let path = sessions.join(FILES[0]);
    fs::hard_link(&path, f.root.join("outside")).unwrap();
    assert!(f.lab.validate().is_err());
    fs::remove_file(path).unwrap();
    assert!(f.lab.validate().is_err());
    fs::rename(&f.lab.home, f.root.join("moved")).unwrap();
    assert!(platforms::get_adapter("codex", &f.lab.settings(&AppSettings::default())).is_err());
}

#[cfg(unix)]
#[test]
fn symlinked_sessions_are_rejected() {
    let f = Fixture::new();
    let sessions = f.lab.home.join("sessions");
    let moved = f.root.join("outside");
    fs::rename(&sessions, &moved).unwrap();
    std::os::unix::fs::symlink(&moved, sessions).unwrap();
    assert!(f.lab.validate().is_err());
}

#[test]
fn external_keys_and_cross_session_targets_cannot_read_or_write() {
    let f = Fixture::new();
    let settings = f.lab.settings(&Default::default());
    let adapter = platforms::get_adapter("codex", &settings).unwrap();
    let path = f.root.join("outside.jsonl");
    fs::write(&path, "sentinel").unwrap();
    let outside = platforms::codex::encode_path_key(&path);
    assert!(adapter
        .get_session_detail(&outside, &Default::default())
        .is_err());
    assert!(adapter
        .update_message(&format!("{outside}::1"), "oops")
        .is_err());
    assert_eq!(fs::read_to_string(path).unwrap(), "sentinel");
    assert!(check_target(&settings, &f.key(0), &format!("{}::1", f.key(1))).is_err());
}

#[test]
fn app_database_must_not_be_a_hard_link() {
    let f = Fixture::new();
    let profile = f.root.join("profile");
    check_profile(&profile).unwrap();
    fs::create_dir(&profile).unwrap();
    fs::hard_link(
        f.lab.home.join("sessions").join(FILES[0]),
        profile.join("memory-forge.db"),
    )
    .unwrap();
    assert!(check_profile(&profile).is_err());
}

#[test]
fn persistent_packed_sample_is_editable_and_restorable_in_isolation() {
    let f = Fixture::new();
    f.lab.seed_packed().unwrap();
    let settings = f.lab.settings(&Default::default());
    let db = database::DbState::new(f.root.join("forge.db").to_str().unwrap()).unwrap();
    database::init_tables(&db.conn.lock().unwrap()).unwrap();
    let key = PACKED_SAMPLE;
    let read = || service::session_detail(&db, &settings, "codex", key).unwrap();
    let bytes = fs::read(f.lab.packed_path()).unwrap();
    let question = &read().blocks[0];
    assert!(question.editable);
    service::session_edit_message(&db, &settings, "codex", &question.edit_target, "新的星空问题", key, Some(&question.content)).unwrap();
    f.lab.seed_packed().unwrap();
    assert_eq!(read().blocks[0].content, "新的星空问题");
    let id = service::session_edit_log(&db, "codex", key).unwrap()[0].id;
    service::session_restore_message(&db,&settings,"codex",id,key).unwrap();
    assert_eq!(fs::read(f.lab.packed_path()).unwrap(),bytes);
}

#[test]
fn synthetic_edits_and_restore_stay_in_the_selected_session() {
    let f = Fixture::new();
    let settings = f.lab.settings(&Default::default());
    let db = database::DbState::new(":memory:").unwrap();
    database::init_tables(&db.conn.lock().unwrap()).unwrap();
    let key = f.key(0);
    let read = |key: &str| service::session_detail(&db, &settings, "codex", key).unwrap();
    let target = read(&key).blocks[0].edit_target.clone();
    service::session_edit_message(
        &db,
        &settings,
        "codex",
        &target,
        "修改🌱",
        &key,
        Some("before"),
    )
    .unwrap();
    assert_eq!(read(&key).blocks[0].content, "修改🌱");
    let log = service::session_edit_log(&db, "codex", &key).unwrap();
    service::session_restore_message(&db, &settings, "codex", log[0].id, &key).unwrap();
    assert_eq!(read(&key).blocks[0].content, "before");
    assert_eq!(read(&f.key(1)).blocks[0].content, "before");
}

#[cfg(all(feature = "ssh-live", not(feature = "personal")))]
#[test]
fn candidate_is_bound_to_temporary_fixtures_and_live_commands() {
    let context: tauri::Context<tauri::Wry> = tauri::generate_context!();
    let config = context.config();
    assert!(config.build.dev_url.is_none());
    assert!(context.assets().get(&"index.html".into()).is_some());
    let lab = Lab::for_launch(&config.identifier, config.product_name.as_deref()).unwrap().unwrap();
    assert_eq!(lab.home, PathBuf::from(env!("MF_CANDIDATE_ROOT")).join("fixtures"));
    for other in [Profile::Dev, Profile::SshLab] {
        assert!(Lab::for_launch(other.identifier(), Some(PROFILE.title())).is_err());
        assert!(Lab::for_launch(PROFILE.identifier(), Some(other.title())).is_err());
    }
    assert!(live_ssh(false) && live_ssh(true) && !simulations(true));
    for name in ["ssh_lab_remote", "ssh_direct_profiles", "ssh_live_trust", "ssh_personal_config"] {
        assert!(allowed(name));
    }
    for name in ["ssh_lab_control", "ssh_profile_create", "ssh_profile_list", "ssh_inspect_host", "ssh_prepare_offline"] {
        assert!(!allowed(name));
    }
}
