use super::*;

struct Fixture(PathBuf);
impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!("mf-meta-{}", uuid::Uuid::new_v4()));
        fs::create_dir(&path).unwrap();
        Self(path)
    }
    fn database(&self, v: usize) -> Connection {
        Connection::open(self.0.join(format!("state_{v}.sqlite"))).unwrap()
    }
    fn snapshot(&self) -> Catalog {
        Catalog::load(&self.0, None)
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

#[test]
fn index_precedence_clear_bom_and_old_schema() {
    let f = Fixture::new();
    let db = f.database(5);
    db.execute_batch("CREATE TABLE threads(id TEXT PRIMARY KEY,name TEXT,title TEXT);
        INSERT INTO threads VALUES ('a','older','preview'),('b','removed','raw'),('c','db only','raw'),('d',NULL,'derived');").unwrap();
    f.database(12)
        .execute_batch("CREATE TABLE threads(id TEXT, title TEXT)")
        .unwrap();
    fs::write(
        f.0.join("session_index.jsonl"),
        concat!(
            "\u{feff}",
            r#"{"id":"a","thread_name":"old"}
{"id":"b","thread_name":" "}
{"id":"a","thread_name":"新标题"}
{"id":"a","thread_name":"bad\nname"}
{"id":"a""#
        ),
    )
    .unwrap();
    let before = fs::read(f.0.join("state_5.sqlite")).unwrap();
    let c = f.snapshot();
    let a = c.resolve("a", "key", "");
    assert!(a.title_conflict);
    assert_eq!(a.title.as_deref(), Some("新标题"));
    assert_eq!(c.resolve("b", "key", "").title_source, "cleared");
    assert!(c.resolve("b", "key", "").title.is_none());
    assert_eq!(c.resolve("c", "key", "").title.as_deref(), Some("db only"));
    assert!(c.resolve("d", "key", "").title.is_none());
    assert_eq!(before, fs::read(f.0.join("state_5.sqlite")).unwrap());
}

#[test]
fn project_binding_longest_root_ambiguity_and_case() {
    let f = Fixture::new();
    let db = f.database(7);
    db.execute_batch("CREATE TABLE threads(id TEXT PRIMARY KEY,project_id TEXT,rollout_path TEXT,archived INTEGER);
    CREATE TABLE projects(id TEXT,name TEXT);
    CREATE TABLE project_roots(project_id TEXT,path TEXT);
    INSERT INTO threads VALUES('a','p','C:/a.jsonl',1);
    INSERT INTO projects VALUES ('p','Alpha'),('q','Beta');
    INSERT INTO project_roots VALUES ('p','/team'),('q','/team/sub'),('q','C:/Work/Repo'),('q','/team/conflict'),('p','/team/conflict');").unwrap();
    let c = f.snapshot();
    let a = c.resolve("a", "c:/a.jsonl.zst", "/team/sub");
    assert_eq!(a.project_source, "explicit");
    assert_eq!(a.project_name.as_deref(), Some("Alpha"));
    assert!(a.archive_conflict);
    assert_eq!(
        c.resolve("a", "C:/different.jsonl", "/team/sub/w")
            .project_name
            .as_deref(),
        Some("Beta")
    );
    assert_eq!(c.resolve("b", "", "c:/work/REPO/x").project_source, "root");
    assert_eq!(
        c.resolve("b", "", "/team/conflict/x").project_source,
        "ambiguous"
    );
    for dir in ["/Team/sub", "/team2", "C:/Work/repo2"] {
        assert!(c.resolve("b", "", dir).project_id.is_none());
    }
}

#[test]
fn isolated_wal_and_locked_databases() {
    let f = Fixture::new();
    let db = f.database(5);
    db.execute_batch(
        "PRAGMA journal_mode=WAL; CREATE TABLE threads(id TEXT, name TEXT);
      INSERT INTO threads VALUES('same','committed'); BEGIN IMMEDIATE;
      UPDATE threads SET name='uncommitted';",
    )
    .unwrap();
    let c = Catalog::load(&f.0, Some("same"));
    assert_eq!(
        c.resolve("same", "", "").title.as_deref(),
        Some("committed")
    );
    db.execute_batch("ROLLBACK; PRAGMA journal_mode=DELETE; BEGIN EXCLUSIVE;")
        .unwrap();
    assert!(f.snapshot().resolve("same", "", "").title.is_none());
    let empty = Fixture::new();
    assert!(empty.snapshot().resolve("same", "", "").title.is_none());
    assert_eq!(fs::read_dir(&empty.0).unwrap().count(), 0);
}

#[test]
fn service_search_alias_reset_and_archives_use_the_same_metadata() {
    use crate::{database, session_service as service};
    let f = Fixture::new();
    for (dir, id) in [("sessions", "active"), ("archived_sessions", "stored")] {
        let root = f.0.join(dir);
        fs::create_dir(&root).unwrap();
        let row = serde_json::json!({"type":"session_meta","payload":{"id":id,"cwd":"/demo/root"}});
        fs::write(root.join("test.jsonl"), row.to_string()).unwrap();
    }
    fs::write(
        f.0.join("session_index.jsonl"),
        r#"{"id":"active","thread_name":"Native"}"#,
    )
    .unwrap();
    let state = f.database(5);
    state
        .execute_batch(
            "CREATE TABLE threads(id TEXT PRIMARY KEY, name TEXT,project_id TEXT);
        CREATE TABLE projects(id TEXT PRIMARY KEY,name TEXT);
        INSERT INTO projects VALUES('p','Nebula');
        INSERT INTO threads VALUES('active','stale','p'),('stored','Historic','p');",
        )
        .unwrap();
    let db = database::DbState::new(":memory:").unwrap();
    database::init_tables(&db.conn.lock().unwrap()).unwrap();
    let settings = AppSettings {
        codex_home: Some(f.0.to_string_lossy().into_owned()),
        codex_project_root: Some("/demo".into()),
        ..Default::default()
    };
    let list = |query, archived| {
        service::session_list(&db, &settings, "codex", query, None, 0, archived).unwrap()
    };
    let page = list(Some("nebula"), false);
    assert_eq!(page.total, 1);
    let key = &page.items[0].session_key;
    assert_eq!(page.items[0].display_title, "Native");
    assert_eq!(
        page.codex_metadata[key].project_name.as_deref(),
        Some("Nebula")
    );
    assert_eq!(list(None, true).items[0].display_title, "Historic");
    for (alias, expected) in [("Personal", "Personal"), ("", "Native")] {
        service::session_set_alias(&db, "codex", key, alias).unwrap();
        assert_eq!(list(Some("Native"), false).items[0].display_title, expected);
        let detail = service::session_detail(&db, &settings, "codex", key).unwrap();
        assert_eq!(detail.title, expected);
        assert_eq!(detail.alias_title, alias);
    }
}
