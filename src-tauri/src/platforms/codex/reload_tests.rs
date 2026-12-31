//! Opt-in test. Only the synthetic root and fixed session created here can be edited.
use super::*;
use crate::{database, session_service, settings::AppSettings};
use sha2::{Digest, Sha256};
use std::{
    io::Write,
    process::{Command, Stdio},
};

const A: &str = "019b76da-a800-7000-8000-000000000054";
const B: &str = "019b76da-a800-7000-8000-000000000055";
const OLD: &str = "MF54_OLD";
const NEW: &str = "MF54_NEW_变长验证";
const CONTROL: &str = "MF54_CONTROL";

pub(crate) fn seed(root: &Path, id: &str, text: &str) -> PathBuf {
    let dir = root.join("sessions/2026/01/01");
    fs::create_dir_all(&dir).unwrap();
    let file = dir.join(format!("rollout-2026-01-01T00-00-00-{id}.jsonl"));
    let stamp = "2026-01-01T00:00:00.000Z";
    let rows = [
        serde_json::json!({"type":"session_meta","payload":{"id":id,"timestamp":stamp,"cwd":root,"originator":"codex_cli_rs","cli_version":"0.179.0","source":"cli","model_provider":"mf_lab","base_instructions":{"text":"synthetic"}}}),
        serde_json::json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"test","started_at":1767225600}}),
        serde_json::json!({"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":text}]}}),
        serde_json::json!({"type":"event_msg","payload":{"type":"user_message","message":text,"images":[],"local_images":[],"text_elements":[]}}),
        serde_json::json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"test","completed_at":1767225610}}),
    ];
    let mut out = File::create_new(&file).unwrap();
    for mut row in rows {
        row["timestamp"] = stamp.into();
        writeln!(out, "{row}").unwrap();
    }
    file
}

#[test]
#[ignore = "requires isolated local Codex CLI, Node 24 and loopback, run alone"]
fn isolated_codex_reload() {
    let root = std::env::temp_dir().join(format!("mf-p54-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&root).unwrap();
    let file = seed(&root, A, OLD);
    let control = seed(&root, B, CONTROL);
    let backups = root.join("backups");
    super::super::safe_write::set_backup_root(backups.clone());
    let key = encode_path_key(&file);
    let settings = AppSettings {
        codex_home: Some(root.to_str().unwrap().into()),
        ..Default::default()
    };
    let db = database::DbState::new(":memory:").unwrap();
    database::init_tables(&db.conn.lock().unwrap()).unwrap();
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../scripts/codex-reload-lab.mjs");
    let mut child = Command::new("node")
        .arg(script)
        .arg(A)
        .arg(B)
        .current_dir(&root)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut step = 0;
    let mut original = None;
    let mut other = None;
    let mut log = None;
    for line in BufReader::new(child.stdout.take().unwrap()).lines() {
        let line = line.unwrap();
        let (op, expected) = line.split_once(' ').unwrap();
        assert_eq!(op, ["edit", "restore", "context"][step]);
        let before = fs::read(&file).unwrap();
        assert_eq!(format!("{:x}", Sha256::digest(&before)), expected);
        let previous = other.get_or_insert_with(|| fs::read(&control).unwrap());
        assert_eq!(*previous, fs::read(&control).unwrap());
        let detail = session_service::session_detail(&db, &settings, "codex", &key).unwrap();
        assert_eq!(detail.session_id, A);
        assert_eq!(detail.blocks.len(), 1);
        let block = &detail.blocks[0];
        if step != 1 {
            if step == 0 {
                original = Some(before.clone());
            } else {
                assert_eq!(original.as_ref().unwrap(), &before);
            }
            assert_eq!(block.content, OLD);
            session_service::session_edit_message(
                &db,
                &settings,
                "codex",
                &block.edit_target,
                NEW,
                &key,
                Some(OLD),
            )
            .unwrap();
            log = Some(session_service::session_edit_log(&db, "codex", &key).unwrap()[0].id);
        } else {
            assert_eq!(block.content, NEW);
            session_service::session_restore_message(&db, &settings, "codex", log.unwrap(), &key)
                .unwrap();
            assert_eq!(original.as_ref().unwrap(), &fs::read(&file).unwrap());
        }
        assert!(fs::read_dir(&backups)
            .unwrap()
            .flatten()
            .any(|f| fs::read(f.path()).unwrap() == before));
        let after = fs::read_to_string(&file).unwrap();
        assert_eq!(after.matches(if step != 1 { NEW } else { OLD }).count(), 2);
        step += 1;
        writeln!(child.stdin.as_mut().unwrap(), "ok").unwrap();
    }
    assert!(
        child.wait().unwrap().success(),
        "probe failed; synthetic root: {}",
        root.display()
    );
    assert_eq!(step, 3);
    assert_eq!(other.unwrap(), fs::read(control).unwrap());
    assert!(fs::read_to_string(file).unwrap().contains(NEW));
    fs::remove_dir_all(root).unwrap();
}

#[test]
#[ignore = "requires isolated local Codex CLI, Node 24 and loopback, run alone"]
fn isolated_codex_turn_deletion() {
    use packed_write::turns::{plan,save_turns};
    let root = std::env::temp_dir().join(format!("mf-p54-{}", uuid::Uuid::new_v4()));
    fs::create_dir(&root).unwrap();
    let path = seed(&root, A, "MF_KEEP_FIRST");
    seed(&root, B, CONTROL);
    let first = fs::read_to_string(&path).unwrap();
    let body = first.split_once('\n').unwrap().1;
    let mut output = fs::OpenOptions::new().append(true).open(&path).unwrap();
    for (id, text) in [("remove", "MF_REMOVE_MIDDLE"), ("last", "MF_KEEP_LAST")] {
        let turn = body.replace("\"test\"", &format!("\"{id}\"")).replace("MF_KEEP_FIRST", text);
        output.write_all(turn.as_bytes()).unwrap();
    }
    drop(output);
    let db = database::DbState::new(root.join("forge.db").to_str().unwrap()).unwrap();
    database::init_tables(&db.conn.lock().unwrap()).unwrap();
    let settings = AppSettings { codex_home: Some(root.to_string_lossy().into_owned()), ..Default::default() };
    let key = encode_path_key(&path);
    let preview = plan(&settings,&key).unwrap();
    save_turns(&db,&settings,&key,preview["digest"].as_str().unwrap(),&[1],None).unwrap();
    assert!(!fs::read_to_string(&path).unwrap().contains("MF_REMOVE_MIDDLE"));
    drop(db);
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../scripts/codex-reload-lab.mjs");
    let mut child = Command::new("node").arg(script).arg(A).arg(B)
        .env("MF_TURN_CHECK","1").current_dir(&root).stdin(Stdio::piped()).spawn().unwrap();
    // Keep the pipe open for the lifetime of the isolated peer.
    let input = child.stdin.take().unwrap();
    let status = child.wait().unwrap();
    drop(input);
    assert!(status.success());
    for _ in 0..30 {
        if fs::remove_dir_all(&root).is_ok() {return}
        std::thread::sleep(Duration::from_millis(150));
    }
    assert!(!root.exists());
}
