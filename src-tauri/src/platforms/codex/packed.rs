//! Bounded local Zstd snapshots. Never materialize a plain rollout on disk.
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
    if path.with_extension("").exists() || !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
        return Err(CHANGED.into());
    }
    SessionSummaryCache::fingerprint(path).ok_or_else(|| CHANGED.into())
}

fn visit(
    path: &Path,
    mut apply: impl FnMut(usize, &Value, usize) -> Result<(), String>,
) -> Result<[u8; 32], String> {
    let before = version(path)?;
    let mut input = reader(path).map_err(|e| e.to_string())?;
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
        let value = serde_json::from_slice(&bytes)
            .map_err(|_| format!("Invalid compressed Codex row {}", index + 1))?;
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
) -> Result<SessionDetail, String> {
    let mut projection = parser::BlockProjection::default();
    let mut id = None;
    let mut cwd = None;
    let mut budget = MAX_DISPLAY;
    let first = visit(path, |_, row, size| {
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
            budget = budget.checked_sub(size + 256).ok_or(LIMIT)?;
        }
        projection.observe(row);
        Ok(())
    })?;
    let second = visit(path, |index, row, _| {
        if cancelled() {
            return Err("Selection changed".into());
        }
        projection.push(index, row, "");
        Ok(())
    })?;
    if first != second {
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
    for block in &mut detail.blocks {
        block.editable = false;
        block.edit_target.clear();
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
