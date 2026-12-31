//! Synchronize the thread list only for an edit of the first real prompt.
use super::{codex_message_text_parts, should_include_response_message, JsonlEditor};
use serde_json::Value;
use std::path::Path;

fn is_prompt(text: &str) -> bool {
    !text.trim().is_empty() && should_include_response_message("user", text)
}

fn first_part(payload: &Value) -> Option<(usize, String)> {
    let message = match payload["type"].as_str()? {
        "message" if payload["role"] == "user" => payload,
        "user_message" => {
            return payload["message"]
                .as_str()
                .filter(|s| is_prompt(s))
                .map(|s| (0, s.to_owned()))
        }
        "item_completed" if payload["item"]["type"] == "UserMessage" => {
            if let Some(text) = payload["item"]["text"].as_str().filter(|s| is_prompt(s)) {
                return Some((0, text.to_owned()));
            }
            &payload["item"]
        }
        _ => return None,
    };
    codex_message_text_parts(message)
        .into_iter()
        .find(|part| is_prompt(&part.text))
        .map(|part| (part.content_index, part.text))
}

// Inspect the original rows, before editing either the response or its mirrors.
pub(super) fn is_first(editor: &JsonlEditor, lines: &[usize], target: usize, part: usize) -> bool {
    let parse = |i: usize| {
        editor
            .line(lines[i])
            .and_then(|s| serde_json::from_str::<Value>(s).ok())
    };
    let Some(selected) = parse(target) else {
        return false;
    };
    let payload = &selected["payload"];
    let Some((index, text)) = first_part(payload) else {
        return false;
    };
    if part != index {
        return false;
    }
    let Some(meta) = parse(0) else { return false };
    let Some(thread) = meta["payload"]["id"].as_str().filter(|s| !s.is_empty()) else {
        return false;
    };
    if meta["type"] != "session_meta"
        || payload["thread_id"].as_str().is_some_and(|id| id != thread)
    {
        return false;
    }
    // Usually the first user message is near the beginning, even in a large rollout.
    let mut event = payload["type"] == "user_message";
    let mut completed = false;
    let mut preceding_copy = false;
    for i in 1..target {
        let Some(row) = parse(i) else { return false };
        let prior = &row["payload"];
        let kind = prior["type"].as_str().unwrap_or_default();
        if preceding_copy
            && (matches!(
                kind,
                "task_started"
                    | "turn_started"
                    | "turn_complete"
                    | "turn_aborted"
                    | "task_complete"
                    | "turn_context"
                    | "agent_message"
            ) || row["type"] == "turn_context"
                || prior["role"] == "assistant")
        {
            return false;
        }
        let Some((_, previous)) = first_part(prior) else {
            continue;
        };
        // A legacy event or completed item can precede its response. An
        // earlier response, even with identical text, owns the summary.
        if target - i > 3
            || previous != text
            || prior["thread_id"].as_str().is_some_and(|id| id != thread)
            || prior["turn_id"]
                .as_str()
                .zip(payload["turn_id"].as_str())
                .is_some_and(|(a, b)| a != b)
        {
            return false;
        }
        match kind {
            "user_message" if !event => event = true,
            "item_completed" if !completed => completed = true,
            _ => return false,
        }
        preceding_copy = true;
    }
    true
}

fn without_terminator(text: &str) -> &str {
    text.strip_suffix("\r\n")
        .or_else(|| text.strip_suffix('\n'))
        .unwrap_or(text)
}

pub(super) fn replacement<'a>(stored: &str, old: &str, new: &'a str) -> Option<&'a str> {
    if stored.is_empty() {
        return None;
    }
    if stored == old {
        Some(new)
    } else if stored == without_terminator(old) {
        Some(without_terminator(new))
    } else {
        None
    }
}

pub(super) fn same_rollout(path: &Path, stored: &str) -> bool {
    let Some(path) = path.to_str() else {
        return false;
    };
    // A compressed rollout can be indexed by its logical .jsonl key.
    let key = path
        .strip_suffix(".jsonl.zst")
        .map(|base| format!("{base}.jsonl"));
    let matches = |candidate: &str| {
        #[cfg(windows)]
        {
            fn normalize(s: &str) -> String {
                let s = s.replace('\\', "/");
                if let Some(unc) = s.strip_prefix("//?/UNC/") {
                    return format!("//{unc}").to_lowercase();
                }
                s.strip_prefix("//?/").unwrap_or(&s).to_lowercase()
            }
            normalize(candidate) == normalize(stored)
        }
        #[cfg(not(windows))]
        {
            candidate == stored
        }
    };
    matches(path) || key.as_deref().is_some_and(matches)
}

// An explicit name can equal the first prompt. Only update a matching title
// when the index has no name for this thread or its last rename was a reset.
// An unreadable or incomplete index must not block first-message/preview sync.
pub(super) fn can_sync_title(home: &Path, thread: &str) -> bool {
    use std::io::{ErrorKind, Read, Seek, SeekFrom};

    #[derive(serde::Deserialize)]
    struct Entry {
        id: String,
        thread_name: String,
    }

    const MAX: u64 = 8 * 1024 * 1024;
    let path = home.join("session_index.jsonl");
    let len = match path.symlink_metadata() {
        Err(e) => return e.kind() == ErrorKind::NotFound,
        Ok(meta) if meta.is_file() => meta.len(),
        _ => return false,
    };
    #[cfg(any(feature = "personal", feature = "ssh-lab"))]
    if !crate::personal::regular(&path) {
        return false;
    }
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    // Scan the append-only index newest first. Discard a partial leading row.
    let offset = len.saturating_sub(MAX + 1);
    let mut data = Vec::new();
    if file.seek(SeekFrom::Start(offset)).is_err()
        || file.take(MAX + 2).read_to_end(&mut data).is_err()
        || data.len() as u64 != len - offset
    {
        return false;
    }
    let mut lines = data
        .strip_prefix(b"\xef\xbb\xbf")
        .unwrap_or(&data)
        .split(|&b| b == b'\n');
    if len > MAX {
        lines.next();
    }
    for line in lines.rev() {
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        let Ok(entry) = serde_json::from_slice::<Entry>(line) else {
            return false;
        };
        if entry.id == thread {
            return entry.thread_name.trim().is_empty();
        }
    }
    len <= MAX
}
