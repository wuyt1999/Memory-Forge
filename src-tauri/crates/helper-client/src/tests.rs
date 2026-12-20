use super::*;

fn peer(mode: &str) -> Command {
    let mut cmd = Command::new(std::env::var_os("MF_TEST_NODE").unwrap_or_else(|| "node".into()));
    cmd.env_remove("NODE_OPTIONS")
        .arg(concat!(env!("CARGO_MANIFEST_DIR"), "/src/peer.cjs"))
        .arg(mode);
    cmd
}
async fn connect(mode: &str) -> Client {
    Client::start(
        peer(mode),
        Limits {
            request: Duration::from_secs(5),
            cancellation: Duration::from_millis(350),
            ..Default::default()
        },
    )
    .await
    .unwrap()
}
async fn first(c: &Client) -> (Snapshot, Item) {
    let Output::Page {
        snapshot,
        total: 1,
        skipped_directories: 0,
        mut items,
    } = c.page(None, 0, 30, true).unwrap().wait().await.unwrap()
    else {
        panic!()
    };
    (snapshot, items.pop().unwrap())
}
async fn started(p: &Pending) {
    let mut progress = p.progress();
    timeout(
        Duration::from_secs(4),
        progress.wait_for(|v| *v == Some((1, 2))),
    )
    .await
    .unwrap()
    .unwrap();
}
async fn stopped(c: &Client) {
    let mut finished = c.finished.clone();
    timeout(Duration::from_secs(4), finished.wait_for(|v| *v))
        .await
        .unwrap()
        .unwrap();
    assert!(c.is_closed());
}

#[tokio::test]
async fn handshake_page_and_split_utf8() {
    let c = connect("normal").await;
    assert_eq!(c.helper_version, "0.1.0");
    let (s, item) = first(&c).await;
    let detail = c.detail(&s, &item).unwrap();
    started(&detail).await;
    let Output::Detail(bytes) = detail.wait().await.unwrap() else {
        panic!()
    };
    assert_eq!(bytes, "{\"payload\":{\"message\":\"薄荷🌱\"}}\n".as_bytes());
    c.disconnect().await.unwrap();
    c.disconnect().await.unwrap();
    assert_eq!(c.page(None, 0, 1, true).err(), Some(Error::Closed));
}

#[tokio::test]
async fn capability_refusal_keeps_inventory_available() {
    let c = connect("limited").await;
    let (s, item) = first(&c).await;
    assert_eq!(c.detail(&s, &item).err(), Some(Error::Incompatible));
    first(&c).await;
    c.disconnect().await.unwrap();
}

#[tokio::test]
async fn startup_failures_are_distinct() {
    assert_eq!(
        Client::start(peer("incompatible"), Limits::default())
            .await
            .err(),
        Some(Error::Incompatible)
    );
    let limits = Limits {
        handshake: Duration::from_millis(250),
        ..Default::default()
    };
    assert_eq!(
        Client::start(peer("silent"), limits).await.err(),
        Some(Error::Timeout)
    );
    assert_eq!(
        Client::start(
            Command::new(concat!(env!("CARGO_MANIFEST_DIR"), "/absent-executable")),
            limits
        )
        .await
        .err(),
        Some(Error::Launch)
    );
}

#[tokio::test]
async fn foreground_overtakes_waiting_index_and_queue_is_bounded() {
    let c = connect("order").await;
    let (s, item) = first(&c).await;
    // No await between submissions on this current-thread runtime.
    let bg = c.background(&s, vec!["a".repeat(64)]).unwrap();
    assert_eq!(
        c.background(&s, vec!["a".repeat(64)]).err(),
        Some(Error::Busy)
    );
    let fg = c.detail(&s, &item).unwrap();
    assert!(matches!(fg.wait().await, Ok(Output::Detail(_))));
    assert!(matches!(bg.wait().await,Ok(Output::Summaries(v)) if v.len()==1));
    c.disconnect().await.unwrap();
}

#[tokio::test]
async fn dropped_queue_entry_is_not_sent() {
    let c = connect("crash").await;
    let (s, item) = first(&c).await;
    c.detail(&s, &item).unwrap().cancel();
    first(&c).await;
    c.disconnect().await.unwrap();
}

#[tokio::test]
async fn cancellation_drains_partial_header_and_terminal_before_reuse() {
    let c = connect("cancel").await;
    let (s, item) = first(&c).await;
    let p = c.detail(&s, &item).unwrap();
    started(&p).await;
    p.cancel();
    first(&c).await;
    c.disconnect().await.unwrap();
}

#[tokio::test]
async fn unacknowledged_cancel_reaps_uncooperative_peer() {
    let c = connect("ignore").await;
    let (s, item) = first(&c).await;
    let p = c.detail(&s, &item).unwrap();
    started(&p).await;
    let queued = c.page(None, 0, 1, true).unwrap();
    p.cancel();
    stopped(&c).await;
    assert_eq!(queued.wait().await.err(), Some(Error::Closed));
}

#[tokio::test]
async fn request_deadline_closes_stalled_transport() {
    let mut c = connect("stall").await;
    let (s, item) = first(&c).await;
    c.limits.request = Duration::from_millis(250);
    assert_eq!(
        c.detail(&s, &item).unwrap().wait().await.err(),
        Some(Error::Timeout)
    );
    stopped(&c).await;
}

#[tokio::test]
async fn malformed_frames_wrong_revision_and_changed_prefix_are_terminal() {
    for mode in ["oversize", "wrongId", "revision", "changed"] {
        let c = connect(mode).await;
        let (s, item) = first(&c).await;
        assert_eq!(
            c.detail(&s, &item).unwrap().wait().await.err(),
            Some(Error::Protocol),
            "{mode}"
        );
        stopped(&c).await;
    }
}

#[tokio::test]
async fn process_exit_or_truncation_never_returns_partial_bytes() {
    for mode in ["crash", "truncated"] {
        let c = connect(mode).await;
        let (s, item) = first(&c).await;
        assert_eq!(
            c.detail(&s, &item).unwrap().wait().await.err(),
            Some(Error::Closed)
        );
        stopped(&c).await;
    }
}

#[tokio::test]
async fn row_error_discards_bytes_and_preserves_channel() {
    let c = connect("denied").await;
    let (s, item) = first(&c).await;
    assert_eq!(
        c.detail(&s, &item).unwrap().wait().await.err(),
        Some(Error::Remote(Code::PermissionDenied))
    );
    first(&c).await;
    c.disconnect().await.unwrap();
}

#[tokio::test]
async fn disconnect_invalidates_buffered_active_and_queued_work() {
    let c = connect("stall").await;
    let (s, item) = first(&c).await;
    let buffered = c.page(Some(&s), 0, 30, true).unwrap();
    let active = c.detail(&s, &item).unwrap();
    started(&active).await;
    let queue = c.page(None, 0, 30, true).unwrap();
    c.disconnect().await.unwrap();
    for job in [buffered, active, queue] {
        assert_eq!(job.wait().await.err(), Some(Error::Closed));
    }
    let new = connect("normal").await;
    let (fresh, _) = first(&new).await;
    assert_eq!(s.id, fresh.id);
    assert_eq!(new.detail(&s, &item).err(), Some(Error::Stale));
    assert_eq!(new.page(Some(&s), 0, 30, true).err(), Some(Error::Stale));
    assert_eq!(
        new.background(&s, vec!["a".repeat(64)]).err(),
        Some(Error::Stale)
    );
    new.disconnect().await.unwrap();
}

#[tokio::test]
async fn invalid_outgoing_requests_do_not_poison_connection() {
    let c = connect("normal").await;
    let (s, _) = first(&c).await;
    assert_eq!(c.page(None, 1, 1, true).err(), Some(Error::Invalid));
    assert_eq!(
        c.background(&s, vec!["z".repeat(64)])
            .unwrap()
            .wait()
            .await
            .err(),
        Some(Error::Invalid)
    );
    first(&c).await;
    c.disconnect().await.unwrap();
}

#[tokio::test]
async fn foreground_queue_has_a_hard_limit() {
    let c = connect("stall").await;
    let (s, item) = first(&c).await;
    let active = c.detail(&s, &item).unwrap();
    started(&active).await;
    let waiting = (0..8)
        .map(|_| c.page(None, 0, 1, true).unwrap())
        .collect::<Vec<_>>();
    assert_eq!(c.page(None, 0, 1, true).err(), Some(Error::Busy));
    c.disconnect().await.unwrap();
    for request in waiting {
        assert_eq!(request.wait().await.err(), Some(Error::Closed));
    }
}

#[tokio::test]
async fn drop_revokes_work_and_reaps_even_if_child_ignores_eof() {
    let c = connect("ignore").await;
    let (s, item) = first(&c).await;
    let pending = c.detail(&s, &item).unwrap();
    started(&pending).await;
    let mut finished = c.finished.clone();
    drop(c);
    assert_eq!(pending.wait().await.err(), Some(Error::Closed));
    timeout(Duration::from_secs(6), finished.wait_for(|v| *v))
        .await
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn manifest_size_must_match_complete_even_for_well_formed_stream() {
    let c = connect("normal").await;
    let (s, mut item) = first(&c).await;
    if let Item::Available { size, .. } = &mut item {
        *size += 1;
    }
    assert_eq!(
        c.detail(&s, &item).unwrap().wait().await.err(),
        Some(Error::Protocol)
    );
    stopped(&c).await;
}
