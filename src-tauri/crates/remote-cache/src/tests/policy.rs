use super::*;
use sha2::{Digest, Sha256};

fn standard() -> CachePolicy {
    CachePolicy {
        mode: CacheMode::Standard,
        ..Default::default()
    }
}

fn sample(path: &str) -> Record {
    let mut r = record(path);
    let m = r.metadata.as_mut().unwrap();
    m.prefix_length = 4;
    m.prefix_sha256 = Sha256::digest(b"abcd").into();
    m.preview = Some("synthetic-preview".to_owned());
    r
}

fn previews(db: &Cache) -> usize {
    db.db
        .query_row("SELECT count(*) FROM session_previews", [], |r| r.get(0))
        .unwrap()
}

#[test]
fn strict_never_writes_preview_bytes() {
    let temp = tempdir().unwrap();
    let mut db = Cache::open(temp.path(), &identity(A)).unwrap();
    db.put_batch(&[sample(FILE)]).unwrap();
    for _ in 0..2 {
        assert!(db
            .lookup(FILE, None)
            .unwrap()
            .unwrap()
            .metadata
            .unwrap()
            .preview
            .is_none());
    }
    assert_eq!(previews(&db), 0);
    drop(db);
    let bytes = fs::read(path(temp.path())).unwrap();
    let marker = b"synthetic-preview";
    assert!(!bytes.windows(marker.len()).any(|s| s == marker));
}

#[test]
fn standard_truncates_unicode_and_reopens_with_empty_memory() {
    let temp = tempdir().unwrap();
    let mut db = Cache::open_with_policy(temp.path(), &identity(A), standard()).unwrap();
    let mut row = sample(FILE);
    row.metadata.as_mut().unwrap().preview = Some("叶🌱".repeat(100));
    db.put_batch(&[row]).unwrap();
    drop(db);
    let mut db = Cache::open_with_policy(temp.path(), &identity(A), standard()).unwrap();
    assert_eq!(db.stats().hit_rate(), None);
    let item = db.lookup(FILE, None).unwrap().unwrap();
    assert_eq!(item.metadata.unwrap().preview, Some("叶🌱".repeat(60)));
    assert_eq!(db.stats().sqlite_hits, 1);
    assert_eq!(db.stats().entries, 1);
}

#[test]
fn switching_to_strict_revokes_pending_work_and_clears_disk_and_memory() {
    let temp = tempdir().unwrap();
    let id = identity(A);
    let mut db = Cache::open_with_policy(temp.path(), &id, standard()).unwrap();
    db.put_batch(&[sample(FILE)]).unwrap();
    db.lookup(FILE, None).unwrap();
    let scan = db.begin_scan();
    db.set_policy(CachePolicy::default()).unwrap();
    assert_eq!(
        db.commit_scan(scan, Coverage::Complete).err(),
        Some(Error::StaleScan)
    );
    assert_eq!(db.stats().entries, 0);
    assert_eq!(previews(&db), 0);
    assert!(db
        .get(FILE)
        .unwrap()
        .unwrap()
        .metadata
        .unwrap()
        .preview
        .is_none());
    db.set_policy(standard()).unwrap();
    db.put_batch(&[sample(FILE)]).unwrap();
    drop(db);
    assert_eq!(previews(&Cache::open(temp.path(), &id).unwrap()), 0);
}

#[test]
fn parser_upgrade_keeps_file_index_and_requests_reparse() {
    let temp = tempdir().unwrap();
    let id = identity(A);
    Cache::open_with_policy(temp.path(), &id, standard())
        .unwrap()
        .put_batch(&[sample(FILE)])
        .unwrap();
    let mut db = Cache::open_with_policy(
        temp.path(),
        &id,
        CachePolicy {
            parser_version: 2,
            ..standard()
        },
    )
    .unwrap();
    assert_eq!(db.stats().parser_invalidations, 1);
    assert_eq!(db.file_count().unwrap(), 1);
    assert_eq!(previews(&db), 0);
    assert!(db.lookup(FILE, None).unwrap().is_none());
    let mut scan = db.begin_scan();
    let mut item = sample(FILE);
    scan.observe(FILE, item.file_size, item.modified_at)
        .unwrap();
    let report = db.commit_scan(scan, Coverage::Complete).unwrap();
    assert_eq!(report.pending, [FILE]);
    assert_eq!(
        db.store_metadata(&report, &[item.clone()]),
        Err(Error::InvalidInput)
    );
    item.metadata.as_mut().unwrap().parser_version = 2;
    db.store_metadata(&report, &[item]).unwrap();
    assert!(db.lookup(FILE, None).unwrap().is_some());
}

#[test]
fn same_stamp_changed_prefix_invalidates_both_tiers() {
    let temp = tempdir().unwrap();
    let mut db = Cache::open_with_policy(temp.path(), &identity(A), standard()).unwrap();
    db.put_batch(&[sample(FILE)]).unwrap();
    assert!(db.lookup(FILE, Some(b"abcd-tail")).unwrap().is_some());
    assert_eq!(
        db.lookup(FILE, Some(b"ab")).err(),
        Some(Error::InvalidInput)
    );
    assert!(db.lookup(FILE, Some(b"abce")).unwrap().is_none());
    assert!(db.lookup(FILE, None).unwrap().is_none());
    assert_eq!(db.stats().entries, 0);
    assert_eq!(db.stats().prefix_changes, 1);
    assert_eq!(db.stats().prefix_checks, 2);
    assert_eq!(db.stats().misses, 2);
    assert_eq!(previews(&db), 0);
    assert_eq!(db.file_count().unwrap(), 1);
}

#[test]
fn recency_and_misses_are_counted_across_tiers() {
    let temp = tempdir().unwrap();
    let mut db = Cache::open_with_policy(
        temp.path(),
        &identity(A),
        CachePolicy {
            max_entries: 2,
            ..standard()
        },
    )
    .unwrap();
    db.put_batch(&[sample("a.jsonl"), sample("b.jsonl"), sample("c.jsonl")])
        .unwrap();
    for key in ["a", "b", "a", "c", "a", "b"] {
        db.lookup(&format!("{key}.jsonl"), None).unwrap().unwrap();
    }
    assert!(db.lookup("absent.jsonl", None).unwrap().is_none());
    let stats = db.stats();
    assert_eq!(
        (stats.memory_hits, stats.sqlite_hits, stats.misses),
        (2, 4, 1)
    );
    assert_eq!((stats.entries, stats.evictions), (2, 2));
    assert_eq!(stats.hit_rate(), Some(6.0 / 7.0));
}

#[test]
fn byte_budget_and_oversized_rows_do_not_evict_unrelated_entries() {
    let temp = tempdir().unwrap();
    let mut db = Cache::open_with_policy(
        temp.path(),
        &identity(A),
        CachePolicy {
            max_bytes: 600,
            ..standard()
        },
    )
    .unwrap();
    let mut large = sample("large.jsonl");
    large.metadata.as_mut().unwrap().project_path = "p".repeat(1000);
    db.put_batch(&[
        sample("a.jsonl"),
        sample("b.jsonl"),
        sample("c.jsonl"),
        large,
    ])
    .unwrap();
    for name in ["a", "b", "c", "large", "c"] {
        db.lookup(&format!("{name}.jsonl"), None).unwrap().unwrap();
    }
    assert!(db.stats().estimated_bytes <= 600);
    assert!(db.stats().evictions > 0);
    assert_eq!(db.stats().memory_hits, 1);
}

#[test]
fn partial_scan_and_manual_changes_cannot_leak_hot_rows() {
    let temp = tempdir().unwrap();
    let mut db = Cache::open_with_policy(temp.path(), &identity(A), standard()).unwrap();
    db.put_batch(&[sample(FILE)]).unwrap();
    db.lookup(FILE, None).unwrap();
    let scan = db.begin_scan();
    db.commit_scan(scan, Coverage::Partial).unwrap();
    assert!(db.lookup(FILE, None).unwrap().is_none());
    assert_eq!(previews(&db), 1);
    db.set_policy(CachePolicy::default()).unwrap();
    assert_eq!(previews(&db), 0);
    db.put_batch(&[sample("a.jsonl")]).unwrap();
    db.lookup("a.jsonl", None).unwrap();
    db.remove("a.jsonl").unwrap();
    assert!(db.lookup("a.jsonl", None).unwrap().is_none());
}

#[test]
fn v2_upgrade_preserves_structure_and_does_not_invent_previews() {
    let temp = tempdir().unwrap();
    let id = identity(A);
    Cache::open(temp.path(), &id)
        .unwrap()
        .put_batch(&[record(FILE)])
        .unwrap();
    Connection::open(path(temp.path()))
        .unwrap()
        .execute_batch(
            "DROP TABLE helper_revisions; DROP TABLE session_previews; PRAGMA user_version=2;",
        )
        .unwrap();
    let mut db = Cache::open_with_policy(temp.path(), &id, standard()).unwrap();
    assert!(db.lookup(FILE, None).unwrap().unwrap() == record(FILE));
    assert_eq!(previews(&db), 0);
}

#[test]
fn ten_thousand_rows_reopen_and_keep_recent_page_hot() {
    use std::time::Instant;
    let temp = tempdir().unwrap();
    let id = identity(A);
    let rows: Vec<_> = (0..10_000)
        .map(|n| sample(&format!("demo/{n}.jsonl")))
        .collect();
    Cache::open_with_policy(temp.path(), &id, standard())
        .unwrap()
        .put_batch(&rows)
        .unwrap();
    let mut db = Cache::open_with_policy(temp.path(), &id, standard()).unwrap();
    let start = Instant::now();
    for row in &rows {
        assert!(db.lookup(&row.relative_path, None).unwrap().as_ref() == Some(row));
    }
    let cold = start.elapsed();
    let start = Instant::now();
    for row in &rows[9970..] {
        assert!(db.lookup(&row.relative_path, None).unwrap().is_some());
    }
    let warm = start.elapsed();
    let stats = db.stats();
    assert_eq!(stats.entries, 1024);
    assert_eq!(stats.evictions, 8976);
    assert_eq!((stats.memory_hits, stats.sqlite_hits), (30, 10000));
    assert!(stats.estimated_bytes <= standard().max_bytes);
    println!(
        "10k SQLite {cold:?}, 30 hot {warm:?}, estimated bytes {}",
        stats.estimated_bytes
    );
}

#[test]
fn committed_changes_invalidate_hot_rows_but_rollback_keeps_previous_snapshot() {
    let temp = tempdir().unwrap();
    let mut db = Cache::open_with_policy(temp.path(), &identity(A), standard()).unwrap();
    db.put_batch(&[sample(FILE), sample("b.jsonl")]).unwrap();
    let old = db.lookup(FILE, None).unwrap().unwrap();
    db.lookup("b.jsonl", None).unwrap();
    db.db
        .execute_batch(
            "CREATE TEMP TRIGGER fail BEFORE INSERT ON session_previews
        BEGIN SELECT RAISE(ABORT,'abort'); END;",
        )
        .unwrap();
    let mut changed = sample(FILE);
    changed.modified_at += 1;
    assert_eq!(db.put_batch(&[changed.clone()]), Err(Error::Storage));
    assert!(db.lookup(FILE, None).unwrap() == Some(old));
    assert_eq!(db.stats().memory_hits, 1);
    let mut scan = db.begin_scan();
    scan.observe(FILE, changed.file_size, changed.modified_at)
        .unwrap();
    db.commit_scan(scan, Coverage::Complete).unwrap();
    assert_eq!(db.stats().entries, 0);
    assert!(db.lookup(FILE, None).unwrap().is_none());
    assert!(db.lookup("b.jsonl", None).unwrap().is_none());
}

#[test]
fn policies_and_stats_are_isolated_by_source() {
    let temp = tempdir().unwrap();
    let mut a = Cache::open_with_policy(temp.path(), &identity(A), standard()).unwrap();
    let mut b = Cache::open(temp.path(), &identity(B)).unwrap();
    for db in [&mut a, &mut b] {
        db.put_batch(&[sample(FILE)]).unwrap();
        db.lookup(FILE, None).unwrap();
    }
    assert!(a
        .lookup(FILE, None)
        .unwrap()
        .unwrap()
        .metadata
        .unwrap()
        .preview
        .is_some());
    assert_eq!(b.stats().memory_hits, 0);
    assert!(b
        .lookup(FILE, None)
        .unwrap()
        .unwrap()
        .metadata
        .unwrap()
        .preview
        .is_none());
    assert_eq!((previews(&a), previews(&b)), (1, 0));
}
