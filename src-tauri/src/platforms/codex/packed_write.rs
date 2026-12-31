//! Versioned Zstd edits and grouped batch erasure for active Codex recordings.
use super::packed_projection::{self as projection, Change};
use super::*;
pub(crate) mod turns;
use crate::session_service::EraseTarget;
use crate::{database::DbState, settings::AppSettings};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::io::{Read, Seek, Write};

pub(super) const MAX_FILE: u64 = 32 * 1024 * 1024;
pub(super) const MAX_TEXT: usize = 64 * 1024 * 1024;
pub(super) const MAX_LINES: usize = 200_000;
const LIMIT: &str = "记录超出编辑限制，请检查文件大小、行数或选区。";
const STALE: &str = "记录已变化或正在使用，请刷新后重试。";
const PENDING:&str="上次会话写入结果不确定，已停止写入。请保留 session-backups 中的 .pending 和 .bak 并核对记录及数据库。";

pub(crate) fn is_target(target: &str) -> bool {
    target
        .split_once("::")
        .is_some_and(|(_, part)| part.starts_with("zst:"))
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn checked_file(path: &Path) -> Result<(), String> {
    let meta = crate::lab::plain_metadata(path)?;
    if !meta.is_file() {
        return Err(STALE.into());
    }
    crate::lab::check_links(path, &meta)
}

fn read_limited(reader: impl Read, limit: u64) -> Result<Vec<u8>, String> {
    let mut bytes = Vec::new();
    reader
        .take(limit + 1)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    if bytes.len() as u64 > limit {
        return Err(LIMIT.into());
    }
    Ok(bytes)
}

pub(super) fn file_digest(path: &Path) -> Result<String, String> {
    bounded_digest(path, MAX_FILE)
}

fn bounded_digest(path: &Path, limit: u64) -> Result<String, String> {
    let mut input = File::open(path)
        .map_err(|e| e.to_string())?
        .take(limit + 1);
    let mut hash = Sha256::new();
    if std::io::copy(&mut input, &mut hash).map_err(|e| e.to_string())? > limit {
        return Err(LIMIT.into());
    }
    Ok(format!("{:x}", hash.finalize()))
}

fn decode(bytes: &[u8]) -> Result<String, String> {
    let mut decoder = zstd::stream::read::Decoder::new(bytes).map_err(|e| e.to_string())?;
    decoder.window_log_max(26).map_err(|e| e.to_string())?;
    let mut text = String::new();
    decoder
        .take(MAX_TEXT as u64 + 1)
        .read_to_string(&mut text)
        .map_err(|e| e.to_string())?;
    if text.len() > MAX_TEXT || text.lines().count() > MAX_LINES {
        return Err(LIMIT.into());
    }
    Ok(text)
}

#[cfg(all(windows, any(feature = "ssh-lab", feature = "personal")))]
pub(crate) fn read_for_probe(path: &Path) -> Result<impl BufRead, String> {
    checked_file(path)?;
    let file = File::open(path).map_err(|_| STALE)?;
    let mut decoder = zstd::stream::read::Decoder::new(file).map_err(|_| STALE)?;
    decoder.window_log_max(26).map_err(|_| STALE)?;
    Ok(BufReader::new(decoder))
}

fn write_new(path: &Path, data: &[u8]) -> Result<(), String> {
    let mut file = File::create_new(path).map_err(|e| e.to_string())?;
    file.write_all(data)
        .and_then(|_| file.sync_all())
        .map_err(|e| e.to_string())
}

#[cfg(test)]
thread_local! { pub(super) static INTERRUPT: std::cell::Cell<bool> = const {std::cell::Cell::new(false)}; }

fn replace(file: &mut File, bytes: &[u8]) -> Result<(), String> {
    #[cfg(test)]
    if INTERRUPT.with(|flag| flag.replace(false)) {
        file.rewind()
            .and_then(|_| file.write_all(&bytes[..bytes.len() / 2]))
            .map_err(|e| e.to_string())?;
        return Err("injected short write".into());
    }
    file.rewind()
        .and_then(|_| file.write_all(bytes))
        .and_then(|_| file.set_len(bytes.len() as u64))
        .and_then(|_| file.sync_all())
        .and_then(|_| file.rewind())
        .map_err(|e| e.to_string())?;
    if read_limited(file, bytes.len() as u64)? != bytes {
        return Err("会话文件回读失败".into());
    }
    Ok(())
}

fn root(db: &DbState, adapter: &CodexPlatform) -> Result<PathBuf, String> {
    #[cfg(test)]
    let root = Path::new(&db.db_path)
        .parent()
        .ok_or(STALE)?
        .join("session-backups");
    #[cfg(not(test))]
    let root = crate::platforms::safe_write::backup_root()
        .ok_or("未配置备份目录")?
        .to_owned();
    let _ = (db, adapter);
    #[cfg(feature = "ssh-lab")]
    let root = if let Some(path) = &adapter.dev_backup {
        crate::lab::check_profile(path)?;
        path.clone()
    } else {
        root
    };
    if !root.is_absolute() {
        return Err("无效备份目录".into());
    }
    if !root.try_exists().map_err(|e| e.to_string())? {
        fs::create_dir(&root).map_err(|e| e.to_string())?;
    }
    if !crate::lab::plain_metadata(&root)?.is_dir() {
        return Err("无效备份目录".into());
    }
    Ok(root)
}

#[derive(Serialize, Deserialize)]
struct Receipt {
    key: String,
    thread: String,
    before: String,
    after: String,
    databases: Vec<String>,
    changes: Vec<Change>,
}

pub(super) fn attach(conn: &Connection, home: &Path) -> Result<Vec<String>, String> {
    let mut names = Vec::new();
    for (prefix, schema) in [("thread_history_", "hist"), ("state_", "state")] {
        let mut candidates = Vec::new();
        for entry in fs::read_dir(home).map_err(|e| e.to_string())? {
            let name = entry
                .map_err(|e| e.to_string())?
                .file_name()
                .to_string_lossy()
                .into_owned();
            if name
                .strip_prefix(prefix)
                .and_then(|s| s.strip_suffix(".sqlite"))
                .is_some_and(|s| s.parse::<u32>().is_ok())
            {
                candidates.push(name);
            }
        }
        if candidates.len() > 1 {
            return Err("检测到多个 Codex 数据库版本，无法安全同步。".into());
        }
        if let Some(name) = candidates.pop() {
            let path = home.join(&name);
            checked_file(&path)?;
            for suffix in ["-wal", "-shm", "-journal"] {
                let side = home.join(format!("{name}{suffix}"));
                if side.symlink_metadata().is_ok() {
                    checked_file(&side)?;
                }
            }
            conn.execute(
                &format!("ATTACH DATABASE ?1 AS {schema}"),
                [path.to_str().ok_or(STALE)?],
            )
            .map_err(|e| e.to_string())?;
            names.push(name);
        }
    }
    Ok(names)
}

fn validate_undo(restored: &str, expected: &str) -> Result<(), String> {
    // A backup may differ in JSON escaping, but never in unrelated values.
    if expected.lines().count() != restored.lines().count() {
        return Err(STALE.into());
    }
    for (a, b) in expected.lines().zip(restored.lines()) {
        if a != b
            && serde_json::from_str::<Value>(a).map_err(|_| STALE)?
                != serde_json::from_str::<Value>(b).map_err(|_| STALE)?
        {
            return Err(STALE.into());
        }
    }
    Ok(())
}

fn recording_text(bytes: &[u8], plain: bool) -> Result<String, String> {
    if !plain {
        return decode(bytes);
    }
    let raw = std::str::from_utf8(bytes).map_err(|_| STALE)?;
    if raw.lines().count() > MAX_LINES || raw.lines().any(|s| s.len() + 1 > 16 * 1024 * 1024) {
        return Err(LIMIT.into());
    }
    Ok(raw.to_owned())
}

const BATCH: &str = "batch";
const MAX_BATCH: usize = 64;

fn split<'a>(key: &str, target: &'a str) -> Result<(&'a str, &'a str), String> {
    target.strip_prefix(key)
        .and_then(|s| s.strip_prefix("::zst:"))
        .and_then(|s| s.split_once("::"))
        .ok_or_else(|| STALE.to_string())
}

pub(crate) fn erase(
    db: &DbState,
    settings: &AppSettings,
    key: &str,
    targets: &[EraseTarget],
) -> Result<(), String> {
    if targets.is_empty() || targets.len() > MAX_BATCH {
        return Err(LIMIT.into());
    }
    // Plain block IDs are positional. Bind them to one file revision before
    // validating all displayed originals, and recheck under the writer lock.
    let plain = !is_target(&targets[0].edit_target);
    let version = if plain {
        let adapter = crate::platforms::codex_adapter(settings)?;
        let path = adapter.resolve(key)?;
        if !adapter.writable(&path) || adapter.key(&path) != key {
            return Err(STALE.into());
        }
        checked_file(&path)?;
        bounded_digest(&path, MAX_TEXT as u64)?
    } else {
        split(key, &targets[0].edit_target)?.0.to_owned()
    };
    let mut entries = Vec::new();
    for row in targets {
        let position = if plain {
            row.edit_target.strip_prefix(key).and_then(|s| s.strip_prefix("::")).ok_or(STALE)?
        } else {
            let (stamp, position) = split(key, &row.edit_target)?;
            if stamp != version { return Err(STALE.into()); }
            position
        };
        if row.expected_content.trim().is_empty() {
            return Err(STALE.into());
        }
        entries.push((position, &row.expected_content));
    }
    let old = serde_json::to_string(&entries).map_err(|_| LIMIT)?;
    let kind = if plain { "jsonl" } else { "zst" };
    let target = format!("{key}::{kind}:{version}::{BATCH}");
    save(db, settings, key, &target, "", &old, None)
}

// Positions are immutable within a version. Work backwards so that clearing
// the first prompt cannot make the next one look like the original first.
fn prepare_batch(
    editor: &mut JsonlEditor,
    key: &str,
    entries: &[(String, String)],
) -> Result<Vec<Prepared>, String> {
    if entries.is_empty() || entries.len() > MAX_BATCH {
        return Err(LIMIT.into());
    }
    let mut positions = std::collections::BTreeMap::new();
    for (position, value) in entries {
        let mut parts = vec![key];
        parts.extend(position.split("::"));
        let index = parts[1].parse::<usize>().map_err(|_| STALE)?;
        if !matches!(parts.len(), 2 | 4) || value.trim().is_empty()
            || positions.insert(index, (parts, value)).is_some() {
            return Err(STALE.into());
        }
    }
    positions.into_values().rev().map(|(parts, value)| {
        prepare(editor, &parts, "", Some(value))
    }).collect()
}

pub(crate) fn save(
    db: &DbState,
    settings: &AppSettings,
    key: &str,
    target: &str,
    text: &str,
    old: &str,
    undo: Option<i64>,
) -> Result<(), String> {
    let prefix = format!("{key}::jsonl:");
    let plain = target.starts_with(&prefix);
    let (version, position) = if plain {
        (target.strip_prefix(&prefix).and_then(|s| s.strip_suffix("::batch")).ok_or(STALE)?, BATCH)
    } else {
        split(key, target)?
    };
    let kind = if plain { "jsonl" } else { "zst" };
    let limit = if plain { MAX_TEXT as u64 } else { MAX_FILE };
    let suffix = if plain { "jsonl" } else { "jsonl.zst" };
    let block_id = |version: &str, pos: &str| if plain {
        format!("{key}::{pos}")
    } else {
        format!("{key}::zst:{version}::{pos}")
    };
    let batch = position == BATCH;
    let restoring = batch && old.is_empty();
    let entries: Vec<(String, String)> = if batch {
        if old.is_empty() == text.is_empty() || (restoring && undo.is_none()) {
            return Err(STALE.into());
        }
        serde_json::from_str(if restoring { text } else { old }).map_err(|_| STALE)?
    } else {
        if old.len() > 1024 * 1024 || old.trim().is_empty() {
            return Err(LIMIT.into());
        }
        if text.trim().is_empty() || text == old || text.len() > 1024 * 1024 {
            return Err("仅支持修改为不同的非空消息，最大 1 MiB。".into());
        }
        Vec::new()
    };
    let adapter = crate::platforms::codex_adapter(settings)?;
    let path = adapter.resolve(key)?;
    let writable = if plain { adapter.writable(&path) } else { adapter.can_pack(&path) };
    if !writable || adapter.key(&path) != key {
        return Err(STALE.into());
    }
    if batch && !restoring {
        let detail = adapter.get_session_detail(key, &HashMap::new())?;
        for (pos, expected) in &entries {
            let id = block_id(version, pos);
            if !detail.blocks.iter().any(|b| b.editable && b.edit_target == id && b.content == *expected) {
                return Err(STALE.into());
            }
        }
    } else if !batch && undo.is_some() {
        let detail = adapter.get_session_detail(key, &HashMap::new())?;
        if !detail.blocks.iter().any(|b| b.editable && b.edit_target == target && b.content == old) {
            return Err(STALE.into());
        }
    }
    checked_file(&path)?;
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(1);
    }
    let mut file = options.open(&path).map_err(|_| STALE)?;
    #[cfg(not(windows))]
    file.try_lock().map_err(|_| STALE)?;
    let original = read_limited(&file, limit)?;
    if digest(&original) != version {
        return Err(STALE.into());
    }
    let raw = recording_text(&original, plain)?;
    let raw_len = raw.len();
    let mut editor = JsonlEditor::from_text(raw);
    let edits = if restoring {
        Vec::new()
    } else if batch {
        prepare_batch(&mut editor, key, &entries)?
    } else {
        let mut parts = vec![key];
        parts.extend(position.split("::"));
        if !matches!(parts.len(), 2 | 4) {
            return Err(STALE.into());
        }
        vec![prepare(&mut editor, &parts, text, Some(old))?]
    };
    let first = *editor.parsed_line_indices().first().ok_or(STALE)?;
    let meta: Value = serde_json::from_str(editor.line(first).ok_or(STALE)?).map_err(|_| STALE)?;
    let thread = meta["payload"]["id"].as_str().filter(|id| !id.is_empty()).ok_or(STALE)?;
    if edits.iter().any(|e| e.thread_id.as_deref() != Some(thread)) {
        return Err(STALE.into());
    }
    let rendered = editor.render();
    if rendered.len() > MAX_TEXT || rendered.lines().any(|s| s.len() + 1 > 16 * 1024 * 1024) {
        return Err(LIMIT.into());
    }
    if !batch && !should_include_response_message(&edits[0].role, text) {
        return Err("不能将消息改成隐藏的系统上下文。".into());
    }
    let root = root(db, &adapter)?;
    let pending = root.join(format!("{}.pending", digest(key.as_bytes())));
    if pending.try_exists().map_err(|e| e.to_string())? {
        return Err(PENDING.into());
    }
    // A dedicated connection keeps ATTACH and the write lock local to this save.
    let mut conn = Connection::open_with_flags(&db.db_path, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(|e| e.to_string())?;
    conn.busy_timeout(Duration::from_secs(2))
        .map_err(|e| e.to_string())?;
    let home = adapter.sessions_root.parent().ok_or(STALE)?;
    let databases = attach(&conn, home)?;
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let mut changes = Vec::new();
    if databases.iter().any(|n| n.starts_with("state_")) {
        if let Some(edit) = edits.iter().find(|e| e.first_user).or(edits.first()) {
            changes = projection::state(&tx, thread, &path, edit, text)?;
        }
    }
    let next = if let Some(id) = undo {
        let json: String = tx
            .query_row(
                "SELECT receipt FROM codex_packed_edits p JOIN edit_log e ON p.log_id=e.id
             WHERE e.id=?1 AND e.platform='codex' AND e.session_key=?2 AND e.edit_target=?3",
                params![id, key, target],
                |row| row.get(0),
            )
            .map_err(|_| STALE)?;
        let previous: Receipt = serde_json::from_str(&json).map_err(|_| STALE)?;
        if previous.key != key
            || previous.after != version
            || previous.thread != thread
            || previous.databases != databases
            || previous.before.len() != 64
            || !previous.before.bytes().all(|c| c.is_ascii_hexdigit())
        {
            return Err(STALE.into());
        }
        let backup = root.join(format!("{}.{suffix}.bak", previous.before));
        checked_file(&backup)?;
        let bytes = read_limited(File::open(backup).map_err(|_| STALE)?, limit)?;
        if digest(&bytes) != previous.before {
            return Err(STALE.into());
        }
        if restoring {
            // Validate the inverse by replaying the clear on the original.
            // Empty copies alone can no longer tell us which item they mirrored.
            let mut replay = JsonlEditor::from_text(recording_text(&bytes, plain)?);
            let original_edits = prepare_batch(&mut replay, key, &entries)?;
            validate_undo(&replay.render(), &rendered)?;
            if databases.iter().any(|n| n.starts_with("state_")) {
                projection::state(&tx, thread, &path, &original_edits[0], "")?;
            }
        } else {
            validate_undo(&recording_text(&bytes, plain)?, &rendered)?;
        }
        changes = previous.changes;
        for change in &mut changes {
            change.reverse()
        }
        bytes
    } else {
        if databases.iter().any(|n| n.starts_with("thread_history_")) {
            for edit in &edits {
                changes.extend(projection::history(&tx, thread, edit, text)?);
            }
            // JsonlEditor::changes is cumulative, so project the final deltas only once.
            changes.extend(projection::offsets(&tx, thread, edits.last().ok_or(STALE)?, raw_len)?);
        }
        if plain {
            rendered.as_bytes().to_vec()
        } else {
            let bytes = zstd::bulk::compress(rendered.as_bytes(), 3).map_err(|e| e.to_string())?;
            if bytes.len() as u64 > MAX_FILE || decode(&bytes)? != rendered {
                return Err(LIMIT.into());
            }
            bytes
        }
    };
    // An undo replays the earlier receipt. A name may have been set since
    // that edit, so recheck ownership before applying or recording either direction.
    changes.retain(|change| {
        !matches!(change, Change::Summary { field, .. } if field == "title")
            || summary::can_sync_title(home, thread)
    });
    for change in &changes {
        change.apply(&tx, thread)?;
    }
    let after = digest(&next);
    let receipt = Receipt {
        key: key.into(),
        thread: thread.into(),
        before: version.into(),
        after: after.clone(),
        databases,
        changes,
    };
    let json = serde_json::to_string(&receipt).map_err(|e| e.to_string())?;
    let new_target = format!("{key}::{kind}:{after}::{position}");
    tx.execute("INSERT INTO main.edit_log(platform,session_key,edit_target,old_content,new_content) VALUES('codex',?1,?2,?3,?4)",
        params![key,new_target,old,text]).map_err(|e|e.to_string())?;
    tx.execute(
        "INSERT INTO main.codex_packed_edits(log_id,receipt) VALUES(last_insert_rowid(),?1)",
        [&json],
    )
    .map_err(|e| e.to_string())?;
    let backup = root.join(format!("{version}.{suffix}.bak"));
    if !backup.try_exists().map_err(|e| e.to_string())? {
        write_new(&backup, &original)?;
    }
    checked_file(&backup)?;
    if bounded_digest(&backup, limit)? != version {
        return Err("备份校验失败".into());
    }
    if !adapter.can_edit() || adapter.resolve(key)? != path || bounded_digest(&path, limit)? != version {
        return Err(STALE.into());
    }
    write_new(&pending, json.as_bytes())?;
    if let Err(err) = replace(&mut file, &next) {
        replace(&mut file, &original).map_err(|_| PENDING)?;
        fs::remove_file(pending).map_err(|_| PENDING)?;
        return Err(err);
    }
    // WAL transactions spanning files cannot promise power-loss atomicity.
    // Preserve both the backup and the marker when the outcome is uncertain.
    // Byte equality alone cannot tell us whether the parser still exposes
    // this exact message for restore (deduplication, display budget, etc.).
    drop(editor);
    drop(rendered);
    let visible = adapter.get_session_detail(key, &HashMap::new()).is_ok_and(|detail| {
        if batch {
            return entries.iter().all(|(pos, value)| {
                let id = block_id(&after, pos);
                detail.blocks.iter().any(|b| b.edit_target == id &&
                    if restoring { b.editable && b.content == *value } else { b.content.is_empty() })
            });
        }
        detail.blocks.iter().any(|block| {
            block.editable && block.edit_target == new_target && block.content == text
        })
    });
    if !visible || !adapter.can_edit() || adapter.resolve(key).ok().as_ref() != Some(&path) {
        replace(&mut file, &original).map_err(|_| PENDING)?;
        fs::remove_file(pending).map_err(|_| PENDING)?;
        return Err(STALE.into());
    }
    tx.commit().map_err(|_| PENDING)?;
    fs::remove_file(pending).map_err(|_| PENDING)?;
    Ok(())
}
