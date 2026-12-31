//! Versioned whole-turn edits for plain and compressed Codex rollouts.
//! A preview index is meaningful only within its exact source digest.
use super::*;
use rusqlite::Transaction;
use std::collections::HashSet;

mod history;
mod replay;
mod stream;
use stream::{scan, stamp, Staged, MAX_ROLLOUT};
const BOUNDARY: &str = "轮次边界不完整、重复或存在回退，无法安全删除。";
const LOCKED: &str = "会话已变化或正在使用，请重新打开会话核对。";
const CONFLICT: &str = "会话数据库与备份不匹配，已停止。";
const SIZE: &str = "整轮删除的历史数据库快照超过 48 MiB。";
const COORDINATES: &str = "轮次位置与历史数据库游标不一致，无法安全同步。";
const LINE: usize = 16 * 1024 * 1024;

#[derive(Serialize, Default)]
struct Turn {
    time: String,
    prompt: String,
    count: usize,
    blocked: bool,
    reason: Option<&'static str>,
    compacted: bool,
    damaged: bool,
    hashes: Vec<String>,
    // Byte counts are a guard for replay, never a token quote.
    load: usize,
    replay: usize,
    window: usize,
    summaries: usize,
    fallback: bool,
    opaque: bool,
    #[serde(skip)]
    marks: Vec<Turn>,
    #[serde(skip)]
    checkpoint_tail: usize,
    #[serde(skip)]
    replay_start: usize,
    #[serde(skip)]
    id: String,
    #[serde(skip)]
    start: usize,
    #[serde(skip)]
    end: usize,
    #[serde(skip)]
    first: usize,
    #[serde(skip)]
    ordinal: Option<usize>,
    #[serde(skip)]
    numbered: bool,
    #[serde(skip)]
    malformed_at: Option<usize>,
    #[serde(skip)]
    skipped: bool,
    #[serde(skip)]
    missing: bool,
    #[serde(skip)]
    rows: usize,
    #[serde(skip)]
    question: String,
}

// Only tolerate an unfinished encrypted reasoning string on a complete
// physical line. The bytes stay untouched and its neighbours are protected.
fn truncated_reasoning(line: &[u8]) -> bool {
    let Some(body) = line.strip_suffix(b"\n") else {
        return false;
    };
    let body = body.strip_suffix(b"\r").unwrap_or(body);
    let Some(prefix) = body.rsplitn(2, |&b| b == b'"').nth(1) else {
        return false;
    };
    let Ok(prefix) = std::str::from_utf8(prefix) else {
        return false;
    };
    if !prefix
        .trim_end()
        .strip_suffix(':')
        .is_some_and(|s| s.trim_end().ends_with("\"encrypted_content\""))
    {
        return false;
    }
    let mut probe = body.to_vec();
    probe.extend_from_slice(br#""}}"#);
    serde_json::from_slice::<Value>(&probe).is_ok_and(|r| {
        r["type"] == "response_item"
            && r["payload"]["type"] == "reasoning"
            && r["payload"]["encrypted_content"].is_string()
    })
}

// An opaque checkpoint can stay at its original position in this thread.
// It must never be copied into another thread as a new summary.
fn checkpoint_kind(p: &Value) -> Option<bool> {
    if p["replacement_history"].is_null() {
        return p["message"]
            .as_str()
            .filter(|s| !s.trim().is_empty())
            .map(|_| false);
    }
    let rows = p["replacement_history"]
        .as_array()
        .filter(|v| !v.is_empty())?;
    let mut opaque = false;
    for row in rows {
        let kind = row["type"].as_str().filter(|s| !s.is_empty())?;
        if matches!(kind, "compaction" | "context_compaction") {
            row["encrypted_content"]
                .as_str()
                .filter(|s| !s.trim().is_empty())?;
            opaque = true;
        }
    }
    Some(opaque)
}

fn parse(
    mut input: impl BufRead,
    selected: Option<&[usize]>,
    packed: bool,
) -> Result<(String, Vec<Turn>, usize), String> {
    let mut thread = String::new();
    let mut ids = HashSet::new();
    let mut turns: Vec<Turn> = Vec::new();
    let mut damaged = None;
    let mut malformed_at = None;
    let mut numbered = false;
    let mut rows = 0;
    let mut open: Option<Turn> = None;
    let mut pos = 0;
    let mut barrier = None;
    let mut latest_opaque = false;
    let mut marks: Vec<Turn> = Vec::new();
    let mut window = 96_000;
    let mut fault = None;
    let mut pending_calls = std::collections::HashMap::new();
    let mut line = Vec::new();
    let mut need_first = true;
    for i in 0.. {
        line.clear();
        let n = (&mut input)
            .take(LINE as u64 + 1)
            .read_until(b'\n', &mut line)
            .map_err(|e| format!("无法读取轮次记录：{e}"))?;
        if n == 0 {
            break;
        }
        if n > LINE {
            return Err(format!("第 {} 行超过 16 MiB，无法安全解析。", i + 1));
        }
        if i >= MAX_LINES {
            return Err(format!(
                "记录超过 {MAX_LINES} 行，已在第 {} 行停止。",
                i + 1
            ));
        }
        if pos + n > MAX_ROLLOUT as usize {
            return Err("展开后的记录超过 1 GiB，已停止。".into());
        }
        rows = i + 1;
        let row: Value = match serde_json::from_slice(&line) {
            Ok(row) => row,
            Err(_)
                if !packed && open.is_some() && damaged.is_none() && truncated_reasoning(&line) =>
            {
                damaged = Some(i);
                malformed_at = Some(pos);
                pos += n;
                continue;
            }
            Err(_) => return Err(format!("第 {} 行格式无效，无法安全识别轮次。", i + 1)),
        };
        let ordinal = row
            .get("ordinal")
            .filter(|v| !v.is_null())
            .map(|v| {
                v.as_u64()
                    .filter(|n| *n <= i64::MAX as u64)
                    .map(|n| n as usize)
                    .ok_or(COORDINATES)
            })
            .transpose()?;
        numbered |= ordinal.is_some();
        let p = &row["payload"];
        let kind = row["type"].as_str().ok_or(BOUNDARY)?;
        if i == 0 {
            if kind != "session_meta" {
                return Err(BOUNDARY.into());
            }
            thread = p["id"]
                .as_str()
                .filter(|s| !s.is_empty())
                .ok_or(BOUNDARY)?
                .to_owned();
        } else if kind == "session_meta" {
            return Err(BOUNDARY.into());
        }
        if !p.is_object() || p.get("thread_id").is_some_and(|s| s != &thread) {
            return Err(BOUNDARY.into());
        }
        let event = if kind == "event_msg" {
            p["type"].as_str().unwrap_or("")
        } else {
            ""
        };
        if event == "thread_rolled_back" {
            return Err(BOUNDARY.into());
        }
        let marker = kind == "compacted" || event == "context_compacted";
        if let Some(limit) = p["info"]["model_context_window"].as_u64() {
            if event == "token_count" && (4096..=10_000_000).contains(&limit) {
                window = (limit as usize).min(256_000);
            }
        }
        if marker {
            barrier = Some(pos);
            let checkpoint = kind == "compacted";
            let valid = if checkpoint {
                let format = checkpoint_kind(p);
                latest_opaque = format == Some(true);
                format.is_some()
            } else {
                marks.last().is_some_and(|m| m.load > 0 && m.end == pos)
            };
            if !valid {
                fault = Some((i, "summary"));
            }
            if marks.len() >= 4096 {
                return Err(BOUNDARY.into());
            }
            {
                marks.push(Turn {
                    start: pos,
                    end: pos + n,
                    first: i,
                    ordinal,
                    count: 1,
                    skipped: damaged.is_some(),
                    load: if checkpoint { n } else { 0 },
                    opaque: latest_opaque,
                    ..Default::default()
                });
            }
        } else if !matches!(
            kind,
            "response_item"
                | "session_meta"
                | "turn_context"
                | "event_msg"
                | "token_usage_record"
                | "world_state"
        ) || matches!(
            p["type"].as_str(),
            Some("compaction" | "context_compaction" | "compaction_trigger")
        ) || [
            "replacement_history",
            "retained_context",
            "guardian_history",
            "resume_metadata",
        ]
        .iter()
        .any(|k| p.get(*k).is_some_and(|v| !v.is_null()))
        {
            fault = Some((i, "summary"));
        }
        if matches!(event, "turn_started" | "task_started") {
            let id = p["turn_id"]
                .as_str()
                .filter(|s| !s.is_empty() && s.len() <= 256)
                .ok_or(BOUNDARY)?
                .to_owned();
            if open.is_some() || !ids.insert(id.clone()) {
                return Err(BOUNDARY.into());
            }
            open = Some(Turn {
                id,
                time: row["timestamp"]
                    .as_str()
                    .unwrap_or("")
                    .chars()
                    .take(48)
                    .collect(),
                start: pos,
                first: i,
                ordinal,
                skipped: damaged.is_some(),
                rows: 0,
                count: 0,
                end: 0,
                blocked: false,
                compacted: false,
                damaged: false,
                hashes: vec![],
                question: String::new(),
                prompt: String::new(),
                ..Default::default()
            });
        }
        if let Some(t) = open.as_mut() {
            if !p["turn_id"].is_null() && p["turn_id"] != t.id {
                return Err(BOUNDARY.into());
            }
            if kind == "compacted" {
                t.checkpoint_tail = t.load;
            }
            if kind == "response_item" || matches!(event, "user_message" | "agent_message") {
                t.load += n;
            }
            if kind == "response_item" {
                match p["type"].as_str() {
                    Some(
                        "function_call"
                        | "custom_tool_call"
                        | "function_call_output"
                        | "custom_tool_call_output",
                    ) => {
                        let ty = p["type"].as_str().unwrap();
                        // An item id on a standalone named output is not a call id.
                        let standalone = ty == "function_call_output"
                            && p.get("call_id").is_none()
                            && p.get("id").is_some()
                            && p["name"]
                                .as_str()
                                .is_some_and(|s| !s.trim().is_empty() && s.len() <= 256)
                            && (p["output"].is_string() || p["output"].is_array());
                        if let Some(id) = p["call_id"]
                            .as_str()
                            .filter(|s| !s.is_empty() && s.len() <= 256)
                        {
                            let custom = ty.starts_with("custom_");
                            if ty.ends_with("_output") {
                                if !matches!(pending_calls.remove(id), Some((start, kind, _)) if start == t.start && kind == custom)
                                {
                                    fault = Some((i, "tool"));
                                }
                            } else if pending_calls
                                .insert(id.to_owned(), (t.start, custom, i))
                                .is_some()
                            {
                                fault = Some((i, "tool"));
                            }
                        } else if !standalone {
                            fault = Some((i, "tool"));
                        }
                    }
                    _ => {}
                }
            }
            let mut add = |role: &str, text: &str| {
                if !matches!(role, "user" | "assistant")
                    || text.trim().is_empty()
                    || !should_include_response_message(role, text)
                {
                    return;
                }
                if role == "user" && t.question.is_empty() {
                    t.question = text.to_owned();
                    t.prompt = text.chars().take(180).collect();
                }
                if selected.is_none() && t.hashes.len() < 128 {
                    let hash = digest(format!("{role}\n{text}").as_bytes());
                    if !t.hashes.contains(&hash) {
                        t.hashes.push(hash);
                    }
                }
            };
            if matches!(event, "user_message" | "agent_message") {
                add(
                    if event == "user_message" {
                        "user"
                    } else {
                        "assistant"
                    },
                    p["message"].as_str().unwrap_or(""),
                );
            } else if event == "item_completed" {
                let item = &p["item"];
                let role = match item["type"].as_str() {
                    Some("UserMessage") => "user",
                    Some("AgentMessage") => "assistant",
                    _ => "",
                };
                if let Some(text) = item["text"].as_str() {
                    add(role, text);
                }
                for part in codex_message_text_parts(item) {
                    add(role, &part.text);
                }
            } else if p["type"] == "message" {
                let role = p["role"].as_str().unwrap_or("");
                for part in codex_message_text_parts(p) {
                    add(role, &part.text);
                }
            }
        } else if marker && p["turn_id"].is_null() {
            // Standalone checkpoint between closed turns.
        } else if event == "item_completed" {
            let t = turns.last_mut().ok_or(BOUNDARY)?;
            let item = &p["item"];
            if t.end != pos
                || p["turn_id"] != t.id
                || item["type"] != "CommandExecution"
                || item["id"].as_str().is_none_or(|s| s.trim().is_empty())
                || item.get("turn_id").is_some_and(|id| id != &t.id)
            {
                return Err(BOUNDARY.into());
            }
            t.end += n;
            t.count += 1;
        } else if kind == "response_item"
            || !p["turn_id"].is_null()
            || matches!(event, "user_message" | "agent_message")
        {
            return Err(BOUNDARY.into());
        }
        pos += line.len();
        if matches!(event, "task_complete" | "turn_complete" | "turn_aborted") {
            let mut t = open.take().ok_or(BOUNDARY)?;
            if p["turn_id"] != t.id {
                return Err(BOUNDARY.into());
            }
            t.end = pos;
            t.count = i + 1 - t.first;
            if turns.len() >= 2000 {
                return Err("会话超过 2000 轮，已停止。".into());
            }
            // Full questions are needed only for first-question synchronization.
            // A preview must not retain an entire file of large user messages.
            if let Some(indices) = selected {
                let first_kept = need_first && !indices.contains(&turns.len());
                if first_kept {
                    need_first = false;
                }
                if !turns.is_empty() && !first_kept {
                    t.question = String::new();
                }
            } else {
                t.question = String::new();
            }
            turns.push(t);
        }
    }
    if open.is_some() {
        return Err(LOCKED.into());
    }
    if turns.is_empty() {
        return Err(BOUNDARY.into());
    }
    for m in &mut marks {
        m.rows = rows;
    }
    for (_, _, index) in pending_calls.into_values() {
        if fault.is_none_or(|(i, _)| index > i) {
            fault = Some((index, "tool"));
        }
    }
    let mut checkpoint = None;
    let mut base_opaque = false;
    let mut running = 0;
    let mut replay_start = 0;
    let mut mi = 0;
    let (mut prev_end, mut prev_tail) = (0, 0);
    for t in &mut turns {
        t.numbered = numbered;
        t.malformed_at = malformed_at;
        while mi < marks.len() && marks[mi].start < t.start {
            let m = &marks[mi];
            if m.load > 0 {
                running = m.load;
                if m.start < prev_end {
                    running += prev_tail;
                }
                checkpoint = Some(m.first);
                base_opaque = m.opaque;
                replay_start = m.start;
            }
            mi += 1;
        }
        prev_end = t.end;
        prev_tail = t.load - t.checkpoint_tail;
        t.replay_start = replay_start;
        t.replay = running;
        running += t.load;
        t.window = window;

        t.rows = rows;
        t.compacted = barrier.is_some_and(|b| t.start <= b);
        t.missing = damaged.is_some_and(|i| (t.first..t.first + t.count).contains(&i));
        t.damaged = damaged.is_some_and(|i| i + 3 >= t.first && i < t.first + t.count + 3);
        t.reason = if t.damaged {
            Some("near")
        } else if !t.compacted {
            None
        } else if damaged.is_some_and(|i| checkpoint.is_none_or(|k| i > k)) {
            Some("damage")
        } else {
            fault
                .filter(|(i, _)| checkpoint.is_none_or(|k| *i >= k))
                .map(|(_, reason)| reason)
        };
        t.blocked = t.reason.is_some();
        t.fallback = t.compacted && !t.blocked && checkpoint.is_some();
        t.opaque = t.compacted && (base_opaque || latest_opaque);
    }
    let (mut suffix, mut summaries) = (0, 0);
    let mut mi = marks.len();
    for t in turns.iter_mut().rev() {
        while mi > 0 && marks[mi - 1].start >= t.start {
            mi -= 1;
            summaries += usize::from(marks[mi].load > 0);
        }
        suffix += t.load;
        t.replay += suffix;
        t.summaries = summaries;
    }
    turns[0].marks = marks;
    Ok((thread, turns, pos))
}

fn cut<'a>(turns: &'a [Turn], selected: &[usize]) -> Result<(Vec<&'a Turn>, &'a Turn), String> {
    if selected.is_empty()
        || selected.len() > 64
        || selected.len() >= turns.len()
        || !selected.windows(2).all(|w| w[0] < w[1])
    {
        return Err(BOUNDARY.into());
    }
    let mut removed = vec![];
    for i in selected {
        let t = turns.get(*i).ok_or(BOUNDARY)?;
        if t.damaged {
            return Err("该轮次靠近不完整的推理记录，已停止。".into());
        }
        if t.blocked {
            return Err("后续上下文摘要可能仍含本轮内容，已停止。".into());
        }
        removed.push(t);
    }
    let first = turns
        .iter()
        .enumerate()
        .find(|(i, _)| !selected.contains(i))
        .ok_or(BOUNDARY)?
        .1;
    let earliest = removed[0];
    if earliest.compacted {
        for m in &turns[0].marks {
            if m.start >= earliest.start
                && !selected
                    .iter()
                    .any(|i| (turns[*i].start..turns[*i].end).contains(&m.start))
            {
                removed.push(m);
            }
        }
        removed.sort_by_key(|m| m.start);
    }
    Ok((removed, first))
}

fn location(adapter: &CodexPlatform, key: &str) -> Result<PathBuf, String> {
    let path = adapter.resolve(key)?;
    if !(adapter.writable(&path) || adapter.can_cut_packed(&path))
        || adapter.key(&path) != key
        || adapter.lab.as_ref().is_some_and(|l| l.mock_info.is_some())
    {
        return Err(LOCKED.into());
    }
    checked_file(&path)?;
    stream::check_size(path.metadata().map_err(|_| LOCKED)?.len())?;
    Ok(path)
}

#[derive(Serialize, Deserialize)]
struct Proof {
    before: String,
    after: String,
    thread: String,
    databases: Vec<String>,
    turns: Vec<usize>,
    inverse: bool,
    changes: Vec<Change>,
    history: Vec<history::Table>,
    #[serde(default)]
    checkpoint: Option<String>,
    #[serde(default)]
    revision: Option<String>,
}

pub(crate) fn plan(settings: &AppSettings, key: &str) -> Result<Value, String> {
    let adapter = crate::platforms::codex_adapter(settings)?;
    let path = location(&adapter, key)?;
    let mut file = File::open(&path).map_err(|_| LOCKED)?;
    let packed = is_packed(&path);
    let (_, turns, _, version) = scan(&mut file, packed, None)?;
    Ok(serde_json::json!({"digest":version,"turns":turns,"packed":packed}))
}

#[cfg(all(windows, any(feature = "ssh-lab", feature = "personal")))]
pub(crate) fn check_release(
    settings: &AppSettings,
    key: &str,
    version: &str,
    thread: &str,
    selected: &[usize],
    consent: bool,
) -> Result<(), String> {
    let adapter = crate::platforms::codex_adapter(settings)?;
    let path = location(&adapter, key)?;
    if is_packed(&path) {
        return Err(LOCKED.into());
    }
    let mut file = File::open(&path).map_err(|_| LOCKED)?;
    let (id, turns, length, hash) = scan(&mut file, false, Some(selected))?;
    if hash != version || id != thread {
        return Err(LOCKED.into());
    }
    let (removed, _) = cut(&turns, selected)?;
    replay::budget(&removed, turns.len(), selected, consent)?;
    let conn = Connection::open_in_memory().map_err(|_| CONFLICT)?;
    conn.execute_batch(
        "PRAGMA trusted_schema=OFF; PRAGMA query_only=ON; PRAGMA temp_store=MEMORY;",
    )
    .map_err(|_| CONFLICT)?;
    let databases = attach(&conn, adapter.sessions_root.parent().ok_or(LOCKED)?)?;
    if databases.iter().any(|n| n.starts_with("thread_history_")) {
        history::preflight(&conn, thread, &turns, &removed, length)?;
    }
    Ok(())
}

pub(crate) fn save_turns(
    db: &DbState,
    settings: &AppSettings,
    key: &str,
    version: &str,
    selected: &[usize],
    undo: Option<i64>,
) -> Result<(), String> {
    save_with_context(db, settings, key, version, selected, undo, false)
}

pub(crate) fn save_with_context(
    db: &DbState,
    settings: &AppSettings,
    key: &str,
    version: &str,
    selected: &[usize],
    undo: Option<i64>,
    consent: bool,
) -> Result<(), String> {
    if undo.is_some() && consent {
        return Err(CONFLICT.into());
    }
    let adapter = crate::platforms::codex_adapter(settings)?;
    let path = location(&adapter, key)?;
    let home = adapter.sessions_root.parent().ok_or(LOCKED)?;
    let packed = is_packed(&path);
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        options.share_mode(1);
    }
    let mut file = options.open(&path).map_err(|_| LOCKED)?;
    #[cfg(not(windows))]
    file.try_lock().map_err(|_| LOCKED)?;
    let root = root(db, &adapter)?;
    let pending = root.join(format!("{}.pending", digest(key.as_bytes())));
    if pending.try_exists().map_err(|_| PENDING)? {
        return Err(PENDING.into());
    }
    let mut conn = Connection::open_with_flags(&db.db_path, OpenFlags::SQLITE_OPEN_READ_WRITE)
        .map_err(|_| CONFLICT)?;
    conn.busy_timeout(Duration::from_secs(2))
        .map_err(|_| CONFLICT)?;
    conn.execute_batch("PRAGMA trusted_schema=OFF; PRAGMA temp_store=MEMORY;")
        .map_err(|_| CONFLICT)?;
    let databases = attach(&conn, home)?;
    let backup = |hash: &str| root.join(format!("{hash}.turns.bak"));
    let mut prior = None;
    let mut receipt_text = None;
    if let Some(id) = undo {
        let json: String = conn
            .query_row(
                "SELECT receipt FROM codex_packed_edits p JOIN edit_log e ON p.log_id=e.id
            WHERE e.id=?1 AND e.platform='codex' AND e.session_key=?2 AND e.edit_target=?3",
                params![id, key, format!("{key}::turns:{version}")],
                |r| r.get(0),
            )
            .map_err(|_| CONFLICT)?;
        let proof: Proof = serde_json::from_str(&json).map_err(|_| CONFLICT)?;
        if proof.after != version
            || proof.databases != databases
            || proof.before.len() != 64
            || !proof.before.bytes().all(|b| b.is_ascii_hexdigit())
        {
            return Err(CONFLICT.into());
        }
        receipt_text = Some(json);
        prior = Some(proof);
    }
    let inverse = prior.as_ref().is_some_and(|p| !p.inverse);
    let indices = prior
        .as_ref()
        .map_or_else(|| selected.to_vec(), |p| p.turns.clone());
    let selected = indices.as_slice();
    let (thread, current, length, hash) = scan(&mut file, packed, Some(selected))?;
    if hash != version {
        return Err(LOCKED.into());
    }
    let mut next = match &prior {
        Some(proof) => {
            if proof.thread != thread {
                return Err(CONFLICT.into());
            }
            Staged::restore(backup(&proof.before), &proof.before)?
        }
        None => Staged::new(&root)?,
    };
    let (turns, length) = if inverse {
        let (tid, turns, len, hash) = scan(next.file(), packed, Some(selected))?;
        if tid != thread || hash != prior.as_ref().ok_or(CONFLICT)?.before {
            return Err(CONFLICT.into());
        }
        (turns, len)
    } else {
        (current, length)
    };
    let (removed, first) = cut(&turns, selected)?;
    let mut checkpoint = prior.as_ref().and_then(|p| p.checkpoint.clone());
    // Stage and compare the decoded byte stream before taking SQLite write locks.
    let legacy_restore = inverse && prior.as_ref().is_some_and(|p| p.revision.is_none());
    if inverse {
        stream::compare_cut(
            next.file(),
            &mut file,
            packed,
            &removed,
            length,
            checkpoint.as_deref(),
            legacy_restore,
        )?;
    } else if prior.is_some() {
        stream::compare_cut(
            &mut file,
            next.file(),
            packed,
            &removed,
            length,
            checkpoint.as_deref(),
            false,
        )?;
    } else {
        replay::budget(&removed, turns.len(), selected, consent)?;
        if consent && databases.iter().any(|n| n.starts_with("thread_history_")) {
            history::preflight(&conn, &thread, &turns, &removed, length)?;
        }
        stream::write_cut(&mut file, next.file(), packed, &removed)?;
        if consent {
            checkpoint = Some(stream::append_checkpoint(
                home,
                next.file(),
                packed,
                removed[0].replay_start,
                removed[0].window,
            )?);
            stream::compare_cut(
                &mut file,
                next.file(),
                packed,
                &removed,
                length,
                checkpoint.as_deref(),
                false,
            )?;
        }
        {
            let (new_id, kept, _, _) = scan(next.file(), packed, None)?;
            if new_id != thread
                || !kept.iter().map(|t| &t.id).eq(turns
                    .iter()
                    .enumerate()
                    .filter(|(i, _)| !selected.contains(i))
                    .map(|(_, t)| &t.id))
            {
                return Err(CONFLICT.into());
            }
        }
    }
    let after = stamp(next.file())?;
    if after == version || prior.as_ref().is_some_and(|p| p.before != after) {
        return Err(CONFLICT.into());
    }
    let mut saved = Staged::backup(backup(version), &mut file, version)?;
    if location(&adapter, key)? != path || stamp(&mut file)? != version {
        return Err(LOCKED.into());
    }
    let tid = thread.clone();
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|_| CONFLICT)?;
    if let (Some(id), Some(text)) = (undo, receipt_text) {
        let valid: bool = tx.query_row(
            "SELECT EXISTS(SELECT 1 FROM codex_packed_edits p JOIN edit_log e ON p.log_id=e.id
             WHERE e.id=?1 AND e.platform='codex' AND e.session_key=?2 AND e.edit_target=?3 AND p.receipt=?4)",
            params![id,key,format!("{key}::turns:{version}"),text], |r| r.get(0)
        ).map_err(|_| CONFLICT)?;
        if !valid {
            return Err(CONFLICT.into());
        }
    }
    let revision = match &prior {
        Some(proof) => proof.revision.clone(),
        None => Some(uuid::Uuid::new_v4().simple().to_string().to_uppercase()),
    };
    let history = if databases.iter().any(|n| n.starts_with("thread_history_")) {
        history::project(
            &tx,
            &tid,
            &turns,
            &removed,
            length,
            prior.as_ref(),
            inverse,
            revision.as_deref(),
        )?
    } else {
        vec![]
    };
    let mut changes = if let Some(previous) = prior {
        let mut list = previous.changes;
        for change in &mut list {
            change.reverse();
        }
        list
    } else if selected.contains(&0) && databases.iter().any(|n| n.starts_with("state_")) {
        history::summary_changes(&tx, &tid, &path, &turns[0].question, &first.question)?
    } else {
        vec![]
    };
    changes.retain(|c| {
        !matches!(c,Change::Summary{field,..} if field=="title")
            || summary::can_sync_title(home, &tid)
    });
    for c in &changes {
        if !matches!(c, Change::Summary { .. }) {
            return Err(CONFLICT.into());
        }
        c.apply(&tx, &tid)?;
    }
    let receipt = Proof {
        before: version.into(),
        after: after.clone(),
        thread,
        databases,
        turns: selected.to_vec(),
        inverse,
        changes,
        history,
        revision,
        checkpoint,
    };
    let json = serde_json::to_vec(&receipt).map_err(|_| CONFLICT)?;
    if json.len() > 64 * 1024 * 1024 {
        return Err("删除回执超过 64 MiB，未修改会话。".into());
    }
    let label = format!(
        "{} 轮 · {}",
        selected.len(),
        selected
            .iter()
            .map(|i| format!("#{}", i + 1))
            .collect::<Vec<_>>()
            .join(", ")
    );
    let (old, new) = if inverse {
        ("已删除整轮".to_string(), label)
    } else {
        (label, "已删除整轮".to_string())
    };
    tx.execute("INSERT INTO main.edit_log(platform,session_key,edit_target,old_content,new_content) VALUES('codex',?1,?2,?3,?4)",
        params![key,format!("{key}::turns:{after}"),old,new]).map_err(|_|CONFLICT)?;
    tx.execute(
        "INSERT INTO main.codex_packed_edits(log_id,receipt) VALUES(last_insert_rowid(),?1)",
        [std::str::from_utf8(&json).map_err(|_| CONFLICT)?],
    )
    .map_err(|_| CONFLICT)?;
    if !adapter.can_edit() || location(&adapter, key)? != path {
        return Err(LOCKED.into());
    }
    write_new(&pending, &json)?;
    if stream::publish(&mut file, next.file(), &after).is_err()
        || !adapter.can_edit()
        || adapter.resolve(key).ok().as_ref() != Some(&path)
    {
        stream::publish(&mut file, saved.file(), version).map_err(|_| PENDING)?;
        fs::remove_file(&pending).map_err(|_| PENDING)?;
        return Err(LOCKED.into());
    }
    tx.commit().map_err(|_| PENDING)?;
    fs::remove_file(pending).map_err(|_| PENDING)?;
    Ok(())
}
