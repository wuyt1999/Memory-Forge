use super::*;
use crate::{
    database,
    platforms::codex::{encode_path_key, reload_tests::seed},
    settings::AppSettings,
};
use std::{
    os::windows::process::CommandExt,
    process::{Child, Command, Stdio},
    sync::Arc,
};

const A: &str = "019b76da-a800-7000-8000-000000000054";
const B: &str = "019b76da-a800-7000-8000-000000000055";
const OLD: &str = "MF_WINDOWS_TEST";

struct Fixture {
    root: PathBuf,
    source: SessionSource,
    file: PathBuf,
    key: String,
}
impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir().join(format!(
            "mf-w-{}",
            &uuid::Uuid::new_v4().simple().to_string()[..12]
        ));
        fs::create_dir(&root).unwrap();
        crate::platforms::safe_write::set_backup_root(root.join("session-backups"));
        let home = root.join("data");
        let file = seed(&home, A, OLD);
        let key = encode_path_key(&file);
        let mut settings = AppSettings {
            local_access: Some(
                serde_json::from_value(serde_json::json!({"home":home,"writable":true})).unwrap(),
            ),
            ..Default::default()
        };
        personal::configure(&mut settings);
        #[cfg(feature = "ssh-lab")]
        { settings.dev_backup = Some(root.join("local-codex-backups")); }
        let db = Arc::new(database::DbState::new(root.join("catalog.db").to_str().unwrap()).unwrap());
        database::init_tables(&db.conn.lock().unwrap()).unwrap();
        Self {
            root,
            source: SessionSource { settings, db },
            file,
            key,
        }
    }
    fn block(&self) -> String {
        let detail = session_service::session_detail(
            &self.source.db,
            &self.source.settings,
            "codex",
            &self.key,
        )
        .unwrap();
        detail
            .blocks
            .iter()
            .find(|b| b.editable && b.content == OLD)
            .unwrap()
            .edit_target
            .clone()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.source.db = Arc::new(database::DbState::new(":memory:").unwrap());
        let _ = fs::remove_dir_all(&self.root);
    }
}

#[test]
fn direct_only_when_free_and_finished() {
    let f = Fixture::new();
    let target = f.block();
    assert_eq!(probe(&f.source, &f.key).unwrap().state, "free");
    let writer = OpenOptions::new().append(true).open(&f.file).unwrap();
    assert_eq!(probe(&f.source, &f.key).unwrap().state, "blocked");
    assert!(edit(&f.source, &f.key, &target, OLD, "bad", None).is_err());
    drop(writer);
    assert!(edit(&f.source, &f.key, &target, OLD, "bad", Some("stale")).is_err());
    let before = fs::read(&f.file).unwrap();
    let mut stream = OpenOptions::new().append(true).open(&f.file).unwrap();
    writeln!(
        stream,
        "{}",
        serde_json::json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"active"}})
    )
    .unwrap();
    drop(stream);
    assert_eq!(probe(&f.source, &f.key).unwrap().state, "busy");
    assert_eq!(
        edit(&f.source, &f.key, &target, OLD, "bad", None),
        Err(BUSY.to_string())
    );
    fs::write(&f.file, &before).unwrap();
    edit(&f.source, &f.key, &target, OLD, "direct", None).expect("direct edit");
    assert!(fs::read_to_string(&f.file).unwrap().contains("direct"));
}

#[test]
fn compressed_probe_distinguishes_idle_busy_and_pending() {
    let f = Fixture::new();
    let packed = f.file.with_extension("jsonl.zst");
    let mut raw = fs::read_to_string(&f.file).unwrap();
    fs::write(&packed, zstd::bulk::compress(raw.as_bytes(), 1).unwrap()).unwrap();
    fs::remove_file(&f.file).unwrap();
    assert_eq!(probe(&f.source, &f.key).unwrap().state, "free");
    raw.push_str(r#"{"type":"event_msg","payload":{"type":"turn_started","turn_id":"next"}}"#);
    fs::write(&packed, zstd::bulk::compress(raw.as_bytes(), 1).unwrap()).unwrap();
    assert_eq!(probe(&f.source, &f.key).unwrap().state, "busy");
    let backup = f.root.join("local-codex-backups");
    fs::create_dir_all(&backup).unwrap();
    fs::write(backup.join(format!("{A}.release")), b"pending").unwrap();
    assert_eq!(probe(&f.source, &f.key).unwrap().state, "blocked");
}

#[test]
fn refuse_related_pinned_or_unfinished_threads() {
    let f = Fixture::new();
    let home = f.root.join("data");
    let db = rusqlite::Connection::open(home.join("state_5.sqlite")).unwrap();
    db.execute_batch("CREATE TABLE threads(id,rollout_path,project_id,cwd,name,title,thread_section_id,section_position,section_entered_at_ms,archived,is_pinned,attached_thread_parent_id);
        CREATE TABLE thread_spawn_edges(parent_thread_id,child_thread_id);").unwrap();
    db.execute(
        "INSERT INTO threads(id,rollout_path,archived,is_pinned) VALUES(?1,?2,0,0)",
        [A, f.file.to_str().unwrap()],
    )
    .unwrap();
    assert!(state(&home, A, &f.file).is_ok());
    for sql in [
        "UPDATE threads SET is_pinned=1",
        "UPDATE threads SET archived=1",
        "UPDATE threads SET attached_thread_parent_id='parent'",
        "INSERT INTO thread_spawn_edges VALUES(?1,'child')",
        "UPDATE threads SET rollout_path='other'",
    ] {
        let query = sql.replace("?1", &format!("'{A}'"));
        db.execute_batch(&query).unwrap();
        assert!(state(&home, A, &f.file).is_err());
        db.execute_batch("DELETE FROM thread_spawn_edges").unwrap();
        db.execute("UPDATE threads SET rollout_path=?1, archived=0, is_pinned=0, attached_thread_parent_id=NULL", [f.file.to_str().unwrap()]).unwrap();
    }
    let hist = rusqlite::Connection::open(home.join("thread_history_2.sqlite")).unwrap();
    hist.execute_batch("CREATE TABLE thread_turns(thread_id,status,completed_at,rollout_ordinal)")
        .unwrap();
    hist.execute("INSERT INTO thread_turns VALUES(?1,'active',NULL,1)", [A])
        .unwrap();
    assert_eq!(state(&home, A, &f.file).unwrap_err(), BUSY);
}

struct Isolated(Child);
impl Drop for Isolated {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

#[test]
#[ignore = "Only run with the installed Store CLI against new synthetic CODEX_HOME"]
fn isolated_windows_release() {
    let f = Fixture::new();
    let home = f.root.join("data");
    let other = seed(&home, B, "CONTROL");
    for path in [&f.file, &other] {
        let text = fs::read_to_string(path)
            .unwrap()
            .replace("mf_lab", "openai");
        fs::write(path, text).unwrap();
    }
    let (_server, mut ui) = start_host(&home);
    ui.resume_fixture(A, &f.file, &home).expect("resume A");
    ui.resume_fixture(B, &other, &home).expect("resume B");
    sleep(Duration::from_millis(450));
    let control = digest(&other).unwrap();
    assert!(locked(&f.file).unwrap());
    assert_eq!(ui.status(A, &f.file).unwrap(), "idle");
    host::sole_holder(&f.file, ui.pid).expect("sole Windows holder");
    let block = f.block();
    let check = probe(&f.source, &f.key).unwrap();
    assert_eq!(check.state, "release", "{:?}", check.reason);
    assert!(edit(&f.source, &f.key, &block, OLD, "BAD", Some("obsolete")).is_err());
    assert!(edit(
        &f.source,
        &f.key,
        &block,
        "stale",
        "BAD",
        check.token.as_deref()
    )
    .is_err());
    assert!(locked(&f.file).unwrap());
    edit(
        &f.source,
        &f.key,
        &block,
        OLD,
        "MF_NEW",
        check.token.as_deref(),
    )
    .expect("archive, restore and edit");
    assert!(!locked(&f.file).unwrap());
    assert_eq!(ui.status(A, &f.file).unwrap(), "notLoaded");
    let resumed = ui.resume_fixture(A, &f.file, &home).unwrap();
    assert!(resumed["thread"]["turns"].to_string().contains("MF_NEW"));
    let check = probe(&f.source, &f.key).unwrap();
    assert_eq!(check.state, "release");
    let detail =
        session_service::session_detail(&f.source.db, &f.source.settings, "codex", &f.key).unwrap();
    let b = detail
        .blocks
        .iter()
        .find(|b| b.content == "MF_NEW")
        .unwrap();
    edit(
        &f.source,
        &f.key,
        &b.edit_target,
        "MF_NEW",
        "",
        check.token.as_deref(),
    )
    .expect("release and clear");
    assert!(!fs::read_to_string(&f.file).unwrap().contains("MF_NEW"));
    assert_eq!(digest(&other).unwrap(), control);
    assert_eq!(ui.status(B, &other).unwrap(), "idle");
    assert!(locked(&other).unwrap());
    // Lose the archive acknowledgement. A new connection to the same peer
    // must restore the original bytes without ever retrying the edit.
    ui.resume_fixture(A, &f.file, &home).unwrap();
    sleep(Duration::from_millis(350));
    let target = Target::new(&f.source, &f.key).unwrap();
    let mut held = target.check().unwrap().unwrap();
    let marker = target.backup(&held).unwrap();
    held.client.archive(&held.id).unwrap();
    target.restore(&mut held, false).unwrap();
    assert_eq!(digest(&f.file).unwrap(), held.hash);
    assert_eq!(target.free().unwrap_err(), PENDING);
    assert!(marker.exists());
    assert_eq!(digest(&other).unwrap(), control);
}

fn start_host(home: &Path) -> (Isolated, Client) {
    let mut cmd = Command::new(std::env::var_os("MF_P54_CLI").unwrap());
    cmd.env_clear()
        .current_dir(home)
        .args(["app-server", "--listen", "unix://"])
        .creation_flags(0x08000000)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null());
    for var in [
        "PATH",
        "SystemRoot",
        "COMSPEC",
        "WINDIR",
        "PATHEXT",
        "PROCESSOR_ARCHITECTURE",
        "NUMBER_OF_PROCESSORS",
        "ProgramFiles",
    ] {
        if let Some(value) = std::env::var_os(var) {
            cmd.env(var, value);
        }
    }
    for var in [
        "HOME",
        "USERPROFILE",
        "LOCALAPPDATA",
        "APPDATA",
        "CODEX_HOME",
        "CODEX_SQLITE_HOME",
        "XDG_CONFIG_HOME",
        "TEMP",
        "TMP",
    ] {
        cmd.env(var, home);
    }
    cmd.env("HTTP_PROXY", "http://127.0.0.1:1")
        .env("HTTPS_PROXY", "http://127.0.0.1:1");
    let server = Isolated(cmd.spawn().unwrap());
    for _ in 0..100 {
        if home
            .join("app-server-control/app-server-control.sock")
            .symlink_metadata()
            .is_ok()
        {
            break;
        }
        sleep(Duration::from_millis(50));
    }
    let ui = Client::open(home, Some(server.0.id())).expect("control socket");
    (server, ui)
}

#[test]
#[ignore = "Isolated Store CLI, new synthetic home only"]
fn isolated_windows_selection_release() {
    use crate::platforms::codex::packed_write::turns;
    let mut f = Fixture::new();
    let home = f.root.join("data");
    let db = database::DbState::new(f.root.join("fixture.db").to_str().unwrap()).unwrap();
    database::init_tables(&db.conn.lock().unwrap()).unwrap();
    f.source.db = Arc::new(db);
    let other = seed(&home, B, "CONTROL");
    let first = fs::read_to_string(&f.file)
        .unwrap()
        .replace("mf_lab", "openai");
    let body = first.split_once('\n').unwrap().1;
    let raw = format!(
        "{}{}{}",
        first,
        body.replace("\"test\"", "\"middle\"")
            .replace(OLD, "SECOND"),
        body.replace("\"test\"", "\"last\"").replace(OLD, "KEEP")
    );
    let packed = f.file.with_extension("jsonl.zst");
    fs::write(&packed, zstd::bulk::compress(raw.as_bytes(), 3).unwrap()).unwrap();
    fs::remove_file(&f.file).unwrap();
    fs::write(
        &other,
        fs::read_to_string(&other)
            .unwrap()
            .replace("mf_lab", "openai"),
    )
    .unwrap();
    let cold = digest(&packed).unwrap();
    let (_server, mut ui) = start_host(&home);
    ui.resume_fixture(B, &other, &home).unwrap();
    sleep(Duration::from_millis(400));
    let control = digest(&other).unwrap();
    let stale = turns::plan(&f.source.settings, &f.key).unwrap();
    // A cold .zst round-trip does not grant permission to release a writer.
    ui.archive(A).expect("cold archive");
    assert_eq!(
        digest(
            &home
                .join("archived_sessions")
                .join(packed.file_name().unwrap())
        )
        .unwrap(),
        cold
    );
    ui.unarchive(A).expect("cold unarchive");
    assert_eq!(digest(&packed).unwrap(), cold);
    let writer = OpenOptions::new().append(true).open(&packed).unwrap();
    assert_eq!(probe(&f.source, &f.key).unwrap().state, "blocked");
    drop(writer);
    ui.resume_fixture_by_id(A).unwrap();
    sleep(Duration::from_millis(500));
    assert!(absent(&packed) && locked(&f.file).unwrap());
    let token = probe(&f.source, &f.key)
        .unwrap()
        .token
        .expect("loaded .jsonl");
    assert!(delete_turns(
        &f.source,
        &f.key,
        stale["digest"].as_str().unwrap(),
        &[0],
        Some(&token)
    )
    .is_err());
    let detail =
        session_service::session_detail(&f.source.db, &f.source.settings, "codex", &f.key).unwrap();
    let rows: Vec<_> = detail
        .blocks
        .iter()
        .filter(|b| b.content == OLD || b.content == "SECOND")
        .map(|b| session_service::EraseTarget {
            edit_target: b.edit_target.clone(),
            expected_content: b.content.clone(),
        })
        .collect();
    assert_eq!(rows.len(), 2);
    let mut bad = rows.clone();
    bad[1].expected_content = "stale".into();
    assert!(erase(&f.source, &f.key, &bad, Some(&token)).is_err());
    assert!(erase(&f.source, &f.key, &rows, None).is_err());
    assert!(locked(&f.file).unwrap());
    let result =
        erase(&f.source, &f.key, &rows, Some(&token)).expect("archive, restore and clear batch");
    assert_eq!(session_service::session_edit_log(&f.source.db, "codex", &f.key).unwrap().len(), 1);
    assert_eq!(result.erased, 2, "{:?}", result.error);
    let cleared = fs::read_to_string(&f.file).unwrap();
    assert!(!cleared.contains(OLD) && !cleared.contains("SECOND") && cleared.contains("KEEP"));
    assert!(!locked(&f.file).unwrap());
    ui.resume_fixture(A, &f.file, &home).unwrap();
    sleep(Duration::from_millis(500));
    let token = probe(&f.source, &f.key)
        .unwrap()
        .token
        .expect("idle after reload");
    let plan = turns::plan(&f.source.settings, &f.key).expect("preview");
    let hash = plan["digest"].as_str().unwrap();
    assert!(delete_turns(&f.source, &f.key, hash, &[1, 1], Some(&token)).is_err());
    assert!(delete_turns(&f.source, &f.key, hash, &[0], None).is_err());
    assert!(locked(&f.file).unwrap());
    delete_turns(&f.source, &f.key, hash, &[0, 1], Some(&token))
        .expect("archive, restore and remove empty turns");
    assert!(!locked(&f.file).unwrap());
    assert_eq!(ui.status(A, &f.file).unwrap(), "notLoaded");
    let result = ui.resume_fixture(A, &f.file, &home).unwrap();
    assert_eq!(result["thread"]["turns"].as_array().unwrap().len(), 1);
    assert_eq!(result["thread"]["turns"][0]["id"], "last");
    assert_eq!(digest(&other).unwrap(), control);
    assert_eq!(ui.status(B, &other).unwrap(), "idle");
    assert!(locked(&other).unwrap());
    eprintln!(
        "Cold Zstd preserved; resume materialized JSONL; two releases verified; control unchanged"
    );
}
