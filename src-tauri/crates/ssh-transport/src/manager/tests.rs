use super::*;
use crate::tests::peer;

const A: &str = "ssh-fixture-a";
const B: &str = "ssh-fixture-b";
const FILE: &str = "2026/会话.jsonl";
const WAIT: Duration = Duration::from_secs(6);

fn start(manager: &mut ConnectionManager, id: &str, mode: &str) -> Connection {
    manager
        .begin(id, "synthetic", None, || Ok(peer(mode)))
        .unwrap()
}

async fn phase(connection: &Connection, expected: Phase) {
    let mut state = connection.subscribe();
    timeout(WAIT, state.wait_for(|p| *p == expected))
        .await
        .expect("state transition timed out")
        .expect("worker ended before transition");
}

#[tokio::test]
async fn duplicates_share_a_worker_and_a_different_target_cannot_reuse_it() {
    let mut pool = ConnectionManager::default();
    let a = start(&mut pool, A, "normal");
    assert_eq!(a.phase(), Phase::Connecting);
    let other = pool
        .begin(A, "synthetic", None, || panic!("extra process"))
        .unwrap();
    assert!(a.jobs.same_channel(&other.jobs));
    assert_eq!(
        pool.begin(A, "other", None, || panic!()).err(),
        Some(Error::BindingChanged)
    );
    assert_eq!(
        pool.begin(A, "synthetic", Some("/new"), || panic!()).err(),
        Some(Error::BindingChanged)
    );
    a.ready().await.unwrap();
    let (left, right) = tokio::join!(a.list(""), other.read_chunk(FILE, 0, 2));
    assert_eq!(left.unwrap().len(), 2);
    assert_eq!(right.unwrap(), b"1\n");
    pool.disconnect(A).await.unwrap();
    assert!(pool.get(A).is_none());
    assert_eq!(other.phase(), Phase::Disconnected);
    assert_eq!(other.list("").await, Err(Error::Closed));
}

#[test]
fn malformed_bindings_are_rejected_before_constructing_a_command() {
    let mut pool = ConnectionManager::default();
    for id in ["local", "mock-a", "ssh-", "ssh-../a", "ssh-bad id"] {
        assert_eq!(
            pool.begin(id, "lab", None, || panic!()).err(),
            Some(Error::InvalidBinding)
        );
    }
    assert_eq!(
        pool.begin(A, "-bad", None, || panic!()).err(),
        Some(Error::InvalidAlias)
    );
    assert_eq!(
        pool.begin(A, "lab", Some("../"), || panic!()).err(),
        Some(Error::UnsafePath)
    );
    assert!(pool.get(A).is_none());
}

#[tokio::test]
async fn connection_can_be_cancelled_before_launch_and_during_root_check() {
    let mut pool = ConnectionManager::default();
    let a = start(&mut pool, A, "stall-init");
    pool.disconnect(A).await.unwrap();
    assert_eq!(a.phase(), Phase::Disconnected);
    let b = start(&mut pool, B, "stall-root");
    phase(&b, Phase::CheckingDirectory).await;
    assert_eq!(b.list("").await, Err(Error::Busy));
    timeout(WAIT, pool.disconnect(B)).await.unwrap().unwrap();
    assert_eq!(b.phase(), Phase::Disconnected);
}

#[tokio::test]
async fn simultaneous_hosts_are_independent_even_with_identical_session_keys() {
    let mut pool = ConnectionManager::default();
    let a = start(&mut pool, A, "stall");
    let b = start(&mut pool, B, "normal");
    tokio::try_join!(a.ready(), b.ready()).unwrap();
    let pending = tokio::spawn(async move { a.read_chunk(FILE, 0, 2).await });
    tokio::task::yield_now().await;
    assert_eq!(b.read_chunk(FILE, 0, 2).await.unwrap(), b"1\n");
    pool.disconnect(A).await.unwrap();
    assert_eq!(pending.await.unwrap(), Err(Error::Cancelled));
    assert_eq!(b.phase(), Phase::Ready);
    assert_eq!(b.list("").await.unwrap().len(), 2);
    pool.shutdown().await.unwrap();
    assert_eq!(b.phase(), Phase::Disconnected);
}

#[tokio::test]
async fn caller_cancellation_retires_only_an_inflight_reader() {
    let mut pool = ConnectionManager::default();
    let a = start(&mut pool, A, "stall");
    a.ready().await.unwrap();
    assert!(
        timeout(Duration::from_millis(200), a.read_chunk(FILE, 0, 3))
            .await
            .is_err()
    );
    phase(&a, Phase::Disconnected).await;
    let fresh = start(&mut pool, A, "normal");
    fresh.ready().await.unwrap();
    assert!(!a.jobs.same_channel(&fresh.jobs));
    assert_eq!(a.list("").await, Err(Error::Closed));
    assert!(fresh.list("").await.is_ok());
    pool.shutdown().await.unwrap();
}

#[tokio::test]
async fn full_queue_applies_backpressure_and_disconnect_preempts_pending_work() {
    let mut pool = ConnectionManager::default();
    let a = start(&mut pool, A, "stall");
    a.ready().await.unwrap();
    let mut replies = Vec::new();
    for _ in 0..QUEUE {
        let (reply, rx) = oneshot::channel();
        a.jobs
            .try_send(Job {
                started: oneshot::channel().0,
                operation: Operation::Read(FILE.to_string(), 0, 4),
                reply,
            })
            .unwrap();
        replies.push(rx);
    }
    assert_eq!(a.list("").await, Err(Error::Busy));
    timeout(WAIT, pool.shutdown()).await.unwrap().unwrap();
    for reply in replies {
        assert!(reply.await.is_err());
    }
    assert_eq!(a.phase(), Phase::Disconnected);
}

#[tokio::test]
async fn cancelled_queued_job_is_skipped_without_closing_a_healthy_session() {
    let mut pool = ConnectionManager::default();
    let a = start(&mut pool, A, "stall");
    a.ready().await.unwrap();
    let (reply, rx) = oneshot::channel();
    a.jobs
        .try_send(Job {
            started: oneshot::channel().0,
            operation: Operation::Read(FILE.to_string(), 0, 4),
            reply,
        })
        .unwrap();
    drop(rx);
    assert_eq!(timeout(WAIT, a.list("")).await.unwrap().unwrap().len(), 2);
    pool.shutdown().await.unwrap();
}

#[tokio::test]
async fn startup_and_request_timeouts_have_distinct_terminal_states() {
    let mut pool = ConnectionManager::default();
    pool.limits.connect = Duration::from_millis(300);
    let a = start(&mut pool, A, "stall-init");
    assert_eq!(a.ready().await, Err(Error::Timeout));
    assert_eq!(a.phase(), Phase::Failed(Error::Timeout));
    pool.limits.connect = WAIT;
    pool.limits.operation = Duration::from_millis(300);
    let b = start(&mut pool, B, "stall");
    b.ready().await.unwrap();
    assert_eq!(b.read_chunk(FILE, 0, 4).await, Err(Error::Timeout));
    phase(&b, Phase::Lost(Error::Timeout)).await;
    pool.shutdown().await.unwrap();
}

#[tokio::test]
async fn failed_reads_dont_retry_implicitly_or_replay_old_requests() {
    let mut pool = ConnectionManager::default();
    let a = start(&mut pool, A, "disconnect");
    a.ready().await.unwrap();
    assert_eq!(a.read_chunk(FILE, 0, 4).await, Err(Error::Closed));
    phase(&a, Phase::Lost(Error::Closed)).await;
    assert_eq!(pool.get(A).unwrap().list("").await, Err(Error::Closed));
    let b = start(&mut pool, A, "denied");
    b.ready().await.unwrap();
    assert_eq!(b.read_chunk(FILE, 0, 4).await, Err(Error::Denied));
    assert!(b.list("").await.is_ok());
    assert_eq!(a.phase(), Phase::Lost(Error::Closed));
    pool.shutdown().await.unwrap();
}

#[tokio::test]
async fn indexing_io_keeps_the_session_alive_but_status_checks_do_not() {
    let mut pool = ConnectionManager::default();
    pool.limits.idle = Duration::from_millis(600);
    let link = start(&mut pool, A, "normal");
    link.ready().await.unwrap();
    // Indexing reads share the same job loop. Exceed the idle interval overall.
    for _ in 0..4 {
        sleep(Duration::from_millis(180)).await;
        assert_eq!(link.read_chunk(FILE, 0, 2).await.unwrap(), b"1\n");
    }
    timeout(WAIT, async {
        while link.phase() == Phase::Ready {
            sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("status polling kept the connection alive");
    assert_eq!(link.phase(), Phase::IdleExpired);
    assert_eq!(link.list("").await, Err(Error::Closed));
    pool.shutdown().await.unwrap();
}

#[tokio::test]
async fn idle_timeout_and_interrupted_process_are_distinguishable() {
    let mut pool = ConnectionManager::default();
    pool.limits.idle = Duration::from_millis(200);
    let a = start(&mut pool, A, "normal");
    a.ready().await.unwrap();
    phase(&a, Phase::IdleExpired).await;
    pool.limits.idle = WAIT;
    let b = start(&mut pool, B, "idle-exit");
    b.ready().await.unwrap();
    phase(&b, Phase::Lost(Error::Closed)).await;
    pool.shutdown().await.unwrap();
}

#[tokio::test]
async fn dropping_manager_revokes_cloned_handles() {
    let mut pool = ConnectionManager::default();
    let a = start(&mut pool, A, "normal");
    a.ready().await.unwrap();
    drop(pool);
    phase(&a, Phase::Disconnected).await;
    assert_eq!(a.list("").await, Err(Error::Closed));
}

#[tokio::test]
async fn startup_diagnostics_are_bounded_redacted_and_classified() {
    let mut pool = ConnectionManager::default();
    for (mode, expected) in [
        ("auth", Error::Authentication),
        ("unknown", Error::HostUnknown),
        ("changed-key", Error::HostKeyChanged),
        ("verification", Error::HostVerification),
        ("subsystem", Error::SftpUnavailable),
        ("refused", Error::Refused),
        ("dns", Error::Resolution),
        ("timed-out", Error::Timeout),
        ("unclassified", Error::Closed),
        ("version", Error::Version),
        ("missing-root", Error::MissingSessions),
    ] {
        let a = start(&mut pool, A, mode);
        let error = timeout(WAIT, a.ready()).await.unwrap().unwrap_err();
        assert_eq!(error, expected, "{mode}");
        assert_eq!(a.phase(), Phase::Failed(expected));
        assert!(!error.to_string().contains("PRIVATE_FIXTURE_TEXT"));
    }
}

#[tokio::test]
async fn queue_timeout_does_not_cancel_the_active_request() {
    let mut pool = ConnectionManager::default();
    pool.limits.queue = Duration::from_millis(120);
    let a = start(&mut pool, A, "slow-read");
    a.ready().await.unwrap();
    let (active, queued) = tokio::join!(biased; a.read_chunk(FILE,0,2), a.list(""));
    assert_eq!(queued, Err(Error::QueueTimeout));
    assert_eq!(active.unwrap(), b"1\n");
    assert_eq!(a.list("").await.unwrap().len(), 2);
    pool.shutdown().await.unwrap();
}

#[tokio::test]
async fn live_browsing_outlives_idle_and_still_disconnects() {
    let mut pool = ConnectionManager::default();
    pool.limits.idle = Duration::from_millis(300);
    let live = start(&mut pool, "ssh-live-synthetic", "normal");
    live.ready().await.unwrap();
    live.begin_browsing().await.unwrap();
    let other = start(&mut pool, B, "normal");
    other.ready().await.unwrap();
    other.begin_browsing().await.unwrap();
    phase(&other, Phase::IdleExpired).await;
    sleep(Duration::from_millis(350)).await;
    assert_eq!(live.phase(), Phase::Ready);
    assert_eq!(
        live.read_chunk(FILE, 0, 2).await.unwrap(),
        b"1
"
    );
    pool.disconnect("ssh-live-synthetic").await.unwrap();
    assert_eq!(live.phase(), Phase::Disconnected);
    pool.shutdown().await.unwrap();
}
