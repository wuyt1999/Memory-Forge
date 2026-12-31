use super::{require, same_file, Result, BUSY, UNSUPPORTED};
use crate::personal::regular;
use rusqlite::{Connection, OpenFlags, OptionalExtension};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    fs::{self, File},
    io::{self, BufRead, BufReader, Read},
    path::Path,
};

pub(super) fn digest(path: &Path) -> Result<String> {
    require(regular(path))?;
    let mut file = File::open(path).map_err(|_| UNSUPPORTED)?;
    let mut hash = Sha256::new();
    io::copy(&mut file, &mut hash).map_err(|_| UNSUPPORTED)?;
    Ok(format!("{:x}", hash.finalize()))
}

// A loaded thread may be between two writes. Never treat a trailing
// task_started as idle just because a sharing probe happened to succeed.
pub(super) fn turn_guard(path: &Path, expected: Option<&str>) -> Result<()> {
    if path.extension().is_some_and(|e| e == "zst") {
        require(expected.is_none())?;
        let raw = crate::platforms::codex::packed_write::read_for_probe(path)?;
        return check_events(raw, None);
    }
    let file = BufReader::new(File::open(path).map_err(|_| UNSUPPORTED)?);
    check_events(file, expected)
}

fn check_events(mut file: impl BufRead, expected: Option<&str>) -> Result<()> {
    let mut line = Vec::new();
    let mut total = 0usize;
    let mut started = None;
    let (mut completed, mut identity) = (false, false);
    loop {
        line.clear();
        const MAX: u64 = 64 * 1024 * 1024;
        let count = (&mut file)
            .take(MAX)
            .read_until(b'\n', &mut line)
            .map_err(|_| UNSUPPORTED)?;
        if count == 0 {
            break;
        }
        total += count;
        require((count as u64) < MAX && total <= 1024 * 1024 * 1024)?;
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        // Skip tool output and attachments in the common case.
        if expected.is_none() || identity {
            let text = std::str::from_utf8(&line).map_err(|_| UNSUPPORTED)?;
            if !text.contains("event_msg") || (!text.contains("task_") && !text.contains("turn_")) {
                continue;
            }
        }
        let event: Value = serde_json::from_slice(&line).map_err(|_| UNSUPPORTED)?;
        let payload = &event["payload"];
        if !identity && expected.is_some() {
            require(event["type"] == "session_meta" && payload["id"].as_str() == expected)?;
            identity = true;
        }
        if event["type"] != "event_msg" {
            continue;
        }
        match payload["type"].as_str() {
            Some("task_started" | "turn_started") => {
                started = Some(payload["turn_id"].clone());
                completed = false;
            }
            Some("task_complete" | "turn_complete" | "turn_aborted") => {
                if started.as_ref().is_some_and(|id| {
                    !id.is_null() && !payload["turn_id"].is_null() && id != &payload["turn_id"]
                }) {
                    return Err(BUSY.into());
                }
                completed = payload["type"] != "turn_aborted";
                started = None;
            }
            _ => {}
        }
    }
    if started.is_some() || (expected.is_some() && !completed) {
        return Err(BUSY.into());
    }
    require(expected.is_none() || identity)
}

fn database(home: &Path, prefix: &str) -> Result<Option<Connection>> {
    let mut db = None;
    for entry in fs::read_dir(home).map_err(|_| UNSUPPORTED)? {
        let entry = entry.map_err(|_| UNSUPPORTED)?;
        let name = entry.file_name().to_string_lossy().into_owned();
        if !name
            .strip_prefix(prefix)
            .and_then(|n| n.strip_suffix(".sqlite"))
            .is_some_and(|n| n.parse::<u32>().is_ok())
        {
            continue;
        }
        require(db.is_none() && regular(&entry.path()))?;
        for suffix in ["-wal", "-shm", "-journal"] {
            let side = home.join(format!("{name}{suffix}"));
            require(super::absent(&side) || regular(&side))?;
        }
        db = Some(
            Connection::open_with_flags(entry.path(), OpenFlags::SQLITE_OPEN_READ_ONLY)
                .map_err(|_| UNSUPPORTED)?,
        );
    }
    Ok(db)
}

pub(super) fn state(home: &Path, id: &str, path: &Path) -> Result<String> {
    let db = database(home, "state_")?.ok_or(UNSUPPORTED)?;
    let (file,metadata):(String,String)=db.query_row(
        "SELECT rollout_path,json_array(project_id,cwd,name,title,thread_section_id,section_position,section_entered_at_ms)
         FROM threads WHERE id=?1 AND archived=0 AND is_pinned=0 AND attached_thread_parent_id IS NULL
         AND NOT EXISTS (SELECT 1 FROM thread_spawn_edges WHERE parent_thread_id=?1 OR child_thread_id=?1)
         AND NOT EXISTS (SELECT 1 FROM threads WHERE attached_thread_parent_id=?1)",
        [id],|r| Ok((r.get(0)?,r.get(1)?))).map_err(|_| UNSUPPORTED)?;
    require(same_file(&file, path))?;
    if let Some(hist) = database(home, "thread_history_")? {
        let complete = hist
            .query_row(
                "SELECT status='completed' AND completed_at IS NOT NULL FROM thread_turns
            WHERE thread_id=?1 ORDER BY rollout_ordinal DESC LIMIT 1",
                [id],
                |r| r.get::<_, bool>(0),
            )
            .optional()
            .map_err(|_| UNSUPPORTED)?;
        if complete != Some(true) {
            return Err(BUSY.into());
        }
    }
    Ok(format!("{:x}", Sha256::digest(metadata.as_bytes())))
}
