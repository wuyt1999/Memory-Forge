use super::*;

fn add(scan: &mut Scan, item: &Record) {
    scan.observe(&item.relative_path, item.file_size, item.modified_at)
        .unwrap();
}

fn sync(db: &mut Cache, names: &[&str], coverage: Coverage) -> SyncReport {
    let mut scan = db.begin_scan();
    for name in names {
        add(&mut scan, &record(name));
    }
    db.commit_scan(scan, coverage).unwrap()
}

fn stored(db: &Cache) -> usize {
    db.db
        .query_row("SELECT count(*) FROM session_files", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn ten_thousand_files_only_reparse_the_35_new_or_changed_rows() {
    let temp = tempdir().unwrap();
    let mut db = Cache::open(temp.path(), &identity(A)).unwrap();
    let mut files: Vec<_> = (0..10_000)
        .map(|n| record(&format!("项目/{n}.jsonl")))
        .collect();
    db.put_batch(&files).unwrap();
    let removed: Vec<_> = files.drain(0..5).map(|r| r.relative_path).collect();
    for (n, file) in files.iter_mut().take(15).enumerate() {
        if n % 2 == 0 {
            file.file_size += 1;
        } else {
            file.modified_at += 1;
        }
    }
    files.extend((10_000..10_020).map(|n| record(&format!("项目/{n}.jsonl"))));
    let mut scan = db.begin_scan();
    for file in files.iter().rev() {
        add(&mut scan, file);
    }
    let before = db.db.total_changes();
    let report = db.commit_scan(scan, Coverage::Complete).unwrap();
    assert!(
        db.db.total_changes() - before < 100,
        "unchanged rows must not be rewritten"
    );
    assert_eq!(report.generation, 1);
    assert_eq!(report.added.len(), 20);
    assert_eq!(report.modified.len(), 15);
    assert_eq!(report.unchanged, 9980);
    assert_eq!(report.missing, removed);
    assert_eq!(report.needs_metadata().count(), 35);
    assert_eq!(db.file_count().unwrap(), 10_015);
    assert_eq!(stored(&db), 10_020);
    assert!(db.get(&removed[0]).unwrap().is_none());
    assert!(db
        .get(&files[0].relative_path)
        .unwrap()
        .unwrap()
        .metadata
        .is_none());
    assert!(db.get(&files[33].relative_path).unwrap().unwrap() == files[33]);
    db.store_metadata(&report, &files[..15]).unwrap();
    db.store_metadata(&report, &files[9995..]).unwrap();
    drop(db);

    let mut db = Cache::open(temp.path(), &identity(A)).unwrap();
    let mut scan = db.begin_scan();
    for file in &files {
        add(&mut scan, file);
    }
    let report = db.commit_scan(scan, Coverage::Complete).unwrap();
    assert_eq!(report.generation, 2);
    assert_eq!(report.removed, removed);
    assert_eq!(report.unchanged, 10_015);
    assert_eq!(report.needs_metadata().count(), 0);
    assert_eq!(stored(&db), 10_015);
}

#[test]
fn partial_walks_preserve_unseen_rows_and_never_confirm_deletions() {
    let temp = tempdir().unwrap();
    let mut db = Cache::open(temp.path(), &identity(A)).unwrap();
    db.put_batch(&[record(FILE), record("gone.jsonl")]).unwrap();
    let first = sync(&mut db, &[FILE], Coverage::Complete);
    assert_eq!(first.missing, ["gone.jsonl"]);
    for _ in 0..2 {
        let report = sync(&mut db, &["visible.jsonl"], Coverage::Partial);
        assert_eq!(report.unverified, 2);
        assert!(report.removed.is_empty() && report.missing.is_empty());
        assert!(db.get(FILE).unwrap().is_none());
        assert_eq!(db.file_count().unwrap(), 1);
        assert_eq!(stored(&db), 3);
        let retained: usize = db
            .db
            .query_row("SELECT count(*) FROM session_metadata", [], |r| r.get(0))
            .unwrap();
        assert_eq!(retained, 2);
        assert_eq!(
            db.store_metadata(&report, &[record(FILE)]),
            Err(Error::StaleScan)
        );
    }
    let report = sync(&mut db, &["visible.jsonl"], Coverage::Complete);
    assert_eq!(report.removed, ["gone.jsonl"]);
    assert_eq!(report.missing, [FILE]);
    assert_eq!(report.pending, ["visible.jsonl"]);
    assert_eq!(stored(&db), 2);
    let report = sync(&mut db, &[FILE, "visible.jsonl"], Coverage::Complete);
    assert_eq!(report.reappeared, [FILE]);
    assert!(db.get(FILE).unwrap().unwrap().metadata.is_none());
}

#[test]
fn interrupted_walk_and_cancelled_walk_preserve_generation_and_previous_metadata() {
    let temp = tempdir().unwrap();
    let mut db = Cache::open(temp.path(), &identity(A)).unwrap();
    let initial = sync(&mut db, &[FILE], Coverage::Complete);
    db.store_metadata(&initial, &[record(FILE)]).unwrap();
    let mut interrupted = db.begin_scan();
    add(&mut interrupted, &record("not-committed.jsonl"));
    drop(interrupted);
    let mut cancelled = db.begin_scan();
    let cancel = cancelled.cancellation();
    add(&mut cancelled, &record("also-not-committed.jsonl"));
    cancel.cancel();
    assert_eq!(
        db.commit_scan(cancelled, Coverage::Complete).err(),
        Some(Error::Cancelled)
    );
    assert_eq!(db.generation().unwrap(), 1);
    assert_eq!(db.file_count().unwrap(), 1);
    assert!(db.get(FILE).unwrap().unwrap() == record(FILE));
}

#[test]
fn stale_scans_cannot_cross_new_attempts_sources_or_reopened_databases() {
    let temp = tempdir().unwrap();
    let mut db = Cache::open(temp.path(), &identity(A)).unwrap();
    let mut other = Cache::open(temp.path(), &identity(B)).unwrap();
    let old = db.begin_scan();
    let current = db.begin_scan();
    assert_eq!(
        db.commit_scan(old, Coverage::Complete).err(),
        Some(Error::StaleScan)
    );
    assert_eq!(
        db.commit_scan(other.begin_scan(), Coverage::Partial).err(),
        Some(Error::StaleScan)
    );
    let report = db.commit_scan(current, Coverage::Complete).unwrap();
    assert_eq!(report.generation, 1);
    let old = db.begin_scan();
    drop(db);
    let mut db = Cache::open(temp.path(), &identity(A)).unwrap();
    let newer = db.begin_scan();
    assert_eq!(
        db.commit_scan(old, Coverage::Complete).err(),
        Some(Error::StaleScan)
    );
    assert_eq!(
        db.commit_scan(newer, Coverage::Complete)
            .unwrap()
            .generation,
        2
    );
    assert_eq!(other.generation().unwrap(), 0);
}

#[test]
fn stale_or_mismatched_metadata_never_overwrites_current_versions() {
    let temp = tempdir().unwrap();
    let mut db = Cache::open(temp.path(), &identity(A)).unwrap();
    let first = sync(&mut db, &[FILE, "same.jsonl"], Coverage::Complete);
    let current = sync(&mut db, &[FILE, "same.jsonl"], Coverage::Complete);
    assert_eq!(
        db.store_metadata(&first, &[record(FILE)]),
        Err(Error::StaleScan)
    );
    let mut changed = record("same.jsonl");
    changed.modified_at += 1;
    assert_eq!(
        db.store_metadata(&current, &[record(FILE), changed]),
        Err(Error::StaleScan)
    );
    assert!(db.get(FILE).unwrap().unwrap().metadata.is_none());
    db.store_metadata(&current, &[record(FILE)]).unwrap();
    assert!(db.get(FILE).unwrap().unwrap() == record(FILE));
    let pending = db.begin_scan();
    db.remove(FILE).unwrap();
    assert_eq!(
        db.commit_scan(pending, Coverage::Complete).err(),
        Some(Error::StaleScan)
    );
}

#[test]
fn duplicate_or_invalid_observation_poison_the_whole_scan() {
    let temp = tempdir().unwrap();
    let mut db = Cache::open(temp.path(), &identity(A)).unwrap();
    for (path, size) in [(FILE, 42), ("../private.jsonl", 0), ("big.jsonl", u64::MAX)] {
        let mut scan = db.begin_scan();
        add(&mut scan, &record(FILE));
        assert_eq!(scan.observe(path, size, 1), Err(Error::InvalidInput));
        assert_eq!(
            db.commit_scan(scan, Coverage::Complete).err(),
            Some(Error::InvalidInput)
        );
    }
    assert_eq!(db.generation().unwrap(), 0);
    assert_eq!(db.file_count().unwrap(), 0);
}

#[test]
fn commit_failure_rolls_back_deletes_invalidation_additions_and_generation() {
    let temp = tempdir().unwrap();
    let mut db = Cache::open(temp.path(), &identity(A)).unwrap();
    db.put_batch(&[record(FILE), record("gone.jsonl")]).unwrap();
    sync(&mut db, &[FILE], Coverage::Complete);
    db.db
        .execute_batch(
            "CREATE TEMP TRIGGER fail_commit BEFORE UPDATE ON sync_state
        BEGIN SELECT RAISE(ABORT, 'offline failure'); END;",
        )
        .unwrap();
    let mut scan = db.begin_scan();
    scan.observe(FILE, 18000, 2).unwrap();
    add(&mut scan, &record("added.jsonl"));
    assert_eq!(
        db.commit_scan(scan, Coverage::Complete).err(),
        Some(Error::Storage)
    );
    assert_eq!(db.generation().unwrap(), 1);
    assert_eq!(stored(&db), 2);
    assert!(db.get(FILE).unwrap().unwrap() == record(FILE));
    assert!(db.get("added.jsonl").unwrap().is_none());
    db.db.execute_batch("DROP TRIGGER fail_commit").unwrap();
    assert_eq!(
        sync(&mut db, &[FILE], Coverage::Complete).removed,
        ["gone.jsonl"]
    );
}

#[test]
fn v1_upgrade_checks_binding_before_writing_and_preserves_data() {
    let temp = tempdir().unwrap();
    let file = path(temp.path());
    Cache::open(temp.path(), &identity(A))
        .unwrap()
        .put_batch(&[record(FILE)])
        .unwrap();
    Connection::open(&file)
        .unwrap()
        .execute_batch("DROP TABLE helper_revisions; DROP TABLE session_previews; DROP TABLE unobserved; PRAGMA user_version=1;")
        .unwrap();
    let wrong = Identity::new(A, [9; 32], "test", HOME, 1).unwrap();
    assert_eq!(
        Cache::open(temp.path(), &wrong).err(),
        Some(Error::IdentityMismatch)
    );
    let version = || {
        Connection::open(&file)
            .unwrap()
            .query_row("PRAGMA user_version", [], |r| r.get::<_, i32>(0))
            .unwrap()
    };
    assert_eq!(version(), 1);
    let mut db = Cache::open(temp.path(), &identity(A)).unwrap();
    assert_eq!(version(), 4);
    assert_eq!(sync(&mut db, &[FILE], Coverage::Complete).unchanged, 1);
    assert!(db.get(FILE).unwrap().unwrap() == record(FILE));
}

#[test]
fn cancelling_after_commit_blocks_late_metadata_without_reverting_the_inventory() {
    let temp = tempdir().unwrap();
    let mut db = Cache::open(temp.path(), &identity(A)).unwrap();
    let mut scan = db.begin_scan();
    let cancel = scan.cancellation();
    add(&mut scan, &record(FILE));
    let report = db.commit_scan(scan, Coverage::Complete).unwrap();
    cancel.cancel();
    assert_eq!(
        db.store_metadata(&report, &[record(FILE)]),
        Err(Error::Cancelled)
    );
    assert!(db.get(FILE).unwrap().unwrap().metadata.is_none());
    assert_eq!(db.generation().unwrap(), 1);
    let retry = sync(&mut db, &[FILE], Coverage::Complete);
    assert_eq!(retry.pending, [FILE]);
    db.store_metadata(&retry, &[record(FILE)]).unwrap();
}

#[test]
fn partial_scan_commits_verified_changes_only_and_reappearance_invalidates_old_data() {
    let temp = tempdir().unwrap();
    let mut db = Cache::open(temp.path(), &identity(A)).unwrap();
    db.put_batch(&[record(FILE), record("changed.jsonl")])
        .unwrap();
    let mut scan = db.begin_scan();
    scan.observe("changed.jsonl", 1, 23).unwrap();
    scan.observe("new.jsonl", 20, 45).unwrap();
    let delta = db.commit_scan(scan, Coverage::Partial).unwrap();
    assert_eq!(delta.added, ["new.jsonl"]);
    assert_eq!(delta.modified, ["changed.jsonl"]);
    assert_eq!(delta.unverified, 1);
    assert_eq!(db.get("changed.jsonl").unwrap().unwrap().file_size, 1);
    assert!(db.get(FILE).unwrap().is_none());
    drop(db);
    let mut db = Cache::open(temp.path(), &identity(A)).unwrap();
    assert!(db.get(FILE).unwrap().is_none());
    let delta = sync(&mut db, &[FILE], Coverage::Partial);
    assert_eq!(delta.reappeared, [FILE]);
    assert!(db.get(FILE).unwrap().unwrap().metadata.is_none());
}

#[test]
fn v3_migration_and_transport_changes_do_not_reuse_unverified_metadata() {
    let t = tempdir().unwrap();
    let id = identity(A);
    let row = record(FILE);
    Cache::open(t.path(), &id)
        .unwrap()
        .put_batch(std::slice::from_ref(&row))
        .unwrap();
    Connection::open(path(t.path()))
        .unwrap()
        .execute_batch("DROP TABLE helper_revisions; PRAGMA user_version=3;")
        .unwrap();
    let mut db = Cache::open(t.path(), &id).unwrap();
    assert!(db.get(FILE).unwrap().unwrap() == row);
    for _ in 0..2 {
        let mut scan = db.begin_scan();
        scan.observe_helper(FILE, row.file_size, row.modified_at, [8; 32])
            .unwrap();
        let report = db.commit_scan(scan, Coverage::Complete).unwrap();
        assert_eq!(report.modified, [FILE]);
        assert!(db.lookup(FILE, None).unwrap().is_none());
        db.store_metadata(&report, std::slice::from_ref(&row))
            .unwrap();
        let report = sync(&mut db, &[FILE], Coverage::Complete);
        assert_eq!(report.modified, [FILE]);
        assert!(db.lookup(FILE, None).unwrap().is_none());
    }
}
