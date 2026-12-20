//! Session data shared by the desktop and the offline SSH reader.
//! No Tauri, filesystem, SQLite or transport dependencies.
#![forbid(unsafe_code)]

pub mod codex;
pub mod titles;

use serde::Serialize;
use std::collections::HashMap;

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ContentMatch {
    pub snippet: String,
    pub match_index: usize,
    pub role: String,
}

#[derive(Debug, Clone, Default, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionAgentGroup {
    pub parent_session_id: Option<String>,
    pub depth: Option<i32>,
    pub nickname: Option<String>,
    pub role: Option<String>,
    pub path: Option<String>,
    #[serde(default)]
    pub orphaned: bool,
    #[serde(default)]
    pub children: Vec<SessionListItem>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionListItem {
    pub platform: String,
    pub session_key: String,
    pub session_id: String,
    pub display_title: String,
    pub alias_title: String,
    pub preview: String,
    pub updated_at: String,
    pub cwd: String,
    pub editable: bool,
    #[serde(default)]
    pub content_matches: Vec<ContentMatch>,
    #[serde(default)]
    pub total_content_matches: usize,
    #[serde(default)]
    pub favorite: bool,
    /// Optional badge shown on session cards, e.g. `CLI` for conversations
    /// that only have a transcript in the Antigravity CLI store.
    #[serde(default)]
    pub source_label: String,
    #[serde(default)]
    pub agent_group: Option<SessionAgentGroup>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolCallBlock {
    pub id: String,
    pub name: String,
    pub kind: String,
    pub status: String,
    pub input: Option<String>,
    pub output: Option<String>,
    pub error: Option<String>,
    pub started_at: Option<String>,
    pub ended_at: Option<String>,
    pub source_meta: serde_json::Value,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TimelineBlock {
    pub id: String,
    pub role: String,
    pub content: String,
    pub editable: bool,
    pub edit_target: String,
    pub source_meta: serde_json::Value,
    #[serde(default)]
    pub tool_calls: Vec<ToolCallBlock>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionDetail {
    pub platform: String,
    pub session_key: String,
    pub session_id: String,
    pub title: String,
    pub alias_title: String,
    pub cwd: String,
    pub commands: HashMap<String, String>,
    pub blocks: Vec<TimelineBlock>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SessionListResult {
    pub total: usize,
    pub items: Vec<SessionListItem>,
}

pub fn tool_text_from_value(value: &serde_json::Value, max_chars: usize) -> Option<String> {
    if value.is_null() {
        return None;
    }

    let raw = value.as_str().map(ToString::to_string).unwrap_or_else(|| {
        serde_json::to_string_pretty(value).unwrap_or_else(|_| value.to_string())
    });

    tool_text_from_str(&raw, max_chars)
}

pub fn tool_text_from_str(value: &str, max_chars: usize) -> Option<String> {
    if value.is_empty() {
        return None;
    }

    let char_count = value.chars().count();
    if char_count <= max_chars {
        return Some(value.to_string());
    }

    let truncated: String = value.chars().take(max_chars).collect();
    Some(format!(
        "{truncated}\n\n[truncated: showing first {max_chars} chars of {char_count}]"
    ))
}
