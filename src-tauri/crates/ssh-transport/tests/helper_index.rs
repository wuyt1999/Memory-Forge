use memory_forge_helper_client::{Client, Limits};
use memory_forge_remote_cache::{CacheMode, CachePolicy, Coverage, Identity};
use memory_forge_ssh::helper_index::{Batch, Error, Source};
use tempfile::{tempdir, TempDir};
use tokio::{
    process::Command,
    time::{timeout, Duration},
};

const A: &str = "ssh-01234567-0000-4000-8000-000000000001";
const B: &str = "ssh-01234567-0000-4000-8000-000000000002";
async fn open(root: &TempDir, id: &str, mode: &str, standard: bool) -> Source {
    let mut cmd = Command::new(std::env::var_os("MF_TEST_NODE").unwrap_or_else(|| "node".into()));
    cmd.env_remove("NODE_OPTIONS")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/tests/index-peer.cjs"))
        .arg(mode);
    let client = Client::start(cmd, Limits::default()).await.unwrap();
    let identity = Identity::new(id, [1; 32], "test", "/home/test/.codex", 1).unwrap();
    let policy = CachePolicy {
        mode: if standard {
            CacheMode::Standard
        } else {
            CacheMode::Strict
        },
        ..Default::default()
    };
    Source::open(client, root.path(), identity, policy)
        .await
        .unwrap()
}

#[tokio::test]
async fn pages_revision_only_change_and_two_complete_absences() {
    let t = tempdir().unwrap();
    let mut s = open(&t, A, "delta", true).await;
    {
        let v = s.refresh().await.unwrap();
        assert_eq!(v.paths().len(), 101);
        assert_eq!(v.index_remaining().await.unwrap().stored, 101);
        assert_eq!(
            v.metadata("0.jsonl")
                .await
                .unwrap()
                .unwrap()
                .preview
                .as_deref(),
            Some("private-delta")
        );
    }
    {
        let v = s.refresh().await.unwrap();
        assert_eq!(v.report().modified, ["1.jsonl"]);
        assert_eq!(v.report().missing, ["100.jsonl"]);
        assert!(v.metadata("100.jsonl").await.is_err());
        assert_eq!(v.index_remaining().await.unwrap().stored, 1);
    }
    let v = s.refresh().await.unwrap();
    assert_eq!(v.report().removed, ["100.jsonl"]);
    assert_eq!(v.index_remaining().await.unwrap(), Batch::default());
}

#[tokio::test]
async fn reopen_modes_and_identical_paths_across_sources() {
    let t = tempdir().unwrap();
    for (id, mode, standard, count) in [
        (A, "alpha", true, 101),
        (B, "beta", true, 101),
        (A, "alpha", true, 0),
        (A, "strict", false, 0),
        (A, "strict", false, 0),
        (B, "beta", true, 0),
        (A, "refill", true, 0),
    ] {
        let mut s = open(&t, id, mode, standard).await;
        {
            let v = s.refresh().await.unwrap();
            assert_eq!(v.index_remaining().await.unwrap().stored, count);
            if mode == "refill" {
                assert!(v
                    .metadata("0.jsonl")
                    .await
                    .unwrap()
                    .unwrap()
                    .preview
                    .is_none());
                v.visible(&["0.jsonl".into()]).await.unwrap();
                assert!(v
                    .metadata("1.jsonl")
                    .await
                    .unwrap()
                    .unwrap()
                    .preview
                    .is_none());
            }
            assert_eq!(
                v.metadata("0.jsonl").await.unwrap().unwrap().preview,
                standard.then(|| format!("private-{mode}"))
            );
        }
        s.disconnect().await.unwrap();
    }
}

#[tokio::test]
async fn priority_and_detail_prefix_verification() {
    let t = tempdir().unwrap();
    let mut s = open(&t, A, "priority", true).await;
    let v = s.refresh().await.unwrap();
    let (indexed, detail) = tokio::join!(biased;v.index_remaining(),v.detail("0.jsonl"));
    assert_eq!(indexed.unwrap().stored, 101);
    assert_eq!(detail.unwrap(), b"fixture");
    drop(v);
    s.disconnect().await.unwrap();
    let mut s = open(&t, A, "corrupt", true).await;
    let v = s.refresh().await.unwrap();
    assert!(matches!(v.detail("0.jsonl").await, Err(Error::Changed)));
    assert!(v.metadata("0.jsonl").await.unwrap().is_none());
}

#[tokio::test]
async fn cancel_background_then_resume_only_missing_metadata() {
    let t = tempdir().unwrap();
    let mut s = open(&t, A, "cancel", false).await;
    {
        let v = s.refresh().await.unwrap();
        assert_eq!(v.index_next().await.unwrap().unwrap().stored, 16);
        assert!(timeout(Duration::from_millis(150), v.index_next())
            .await
            .is_err());
        assert_eq!(v.detail("0.jsonl").await.unwrap(), b"fixture");
    }
    let v = s.refresh().await.unwrap();
    assert_eq!(v.report().pending.len(), 85);
    assert_eq!(v.index_remaining().await.unwrap().stored, 85);
}

#[tokio::test]
async fn bad_batch_rolls_back_and_unavailable_entries_remain_pending() {
    let t = tempdir().unwrap();
    let mut s = open(&t, A, "wrong", false).await;
    {
        let v = s.refresh().await.unwrap();
        assert!(matches!(v.index_next().await, Err(Error::Changed)));
        assert!(v.metadata("0.jsonl").await.unwrap().is_none());
    }
    s.disconnect().await.unwrap();
    let mut s = open(&t, A, "skip", false).await;
    {
        let v = s.refresh().await.unwrap();
        assert_eq!(v.report().pending.len(), 101);
        assert_eq!(
            v.index_remaining().await.unwrap(),
            Batch {
                stored: 100,
                skipped: 1
            }
        );
    }
    assert_eq!(s.refresh().await.unwrap().report().pending, ["0.jsonl"]);
}

#[tokio::test]
async fn failed_second_page_never_commits_and_partial_coverage_hides() {
    let t = tempdir().unwrap();
    let mut s = open(&t, A, "broken", false).await;
    s.refresh().await.unwrap().index_remaining().await.unwrap();
    assert!(s.refresh().await.is_err());
    assert_eq!(s.refresh().await.unwrap().report().generation, 2);
    s.disconnect().await.unwrap();
    let mut s = open(&t, A, "partial", false).await;
    s.refresh().await.unwrap();
    for _ in 0..2 {
        let v = s.refresh().await.unwrap();
        assert_eq!(v.report().coverage, Coverage::Partial);
        assert!(v.report().removed.is_empty());
        assert_eq!(v.report().unverified, 1);
        assert!(v.metadata("0.jsonl").await.is_err());
    }
}

#[tokio::test]
async fn strict_visible_previews_are_ephemeral_and_scoped() {
    let t = tempdir().unwrap();
    let mut s = open(&t, A, "visible", false).await;
    let v = s.refresh().await.unwrap();
    let rows = v.visible(&v.paths()[..2]).await.unwrap();
    assert_eq!(rows.len(), 2);
    use memory_forge_remote_protocol::Item;
    let Item::Available {
        summary: Some(s), ..
    } = &rows[0]
    else {
        panic!()
    };
    assert_eq!(s.preview, "private-visible");
    let Item::Available {
        summary: Some(agent),
        ..
    } = &rows[1]
    else {
        panic!()
    };
    assert!(agent.agent.is_some());
    assert!(v.metadata("1.jsonl").await.unwrap().is_none());
    assert_eq!(v.index_remaining().await.unwrap().stored, 99);
    assert!(v
        .metadata("0.jsonl")
        .await
        .unwrap()
        .unwrap()
        .preview
        .is_none());
    assert!(v.visible(&["other.jsonl".into()]).await.is_err());
    assert!(v.visible(&v.paths()[..17]).await.is_err());
    assert!(v
        .visible(&["0.jsonl".into(), "0.jsonl".into()])
        .await
        .is_err());
}

#[tokio::test]
async fn cached_preview_needs_fresh_permission_even_in_the_same_snapshot() {
    let root = tempdir().unwrap();
    let mut s = open(&root, A, "revoked", true).await;
    let view = s.refresh().await.unwrap();
    view.index_remaining().await.unwrap();
    let verified = view.verified_previews(&view.paths()[..30]).await.unwrap();
    assert_eq!(verified.len(), 29);
    assert!(!verified.contains_key("0.jsonl"));
    assert!(verified.contains_key("1.jsonl"));
}
