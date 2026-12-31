//! Parse Codex events without assuming a local file or building launch commands.
use super::{
    tool_text_from_str, tool_text_from_value, SessionAgentGroup, SessionDetail, SessionListItem,
    TimelineBlock, ToolCallBlock,
};
use serde_json::{json, Value};
use std::collections::HashSet;
use std::io::BufRead;

#[derive(Clone)]
pub struct SummaryData {
    pub session_id: String,
    pub cwd: String,
    pub preview: String,
    pub agent: Option<CodexAgentMetadata>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CodexAgentMetadata {
    pub parent_session_id: Option<String>,
    pub depth: Option<i32>,
    pub nickname: Option<String>,
    pub role: Option<String>,
    pub path: Option<String>,
}

#[derive(Debug, Clone)]
pub struct CodexTextPart {
    pub content_index: usize,
    pub field_name: String,
    pub content_type: String,
    pub text: String,
}

/// Preserve the local adapter's tolerance for malformed historic rows.
/// Read-only snapshots can reject incomplete rows instead of showing a partial detail.
pub fn rows(raw: &str) -> impl Iterator<Item = serde_json::Result<Value>> + '_ {
    raw.lines()
        .filter(|s| !s.trim().is_empty())
        .map(serde_json::from_str)
}

pub fn scan_summary(reader: impl BufRead, fallback: &str) -> SummaryData {
    let mut session_id = fallback.to_owned();
    let mut cwd = String::new();
    let mut preview = String::new();
    let mut agent = None;
    let mut saw_session_meta = false;
    let mut parsed_lines = 0usize;
    let mut found_session_id = false;

    for line in reader.lines() {
        let Ok(line) = line else { continue };
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        let Ok(parsed) = serde_json::from_str::<Value>(trimmed) else {
            continue;
        };
        parsed_lines += 1;

        let Some(payload) = parsed.get("payload") else {
            continue;
        };

        saw_session_meta |= parsed.get("type").and_then(Value::as_str) == Some("session_meta")
            || payload.get("type").and_then(Value::as_str) == Some("session_meta");
        if agent.is_none() {
            agent = codex_agent_metadata(payload);
        }

        if !found_session_id {
            if let Some(id) = payload.get("id").and_then(Value::as_str) {
                session_id = id.to_string();
                found_session_id = true;
            }
        }
        if cwd.is_empty() {
            cwd = payload
                .get("cwd")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
        }
        if preview.is_empty() {
            match payload.get("type").and_then(Value::as_str) {
                Some("user_message") | Some("agent_message") => {
                    let text = payload.get("message").and_then(Value::as_str).unwrap_or_default();
                    if payload["type"] != "user_message" || !is_internal_codex_user_message(text) {
                        preview = text.chars().take(120).collect();
                    }
                }
                Some("message") => {
                    if let Some(role) = codex_message_role(payload) {
                        for part in codex_message_text_parts(payload) {
                            if should_include_response_message(role, &part.text) {
                                preview = part.text.chars().take(120).collect();
                                break;
                            }
                        }
                    }
                }
                _ => {}
            }
        }

        if !cwd.is_empty()
            && !preview.is_empty()
            && (saw_session_meta || agent.is_some() || parsed_lines >= 256)
        {
            break;
        }
    }

    SummaryData {
        session_id,
        cwd,
        preview,
        agent,
    }
}

pub fn list_item(
    summary: SummaryData,
    session_key: String,
    alias: String,
    updated_at: String,
    editable: bool,
) -> SessionListItem {
    SessionListItem {
        platform: "codex".to_string(),
        session_key,
        session_id: summary.session_id.clone(),
        display_title: if alias.is_empty() {
            summary.session_id
        } else {
            alias.clone()
        },
        alias_title: alias,
        preview: summary.preview,
        updated_at,
        cwd: summary.cwd,
        editable,
        content_matches: vec![],
        total_content_matches: 0,
        favorite: false,
        source_label: String::new(),
        agent_group: summary.agent.map(|agent| SessionAgentGroup {
            parent_session_id: agent.parent_session_id,
            depth: agent.depth,
            nickname: agent.nickname,
            role: agent.role,
            path: agent.path,
            orphaned: false,
            children: Vec::new(),
        }),
    }
}

pub fn detail(lines: &[Value], session_key: &str, fallback: &str, alias: String) -> SessionDetail {
    let thread_id = thread_id(lines, fallback);
    let blocks = blocks(lines, session_key);
    SessionDetail {
        platform: "codex".to_string(),
        session_key: session_key.to_string(),
        session_id: thread_id.clone(),
        title: if alias.is_empty() {
            thread_id.clone()
        } else {
            alias.clone()
        },
        alias_title: alias,
        cwd: cwd(lines),
        commands: Default::default(),
        blocks,
    }
}

fn thread_id(lines: &[Value], fallback: &str) -> String {
    for line in lines {
        if let Some(id) = line
            .get("payload")
            .and_then(|payload| payload.get("id"))
            .and_then(Value::as_str)
        {
            return id.to_string();
        }
    }

    fallback.to_owned()
}

fn cwd(lines: &[Value]) -> String {
    for line in lines {
        if let Some(cwd) = line
            .get("payload")
            .and_then(|payload| payload.get("cwd"))
            .and_then(Value::as_str)
        {
            return cwd.to_string();
        }
    }
    String::new()
}

pub fn blocks(lines: &[Value], file_key: &str) -> Vec<TimelineBlock> {
    let mut projection = BlockProjection::default();
    for line in lines {
        projection.observe(line);
    }
    for (index, line) in lines.iter().enumerate() {
        projection.push(index, line, file_key);
    }
    projection.finish()
}

/// Two passes preserve global mirror suppression across input chunks without
/// retaining every parsed rollout row. Observe all rows before pushing them.
#[derive(Default)]
pub struct BlockProjection {
    blocks: Vec<TimelineBlock>,
    pending_tool_calls: Vec<ToolCallBlock>,
    response_message_signatures: HashSet<(String, String)>,
    starts_turn: bool,
}

impl BlockProjection {
    pub fn observe(&mut self, line: &Value) {
        if line["payload"]["type"] == "message" {
            collect_response_message_signatures(line, &mut self.response_message_signatures);
        }
    }

    pub fn push(&mut self, line_index: usize, line: &Value, file_key: &str) {
        let Some(payload) = line.get("payload") else {
            return;
        };
        let kind = payload["type"].as_str().unwrap_or_default();
        if line["type"] == "event_msg" && matches!(kind,
            "task_started" | "turn_started" | "task_complete" | "turn_complete" | "turn_aborted")
        {
            // A turn can lack a visible user message. Keep its tools and
            // progress separate even if an SSH window cuts across the boundary.
            self.flush_tools();
            if let Some(last) = self.blocks.last_mut() {
                last.source_meta["endsTurn"] = json!(true);
            }
            self.starts_turn = true;
            return;
        }
        let mut block_start = self.blocks.len();
        let timestamp = line
            .get("timestamp")
            .or_else(|| payload.get("timestamp"))
            .and_then(Value::as_str)
            .map(ToString::to_string);

        match kind {
            "message" => {
                if let Some(role) = codex_message_role(payload) {
                    for part in codex_message_text_parts(payload) {
                        if !should_include_response_message(role, &part.text) {
                            continue;
                        }

                        let block = TimelineBlock {
                            id: format!("{line_index}:{}:{role}", part.content_index),
                            role: role.to_string(),
                            content: part.text,
                            editable: true,
                            edit_target: format!(
                                "{file_key}::{line_index}::{}::{}",
                                part.content_index, part.field_name
                            ),
                            source_meta: json!({
                                "lineIndex": line_index,
                                "contentIndex": part.content_index,
                                "payloadType": "message",
                                "contentType": part.content_type,
                            }),
                            tool_calls: Vec::new(),
                        };
                        if role == "user" && self.blocks.len() == block_start {
                            self.flush_tools();
                            block_start = self.blocks.len();
                        }
                        self.push_message(block);
                    }
                }
            }
            "reasoning" => {
                if let Some(block) = codex_reasoning_to_block(payload, line_index) {
                    self.blocks.push(block);
                }
            }
            "user_message" => {
                let content = payload
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if is_internal_codex_user_message(&content)
                    || self.response_message_signatures.contains(&("user".to_string(), content.clone()))
                {
                    return;
                }

                let block = TimelineBlock {
                    id: format!("{line_index}:user"),
                    role: "user".to_string(),
                    content,
                    editable: true,
                    edit_target: format!("{file_key}::{line_index}"),
                    source_meta: json!({ "lineIndex": line_index }),
                    tool_calls: Vec::new(),
                };
                self.flush_tools();
                block_start = self.blocks.len();
                self.push_message(block);
            }
            "agent_message" => {
                let content = payload
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or_default()
                    .to_string();
                if self.response_message_signatures.contains(&("assistant".to_string(), content.clone()))
                {
                    return;
                }

                let block = TimelineBlock {
                    id: format!("{line_index}:assistant"),
                    role: "assistant".to_string(),
                    content,
                    editable: true,
                    edit_target: format!("{file_key}::{line_index}"),
                    source_meta: json!({ "lineIndex": line_index }),
                    tool_calls: Vec::new(),
                };
                self.push_message(block);
            }
            "function_call" => {
                let tool_call = codex_function_call_to_block(payload, line_index);
                push_codex_tool_call(&mut self.pending_tool_calls, tool_call);
            }
            "function_call_output" => {
                let tool_call = codex_function_output_to_block(payload, line_index);
                push_codex_tool_call(&mut self.pending_tool_calls, tool_call);
            }
            _ => {}
        }

        for (part, block) in self.blocks[block_start..].iter_mut().enumerate() {
            let meta = &mut block.source_meta;
            if let Some(timestamp) = &timestamp {
                meta["createdAt"] = json!(timestamp);
            }
            if std::mem::take(&mut self.starts_turn) {
                meta["startsTurn"] = json!(true);
            }
            if block.role == "assistant" {
                if let Some(phase @ ("commentary" | "final_answer")) = payload["phase"].as_str() {
                    meta["phase"] = json!(phase);
                }
                if part > 0 {
                    meta["continuesMessage"] = json!(true);
                }
            }
        }
    }

    fn push_message(&mut self, mut block: TimelineBlock) {
        if block.role == "assistant" {
            block.tool_calls.append(&mut self.pending_tool_calls);
        }
        self.blocks.push(block);
    }

    fn flush_tools(&mut self) {
        if self.pending_tool_calls.is_empty() {
            return;
        }
        if let Some(assistant) = self.blocks.iter_mut().rev()
            .take_while(|b| b.role != "user" && b.source_meta["endsTurn"] != true)
            .find(|b| b.role == "assistant")
        {
            assistant.tool_calls.append(&mut self.pending_tool_calls);
            return;
        }
        // No answer in this turn/window. A display-only row keeps tools
        // accessible without manufacturing an editable message.
        self.blocks.push(TimelineBlock {
            id: format!("tools:{}", self.blocks.len()),
            role: "assistant".into(),
            content: String::new(),
            editable: false,
            edit_target: String::new(),
            source_meta: json!({ "startsTurn": std::mem::take(&mut self.starts_turn), "toolsOnly": true }),
            tool_calls: std::mem::take(&mut self.pending_tool_calls),
        });
    }

    pub fn finish(mut self) -> Vec<TimelineBlock> {
        self.flush_tools();
        self.blocks
    }
}

fn push_codex_tool_call(pending_tool_calls: &mut Vec<ToolCallBlock>, tool_call: ToolCallBlock) {
    if let Some(existing) = pending_tool_calls
        .iter_mut()
        .find(|pending| pending.id == tool_call.id)
    {
        merge_codex_tool_call(existing, tool_call);
    } else {
        pending_tool_calls.push(tool_call);
    }
}

fn merge_codex_tool_call(existing: &mut ToolCallBlock, incoming: ToolCallBlock) {
    if existing.name == "function_call_output" && incoming.name != "function_call_output" {
        existing.name = incoming.name;
    }

    if existing.kind == "function_call_output" && incoming.kind != "function_call_output" {
        existing.kind = incoming.kind;
    }

    if incoming.input.is_some() {
        existing.input = incoming.input;
    }
    if incoming.output.is_some() {
        existing.output = incoming.output;
    }
    if incoming.error.is_some() {
        existing.error = incoming.error;
    }
    if incoming.started_at.is_some() {
        existing.started_at = incoming.started_at;
    }
    if incoming.ended_at.is_some() {
        existing.ended_at = incoming.ended_at;
    }

    existing.status = if existing.error.is_some() {
        "error".to_string()
    } else if existing.output.is_some() {
        "completed".to_string()
    } else {
        "requested".to_string()
    };

    existing.source_meta =
        merge_codex_tool_source_meta(&existing.source_meta, &incoming.source_meta);
}

fn merge_codex_tool_source_meta(left: &Value, right: &Value) -> Value {
    let mut line_indices = Vec::new();
    for value in [left, right] {
        if let Some(line_index) = value.get("lineIndex").and_then(Value::as_u64) {
            line_indices.push(line_index);
        }
        if let Some(items) = value.get("lineIndices").and_then(Value::as_array) {
            for item in items {
                if let Some(line_index) = item.as_u64() {
                    line_indices.push(line_index);
                }
            }
        }
    }
    line_indices.sort_unstable();
    line_indices.dedup();

    json!({
        "payloadType": "function_call",
        "lineIndices": line_indices,
    })
}

fn codex_function_call_to_block(payload: &Value, line_index: usize) -> ToolCallBlock {
    ToolCallBlock {
        id: payload
            .get("call_id")
            .or_else(|| payload.get("id"))
            .and_then(Value::as_str)
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("{line_index}:function_call")),
        name: payload
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("function_call")
            .to_string(),
        kind: "function_call".to_string(),
        status: "requested".to_string(),
        input: payload
            .get("arguments")
            .or_else(|| payload.get("input"))
            .and_then(|value| tool_text_from_value(value, 8192)),
        output: None,
        error: None,
        started_at: payload
            .get("timestamp")
            .and_then(Value::as_str)
            .map(ToString::to_string),
        ended_at: None,
        source_meta: json!({
            "lineIndex": line_index,
            "payloadType": "function_call",
        }),
    }
}

fn codex_function_output_to_block(payload: &Value, line_index: usize) -> ToolCallBlock {
    ToolCallBlock {
        id: payload
            .get("call_id")
            .or_else(|| payload.get("id"))
            .and_then(Value::as_str)
            .map(ToString::to_string)
            .unwrap_or_else(|| format!("{line_index}:function_call_output")),
        name: payload
            .get("name")
            .and_then(Value::as_str)
            .unwrap_or("function_call_output")
            .to_string(),
        kind: "function_call_output".to_string(),
        status: "completed".to_string(),
        input: None,
        output: payload.get("output").and_then(|value| {
            value
                .as_str()
                .and_then(|text| tool_text_from_str(text, 32768))
                .or_else(|| tool_text_from_value(value, 32768))
        }),
        error: payload
            .get("error")
            .and_then(|value| tool_text_from_value(value, 8192)),
        started_at: None,
        ended_at: payload
            .get("timestamp")
            .and_then(Value::as_str)
            .map(ToString::to_string),
        source_meta: json!({
            "lineIndex": line_index,
            "payloadType": "function_call_output",
        }),
    }
}

fn collect_response_message_signatures(line: &Value, signatures: &mut HashSet<(String, String)>) {
    let payload = &line["payload"];
    let Some(role) = codex_message_role(payload) else {
        return;
    };
    for part in codex_message_text_parts(payload) {
        if should_include_response_message(role, &part.text) {
            signatures.insert((role.to_string(), part.text));
        }
    }
}

pub fn codex_message_role(payload: &Value) -> Option<&str> {
    match payload.get("role").and_then(Value::as_str) {
        Some("user") => Some("user"),
        Some("assistant") => Some("assistant"),
        _ => None,
    }
}

pub fn codex_message_text_parts(payload: &Value) -> Vec<CodexTextPart> {
    let Some(content) = payload.get("content") else {
        return Vec::new();
    };

    if let Some(text) = content.as_str() {
        return vec![CodexTextPart {
            content_index: 0,
            field_name: "content".to_string(),
            content_type: "text".to_string(),
            text: text.to_string(),
        }];
    }

    let Some(items) = content.as_array() else {
        return Vec::new();
    };

    items
        .iter()
        .enumerate()
        .filter_map(|(content_index, item)| {
            let text = item.get("text").and_then(Value::as_str)?;
            Some(CodexTextPart {
                content_index,
                field_name: "text".to_string(),
                content_type: item
                    .get("type")
                    .and_then(Value::as_str)
                    .unwrap_or("text")
                    .to_string(),
                text: text.to_string(),
            })
        })
        .collect()
}

pub fn should_include_response_message(role: &str, text: &str) -> bool {
    role != "user" || !is_internal_codex_user_message(text)
}

// Match the entire Codex wrapper. Keep questions quoting AGENTS.md and
// mixed messages with user text after the closing tag.
fn is_agents_envelope(text: &str) -> bool {
    let Some((heading, rest)) = text.split_once('\n') else {
        return false;
    };
    let heading = heading.trim_end();
    if heading != "# AGENTS.md instructions" && !heading.starts_with("# AGENTS.md instructions for ") {
        return false;
    }
    let Some(body) = rest.trim_start().strip_prefix("<INSTRUCTIONS>") else {
        return false;
    };
    let Some((_, tail)) = body.split_once("</INSTRUCTIONS>") else {
        return false;
    };
    let tail = tail.trim();
    tail.is_empty() || (tail.starts_with("<environment_context>") && tail.ends_with("</environment_context>"))
}

fn is_internal_codex_user_message(text: &str) -> bool {
    let trimmed = text.trim_start();
    is_agents_envelope(trimmed)
        || trimmed.starts_with("<environment_context>")
        || trimmed.starts_with(
            "The following is the Codex agent history whose request action you are assessing.",
        )
        || trimmed.starts_with(
            "The following is the Codex agent history added since your last approval assessment.",
        )
}

fn codex_reasoning_to_block(payload: &Value, line_index: usize) -> Option<TimelineBlock> {
    let content = codex_reasoning_text(payload)?;

    Some(TimelineBlock {
        id: format!("{line_index}:reasoning"),
        role: "thinking".to_string(),
        content,
        editable: false,
        edit_target: String::new(),
        source_meta: json!({
            "lineIndex": line_index,
            "payloadType": "reasoning",
            "encrypted": payload.get("encrypted_content").and_then(Value::as_str).is_some(),
        }),
        tool_calls: Vec::new(),
    })
}

pub fn codex_reasoning_text(payload: &Value) -> Option<String> {
    let mut pieces = Vec::new();

    if let Some(content) = payload.get("content") {
        collect_codex_text(content, &mut pieces);
    }

    if let Some(summary) = payload.get("summary") {
        collect_codex_text(summary, &mut pieces);
    }

    let text = pieces
        .into_iter()
        .map(|piece| piece.trim().to_string())
        .filter(|piece| !piece.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");

    if text.is_empty() {
        None
    } else {
        Some(text)
    }
}

fn collect_codex_text(value: &Value, out: &mut Vec<String>) {
    if let Some(text) = value.as_str() {
        out.push(text.to_string());
        return;
    }

    if let Some(items) = value.as_array() {
        for item in items {
            collect_codex_text(item, out);
        }
        return;
    }

    if let Some(object) = value.as_object() {
        for key in ["text", "summary", "content"] {
            if let Some(nested) = object.get(key) {
                collect_codex_text(nested, out);
            }
        }
    }
}

pub fn codex_agent_metadata(payload: &Value) -> Option<CodexAgentMetadata> {
    let source_spawn = payload
        .get("source")
        .and_then(|source| source.get("subagent"))
        .and_then(|subagent| subagent.get("thread_spawn"));
    let is_subagent = source_spawn.is_some()
        || payload
            .get("parent_thread_id")
            .and_then(Value::as_str)
            .is_some()
        || payload.get("thread_source").and_then(Value::as_str) == Some("subagent");
    if !is_subagent {
        return None;
    }

    let text = |name: &str| {
        payload
            .get(name)
            .and_then(Value::as_str)
            .or_else(|| {
                source_spawn
                    .and_then(|spawn| spawn.get(name))
                    .and_then(Value::as_str)
            })
            .map(ToString::to_string)
    };
    let depth = source_spawn
        .and_then(|spawn| spawn.get("depth"))
        .and_then(Value::as_i64)
        .and_then(|value| i32::try_from(value).ok());

    Some(CodexAgentMetadata {
        parent_session_id: text("parent_thread_id"),
        depth,
        nickname: text("agent_nickname"),
        role: text("agent_role").or_else(|| text("agent_type")),
        path: text("agent_path"),
    })
}
