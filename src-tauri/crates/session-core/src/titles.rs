//! Codex appends renames in file order. Retain clears so an older database
//! name cannot silently replace an explicit reset.
use serde::Deserialize;
use std::collections::HashMap;

pub const MAX_BYTES: usize = 4 * 1024 * 1024;
pub type Names = HashMap<String, Option<String>>;

#[derive(Deserialize)]
struct Entry {
    id: String,
    thread_name: String,
}

pub fn valid_name(raw: &str) -> Option<String> {
    let value = raw.trim();
    (!value.is_empty() && value.len() <= 2048 && !value.chars().any(char::is_control))
        .then(|| value.to_owned())
}

pub fn parse(bytes: &[u8]) -> Names {
    let mut names = Names::new();
    if bytes.len() > MAX_BYTES {
        return names;
    }
    let bytes = bytes.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(bytes);
    for line in bytes.split(|&b| b == b'\n').take(100_000) {
        if line.len() > 16384 {
            continue;
        }
        let Ok(entry) = serde_json::from_slice::<Entry>(line) else {
            continue;
        };
        if entry.id.trim().is_empty()
            || entry.id.len() > 128
            || entry.id.chars().any(char::is_control)
        {
            continue;
        }
        let name = valid_name(&entry.thread_name);
        if name.is_some() || entry.thread_name.trim().is_empty() {
            names.insert(entry.id, name);
        }
    }
    names
}
