use super::*;
use rusqlite::{
    params_from_iter,
    types::{Value as Cell, ValueRef},
    OptionalExtension,
};

const TABLES: [&str; 3] = [
    "thread_turns",
    "thread_items",
    "thread_history_projection_state",
];

#[derive(Serialize, Deserialize, Clone, PartialEq)]
pub(super) struct Table {
    columns: Vec<String>,
    rows: Vec<Vec<Value>>,
}

fn check_schema(tx: &Transaction<'_>, thread: &str) -> Result<(), String> {
    let mut q = tx
        .prepare("SELECT tbl_name,sql FROM hist.sqlite_master WHERE type='trigger' LIMIT 2")
        .map_err(|_| CONFLICT)?;
    let mut triggers = q.query([]).map_err(|_| CONFLICT)?;
    if let Some(row) = triggers.next().map_err(|_| CONFLICT)? {
        let table: String = row.get(0).map_err(|_| CONFLICT)?;
        let sql: String = row.get(1).map_err(|_| CONFLICT)?;
        let normalized = sql
            .to_ascii_lowercase()
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        let body = normalized
            .strip_prefix("create trigger ")
            .and_then(|s| s.split_once(' '))
            .filter(|(name, _)| name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_'))
            .and_then(|(_, s)| s.strip_prefix("after delete on thread_history_projection_state "))
            .map(|s| s.strip_prefix("for each row ").unwrap_or(s))
            .map(|s| {
                s.replace(" =", "=")
                    .replace("= ", "=")
                    .replace(" ;", ";")
                    .replace("; ", ";")
            });
        if table != TABLES[2]
            || triggers.next().map_err(|_| CONFLICT)?.is_some()
            || body.as_deref().is_none_or(|s| {
                s.strip_suffix(';').unwrap_or(s)
                    != "begin delete from thread_realtime_items where thread_id=old.thread_id;end"
            })
        {
            return Err("历史库包含未支持的触发器，无法安全同步。".into());
        }
        let realtime: bool = tx
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM hist.thread_realtime_items WHERE thread_id=?1)",
                [thread],
                |r| r.get(0),
            )
            .map_err(|_| CONFLICT)?;
        if realtime {
            return Err("此会话含实时交互记录，暂不支持整轮删除。".into());
        }
    }
    Ok(())
}

fn snapshot(tx: &Transaction<'_>, thread: &str) -> Result<Vec<Table>, String> {
    let mut data = Vec::new();
    check_schema(tx, thread)?;
    let mut budget = 48usize * 1024 * 1024;
    for table in TABLES {
        let mut stmt = tx
            .prepare(&format!("SELECT * FROM hist.{table} WHERE thread_id=?1"))
            .map_err(|_| CONFLICT)?;
        let columns = stmt
            .column_names()
            .iter()
            .map(|s| s.to_string())
            .collect::<Vec<_>>();
        let mut cursor = stmt.query([thread]).map_err(|_| CONFLICT)?;
        let mut rows = vec![];
        while let Some(row) = cursor.next().map_err(|_| CONFLICT)? {
            if rows.len() >= MAX_LINES {
                return Err(CONFLICT.into());
            }
            let mut cells = Vec::new();
            for i in 0..columns.len() {
                let value = match row.get_ref(i).map_err(|_| CONFLICT)? {
                    ValueRef::Null => Value::Null,
                    ValueRef::Integer(n) => n.into(),
                    ValueRef::Text(s) => std::str::from_utf8(s).map_err(|_| CONFLICT)?.into(),
                    _ => return Err(CONFLICT.into()),
                };
                budget = budget
                    .checked_sub(value.as_str().map_or(16, |s| s.len() + 16))
                    .ok_or(SIZE)?;
                cells.push(value);
            }
            rows.push(cells);
        }
        rows.sort_by_cached_key(|r| serde_json::to_string(r).unwrap_or_default());
        data.push(Table { columns, rows });
    }
    Ok(data)
}

fn field<'a>(table: &Table, row: &'a [Value], name: &str) -> Option<&'a Value> {
    row.get(table.columns.iter().position(|s| s == name)?)
}

fn number(table: &Table, row: &[Value], name: &str) -> Option<usize> {
    usize::try_from(field(table, row, name)?.as_u64()?).ok()
}

// Keep file positions in decoded bytes. Ordinals are a separate coordinate
// system: historical gaps survive a cut, and a malformed row may be unindexed.
struct Coordinates {
    starts: std::collections::HashMap<usize, usize>,
    trailing: usize,
}

fn coordinates(
    data: &[Table],
    turns: &[Turn],
    removed: &[&Turn],
    length: usize,
) -> Result<Coordinates, String> {
    use std::collections::HashMap;
    let state = &data[2];
    let skipped = removed.iter().any(|t| t.skipped);
    if state.rows.len() > 1 {
        return Err(COORDINATES.into());
    }
    if state.rows.is_empty() || !state.columns.iter().any(|s| s == "next_rollout_ordinal") {
        if skipped {
            return Err(COORDINATES.into());
        }
        return Ok(Coordinates {
            starts: removed.iter().map(|t| (t.first, t.first)).collect(),
            trailing: 0,
        });
    }
    let cursor = &state.rows[0];
    let total = number(state, cursor, "next_rollout_ordinal")
        .filter(|v| *v <= i64::MAX as usize - MAX_LINES)
        .ok_or(COORDINATES)?;
    let size = number(state, cursor, "next_rollout_byte_offset").ok_or(COORDINATES)?;
    let mut count = turns[0].rows;
    if size != length {
        // A new summary may be waiting for Codex to index it.
        if !turns[0]
            .marks
            .last()
            .is_some_and(|m| m.load > 0 && m.end == length && m.start == size)
        {
            return Err(COORDINATES.into());
        }
        count -= 1;
    }
    let table = &data[0];
    let mut anchors = HashMap::new();
    for row in &table.rows {
        let id = field(table, row, "turn_id")
            .and_then(Value::as_str)
            .ok_or(COORDINATES)?;
        if anchors.insert(id, row).is_some() {
            return Err(COORDINATES.into());
        }
    }
    // Partial legacy indices can only prove the old uniform mapping.
    let indexed = table.columns.iter().any(|s| s == "rollout_ordinal");
    if anchors.len() != turns.len() || !indexed {
        let shift = count
            .checked_sub(total)
            .filter(|n| *n == 0 || (*n == 1 && turns.iter().any(|t| t.skipped)))
            .ok_or(COORDINATES)?;
        let ordinal = |t: &Turn| t.first - shift * usize::from(t.skipped);
        if indexed {
            if removed
                .iter()
                .any(|t| !t.id.is_empty() && !anchors.contains_key(t.id.as_str()))
                || turns
                    .iter()
                    .filter(|t| anchors.contains_key(t.id.as_str()))
                    .count()
                    != anchors.len()
            {
                return Err(COORDINATES.into());
            }
            for t in turns {
                if let Some(row) = anchors.get(t.id.as_str()) {
                    if t.ordinal.is_some_and(|n| n != ordinal(t))
                        || number(table, row, "rollout_ordinal") != Some(ordinal(t))
                        || number(table, row, "rollout_byte_offset") != Some(t.start)
                    {
                        return Err(COORDINATES.into());
                    }
                }
            }
        }
        return Ok(Coordinates {
            starts: removed.iter().map(|t| (t.first, ordinal(t))).collect(),
            trailing: 0,
        });
    }

    let mut gaps = Vec::with_capacity(turns.len() + 1);
    let mut bounds = HashMap::new();
    for t in turns {
        let row = anchors.get(t.id.as_str()).ok_or(COORDINATES)?;
        let seq = number(table, row, "rollout_ordinal")
            .filter(|v| *v < total)
            .ok_or(COORDINATES)?;
        let gap = (seq + usize::from(t.skipped))
            .checked_sub(t.first)
            .ok_or(COORDINATES)?;
        if t.ordinal.is_some_and(|n| n != seq)
            || number(table, row, "rollout_byte_offset") != Some(t.start)
            || gaps.last().is_some_and(|prev| *prev > gap)
        {
            return Err(COORDINATES.into());
        }
        gaps.push(gap);
        bounds.insert(t.id.as_str(), (seq, seq + t.count));
    }
    let last = turns.last().ok_or(COORDINATES)?;
    let tail = (total + usize::from(last.skipped || last.missing))
        .checked_sub(count)
        .ok_or(COORDINATES)?;
    let gap = *gaps.last().ok_or(COORDINATES)?;
    if tail != gap && !(last.missing && tail == gap + 1) {
        return Err(COORDINATES.into());
    }
    gaps.push(tail);
    for (i, t) in turns.iter().enumerate() {
        if t.missing && gaps[i + 1] == gaps[i] {
            bounds.get_mut(t.id.as_str()).ok_or(COORDINATES)?.1 -= 1;
        }
    }
    let items = &data[1];
    for row in &items.rows {
        if let Some(value) = field(items, row, "rollout_ordinal").filter(|v| !v.is_null()) {
            let (lo, hi) = field(items, row, "turn_id")
                .and_then(Value::as_str)
                .and_then(|k| bounds.get(k))
                .ok_or(COORDINATES)?;
            let n = usize::try_from(value.as_u64().ok_or(COORDINATES)?).map_err(|_| COORDINATES)?;
            if n < *lo || n >= *hi {
                return Err(COORDINATES.into());
            }
        }
    }
    let mut mapped = HashMap::new();
    for t in removed {
        let i = turns
            .partition_point(|turn| turn.first <= t.first)
            .checked_sub(1)
            .ok_or(COORDINATES)?;
        // Never guess which side owns a between-turn marker if a gap crosses it.
        if t.first >= turns[i].first + turns[i].count && gaps[i] != gaps[i + 1] {
            return Err(COORDINATES.into());
        }
        mapped.insert(t.first, t.first + gaps[i] - usize::from(t.skipped));
    }
    // Only a gap beyond every surviving turn can be retired from the cursor.
    let last_kept = turns
        .iter()
        .rposition(|t| !mapped.contains_key(&t.first))
        .ok_or(COORDINATES)?;
    let trailing = gap - gaps[last_kept];
    if trailing > 0 && turns[last_kept].missing {
        return Err(COORDINATES.into());
    }
    Ok(Coordinates {
        starts: mapped,
        trailing,
    })
}

pub(super) fn preflight(
    conn: &Connection,
    thread: &str,
    turns: &[Turn],
    removed: &[&Turn],
    length: usize,
) -> Result<(), String> {
    // Never hold a read transaction across archive or model calls.
    let data = {
        let tx = conn.unchecked_transaction().map_err(|_| CONFLICT)?;
        snapshot(&tx, thread)?
    };
    shifted(&data, turns, removed, length, false).map(|_| ())
}

fn shifted(
    data: &[Table],
    turns: &[Turn],
    removed: &[&Turn],
    length: usize,
    legacy_restore: bool,
) -> Result<Vec<Table>, String> {
    let coords = coordinates(data, turns, removed, length)?;
    let ordinal_start = |t: &Turn| coords.starts[&t.first];
    let mut anchors: HashSet<_> = removed
        .iter()
        .filter(|t| t.skipped && !t.id.is_empty())
        .map(|t| t.id.as_str())
        .collect();
    let mut result = data.to_vec();
    for (idx, table) in result.iter_mut().enumerate() {
        let id = table.columns.iter().position(|s| s == "turn_id");
        let mut rows = vec![];
        for mut row in table.rows.drain(..) {
            if row.len() != table.columns.len() {
                return Err(CONFLICT.into());
            }
            if idx < 2 {
                let turn = row[id.ok_or(CONFLICT)?].as_str().ok_or(CONFLICT)?;
                if turn.is_empty() {
                    return Err(COORDINATES.into());
                }
                let ordinal = table
                    .columns
                    .iter()
                    .position(|s| s == "rollout_ordinal")
                    .and_then(|i| row[i].as_u64());
                let marker = removed
                    .iter()
                    .any(|m| m.id.is_empty() && Some(ordinal_start(m) as u64) == ordinal);
                if marker {
                    // Never drop a normal item merely because its position coincides.
                    let kind = table
                        .columns
                        .iter()
                        .position(|s| s == "item_type")
                        .and_then(|i| row[i].as_str());
                    if idx != 1
                        || !matches!(
                            kind,
                            Some(
                                "contextCompaction"
                                    | "context_compaction"
                                    | "contextCompacted"
                                    | "compacted"
                                    | "compaction"
                            )
                        )
                    {
                        return Err(COORDINATES.into());
                    }
                    continue;
                }
                if let Some(t) = removed.iter().find(|t| t.id == turn) {
                    if idx == 0 {
                        let value = |field: &str| {
                            let i = table.columns.iter().position(|s| s == field)?;
                            row[i].as_u64()
                        };
                        let has = |name: &str| table.columns.iter().any(|s| s == name);
                        if (t.skipped && !anchors.remove(turn))
                            || ((t.skipped || has("rollout_ordinal"))
                                && value("rollout_ordinal") != Some(ordinal_start(t) as u64))
                            || ((t.skipped || has("rollout_byte_offset"))
                                && value("rollout_byte_offset") != Some(t.start as u64))
                        {
                            return Err(COORDINATES.into());
                        }
                    }
                    // Cross-check the projected turn id against file coordinates.
                    for (col, cell) in table.columns.iter().zip(&row) {
                        if cell.is_null() {
                            continue;
                        }
                        let (lo, hi) = match col.as_str() {
                            "rollout_ordinal" | "rollout_end_ordinal" | "updated_at_ordinal" => {
                                let start = ordinal_start(t);
                                (start, start + t.count - 1)
                            }
                            "rollout_byte_offset" | "rollout_end_byte_offset" => (t.start, t.end),
                            _ => continue,
                        };
                        if !cell
                            .as_u64()
                            .is_some_and(|v| (lo as u64..=hi as u64).contains(&v))
                        {
                            return Err(COORDINATES.into());
                        }
                    }
                    continue;
                }
            }
            for (field, val) in table.columns.iter().zip(row.iter_mut()) {
                // Only while matching an old backup. New edits always update all fields.
                if val.is_null()
                    || (legacy_restore
                        && matches!(
                            field.as_str(),
                            "updated_at_ordinal"
                                | "rollout_end_ordinal"
                                | "items_revision_byte_offset"
                        ))
                {
                    continue;
                }
                let ordinal = match field.as_str() {
                    "rollout_ordinal"
                    | "next_rollout_ordinal"
                    | "rollout_end_ordinal"
                    | "updated_at_ordinal" => true,
                    "items_revision_byte_offset" => false,
                    "rollout_byte_offset"
                    | "rollout_end_byte_offset"
                    | "next_rollout_byte_offset" => false,
                    _ => continue,
                };
                let n = val
                    .as_u64()
                    .filter(|v| {
                        if ordinal {
                            *v <= i64::MAX as u64
                        } else {
                            *v <= length as u64
                        }
                    })
                    .ok_or(CONFLICT)? as usize;
                let mut new = n;
                for t in removed {
                    let (a, b) = if ordinal {
                        (ordinal_start(t), ordinal_start(t) + t.count)
                    } else {
                        (t.start, t.end)
                    };
                    if (n > a || (ordinal && n == a && idx < 2)) && n < b {
                        return Err(COORDINATES.into());
                    }
                    if n >= b {
                        new = new.checked_sub(b - a).ok_or(CONFLICT)?;
                    }
                }
                if field == "next_rollout_ordinal" {
                    new = new.checked_sub(coords.trailing).ok_or(COORDINATES)?;
                }
                *val = new.into();
            }
            rows.push(row);
        }
        rows.sort_by_cached_key(|r| serde_json::to_string(r).unwrap_or_default());
        table.rows = rows;
    }
    if !anchors.is_empty() {
        return Err(COORDINATES.into());
    }
    if legacy_restore {
        return Ok(result);
    }
    // End ordinals are inclusive. A surviving item may be updated later,
    // but neither its creation nor its last update can pass the cursor.
    let state = &result[2];
    if let Some(cursor) = state.rows.first() {
        let limit = number(state, cursor, "next_rollout_ordinal");
        if number(state, cursor, "items_revision_byte_offset")
            .zip(number(state, cursor, "next_rollout_byte_offset"))
            .is_some_and(|(a, b)| a > b)
        {
            return Err(COORDINATES.into());
        }
        for table in &result[..2] {
            for row in &table.rows {
                let start = number(table, row, "rollout_ordinal");
                for key in [
                    "rollout_ordinal",
                    "rollout_end_ordinal",
                    "updated_at_ordinal",
                ] {
                    if let Some(n) = number(table, row, key) {
                        if start.is_some_and(|a| n < a) || limit.is_some_and(|b| n >= b) {
                            return Err(COORDINATES.into());
                        }
                    }
                }
            }
        }
    }
    Ok(result)
}

pub(super) fn project(
    tx: &Transaction<'_>,
    thread: &str,
    turns: &[Turn],
    removed: &[&Turn],
    length: usize,
    prior: Option<&Proof>,
    inverse: bool,
    revision: Option<&str>,
) -> Result<Vec<Table>, String> {
    let actual = snapshot(tx, thread)?;
    let original = prior.map_or(&actual, |p| &p.history);
    if original.len() != TABLES.len()
        || original
            .iter()
            .zip(&actual)
            .any(|(a, b)| a.columns != b.columns)
    {
        return Err(CONFLICT.into());
    }
    let mut reduced = shifted(
        original,
        turns,
        removed,
        length,
        inverse && revision.is_none(),
    )?;
    let state = &mut reduced[2];
    if let (Some(token), Some(i), Some(row)) = (
        revision,
        state.columns.iter().position(|s| s == "items_revision"),
        state.rows.first_mut(),
    ) {
        if !row[i].is_null() {
            if !row[i].is_string() {
                return Err(CONFLICT.into());
            }
            row[i] = Value::String(token.into());
        }
    }
    if &actual != if inverse { &reduced } else { original } {
        return Err(CONFLICT.into());
    }
    let expected = if inverse { original } else { &reduced };
    // Keep the state row alive. Deleting it can cascade into realtime items.
    for table in TABLES[..2].iter().rev() {
        tx.execute(
            &format!("DELETE FROM hist.{table} WHERE thread_id=?1"),
            [thread],
        )
        .map_err(|_| CONFLICT)?;
    }
    for (name, table) in TABLES[..2].iter().zip(expected) {
        let args = vec!["?"; table.columns.len()].join(",");
        let mut insert = tx
            .prepare(&format!("INSERT INTO hist.{name} VALUES ({args})"))
            .map_err(|_| CONFLICT)?;
        let id = table
            .columns
            .iter()
            .position(|s| s == "thread_id")
            .ok_or(CONFLICT)?;
        for row in &table.rows {
            if row.get(id).and_then(Value::as_str) != Some(thread) {
                return Err(CONFLICT.into());
            }
            let cells = row
                .iter()
                .map(|v| match v {
                    Value::Null => Ok(Cell::Null),
                    Value::String(s) => Ok(Cell::Text(s.clone())),
                    _ => v.as_i64().map(Cell::Integer).ok_or(CONFLICT),
                })
                .collect::<Result<Vec<_>, _>>()?;
            insert
                .execute(params_from_iter(cells))
                .map_err(|_| CONFLICT)?;
        }
    }
    let state = &expected[2];
    if state.rows.len() > 1 {
        return Err(COORDINATES.into());
    }
    if let Some(row) = state.rows.first() {
        for field in [
            "next_rollout_byte_offset",
            "next_rollout_ordinal",
            "items_revision_byte_offset",
            "items_revision",
        ] {
            if let Some(i) = state.columns.iter().position(|s| s == field) {
                let cell = row.get(i).ok_or(CONFLICT)?;
                let value = match cell {
                    Value::Null => Cell::Null,
                    Value::String(s) if field == "items_revision" => Cell::Text(s.clone()),
                    _ => Cell::Integer(cell.as_i64().ok_or(CONFLICT)?),
                };
                tx.execute(&format!("UPDATE hist.thread_history_projection_state SET {field}=?1 WHERE thread_id=?2"),
                    params![value, thread]).map_err(|_| CONFLICT)?;
            }
        }
    }
    if snapshot(tx, thread)? != *expected {
        return Err(CONFLICT.into());
    }
    Ok(original.clone())
}

pub(super) fn summary_changes(
    tx: &Transaction<'_>,
    tid: &str,
    path: &Path,
    old: &str,
    new: &str,
) -> Result<Vec<Change>, String> {
    let mut changes = vec![];
    for field in ["rollout_path", "first_user_message", "preview", "title"] {
        let value: Option<Option<String>> = tx
            .query_row(
                &format!("SELECT {field} FROM state.threads WHERE id=?1"),
                [tid],
                |r| r.get(0),
            )
            .optional()
            .map_err(|_| CONFLICT)?;
        let Some(value) = value else { continue };
        let value = value.unwrap_or_default();
        if field == "rollout_path" {
            if !summary::same_rollout(path, &value) {
                return Err(CONFLICT.into());
            }
            continue;
        }
        if let Some(replacement) = summary::replacement(&value, old, new) {
            if value != replacement {
                changes.push(Change::Summary {
                    field: field.into(),
                    old: value,
                    new: replacement.into(),
                });
            }
        } else if field == "first_user_message" && !value.is_empty() {
            return Err(CONFLICT.into());
        }
    }
    Ok(changes)
}
