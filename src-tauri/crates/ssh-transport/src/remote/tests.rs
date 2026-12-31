#[path = "../../../session-core/fixtures/contract.rs"]
mod contract;

use super::*;
use crate::{tests::peer, ConnectionManager};

async fn scan(pool: &mut ConnectionManager, id: &str, mode: &str) -> Inventory {
    let mut command = peer(mode);
    command.env("MF_SYNTHETIC_RECORD", contract::RECORD);
    let connection = pool.simulated(id, command).unwrap();
    connection.ready().await.unwrap();
    Inventory::scan(connection).await.unwrap()
}

#[tokio::test]
async fn remote_matches_the_shared_local_projection_without_edit_targets() {
    let mut pool = ConnectionManager::default();
    let mut inventory = scan(&mut pool, "ssh-a", "rollout-projection").await;
    let page = inventory.page(0, PAGE_SIZE).await.unwrap();
    let item = &page.items[0];
    let detail = inventory.detail(&item.session_key).await.unwrap();
    contract::assert_projection(item, &detail);
    assert_eq!(item.display_title, item.preview);
    assert_eq!(detail.title, item.display_title);
    assert!(!item.editable);
    assert!(detail.commands.is_empty());
    assert!(detail
        .blocks
        .iter()
        .all(|block| !block.editable && block.edit_target.is_empty()));
    pool.shutdown().await.unwrap();
}

#[tokio::test]
async fn only_the_requested_summary_is_read_once_and_reopened_for_access_checks() {
    let mut pool = ConnectionManager::default();
    let mut inventory = scan(&mut pool, "ssh-a", "rollout-lazy").await;
    assert_eq!(inventory.total(), 3);
    assert!(inventory.summaries.is_empty());
    // The peer rejects off-page opens and any READ on the second handle.
    for _ in 0..2 {
        let page = inventory.page(0, 1).await.unwrap();
        assert_eq!(page.next_offset, Some(1));
        assert_eq!(page.items[0].preview, "first");
    }
    assert_eq!(inventory.summaries.len(), 1);
    pool.shutdown().await.unwrap();
}

#[tokio::test]
async fn global_order_stable_pagination_and_full_linux_project_names() {
    let mut pool = ConnectionManager::default();
    let mut inventory = scan(&mut pool, "ssh-a", "rollout-pages").await;
    let first = inventory.page(0, 2).await.unwrap();
    assert_eq!(first.total, 3);
    assert_eq!(first.items[0].preview, "first");
    assert_eq!(first.items[0].updated_at, "99000000000");
    assert_eq!(first.items[1].preview, "second");
    let tail = inventory.page(first.next_offset.unwrap(), 2).await.unwrap();
    assert_eq!(tail.items[0].preview, "third");
    assert!(tail.next_offset.is_none());
    let all = inventory.page(0, PAGE_SIZE).await.unwrap();
    assert_eq!(all.groups.len(), 2);
    assert_eq!(all.groups[0].cwd, "/甲/团队/演示");
    assert_eq!(all.groups[0].positions, [0, 1]);
    assert_eq!(all.groups[1].cwd, "/乙/团队/演示");
    assert_eq!(all.groups[1].positions, [2]);
    assert_eq!(all.items[0].session_id, all.items[1].session_id);
    assert_ne!(all.items[0].session_key, all.items[1].session_key);
    assert!(inventory
        .page(usize::MAX, 1)
        .await
        .unwrap()
        .items
        .is_empty());
    for limit in [0, 101] {
        assert!(matches!(inventory.page(0, limit).await, Err(Error::Limit)));
    }
    pool.shutdown().await.unwrap();
}

#[tokio::test]
async fn foreign_keys_and_stale_connections_cannot_access_another_inventory() {
    let mut pool = ConnectionManager::default();
    let mut a = scan(&mut pool, "ssh-a", "rollout-pages").await;
    let mut b = scan(&mut pool, "ssh-b", "rollout-pages").await;
    let key = a.page(0, 1).await.unwrap().items.remove(0).session_key;
    assert_eq!(key.len(), 64);
    assert_ne!(key, b.files[0].key);
    for invalid in [key.as_str(), "../auth.json", "2025/01/老会话.jsonl"] {
        assert!(matches!(
            b.detail(invalid).await,
            Err(Error::UnknownSession)
        ));
    }
    pool.disconnect("ssh-a").await.unwrap();
    let again = scan(&mut pool, "ssh-a", "rollout-pages").await;
    assert_eq!(again.files[0].key, key);
    assert!(matches!(a.page(0, 1).await, Err(Error::Closed)));
    assert!(matches!(a.detail(&key).await, Err(Error::Closed)));
    pool.shutdown().await.unwrap();
}

#[tokio::test]
async fn unreadable_subtrees_are_counted_without_hiding_siblings() {
    let mut pool = ConnectionManager::default();
    let mut inventory = scan(&mut pool, "ssh-a", "rollout-partial-tree").await;
    assert_eq!(inventory.skipped_directories(), 2);
    let page = inventory.page(0, PAGE_SIZE).await.unwrap();
    assert_eq!(page.total, 1);
    assert_eq!(page.items[0].display_title, "visible");
    assert!(page.unavailable.is_empty());
    pool.shutdown().await.unwrap();
}

#[tokio::test]
async fn denied_root_is_not_an_empty_inventory() {
    let mut pool = ConnectionManager::default();
    let connection = pool
        .simulated("ssh-a", peer("rollout-root-denied"))
        .unwrap();
    connection.ready().await.unwrap();
    assert!(matches!(
        Inventory::scan(connection).await,
        Err(Error::Denied)
    ));
    pool.shutdown().await.unwrap();
}

#[tokio::test]
async fn one_denied_file_does_not_skip_or_duplicate_the_next_page() {
    let mut pool = ConnectionManager::default();
    let mut inventory = scan(&mut pool, "ssh-a", "rollout-denied").await;
    let page = inventory.page(0, 2).await.unwrap();
    assert_eq!(page.items.len(), 1);
    assert_eq!(
        page.unavailable,
        [(inventory.files[1].key.clone(), Error::Denied)]
    );
    let next = inventory.page(page.next_offset.unwrap(), 2).await.unwrap();
    assert_eq!(next.items[0].preview, "third");
    pool.shutdown().await.unwrap();
}

#[tokio::test]
async fn short_reads_and_split_utf8_across_packets_preserve_the_whole_session() {
    let mut pool = ConnectionManager::default();
    let mut inventory = scan(&mut pool, "ssh-a", "rollout-short").await;
    let page = inventory.page(0, 1).await.unwrap();
    assert_eq!(page.items[0].preview, "x".repeat(120));
    let detail = inventory.detail(&page.items[0].session_key).await.unwrap();
    assert_eq!(detail.blocks.len(), 2);
    assert!(detail.blocks[0].content.ends_with('🌱'));
    assert_eq!(detail.blocks[1].content, "尾".repeat(32_000));
    pool.shutdown().await.unwrap();
}

#[tokio::test]
async fn refuses_stale_listing_mid_read_edits_replacement_and_early_eof() {
    let mut pool = ConnectionManager::default();
    for mode in [
        "rollout-stale",
        "rollout-change",
        "rollout-replace",
        "rollout-eof",
    ] {
        let mut inventory = scan(&mut pool, "ssh-a", mode).await;
        let result = inventory.detail(&inventory.files[0].key.clone()).await;
        assert_eq!(result.err(), Some(Error::Changed), "{mode}");
        assert_eq!(inventory.connection.phase(), Phase::Ready);
        pool.disconnect("ssh-a").await.unwrap();
    }
}

#[tokio::test]
async fn summary_falls_back_at_limit_and_oversized_detail_is_never_downloaded() {
    let mut pool = ConnectionManager::default();
    let mut inventory = scan(&mut pool, "ssh-a", "rollout-huge").await;
    let page = inventory.page(0, 1).await.unwrap();
    let item = &page.items[0];
    assert_eq!(item.display_title, "same-thread");
    assert!(item.preview.is_empty());
    assert_eq!(
        inventory.detail(&item.session_key).await.err(),
        Some(Error::Limit)
    );
    assert_eq!(inventory.connection.phase(), Phase::Ready);
    pool.shutdown().await.unwrap();
}

#[tokio::test]
async fn invalid_tail_cannot_be_displayed_as_a_complete_snapshot() {
    let mut pool = ConnectionManager::default();
    let mut inventory = scan(&mut pool, "ssh-a", "rollout-invalid").await;
    assert_eq!(
        inventory
            .detail(&inventory.files[0].key.clone())
            .await
            .err(),
        Some(Error::InvalidRecording)
    );
    assert!(matches!(
        decode(vec![0xff], "k", "f"),
        Err(Error::InvalidRecording)
    ));
    pool.shutdown().await.unwrap();
}

#[tokio::test]
async fn equal_length_rewrite_within_the_same_second_invalidates_cached_summary() {
    let mut pool = ConnectionManager::default();
    let mut inventory = scan(&mut pool, "ssh-a", "rollout-same-size").await;
    let first = inventory.page(0, 1).await.unwrap();
    let key = &first.items[0].session_key;
    assert_eq!(inventory.detail(key).await.err(), Some(Error::Changed));
    let page = inventory.page(0, 1).await.unwrap();
    assert!(page.items.is_empty());
    assert_eq!(page.unavailable, [(key.clone(), Error::Changed)]);
    pool.shutdown().await.unwrap();
}

#[tokio::test]
async fn indexing_yields_to_pages_and_resumes_only_missing_metadata() {
    for standard in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        let mut pool = ConnectionManager::default();
        for pass in 0..2 {
            let mut inv = scan(&mut pool, "ssh-lab-a", "rollout-pages").await;
            inv.attach_cache(LabCache::at(temp.path(), &lab_id(), standard).unwrap())
                .await;
            if pass == 0 {
                let first = inv.page(0, 1).await.unwrap();
                assert_eq!(inv.cache_status()["pending"], 2);
                inv.index_step().await.unwrap();
                assert_eq!(inv.cache_status()["pending"], 1);
                assert!(inv.summaries.contains_key(&1));
                assert_eq!(inv.page(1, 1).await.unwrap().items[0].preview, "second");
                assert_eq!(inv.cache_status()["reads"], 2);
                assert_eq!(first.items.len(), 1);
            } else {
                assert_eq!(inv.cache_status()["scheduled"], 1);
                inv.index_step().await.unwrap();
                inv.index_step().await.unwrap();
                assert_eq!(inv.cache_status()["reads"], 1);
                assert_eq!(inv.cache_status()["pending"], 0);
            }
            pool.disconnect("ssh-lab-a").await.unwrap();
        }
    }
}

#[tokio::test]
async fn indexing_skips_denied_files_and_continues() {
    let temp = tempfile::tempdir().unwrap();
    let mut pool = ConnectionManager::default();
    let mut inv = scan(&mut pool, "ssh-lab-a", "rollout-denied").await;
    inv.attach_cache(LabCache::at(temp.path(), &lab_id(), true).unwrap())
        .await;
    for _ in 0..3 {
        inv.index_step().await.unwrap();
    }
    assert_eq!(inv.cache_status()["skipped"], 1);
    assert_eq!(inv.cache_status()["pending"], 0);
    assert_eq!(inv.cache_status()["reads"], 2);
    pool.shutdown().await.unwrap();
}

fn lab_id() -> memory_forge_remote_cache::Identity {
    memory_forge_remote_cache::Identity::new(
        "ssh-lab-a",
        [3; 32],
        "mf-test",
        "/home/mf-test/.codex",
        1,
    )
    .unwrap()
}

#[tokio::test]
async fn reconnect_checks_file_access_even_for_cached_previews() {
    let temp = tempfile::tempdir().unwrap();
    let mut pool = ConnectionManager::default();
    for mode in ["rollout-pages", "rollout-denied"] {
        let mut inventory = scan(&mut pool, "ssh-lab-a", mode).await;
        inventory
            .attach_cache(LabCache::at(temp.path(), &lab_id(), true).unwrap())
            .await;
        let page = inventory.page(0, 3).await.unwrap();
        if mode == "rollout-pages" {
            assert_eq!(page.items.len(), 3);
            assert_eq!(inventory.cache_status()["reads"], 3);
        } else {
            assert_eq!(page.items.len(), 2);
            assert_eq!(page.unavailable[0].1, Error::Denied);
            assert_eq!(inventory.cache_status()["reused"], 2);
            assert_eq!(inventory.cache_status()["reads"], 0);
            inventory.summaries.clear();
            assert_eq!(inventory.page(0, 1).await.unwrap().items.len(), 1);
        }
        pool.disconnect("ssh-lab-a").await.unwrap();
    }
}

#[tokio::test]
async fn cached_prefix_rejects_same_stamp_rewrite_and_evicts_stale_row() {
    let temp = tempfile::tempdir().unwrap();
    let mut pool = ConnectionManager::default();
    for first in [true, false] {
        let mut inventory = scan(&mut pool, "ssh-lab-a", "rollout-same-size").await;
        inventory
            .attach_cache(LabCache::at(temp.path(), &lab_id(), true).unwrap())
            .await;
        let page = inventory.page(0, 1).await.unwrap();
        if !first {
            assert_eq!(inventory.cache_status()["reused"], 1);
            assert_eq!(
                inventory.detail(&page.items[0].session_key).await.err(),
                Some(Error::Changed)
            );
        }
        pool.disconnect("ssh-lab-a").await.unwrap();
    }
    let db = memory_forge_remote_cache::Cache::open(temp.path(), &lab_id()).unwrap();
    assert_eq!(db.file_count().unwrap(), 0);
}

#[test]
fn rejects_rebound_cache_identity_instead_of_falling_back() {
    let temp = tempfile::tempdir().unwrap();
    drop(LabCache::at(temp.path(), &lab_id(), true).unwrap());
    let changed = memory_forge_remote_cache::Identity::new(
        "ssh-lab-a",
        [4; 32],
        "mf-test",
        "/home/mf-test/.codex",
        1,
    )
    .unwrap();
    assert_eq!(
        LabCache::at(temp.path(), &changed, true).err(),
        Some(Error::Denied)
    );
}

#[tokio::test]
async fn revoked_same_page_never_returns_old_preview_or_detail() {
    for (standard, prefetch, warm) in [
        (false, false, false),
        (true, false, false),
        (true, true, false),
        (true, false, true),
    ] {
        let temp = tempfile::tempdir().unwrap();
        let mut pool = ConnectionManager::default();
        if warm {
            let mut old = scan(&mut pool, "ssh-lab-a", "rollout-pages").await;
            old.attach_cache(LabCache::at(temp.path(), &lab_id(), true).unwrap())
                .await;
            old.page(1, 1).await.unwrap();
            pool.disconnect("ssh-lab-a").await.unwrap();
        }
        let mut inv = scan(&mut pool, "ssh-lab-a", "rollout-revoke").await;
        inv.attach_cache(LabCache::at(temp.path(), &lab_id(), standard).unwrap())
            .await;
        if prefetch {
            inv.index_step().await.unwrap();
            inv.index_step().await.unwrap();
        } else {
            assert_eq!(inv.page(1, 1).await.unwrap().items[0].preview, "second");
        }
        assert_eq!(inv.cache_status()["reused"], usize::from(warm));
        let key = inv.files[1].key.clone();
        let denied = inv.page(0, 3).await.unwrap();
        assert_eq!(denied.unavailable, [(key.clone(), Error::Denied)]);
        assert_eq!(denied.items.len(), 2);
        assert!(!inv.summaries.contains_key(&1));
        assert_eq!(inv.detail(&key).await.err(), Some(Error::Denied));
        let restored = inv.page(1, 1).await.unwrap();
        assert_eq!(restored.items[0].preview, "second");
        assert_eq!(inv.cache_status()["reused"], usize::from(warm));
        assert!(inv.detail(&key).await.is_ok());
        pool.shutdown().await.unwrap();
    }
}

#[tokio::test]
async fn compressed_and_plain_windows_keep_independent_search_state() {
    let mut pool = ConnectionManager::default();
    let mut inv = scan(&mut pool, "ssh-a", "rollout-stream").await;
    let page = inv.page(0, 30).await.unwrap();
    assert_eq!(page.items.len(), 2);
    assert_eq!(page.unavailable.len(), 1);
    assert_eq!(page.items[0].preview, "compressed");
    let key = &page.items[1].session_key;
    assert!(inv.window(key, 0, false).await.unwrap().1);
    let (packed, more) = inv
        .window(&page.items[0].session_key, 0, true)
        .await
        .unwrap();
    assert!(!more);
    assert_eq!(packed.blocks[0].content, "compressed");
    #[cfg(windows)]
    {
        // Search results cannot confer write access. Opening the corresponding
        // timeline registers only the messages actually returned to that view.
        assert_eq!(inv.displayed.as_ref().unwrap().0, *key);
    }
    let (last, more) = inv.window(key, 1, false).await.unwrap();
    assert!(!more);
    assert_eq!(last.blocks.last().unwrap().content, "last");
    #[cfg(windows)]
    {
        let packed_key = &page.items[0].session_key;
        inv.window(packed_key, 0, false).await.unwrap();
        let (shown, ids) = inv.displayed.as_ref().unwrap();
        assert_eq!(shown, packed_key);
        assert!(ids.contains(&inspection::signature("user", "compressed")));
    }
    assert!(matches!(
        inv.window(key, 1, false).await,
        Err(Error::Changed)
    ));
    pool.shutdown().await.unwrap();
}

#[tokio::test]
async fn title_index_only_on_request_preserves_preview() {
    let mut pool = ConnectionManager::default();
    let mut inv = scan(&mut pool, "ssh-a", "rollout-titles").await;
    assert!(inv.load_titles().await.unwrap());
    let page = inv.page(0, 1).await.unwrap();
    let item = &page.items[0];
    assert_eq!(item.alias_title, "索引标题");
    assert_ne!(item.preview, item.display_title);
    let (detail, _) = inv.window(&item.session_key, 0, false).await.unwrap();
    assert_eq!(detail.title, item.alias_title);
    pool.shutdown().await.unwrap();
}

#[tokio::test]
async fn recent_appends_retry_only_before_the_first_summary() {
    let mut pool = ConnectionManager::default();
    let mut inv = scan(&mut pool, "ssh-a", "rollout-active").await;
    inv.titles
        .insert("same-thread".into(), "saved title".into());
    let page = inv.page(0, 2).await.unwrap();
    assert_eq!(page.items.len(), 2);
    assert!(page.unavailable.is_empty());
    for item in page.items {
        assert_eq!(item.display_title, "saved title");
        let (detail, _) = inv
            .read_window(&item.session_key, 0, false, true)
            .await
            .unwrap();
        assert_eq!(detail.blocks.last().unwrap().content, "appended");
    }
    let mut busy = scan(&mut pool, "ssh-b", "rollout-busy").await;
    let page = busy.page(0, 2).await.unwrap();
    assert!(page.items.is_empty());
    assert_eq!(page.unavailable.len(), 2);
    assert!(page.unavailable.iter().all(|(_, e)| *e == Error::Changed));
    pool.shutdown().await.unwrap();
}

#[tokio::test]
async fn lazy_pages_never_prefetch_recordings() {
    let mut pool = ConnectionManager::default();
    let mut inv = scan(&mut pool, "ssh-a", "rollout-titles").await;
    assert!(inv.start_listing().await.unwrap());
    let page = inv.page(0, PAGE_SIZE).await.unwrap();
    assert!(inv.summaries.is_empty());
    assert!(inv.files.iter().all(|f| f.prefix.is_none()));
    let item = &page.items[0];
    assert!(item.preview.is_empty());
    let (detail, _) = inv.window(&item.session_key, 0, false).await.unwrap();
    assert_eq!(detail.alias_title, "索引标题");
    assert_eq!(inv.summaries.len(), 1);
}

#[tokio::test]
async fn thousand_live_rows_only_read_selected_file_and_reuse_project() {
    let mut pool = ConnectionManager::default();
    for standard in [false, true] {
        let temp = tempfile::tempdir().unwrap();
        for warm in [false, true] {
            let mut inv = scan(&mut pool, "ssh-lab-a", "rollout-catalog").await;
            inv.attach_cache(LabCache::at(temp.path(), &lab_id(), standard).unwrap())
                .await;
            assert!(inv.start_listing().await.unwrap());
            assert_eq!(inv.total(), 1000);
            assert_eq!(inv.cache_status()["pending"], 0);
            inv.index_step().await.unwrap();
            let mut items = Vec::new();
            for offset in (0..1000).step_by(PAGE_SIZE) {
                items.extend(inv.page(offset, PAGE_SIZE).await.unwrap().items);
            }
            assert_eq!(items.len(), 1000);
            assert!(items.iter().all(|item| item.preview.is_empty()));
            assert_eq!(items[0].display_title, "Indexed");
            assert_eq!(items[0].cwd, if warm { "/workspace" } else { "" });
            assert_eq!(inv.cache_status()["reads"], 0);
            assert!(inv.files.iter().all(|file| file.prefix.is_none()));
            if !warm {
                let (detail, _) = inv.window(&items[0].session_key, 0, false).await.unwrap();
                assert_eq!(detail.cwd, "/workspace");
                assert_eq!(inv.cache_status()["reads"], 1);
            }
            pool.disconnect("ssh-lab-a").await.unwrap();
        }
    }
}

#[tokio::test]
async fn compare_cold_catalog_with_eager_summaries() {
    let mut pool = ConnectionManager::default();
    for lazy in [false, true] {
        let mode = if lazy {
            "rollout-catalog"
        } else {
            "rollout-eager"
        };
        let mut inv = scan(&mut pool, "ssh-a", mode).await;
        let start = std::time::Instant::now();
        if lazy {
            inv.start_listing().await.unwrap();
        } else {
            inv.load_titles().await.unwrap();
        }
        for offset in (0..1000).step_by(PAGE_SIZE) {
            let page = inv.page(offset, PAGE_SIZE).await.unwrap();
            assert!(page.unavailable.is_empty());
            assert_eq!(page.items.len(), PAGE_SIZE.min(1000 - offset));
            if offset == 0 {
                eprintln!("{mode} first page {:?}", start.elapsed());
            }
        }
        eprintln!("{mode} all pages {:?}", start.elapsed());
        assert_eq!(
            inv.files.iter().filter(|f| f.prefix.is_some()).count(),
            if lazy { 0 } else { 1000 }
        );
        pool.disconnect("ssh-a").await.unwrap();
    }
}

#[tokio::test]
async fn background_headers_skip_previews_and_do_not_bind_foreground_windows() {
    let mut pool = ConnectionManager::default();
    let mut inv = scan(&mut pool, "ssh-a", "rollout-projects").await;
    inv.start_listing().await.unwrap();
    let items = inv.page(0, PAGE_SIZE).await.unwrap().items;
    for (row, cwd) in items.iter().zip(["/work", "/packed"]) {
        let meta = inv.project_header(&row.session_key).await.unwrap();
        assert_eq!(meta.cwd, cwd);
        assert!(meta.preview.is_empty());
    }
    assert!(matches!(
        inv.project_header(&items[2].session_key).await,
        Err(Error::InvalidRecording)
    ));
    assert!(inv.summaries.is_empty());
    assert!(inv.files.iter().all(|f| f.prefix.is_none()));
    let (detail, _) = inv.window(&items[1].session_key, 0, false).await.unwrap();
    assert_eq!(detail.cwd, "/packed");
    pool.shutdown().await.unwrap();
}

#[tokio::test]
async fn discovered_project_survives_reconnect_without_a_preview() {
    let temp = tempfile::tempdir().unwrap();
    let mut pool = ConnectionManager::default();
    for warm in [false, true] {
        let mut inv = scan(&mut pool, "ssh-lab-a", "rollout-catalog").await;
        inv.attach_cache(LabCache::at(temp.path(), &lab_id(), false).unwrap())
            .await;
        inv.start_listing().await.unwrap();
        let item = inv.page(0, 1).await.unwrap().items.remove(0);
        assert_eq!(item.cwd, if warm { "/workspace" } else { "" });
        assert!(item.preview.is_empty());
        assert_eq!(inv.cache_status()["reads"], 0);
        if !warm {
            let data = inv.project_header(&item.session_key).await.unwrap();
            assert_eq!(data.cwd, "/workspace");
        }
        pool.disconnect("ssh-lab-a").await.unwrap();
    }
}
