//! Bounded local Zstd and large plain snapshots. Never materialize a plain rollout on disk.
use super::*;
use sha2::{Digest, Sha256};
use std::io::{self, Read};

const MAX_LINE: u64 = 16 * 1024 * 1024;
const MAX_EXPANDED: u64 = 4 * 1024 * 1024 * 1024;
const MAX_DISPLAY: usize = 64 * 1024 * 1024;
const MAX_ROWS: usize = 1_000_000;
const CHANGED: &str = "Codex recording changed. Refresh the session list.";
const LIMIT: &str = "Compressed Codex recording exceeds the local reading limit.";

pub(super) fn is_packed(path: &Path) -> bool {
    path.to_string_lossy().ends_with(".jsonl.zst")
}

pub(super) fn sample(path: &Path) -> bool {
    path == Path::new(crate::lab::PACKED_SAMPLE)
}

fn reader(path: &Path) -> io::Result<impl BufRead> {
    let file: Box<dyn Read> = if sample(path) {
        let fixture = include_bytes!("observatory.jsonl");
        Box::new(io::Cursor::new(zstd::stream::encode_all(&fixture[..], 1)?))
    } else {
        Box::new(File::open(path)?)
    };
    let mut decoder = zstd::stream::read::Decoder::new(file)?;
    decoder.window_log_max(26)?;
    Ok(BufReader::new(decoder))
}

/// Stream into a newly created destination. Never replace an existing recording.
pub(crate) fn export_copy(path: &Path, output: &Path) -> Result<u64, String> {
    let compressed = is_packed(path);
    let before = if compressed { Some(version(path)?) } else { None };
    let mut source: Box<dyn Read> = if compressed {
        Box::new(reader(path).map_err(|e| e.to_string())?)
    } else {
        Box::new(File::open(path).map_err(|e| e.to_string())?)
    };
    let mut file = File::create_new(output).map_err(|e| e.to_string())?;
    let result = (|| {
        let bytes = io::copy(&mut source.by_ref().take(MAX_EXPANDED + 1), &mut file)
            .map_err(|e| e.to_string())?;
        if bytes > MAX_EXPANDED { return Err(LIMIT.to_owned()); }
        if let Some(stamp) = before {
            let current = version(path)?;
            if stamp.file_size != current.file_size || stamp.modified_at != current.modified_at {
                return Err(CHANGED.to_owned());
            }
        }
        file.sync_all().map_err(|e| e.to_string())?;
        Ok(bytes)
    })();
    drop(file);
    if result.is_err() {
        fs::remove_file(output).map_err(|e| format!("Cannot remove incomplete export: {e}"))?;
    }
    result
}

pub(super) fn prefix(path: &Path) -> io::Result<impl BufRead> {
    let mut bytes = Vec::new();
    reader(path)?.take(1024 * 1024).read_to_end(&mut bytes)?;
    Ok(io::Cursor::new(bytes))
}

fn version(path: &Path) -> Result<crate::database::SessionSummaryFingerprint, String> {
    if sample(path) {
        return Ok(crate::database::SessionSummaryFingerprint {
            file_size: 0,
            modified_at: "embedded".into(),
        });
    }
    if (is_packed(path) && path.with_extension("").exists()) || !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return Err(CHANGED.into());
    }
    SessionSummaryCache::fingerprint(path).ok_or_else(|| CHANGED.into())
}

fn visit(
    path: &Path,
    mut apply: impl FnMut(usize, &Value, usize) -> Result<(), String>,
) -> Result<[u8; 32], String> {
    let before = version(path)?;
    let packed = is_packed(path);
    let mut input: Box<dyn BufRead> = if packed {
        Box::new(reader(path).map_err(|e| e.to_string())?)
    } else {
        Box::new(BufReader::new(File::open(path).map_err(|e| e.to_string())?))
    };
    let mut bytes = Vec::new();
    let mut digest = Sha256::new();
    let mut total = 0;
    let mut index = 0;
    loop {
        bytes.clear();
        let n = (&mut input)
            .take(MAX_LINE + 1)
            .read_until(b'\n', &mut bytes)
            .map_err(|e| format!("Invalid Codex Zstd stream: {e}"))?;
        if n == 0 {
            break;
        }
        total += n as u64;
        if n as u64 > MAX_LINE || total > MAX_EXPANDED || index >= MAX_ROWS {
            return Err(LIMIT.into());
        }
        digest.update(&bytes);
        if bytes.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let value = match serde_json::from_slice(&bytes) {
            Ok(row) => row,
            Err(_) if !packed => continue, // Same historical tolerance as parser::rows.
            Err(_) => return Err(format!("Invalid compressed Codex row {}", index + 1)),
        };
        apply(index, &value, n)?;
        index += 1;
    }
    if index == 0 {
        return Err("Empty compressed Codex recording".into());
    }
    if version(path)? != before {
        return Err(CHANGED.into());
    }
    Ok(digest.finalize().into())
}

pub(super) fn detail(
    path: &Path,
    key: &str,
    alias: String,
    cancelled: &dyn Fn() -> bool,
    can_edit: bool,
) -> Result<SessionDetail, String> {
    let packed = is_packed(path);
    let mut skipped = std::collections::HashSet::new();
    let mut projection = parser::BlockProjection::default();
    let mut id = None;
    let mut cwd = None;
    let mut budget = MAX_DISPLAY;
    let mut expanded = 0usize;
    let mut valid = can_edit;
    let mut compacted = None;
    let stamp = if packed && can_edit { Some(packed_write::file_digest(path)?) } else { None };
    let first = visit(path, |index, row, size| {
        expanded = expanded.saturating_add(size);
        if index == 0 {
            valid &= row["type"] == "session_meta" && row["payload"]["id"].as_str().is_some_and(|s| !s.is_empty());
        } else if row["type"] == "session_meta" {
            valid = false;
        }
        if row["type"] == "compacted" { compacted = Some(index); }
        if packed { valid &= expanded <= packed_write::MAX_TEXT && index < packed_write::MAX_LINES; }
        if cancelled() {
            return Err("Selection changed".into());
        }
        let payload = &row["payload"];
        if id.is_none() {
            id = payload["id"].as_str().map(str::to_owned);
        }
        if cwd.is_none() {
            cwd = payload["cwd"].as_str().map(str::to_owned);
        }
        if matches!(
            payload["type"].as_str(),
            Some(
                "message"
                    | "reasoning"
                    | "user_message"
                    | "agent_message"
                    | "function_call"
                    | "function_call_output"
            )
        ) {
            // Keep the display bounded without preventing the independent turn
            // scanner from visiting the whole file. Do not edit a partial view.
            let Some(left) = budget.checked_sub(size + 256) else {
                skipped.insert(index);
                valid = false;
                return Ok(());
            };
            budget = left;
        }
        projection.observe(row);
        Ok(())
    })?;
    let target = match &stamp {
        Some(hash) if valid => format!("{key}::zst:{hash}"),
        None if !packed && valid => key.to_owned(),
        _ => String::new(),
    };
    let second = visit(path, |index, row, _| {
        if cancelled() {
            return Err("Selection changed".into());
        }
        if !skipped.contains(&index) { projection.push(index, row, &target); }
        Ok(())
    })?;
    if first != second || (packed && can_edit && stamp != Some(packed_write::file_digest(path)?)) {
        return Err(CHANGED.into());
    }
    let mut detail = parser::detail(
        &[],
        key,
        id.as_deref().unwrap_or_else(|| fallback_id(path)),
        alias,
    );
    detail.cwd = cwd.unwrap_or_default();
    detail.blocks = projection.finish();
    if !skipped.is_empty() {
        if let Some(block) = detail.blocks.first_mut() {
            block.source_meta["displayLimited"] = true.into();
        }
    }
    for block in &mut detail.blocks {
        if packed { block.source_meta["compressed"] = Value::Bool(true); }
        if compacted.is_some_and(|limit| block.source_meta["lineIndex"].as_u64().is_some_and(|i| i < limit as u64)) {
            block.source_meta["beforeCompaction"] = Value::Bool(true);
        }
        if !packed && valid { continue; }
        if !valid || block.content.len()>1024*1024 || !block.editable || !matches!(block.role.as_str(), "user" | "assistant") {
            block.editable = false;
            block.edit_target.clear();
        } else if block.content.trim().is_empty() {
            // Keep the versioned position for batch verification/undo only.
            block.editable = false;
        }
    }
    Ok(detail)
}

pub(super) fn search(path: &Path, needle: &str) -> Vec<ContentMatch> {
    let mut matches = Vec::new();
    let mut position = 0;
    let result = visit(path, |_, row, _| {
        if matches.len() < 256 {
            if let Some(entry) = search_entry(row, position) {
                position += 1;
                if entry.search_text_lower.contains(needle) {
                    matches.extend(content_entries_to_matches(vec![entry], needle));
                }
            }
        }
        Ok(())
    });
    if result.is_err() {
        matches.clear();
    }
    matches
}
