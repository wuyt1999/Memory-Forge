use super::*;
use std::path::Path;

const FILE: &str = "2026/会话.jsonl";
const DATA: &[u8] = "1\n中文🌱\r\n\0\x1a尾".as_bytes();
const NORMAL: Duration = Duration::from_secs(5);

fn node() -> Command {
    Command::new(std::env::var_os("MF_TEST_NODE").unwrap_or_else(|| "node".into()))
}

pub(crate) fn peer(mode: &str) -> Command {
    let mut cmd = node();
    cmd.arg(Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/peer.cjs"))
        .arg(mode)
        .env_remove("NODE_OPTIONS");
    cmd
}

async fn fixture(mode: &str) -> Reader {
    Reader::start(peer(mode), None, NORMAL).await.unwrap()
}

#[tokio::test]
async fn reads_v3_binary_frames_and_reassembles_short_reads() {
    let mut reader = fixture("normal").await;
    assert_eq!(reader.read_chunk(FILE, 0, MAX_CHUNK).await.unwrap(), DATA);
    assert_eq!(reader.read_chunk(FILE, 3, 7).await.unwrap(), &DATA[3..10]);
    assert!(reader.read_chunk(FILE, 100, 5).await.unwrap().is_empty());
    reader.disconnect().await.unwrap();
}

#[tokio::test]
async fn maximum_binary_block_survives_the_process_pipe() {
    let mut reader = fixture("block").await;
    let block = reader.read_chunk(FILE, 0, MAX_CHUNK).await.unwrap();
    assert_eq!(block.len(), MAX_CHUNK as usize);
    assert!(block.iter().all(|&b| b == 0xff));
    reader.disconnect().await.unwrap();
}

#[tokio::test]
async fn unbounded_directory_does_not_return_a_partial_inventory() {
    let mut reader = fixture("too-many").await;
    assert_eq!(reader.list("").await, Err(Error::Limit));
    assert_eq!(reader.list("").await, Err(Error::Closed));
}

#[tokio::test]
async fn custom_linux_home_and_filtered_directory() {
    let mut reader = Reader::start(peer("custom"), Some("/data/测试 空间"), NORMAL)
        .await
        .unwrap();
    let entries = reader.list("").await.unwrap();
    assert_eq!(entries.len(), 2);
    assert_eq!(entries[0].name, "2026");
    assert!(entries[0].directory);
    assert_eq!(
        entries[1],
        Entry {
            name: "会话.jsonl".to_owned(),
            directory: false,
            size: Some(DATA.len() as u64),
            modified: Some(42)
        }
    );
    assert_eq!(reader.read_chunk(FILE, 0, 2).await.unwrap(), b"1\n");
    reader.disconnect().await.unwrap();
}

#[tokio::test]
async fn invalid_home_is_rejected_before_spawn() {
    for home in [
        "/",
        "~/.codex",
        "C:/codex",
        "/tmp/../secret",
        "/home//x",
        "/a\0b",
    ] {
        let result = Reader::start(Command::new("must-not-run"), Some(home), NORMAL).await;
        assert!(matches!(result, Err(Error::UnsafePath)));
    }
}

#[tokio::test]
async fn unsafe_paths_links_and_invalid_ranges_are_rejected() {
    let mut reader = fixture("normal").await;
    for path in [
        "",
        "auth.json",
        ".ssh/id_rsa",
        "../a.jsonl",
        "./b.jsonl",
        "/tmp/f.jsonl",
        "a\\b.jsonl",
        "a//b.jsonl",
        "a\nx.jsonl",
        "alias.jsonl",
        "link/file.jsonl",
    ] {
        assert_eq!(reader.read_chunk(path, 0, 2).await, Err(Error::UnsafePath));
    }
    for (offset, len) in [(0, 0), (0, MAX_CHUNK + 1), (u64::MAX, 1)] {
        assert_eq!(
            reader.read_chunk(FILE, offset, len).await,
            Err(Error::Limit)
        );
    }
    assert_eq!(
        reader.read_chunk("missing.jsonl", 0, 1).await,
        Err(Error::NotFound)
    );
    assert_eq!(reader.read_chunk(FILE, 1, 1).await.unwrap(), b"\n");
    reader.disconnect().await.unwrap();
}

#[tokio::test]
async fn handshake_checks_version_root_and_packet_size() {
    for (mode, expected) in [
        ("version", Error::Version),
        ("escape", Error::UnsafePath),
        ("oversize", Error::Closed),
    ] {
        let result = Reader::start(peer(mode), None, NORMAL).await;
        assert_eq!(result.err(), Some(expected), "{mode}");
    }
}

#[tokio::test]
async fn denied_and_changed_reads_close_handles_without_returning_partial_data() {
    for (mode, expected) in [
        ("denied", Error::Denied),
        ("changed", Error::Changed),
        ("early-eof", Error::Changed),
    ] {
        let mut reader = fixture(mode).await;
        let error = reader.read_chunk(FILE, 0, 12).await.unwrap_err();
        assert_eq!(error, expected);
        assert!(!error.to_string().contains("PRIVATE_FIXTURE_TEXT"));
        assert_eq!(reader.list("").await.unwrap().len(), 2);
        reader.disconnect().await.unwrap();
    }
}

#[tokio::test]
async fn broken_transport_or_malformed_reply_is_not_reused() {
    for (mode, expected) in [
        ("disconnect", Error::Closed),
        ("close-failed", Error::Closed),
        ("empty", Error::Protocol),
        ("overrun", Error::Protocol),
    ] {
        let mut reader = fixture(mode).await;
        assert_eq!(reader.read_chunk(FILE, 0, 2).await, Err(expected), "{mode}");
        assert_eq!(reader.list("").await, Err(Error::Closed));
    }
}

#[tokio::test]
async fn timeouts_cover_both_handshake_and_reads() {
    let short = Duration::from_millis(250);
    assert!(matches!(
        Reader::start(peer("stall-init"), None, short).await,
        Err(Error::Timeout)
    ));
    let mut reader = fixture("stall").await;
    reader.deadline = short;
    assert_eq!(reader.read_chunk(FILE, 0, 4).await, Err(Error::Timeout));
    assert_eq!(reader.list("").await, Err(Error::Closed));
}

#[tokio::test]
async fn cancelling_a_pending_read_releases_the_child() {
    let mut reader = fixture("stall").await;
    let pid = reader.session.as_ref().unwrap().child.id().unwrap();
    assert!(
        timeout(Duration::from_millis(150), reader.read_chunk(FILE, 0, 4))
            .await
            .is_err()
    );
    assert_eq!(reader.list("").await, Err(Error::Closed));
    // Signal 0 only checks the existence of this test's own child PID.
    let status = node()
        .env_remove("NODE_OPTIONS")
        .args([
            "-e",
            r#"
        let tries = 0;
        const poll = setInterval(() => {
          try { process.kill(Number(process.argv[1]), 0); }
          catch (e) { if (e.code === 'ESRCH') clearInterval(poll); else throw e; }
          if (++tries > 40) process.exit(1);
        }, 50);
    "#,
            &pid.to_string(),
        ])
        .status()
        .await
        .unwrap();
    assert!(status.success());
}
