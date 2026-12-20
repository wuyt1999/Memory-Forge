use super::*;

mod policy;
mod sync;
use std::{fs, path::PathBuf};
use tempfile::tempdir;

const A: &str = "ssh-lab-a";
const B: &str = "ssh-01234567-0000-4000-8000-000000000001";
const FILE: &str = "2026/12/项目/rollout-A.jsonl";
const HOME: &str = "/home/test/.codex";

fn identity(id: &str) -> Identity {
    Identity::new(id, [7; 32], "test", HOME, 1).unwrap()
}

fn path(root: &Path) -> PathBuf {
    root.join("remote").join(A).join("cache/metadata.sqlite")
}

fn record(name: &str) -> Record {
    Record {
        relative_path: name.into(),
        file_size: 9000,
        modified_at: 1790000000,
        metadata: Some(Metadata {
            parser_version: 1,
            session_id: "same-session-across-hosts".into(),
            project_path: "/workspace/离线项目 🌱".into(),
            prefix_length: 4096,
            prefix_sha256: [33; 32],
            preview: None,
        }),
    }
}

#[test]
fn restart_and_crud_keep_index_and_optional_metadata_consistent() {
    let temp = tempdir().unwrap();
    let root = temp.path();
    let mut item = record(FILE);
    {
        let mut db = Cache::open(root, &identity(A)).unwrap();
        assert_eq!(db.file_count().unwrap(), 0);
        db.put_batch(&[item.clone(), record("2026/12/项目/rollout-a.jsonl")])
            .unwrap();
    }
    let mut db = Cache::open(root, &identity(A)).unwrap();
    assert_eq!(db.file_count().unwrap(), 2);
    assert!(db.get(FILE).unwrap().unwrap() == item);
    item.modified_at += 1;
    item.metadata.as_mut().unwrap().project_path = "/updated".into();
    db.put_batch(std::slice::from_ref(&item)).unwrap();
    assert!(db.get(FILE).unwrap().unwrap() == item);
    item.file_size += 1;
    item.metadata = None;
    db.put_batch(&[item]).unwrap();
    assert!(db.get(FILE).unwrap().unwrap().metadata.is_none());
    assert!(!db.remove("not-present.jsonl").unwrap());
    assert!(db.remove("2026/12/项目/rollout-a.jsonl").unwrap());
    assert_eq!(db.file_count().unwrap(), 1);
    let rows: u32 = db
        .db
        .query_row("SELECT count(*) FROM session_metadata", [], |r| r.get(0))
        .unwrap();
    assert_eq!(rows, 0);
}

#[test]
fn independent_sources_can_be_open_at_once_and_share_linux_paths_and_session_ids() {
    let temp = tempdir().unwrap();
    let mut a = Cache::open(temp.path(), &identity(A)).unwrap();
    let mut b = Cache::open(temp.path(), &identity(B)).unwrap();
    a.put_batch(&[record(FILE)]).unwrap();
    assert!(b.get(FILE).unwrap().is_none());
    let mut other = record(FILE);
    other.file_size = 18000;
    b.put_batch(&[other]).unwrap();
    assert_eq!(a.get(FILE).unwrap().unwrap().file_size, 9000);
    a.remove(FILE).unwrap();
    assert_eq!(b.get(FILE).unwrap().unwrap().file_size, 18000);
}

#[test]
fn changed_binding_does_not_relabel_or_erase_previous_data() {
    let temp = tempdir().unwrap();
    let root = temp.path();
    Cache::open(root, &identity(A))
        .unwrap()
        .put_batch(&[record(FILE)])
        .unwrap();
    let original = fs::read(path(root)).unwrap();
    for other in [
        Identity::new(A, [5; 32], "test", HOME, 1),
        Identity::new(A, [7; 32], "other", HOME, 1),
        Identity::new(A, [7; 32], "test", "/home/Test/.codex", 1),
        Identity::new(A, [7; 32], "test", HOME, 2),
    ] {
        assert_eq!(
            Cache::open(root, &other.unwrap()).err(),
            Some(Error::IdentityMismatch)
        );
    }
    assert_eq!(fs::read(path(root)).unwrap(), original);
    assert_eq!(
        Cache::open(root, &identity(A))
            .unwrap()
            .file_count()
            .unwrap(),
        1
    );
}

#[test]
fn direct_sources_cannot_alias_old_namespaces_or_other_profiles() {
    let id = "ssh-direct-01234567-0000-4000-8000-000000000001";
    let other = "ssh-direct-01234567-0000-4000-8000-000000000002";
    let direct = |source, home| Identity::direct(source, [1; 32], "dev", home, 1);
    for bad in [
        A,
        B,
        "ssh-direct-../x",
        "ssh-direct-01234567-0000-1000-8000-000000000001",
    ] {
        assert!(direct(bad, HOME).is_err());
    }
    assert!(Identity::new(id, [1; 32], "dev", HOME, 1).is_err());
    assert!(Identity::direct(id, [0; 32], "dev", HOME, 1).is_err());
    assert!(Identity::direct(id, [1; 32], "-F", HOME, 1).is_err());
    assert!(Identity::direct(id, [1; 32], "dev", HOME, 0).is_err());
    let temp = tempdir().unwrap();
    let open = |source, home| Cache::open(temp.path(), &direct(source, home).unwrap());
    open(id, HOME).unwrap().put_batch(&[record(FILE)]).unwrap();
    assert_eq!(open(other, HOME).unwrap().file_count().unwrap(), 0);
    assert_eq!(open(id, "/other").err(), Some(Error::IdentityMismatch));
    assert_eq!(open(id, HOME).unwrap().file_count().unwrap(), 1);
}

#[test]
fn rejects_unbound_and_path_like_identities() {
    for id in [
        "",
        "..",
        "ssh-../x",
        "ssh-uuid",
        "SSH-LAB-A",
        "ssh-lab-a/../../x",
    ] {
        assert!(Identity::new(id, [7; 32], "test", HOME, 1).is_err());
    }
    assert!(Identity::new(A, [0; 32], "test", HOME, 1).is_err());
    assert!(Identity::new(A, [7; 32], "", HOME, 1).is_err());
    assert!(Identity::new(A, [7; 32], "test", "/a/../b", 1).is_err());
    assert!(Identity::new(A, [7; 32], "test", HOME, 0).is_err());
}

#[test]
fn rejects_invalid_records_before_writing_a_batch() {
    let temp = tempdir().unwrap();
    let mut db = Cache::open(temp.path(), &identity(A)).unwrap();
    for name in [
        "",
        "../escape.jsonl",
        "a/../b.jsonl",
        "a:b.jsonl",
        "/etc/file.jsonl",
        "a\\b.jsonl",
        "a//b.jsonl",
        "config",
    ] {
        assert_eq!(
            db.put_batch(&[record(FILE), record(name)]),
            Err(Error::InvalidInput)
        );
        assert_eq!(db.get(name).err(), Some(Error::InvalidInput));
        assert_eq!(db.remove(name), Err(Error::InvalidInput));
    }
    let mut item = record(FILE);
    item.file_size = u64::MAX;
    assert_eq!(db.put_batch(&[item]), Err(Error::InvalidInput));
    let mut item = record(FILE);
    item.file_size = 1;
    assert_eq!(db.put_batch(&[item]), Err(Error::InvalidInput));
    assert_eq!(db.file_count().unwrap(), 0);
}

#[test]
fn late_sql_failure_rolls_back_the_entire_batch() {
    let temp = tempdir().unwrap();
    let mut db = Cache::open(temp.path(), &identity(A)).unwrap();
    db.put_batch(&[record(FILE)]).unwrap();
    db.db
        .execute_batch(
            "CREATE TEMP TRIGGER simulate_failure BEFORE INSERT ON session_metadata
        WHEN NEW.relative_path = 'fail.jsonl' BEGIN SELECT RAISE(ABORT,'private error'); END;",
        )
        .unwrap();
    let mut changed = record(FILE);
    changed.metadata = None;
    let error = db.put_batch(&[changed, record("fail.jsonl")]).unwrap_err();
    assert_eq!(error, Error::Storage);
    assert!(!error.to_string().contains("private"));
    assert!(db.get(FILE).unwrap().unwrap() == record(FILE));
    assert_eq!(db.file_count().unwrap(), 1);
}

#[test]
fn concurrent_owner_is_rejected_until_drop() {
    let temp = tempdir().unwrap();
    let db = Cache::open(temp.path(), &identity(A)).unwrap();
    assert_eq!(
        Cache::open(temp.path(), &identity(A)).err(),
        Some(Error::Busy)
    );
    drop(db);
    Cache::open(temp.path(), &identity(A)).unwrap();
}

#[test]
fn sqlite_contention_is_bounded_and_recoverable() {
    let temp = tempdir().unwrap();
    let mut db = Cache::open(temp.path(), &identity(A)).unwrap();
    let other = Connection::open(path(temp.path())).unwrap();
    other.execute_batch("BEGIN IMMEDIATE").unwrap();
    assert_eq!(db.put_batch(&[record(FILE)]), Err(Error::Busy));
    other.execute_batch("ROLLBACK").unwrap();
    db.put_batch(&[record(FILE)]).unwrap();
}

#[test]
fn corruption_and_unknown_versions_are_not_reinitialized() {
    let temp = tempdir().unwrap();
    let root = temp.path();
    drop(Cache::open(root, &identity(A)).unwrap());
    let file = path(root);
    for mutation in [
        "PRAGMA user_version=5",
        "PRAGMA user_version=1; PRAGMA application_id=42",
        "PRAGMA application_id=1296454211; DROP TABLE session_metadata",
    ] {
        Connection::open(&file)
            .unwrap()
            .execute_batch(mutation)
            .unwrap();
        let original = fs::read(&file).unwrap();
        assert_eq!(
            Cache::open(root, &identity(A)).err(),
            Some(Error::UnsupportedSchema)
        );
        assert_eq!(fs::read(&file).unwrap(), original);
    }
    for bytes in [b"".as_slice(), b"not a SQLite database"] {
        fs::write(&file, bytes).unwrap();
        assert_eq!(Cache::open(root, &identity(A)).err(), Some(Error::Corrupt));
        assert_eq!(fs::read(&file).unwrap(), bytes);
    }
}

#[test]
fn rejects_hardlinks_including_sqlite_sidecars() {
    for name in [
        "metadata.sqlite",
        "metadata.lock",
        "metadata.sqlite-journal",
        "metadata.sqlite-wal",
        "metadata.sqlite-shm",
    ] {
        let temp = tempdir().unwrap();
        let root = temp.path();
        let file = path(root).with_file_name(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        let sentinel = root.join("sentinel");
        fs::write(&sentinel, b"untouched").unwrap();
        fs::hard_link(&sentinel, &file).unwrap();
        assert_eq!(
            Cache::open(root, &identity(A)).err(),
            Some(Error::UnsafePath)
        );
        assert_eq!(fs::read(sentinel).unwrap(), b"untouched");
    }
}

#[test]
fn rejects_relative_roots_and_directory_substitution() {
    let temp = tempdir().unwrap();
    assert_eq!(
        Cache::open(Path::new("."), &identity(A)).err(),
        Some(Error::UnsafePath)
    );
    fs::write(temp.path().join("remote"), b"not a directory").unwrap();
    assert!(Cache::open(temp.path(), &identity(A)).is_err());
}

#[test]
fn ten_thousand_structural_records_round_trip_without_a_body_column() {
    let temp = tempdir().unwrap();
    let records: Vec<_> = (0..10_000)
        .map(|i| record(&format!("2026/01/{:02}/rollout-{i}.jsonl", i / 500 + 1)))
        .collect();
    Cache::open(temp.path(), &identity(A))
        .unwrap()
        .put_batch(&records)
        .unwrap();
    let db = Cache::open(temp.path(), &identity(A)).unwrap();
    assert_eq!(db.file_count().unwrap(), records.len());
    for index in [0, 5_000, 9_999] {
        let expected = &records[index];
        assert!(db.get(&expected.relative_path).unwrap().as_ref() == Some(expected));
    }
    let mut query = db
        .db
        .prepare("SELECT name FROM pragma_table_info('session_metadata')")
        .unwrap();
    let fields = query
        .query_map([], |r| r.get::<_, String>(0))
        .unwrap()
        .collect::<rusqlite::Result<Vec<_>>>()
        .unwrap();
    assert_eq!(
        fields,
        [
            "relative_path",
            "parser_version",
            "session_id",
            "project_path",
            "prefix_length",
            "prefix_sha256"
        ]
    );
}

#[test]
fn orphaned_journal_is_preserved_and_never_attached_to_a_new_cache() {
    let temp = tempdir().unwrap();
    let file = path(temp.path());
    fs::create_dir_all(file.parent().unwrap()).unwrap();
    let journal = file.with_file_name("metadata.sqlite-journal");
    fs::write(&journal, b"unrelated").unwrap();
    assert_eq!(
        Cache::open(temp.path(), &identity(A)).err(),
        Some(Error::UnsafePath)
    );
    assert_eq!(fs::read(journal).unwrap(), b"unrelated");
    assert!(!file.exists());
}

#[test]
fn rejects_cache_with_an_unexpected_trigger() {
    let temp = tempdir().unwrap();
    drop(Cache::open(temp.path(), &identity(A)).unwrap());
    Connection::open(path(temp.path())).unwrap().execute_batch(
        "CREATE TRIGGER stale AFTER INSERT ON session_files BEGIN DELETE FROM session_files; END;"
    ).unwrap();
    assert_eq!(
        Cache::open(temp.path(), &identity(A)).err(),
        Some(Error::UnsupportedSchema)
    );
}

#[cfg(any(windows, unix))]
#[test]
fn refuses_a_redirected_cache_directory() {
    let temp = tempdir().unwrap();
    let target = tempdir().unwrap();
    let link = temp.path().join("remote");
    #[cfg(unix)]
    std::os::unix::fs::symlink(target.path(), &link).unwrap();
    #[cfg(windows)]
    {
        // Directory junctions do not require Windows developer mode.
        let powershell = PathBuf::from(std::env::var_os("SystemRoot").unwrap())
            .join("System32/WindowsPowerShell/v1.0/powershell.exe");
        let status = std::process::Command::new(powershell)
            .args(["-NoProfile", "-NonInteractive", "-Command",
                "New-Item -ItemType Junction -Path $env:MF_TEST_LINK -Target $env:MF_TEST_DEST -ErrorAction Stop | Out-Null"])
            .env("MF_TEST_LINK", &link)
            .env("MF_TEST_DEST", target.path())
            .status().unwrap();
        assert!(status.success());
    }
    assert_eq!(
        Cache::open(temp.path(), &identity(A)).err(),
        Some(Error::UnsafePath)
    );
    assert!(fs::read_dir(target.path()).unwrap().next().is_none());
}
