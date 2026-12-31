//! A reversible set of changes for the selected Codex thread only.
use super::*;
use rusqlite::{OptionalExtension, Transaction};
use serde::{Deserialize, Serialize};
use std::path::Path;

const CONFLICT: &str = "Codex 数据库与记录不一致，已停止。请刷新后核对。";

#[derive(Serialize, Deserialize)]
pub(super) enum Change {
    Item {
        turn: String,
        id: String,
        ordinal: i64,
        old: String,
        new: String,
    },
    Revision {
        old: String,
        new: String,
    },
    Offset {
        turn: Option<String>,
        field: String,
        old: i64,
        new: i64,
    },
    Summary {
        field: String,
        old: String,
        new: String,
    },
}

impl Change {
    pub fn reverse(&mut self) {
        match self {
            Self::Revision { old, new }
            | Self::Item { old, new, .. }
            | Self::Summary { old, new, .. } => std::mem::swap(old, new),
            Self::Offset { old, new, .. } => std::mem::swap(old, new),
        }
    }

    pub fn apply(&self, tx: &Transaction<'_>, thread: &str) -> Result<(), String> {
        let count = match self {
            Self::Item { turn,id,ordinal,old,new } => tx.execute(
                "UPDATE hist.thread_items SET item_json=?1 WHERE thread_id=?2 AND turn_id=?3 AND item_id=?4 AND rollout_ordinal=?5 AND item_json=?6 COLLATE BINARY",
                params![new,thread,turn,id,ordinal,old]),
            Self::Offset { turn:Some(turn), field, old,new } if matches!(field.as_str(),"rollout_byte_offset"|"rollout_end_byte_offset") => tx.execute(
                &format!("UPDATE hist.thread_turns SET {field}=?1 WHERE thread_id=?2 AND turn_id=?3 AND {field}=?4"),
                params![new,thread,turn,old]),
            Self::Offset { turn:None, field,old,new } if matches!(field.as_str(),"next_rollout_byte_offset"|"items_revision_byte_offset") => tx.execute(
                &format!("UPDATE hist.thread_history_projection_state SET {field}=?1 WHERE thread_id=?2 AND {field}=?3"),
                params![new,thread,old]),
            Self::Revision {old,new} => tx.execute(
                "UPDATE hist.thread_history_projection_state SET items_revision=?1 WHERE thread_id=?2 AND items_revision=?3 COLLATE BINARY",
                params![new,thread,old]),
            Self::Summary {field,old,new} if matches!(field.as_str(),"preview"|"title"|"first_user_message") => tx.execute(
                &format!("UPDATE state.threads SET {field}=?1 WHERE id=?2 AND {field}=?3 COLLATE BINARY"),
                params![new,thread,old]),
            _ => return Err(CONFLICT.into()),
        }.map_err(|e| e.to_string())?;
        if count != 1 {
            return Err(CONFLICT.into());
        }
        Ok(())
    }
}

pub(super) fn state(
    tx: &Transaction<'_>,
    thread: &str,
    path: &Path,
    edit: &Prepared,
    text: &str,
) -> Result<Vec<Change>, String> {
    let mut columns = tx
        .prepare("SELECT name FROM state.pragma_table_info('threads')")
        .map_err(|e| e.to_string())?;
    let fields = columns
        .query_map([], |r| r.get::<_, String>(0))
        .map_err(|e| e.to_string())?
        .collect::<rusqlite::Result<Vec<_>>>()
        .map_err(|e| e.to_string())?;
    if !fields.iter().any(|s| s == "id") {
        return Err(CONFLICT.into());
    }
    let mut changes = Vec::new();
    for field in ["rollout_path", "first_user_message", "preview", "title"] {
        if !fields.iter().any(|s| s == field) {
            continue;
        }
        let mut stmt = tx
            .prepare(&format!(
                "SELECT {field} FROM state.threads WHERE id=?1 LIMIT 2"
            ))
            .map_err(|e| e.to_string())?;
        let values = stmt
            .query_map([thread], |r| r.get::<_, Option<String>>(0))
            .map_err(|e| e.to_string())?
            .collect::<rusqlite::Result<Vec<_>>>()
            .map_err(|e| e.to_string())?;
        if values.len() > 1 {
            return Err(CONFLICT.into());
        }
        let Some(value) = values.first() else {
            continue;
        };
        let old = value.as_deref().unwrap_or_default();
        if field == "rollout_path" {
            if !summary::same_rollout(path, old) {
                return Err(CONFLICT.into());
            }
        } else if edit.first_user {
            if let Some(new) = summary::replacement(old, &edit.old_content, text) {
                if new != old {
                    changes.push(Change::Summary {
                        field: field.into(),
                        old: old.into(),
                        new: new.into(),
                    });
                }
            } else if field == "first_user_message" && !old.is_empty() {
                return Err(CONFLICT.into());
            }
        }
    }
    Ok(changes)
}

pub(super) fn history(
    tx: &Transaction<'_>,
    thread: &str,
    edit: &Prepared,
    text: &str,
) -> Result<Vec<Change>, String> {
    let kind = if edit.role == "user" {
        "userMessage"
    } else {
        "agentMessage"
    };
    let indexed: bool = tx
        .query_row(
            // Some older projections contain user messages only. There is no
            // item to patch for a role absent from the entire thread.
            "SELECT EXISTS(SELECT 1 FROM hist.thread_items WHERE thread_id=?1 AND item_type=?2)",
            params![thread, kind],
            |row| row.get(0),
        )
        .map_err(|_| CONFLICT)?;
    if !indexed {
        return Ok(Vec::new());
    }
    let indices = edit.scope.indices(tx, thread)?;
    let mut changes = Vec::new();
    let mut items=tx.prepare(
        "SELECT turn_id,item_id,rollout_ordinal,item_json FROM hist.thread_items WHERE thread_id=?1 AND item_type=?2"
    ).map_err(|e|e.to_string())?;
    let mut rows = items
        .query(params![thread, kind])
        .map_err(|e| e.to_string())?;
    while let Some(row) = rows.next().map_err(|e| e.to_string())? {
        let ordinal: i64 = row.get(2).map_err(|_| CONFLICT)?;
        if !indices.contains(&ordinal) {
            continue;
        }
        let turn: String = row.get(0).map_err(|_| CONFLICT)?;
        let id: String = row.get(1).map_err(|_| CONFLICT)?;
        if edit.scope.turn.as_ref().is_some_and(|v| v != &turn)
            || edit.scope.item.as_ref().is_some_and(|v| v != &id)
        {
            continue;
        }
        if !changes.is_empty() {
            return Err(CONFLICT.into());
        }
        let old: String = row.get(3).map_err(|_| CONFLICT)?;
        let before: Value = serde_json::from_str(&old).map_err(|_| CONFLICT)?;
        let mut after = before.clone();
        let eligible = |v: &&Value| v["text"].as_str() == Some(edit.old_content.as_str());
        let mut candidates = std::iter::once(&before)
            .chain(before["content"].as_array().into_iter().flatten())
            .filter(eligible);
        if let Some(candidate) = candidates.next() {
            if candidates.next().is_some()
                || before["content"].as_str() == Some(&edit.old_content)
                || !(candidate["text_elements"].is_null()
                    || candidate["text_elements"]
                        .as_array()
                        .is_some_and(Vec::is_empty))
            {
                return Err(CONFLICT.into());
            }
        }
        if after["text"].as_str() == Some(&edit.old_content) {
            after["text"] = Value::String(text.into());
        } else if let Some(content) = after.get_mut("content") {
            if let Some(part) = matching_text(content, &edit.old_content) {
                *part = Value::String(text.to_owned());
            }
        }
        if before == after {
            return Err(CONFLICT.into());
        }
        let new = splice_changed_strings(&old, &before, &after).ok_or(CONFLICT)?;
        changes.push(Change::Item {
            turn,
            id,
            ordinal,
            old,
            new,
        });
    }
    if changes.is_empty() {
        return Err(CONFLICT.into());
    }
    Ok(changes)
}

pub(super) fn offsets(
    tx: &Transaction<'_>,
    thread: &str,
    edit: &Prepared,
    raw_len: usize,
) -> Result<Vec<Change>, String> {
    let mut changes = Vec::new();
    let columns = tx
        .prepare("PRAGMA hist.table_info(thread_history_projection_state)")
        .map_err(|_| CONFLICT)?
        .query_map([], |r| r.get::<_, String>(1))
        .map_err(|_| CONFLICT)?
        .collect::<Result<Vec<_>, _>>()
        .map_err(|_| CONFLICT)?;
    // Even a same-length edit invalidates cached thread items.
    if columns.iter().any(|s| s == "items_revision") {
        let old: Option<String> = tx.query_row(
            "SELECT items_revision FROM hist.thread_history_projection_state WHERE thread_id=?1 AND items_revision IS NOT NULL",
            [thread], |r| r.get(0)).optional().map_err(|_| CONFLICT)?;
        if let Some(old) = old {
            changes.push(Change::Revision {
                old,
                new: uuid::Uuid::new_v4().simple().to_string().to_uppercase(),
            });
        }
    }
    // Offsets refer to decoded JSONL bytes, including all original line endings.
    for (table, field, id) in [
        ("thread_turns", "rollout_byte_offset", "turn_id"),
        ("thread_turns", "rollout_end_byte_offset", "turn_id"),
        (
            "thread_history_projection_state",
            "next_rollout_byte_offset",
            "NULL",
        ),
        (
            "thread_history_projection_state",
            "items_revision_byte_offset",
            "NULL",
        ),
    ] {
        if field == "items_revision_byte_offset" && !columns.iter().any(|s| s == field) {
            continue;
        }
        let mut stmt = tx
            .prepare(&format!(
                "SELECT {id},{field} FROM hist.{table} WHERE thread_id=?1 AND {field} IS NOT NULL"
            ))
            .map_err(|e| e.to_string())?;
        let mut rows = stmt.query([thread]).map_err(|e| e.to_string())?;
        while let Some(row) = rows.next().map_err(|e| e.to_string())? {
            let old: i64 = row.get(1).map_err(|_| CONFLICT)?;
            if old < 0 || old as usize > raw_len {
                return Err(CONFLICT.into());
            }
            let new = old
                + edit
                    .changes
                    .iter()
                    .filter(|c| c.old_end <= old as usize)
                    .map(|c| c.delta)
                    .sum::<i64>();
            if new != old {
                changes.push(Change::Offset {
                    turn: row.get(0).map_err(|_| CONFLICT)?,
                    field: field.into(),
                    old,
                    new,
                });
            }
        }
    }
    Ok(changes)
}
