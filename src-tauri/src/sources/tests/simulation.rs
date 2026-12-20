use super::*;
use crate::sources::simulation::{Action, Scenario};

fn input(alias: &str) -> ProfileInput {
    ProfileInput {
        label: alias.into(),
        ssh_alias: alias.into(),
        codex_home: Some("/synthetic/linux/root".into()),
    }
}

#[test]
fn simulation_is_explicit_read_only_and_bound_to_an_isolated_source() {
    let f = Fixture::new();
    let sources = &f.sources;
    let a = sources.store().unwrap().save(None, input("lab-a")).unwrap();
    let b = sources.store().unwrap().save(None, input("lab-b")).unwrap();
    let simulate =
        |p: &Profile, action, scenario| sources.simulate(&p.id, p.revision, action, scenario);
    simulate(&a, Action::Test, Scenario::Success).unwrap();
    assert!(!sources.catalog().0[3].can_browse);
    assert!(!f
        .root
        .join("remote")
        .join(&a.id)
        .join("simulation")
        .exists());
    for p in [&a, &b] {
        simulate(p, Action::Connect, Scenario::Success).unwrap();
        let s = f.get(&p.id);
        let detail = service::session_detail(&s.db, &s.settings, "codex", KEY).unwrap();
        assert!(detail.commands.is_empty() && detail.blocks.iter().all(|b| !b.editable));
        assert!(detail.blocks[0].content.contains(&p.id[4..12]));
        assert!(s
            .settings
            .lab
            .unwrap()
            .home
            .starts_with(f.root.join("remote").join(&p.id)));
    }
    let a_db = f.get(&a.id).db;
    assert!(!Arc::ptr_eq(&a_db, &f.get(&b.id).db));
    simulate(&a, Action::Connect, Scenario::Success).unwrap();
    assert!(Arc::ptr_eq(&a_db, &f.get(&a.id).db));
    let args = json!({"sourceId":a.id,"sessionKey":KEY,"platform":"codex"});
    for op in [
        "session_edit_message",
        "session_restore_message",
        "session_erase_messages",
        "open_path_in_editor",
    ] {
        assert!(sources.resolve(op, &args, Default::default()).is_err());
    }
    assert!(sources
        .resolve(
            "session_detail",
            &json!({"sourceId":a.id,"sessionKey":"../other.jsonl"}),
            Default::default()
        )
        .is_err());
    simulate(&a, Action::Disconnect, Scenario::Success).unwrap();
    assert!(sources
        .resolve("session_list", &args, Default::default())
        .is_err());
    assert!(sources.catalog().0[4].can_browse);
}

#[test]
fn simulated_failures_do_not_connect_or_leak_into_production() {
    let f = Fixture::new();
    let sources = &f.sources;
    let p = sources.store().unwrap().save(None, input("lab-a")).unwrap();
    for (scenario, error) in [
        (Scenario::Authentication, "SSH_LAB_AUTH"),
        (Scenario::Timeout, "SSH_LAB_TIMEOUT"),
        (Scenario::Interrupted, "SSH_LAB_INTERRUPTED"),
    ] {
        assert_eq!(
            sources
                .simulate(&p.id, 1, Action::Connect, scenario)
                .unwrap_err(),
            error
        );
        assert!(!sources.catalog().0[3].can_browse);
    }
    sources
        .simulate(&p.id, 1, Action::Connect, Scenario::Success)
        .unwrap();
    assert!(sources
        .simulate(&p.id, 1, Action::Connect, Scenario::Interrupted)
        .is_err());
    assert!(!sources.catalog().0[3].can_browse);
    let prod = Sources::new(&f.root, Arc::new(DbState::new(":memory:").unwrap()), false).unwrap();
    assert!(prod
        .simulate(&p.id, 1, Action::Connect, Scenario::Success)
        .is_err());
    assert!(sources
        .simulate("local", 1, Action::Connect, Scenario::Success)
        .is_err());
}

#[test]
fn simulated_profile_rename_rebind_and_delete_revoke_stale_requests() {
    let f = Fixture::new();
    let sources = &f.sources;
    let a = sources.store().unwrap().save(None, input("a")).unwrap();
    let connect = |id: &str, rev| sources.simulate(id, rev, Action::Connect, Scenario::Success);
    connect(&a.id, 1).unwrap();
    let mut config = input("a");
    config.label = "Renamed".into();
    let renamed = sources.update_profile(&a.id, 1, config).unwrap();
    assert!(sources.catalog().0[3].can_browse);
    assert!(connect(&a.id, 1).is_err());
    let b = sources
        .update_profile(&a.id, renamed.revision, input("b"))
        .unwrap();
    assert!(!sources.catalog().0[3].can_browse);
    assert!(connect(&a.id, renamed.revision).is_err());
    connect(&b.id, 1).unwrap();
    sources.delete_profile(&b.id, 1).unwrap();
    assert!(connect(&b.id, 1).is_err());
    assert_eq!(sources.catalog().0.len(), 3);
}
