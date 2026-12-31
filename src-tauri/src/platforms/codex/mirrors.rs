//! Match representations of one message without crossing message or turn boundaries.
use super::{matching_text, JsonlEditor, Value};

const WINDOW: usize = 3;

#[derive(Default)]
pub(super) struct Scope {
    pub ordinals: Vec<i64>,
    inferred: Vec<usize>,
    anchor: Option<(usize, usize)>,
    pub turn: Option<String>,
    pub item: Option<String>,
}

fn item_id(payload: &Value) -> Option<&str> {
    payload["item_id"]
        .as_str()
        .or_else(|| payload["item"]["id"].as_str())
}

fn boundary(row: &Value) -> bool {
    matches!(
        row["type"].as_str(),
        Some("turn_context" | "session_meta" | "compacted")
    ) || matches!(
        row["payload"]["type"].as_str(),
        Some(
            "task_started"
                | "task_complete"
                | "turn_started"
                | "turn_complete"
                | "turn_context"
                | "turn_aborted"
                | "context_compacted"
        )
    )
}

fn compatible(known: Option<&str>, candidate: Option<&str>) -> bool {
    known.zip(candidate).is_none_or(|(a, b)| a == b)
}

impl Scope {
    fn include(&mut self, row: &Value, raw: usize) {
        let payload = &row["payload"];
        if self.turn.is_none() {
            self.turn = payload["turn_id"].as_str().map(str::to_owned);
        }
        if self.item.is_none() {
            self.item = item_id(payload).map(str::to_owned);
        }
        if let Some(n) = row["ordinal"].as_i64() {
            self.ordinals.push(n);
        } else if row.get("ordinal").is_none() {
            self.inferred.push(raw);
        }
    }

    // Work in original byte positions even during a multi-message erase.
    pub(super) fn locate(&mut self, editor: &JsonlEditor) -> Result<(), String> {
        let Some(&first) = self.inferred.iter().min() else {
            return Ok(());
        };
        for raw in (0..first).rev() {
            let Some(line) = editor.line(raw) else { break };
            if !line.contains("task_") && !line.contains("turn_") {
                continue;
            }
            let Ok(row) = serde_json::from_str::<Value>(line) else {
                break;
            };
            if row["type"] != "event_msg" {
                continue;
            }
            let p = &row["payload"];
            match p["type"].as_str() {
                Some("task_complete" | "turn_complete" | "turn_aborted") => break,
                Some("task_started" | "turn_started") => {
                    if let Some(id) = p["turn_id"].as_str() {
                        if !compatible(self.turn.as_deref(), Some(id)) {
                            return Err("消息与所属轮次不一致，已停止。".into());
                        }
                        self.turn = Some(id.to_owned());
                        self.anchor =
                            Some((raw, editor.original_offset(raw).ok_or("缺少轮次起点")?));
                    }
                    break;
                }
                _ => {}
            }
        }
        Ok(())
    }

    pub(super) fn indices(
        &self,
        tx: &rusqlite::Transaction<'_>,
        thread: &str,
    ) -> Result<Vec<i64>, String> {
        let conflict = "消息位置与历史库轮次不一致，已停止。";
        let mut delta = 0;
        if let Some((row, byte)) = self.anchor {
            let has_anchor: bool = tx.query_row(
                "SELECT EXISTS(SELECT 1 FROM hist.pragma_table_info('thread_turns') WHERE name='rollout_ordinal')",
                [], |r| r.get(0)).map_err(|_| conflict)?;
            if has_anchor {
                let mut stmt = tx.prepare("SELECT rollout_ordinal,rollout_byte_offset FROM hist.thread_turns WHERE thread_id=?1 AND turn_id=?2 LIMIT 2").map_err(|_| conflict)?;
                let mut rows = stmt
                    .query(rusqlite::params![thread, self.turn])
                    .map_err(|_| conflict)?;
                let anchor = rows.next().map_err(|_| conflict)?.ok_or(conflict)?;
                let index: i64 = anchor.get(0).map_err(|_| conflict)?;
                if index < 0
                    || anchor.get::<_, usize>(1).map_err(|_| conflict)? != byte
                    || rows.next().map_err(|_| conflict)?.is_some()
                {
                    return Err(conflict.into());
                }
                delta = index - row as i64;
            }
        }
        let mut indices = self.ordinals.clone();
        for &raw in &self.inferred {
            indices.push((raw as i64).checked_add(delta).ok_or(conflict)?);
        }
        Ok(indices)
    }
}

fn representation(row: &Value) -> Option<&'static str> {
    let payload = &row["payload"];
    match payload["type"].as_str()? {
        "message" => Some("response"),
        "user_message" | "agent_message" => Some("event"),
        "item_completed"
            if matches!(
                payload["item"]["type"].as_str(),
                Some("UserMessage" | "AgentMessage")
            ) =>
        {
            Some("item_completed")
        }
        _ => None,
    }
}

fn mirror_text<'a>(row: &'a mut Value, role: &str, old: &str) -> Option<&'a mut Value> {
    let payload = row.get_mut("payload")?;
    match (payload["type"].as_str()?, role) {
        ("user_message", "user") | ("agent_message", "assistant") => payload
            .get_mut("message")
            .filter(|value| value.as_str() == Some(old)),
        ("message", _) if payload["role"] == role => {
            matching_text(payload.get_mut("content")?, old)
        }
        ("item_completed", _) => {
            let item = payload.get_mut("item")?;
            match (item["type"].as_str()?, role) {
                ("UserMessage", "user") | ("AgentMessage", "assistant") => {
                    if item.get("text").and_then(Value::as_str) == Some(old) {
                        item.get_mut("text")
                    } else {
                        matching_text(item.get_mut("content")?, old)
                    }
                }
                _ => None,
            }
        }
        _ => None,
    }
}

// Each group may contain at most one row of each representation.
// Return the bounds of the group containing the selected row.
fn group_bounds(
    rows: impl Iterator<Item = (usize, &'static str)>,
    target: usize,
) -> (usize, usize) {
    let mut seen = Vec::new();
    let mut found = false;
    let mut bounds = (target, target);
    for (i, kind) in rows {
        if seen.contains(&kind) {
            if found {
                break;
            }
            seen.clear();
        }
        if seen.is_empty() {
            bounds = (i, i);
        }
        bounds = (bounds.0.min(i), bounds.1.max(i));
        found |= i == target;
        seen.push(kind);
    }
    bounds
}

// R E | R E and E R | E R pair consistently from either end. For R E R,
// the event could belong to either response. Do not guess its owner.
fn group_start(
    editor: &JsonlEditor,
    lines: &[usize],
    target: usize,
    selected: &Value,
    thread: Option<&str>,
    role: &str,
    old: &str,
) -> Option<usize> {
    let mut run = Vec::new();
    for step in [-1, 1] {
        let mut last = target;
        let mut cursor = target;
        while let Some(i) = cursor.checked_add_signed(step).filter(|&i| i < lines.len()) {
            cursor = i;
            if last.abs_diff(i) > WINDOW {
                break;
            }
            let Some(mut row) = editor
                .line(lines[i])
                .and_then(|s| serde_json::from_str::<Value>(s).ok())
            else {
                break;
            };
            if boundary(&row)
                || !compatible(thread, row["payload"]["thread_id"].as_str())
                || !compatible(item_id(&selected["payload"]), item_id(&row["payload"]))
                || !compatible(
                    selected["payload"]["turn_id"].as_str(),
                    row["payload"]["turn_id"].as_str(),
                )
            {
                break;
            }
            let Some(kind) = representation(&row) else {
                continue;
            };
            if mirror_text(&mut row, role, old).is_none() {
                break;
            }
            run.push((i, kind));
            last = i;
        }
        if step < 0 {
            run.reverse();
            run.push((target, representation(selected)?));
        }
    }
    let forward = group_bounds(run.iter().copied(), target);
    let backward = group_bounds(run.iter().rev().copied(), target);
    (forward == backward).then_some(forward.0.max(target.saturating_sub(WINDOW)))
}

pub(super) fn sync(
    editor: &mut JsonlEditor,
    lines: &[usize],
    target: usize,
    thread: Option<&str>,
    role: &str,
    old: &str,
    new: &str,
) -> Result<Scope, String> {
    let mut scope = Scope::default();
    if !matches!(role, "user" | "assistant") {
        return Ok(scope);
    }
    let selected: Value =
        serde_json::from_str(editor.line(lines[target]).ok_or("Missing Codex message")?)
            .map_err(|e| e.to_string())?;
    let selected_thread = selected["payload"]["thread_id"].as_str();
    if !compatible(thread, selected_thread) {
        return Err("消息与当前会话不一致，已停止。".into());
    }
    let thread = thread.or(selected_thread);
    scope.include(&selected, lines[target]);
    let Some(start) = group_start(editor, lines, target, &selected, thread, role, old) else {
        return Ok(scope);
    };
    let mut seen = vec![representation(&selected).unwrap_or_default()];
    for (i, &raw) in lines.iter().enumerate().skip(start) {
        if i == target {
            continue;
        }
        let distance = i.abs_diff(target);
        if distance > WINDOW && role != "assistant" {
            break;
        }
        let Some(line) = editor.line(raw) else { break };
        // A final answer's summary may be separated by many token counts.
        if distance > WINDOW
            && ![
                "message",
                "item_completed",
                "task_",
                "turn_",
                "session_meta",
                "compacted",
            ]
            .iter()
            .any(|tag| line.contains(tag))
        {
            continue;
        }
        let row: Value = serde_json::from_str(line).map_err(|e| e.to_string())?;
        let payload = &row["payload"];
        if !compatible(thread, payload["thread_id"].as_str())
            || !compatible(scope.turn.as_deref(), payload["turn_id"].as_str())
        {
            break;
        }
        if boundary(&row) {
            if i > target
                && role == "assistant"
                && matches!(
                    payload["type"].as_str(),
                    Some("task_complete" | "turn_complete")
                )
                && payload["last_agent_message"] == old
            {
                editor.edit_line(raw, |r| {
                    r["payload"]["last_agent_message"] = Value::String(new.to_owned());
                    Ok(())
                })?;
            }
            break;
        }
        let Some(kind) = representation(&row) else {
            continue;
        };
        if seen.contains(&kind)
            || distance > WINDOW
            || !compatible(scope.item.as_deref(), item_id(payload))
        {
            break;
        }
        let changed = editor.edit_line(raw, |candidate| {
            let Some(text) = mirror_text(candidate, role, old) else {
                return Ok(false);
            };
            *text = Value::String(new.to_owned());
            Ok(true)
        })?;
        if !changed {
            break;
        }
        seen.push(kind);
        scope.include(&row, raw);
    }
    Ok(scope)
}
