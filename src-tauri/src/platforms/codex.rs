use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime};

use rusqlite::{params, Connection, OpenFlags};
use serde_json::Value;
use memory_forge_session_core::codex::{
    self as parser, codex_agent_metadata, codex_message_role, codex_message_text_parts,
    codex_reasoning_text, should_include_response_message, CodexAgentMetadata, SummaryData,
};

use crate::database::{
    CachedSessionSummary, SessionContentEntry, SessionContentIndex, SessionSummaryCache,
};

use super::safe_write::{splice_changed_strings, JsonlEditor, LineChange};
use super::{
    build_commands, content_entries_to_matches, push_bounded_index_entry, visit_bounded_jsonl_lines,
    ContentMatch, PlatformAdapter, SessionDetail, SessionKey, SessionListItem, SessionListResult,
    MAX_INDEX_SOURCE_LINE_BYTES,
};

pub(crate) mod metadata;
mod packed;

pub(super) fn home(settings: &crate::settings::AppSettings, user: &Path) -> PathBuf {
    settings.codex_home.as_ref().map(PathBuf::from)
        .or_else(|| std::env::var_os("CODEX_HOME").map(PathBuf::from))
        .unwrap_or_else(|| user.join(".codex"))
}
#[cfg(test)]
mod packed_tests;
#[cfg(test)]
mod reload_tests;
#[cfg(test)]
mod edit_tests;
use packed::is_packed;

pub struct CodexPlatform {
    #[cfg(feature = "personal")]
    pub(super) grant_write: bool,
    #[cfg(feature = "personal")]
    pub(super) revoked: std::sync::Arc<std::sync::atomic::AtomicBool>,
    native_archives: Vec<PathBuf>,
    lab: Option<crate::lab::Lab>,
    sessions_root: PathBuf,
    project_root: Option<PathBuf>,
}

fn fallback_id(path: &Path) -> &str {
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("unknown");
    if is_packed(path) { stem.trim_end_matches(".jsonl") } else { stem }
}

impl CodexPlatform {
    pub fn new(codex_home: PathBuf, project_root: Option<PathBuf>) -> Self {
        Self {
            #[cfg(feature = "personal")]
            grant_write: false,
            #[cfg(feature = "personal")]
            revoked: Default::default(),
            native_archives: Vec::new(),
            lab: None,
            sessions_root: codex_home.join("sessions"),
            project_root,
        }
    }

    pub fn for_lab(lab: crate::lab::Lab) -> Self {
        Self {
            sessions_root: lab.home.join("sessions"),
            project_root: None,
            #[cfg(feature = "personal")]
            grant_write: false,
            #[cfg(feature = "personal")]
            revoked: Default::default(),
            native_archives: Vec::new(),
            lab: Some(lab),
        }
    }

    fn can_edit(&self) -> bool {
        #[cfg(feature = "personal")]
        if !self.grant_write || self.revoked.load(std::sync::atomic::Ordering::Acquire) { return false; }
        self.lab
            .as_ref()
            .and_then(|lab| lab.mock_info.as_ref())
            .is_none_or(|info| info.can_edit)
    }

    fn key(&self, path: &Path) -> String {
        self.lab.as_ref().map_or_else(|| encode_path_key(path), |lab| lab.key(path))
    }

    fn resolve(&self, key: &str) -> Result<PathBuf, String> {
        #[cfg(feature = "personal")]
        if self.revoked.load(std::sync::atomic::Ordering::Acquire) { return Err("LOCAL_ACCESS_DENIED".into()); }
        match &self.lab {
            Some(lab) => lab.resolve_path(key),
            None => {
                let path = PathBuf::from(key);
                #[cfg(feature = "personal")]
                crate::personal::check_record(self.sessions_root.parent().ok_or("Missing root")?, &path, false)?;
                if !path.symlink_metadata().is_ok_and(|m| m.is_file()) {
                    return Err("Unavailable Codex recording. Refresh the list.".into());
                }
                let real = path.canonicalize().map_err(|e| e.to_string())?;
                let active = self.sessions_root.canonicalize().is_ok_and(|root| real.starts_with(root));
                if !(active || self.is_archived(&real)) || !real.is_file()
                    || is_packed(&path) != is_packed(&real)
                    || !(is_packed(&real) || real.extension().is_some_and(|e| e == "jsonl"))
                    || (is_packed(&real) && real.with_extension("").exists())
                {
                    return Err("Unavailable Codex recording. Refresh the list.".into());
                }
                Ok(real)
            }
        }
    }

    fn archive_root(&self) -> PathBuf {
        self.sessions_root.with_file_name("archived_sessions")
    }

    fn is_archived(&self, path: &Path) -> bool {
        self.lab.is_none() && self.archive_root().canonicalize().is_ok_and(|root|
            path.canonicalize().is_ok_and(|p| p.starts_with(root)))
    }

    fn writable(&self, path: &Path) -> bool {
        self.can_edit() && !is_packed(path) && !self.is_archived(path)
    }

    fn session_files(&self) -> Vec<PathBuf> {
        if let Some(lab) = &self.lab {
            return lab.session_files();
        }
        let mut entries = Vec::new();
        collect_jsonl_recursive(&self.sessions_root, &mut entries);
        entries.extend(self.native_archives.iter().cloned());
        entries
    }

    fn read_jsonl(&self, path: &Path) -> Vec<Value> {
        let raw = fs::read_to_string(path).unwrap_or_default();
        parser::rows(&raw).filter_map(Result::ok).collect()
    }

    fn scan_summary(&self, path: &Path) -> SummaryData {
        if is_packed(path) {
            return packed::prefix(path)
                .map(|reader| parser::scan_summary(reader, fallback_id(path)))
                .unwrap_or_else(|_| parser::scan_summary(std::io::empty(), fallback_id(path)));
        }
        match File::open(path) {
            Ok(file) => parser::scan_summary(BufReader::new(file), fallback_id(path)),
            Err(_) => parser::scan_summary(std::io::empty(), fallback_id(path)),
        }
    }

    fn cached_scan_summary(
        &self,
        path: &Path,
        session_key: &str,
        cache: Option<&SessionSummaryCache<'_>>,
    ) -> SummaryData {
        if packed::sample(path) {
            return self.scan_summary(path);
        }
        let Some(cache) = cache else {
            return self.scan_summary(path);
        };
        let Some(fingerprint) = SessionSummaryCache::fingerprint(path) else {
            return self.scan_summary(path);
        };

        if let Some(cached) = cache.get("codex", session_key, &fingerprint)
            .filter(|row| !row.preview.trim_start().starts_with("# AGENTS.md instructions"))
        {
            return SummaryData {
                session_id: cached.session_id,
                cwd: cached.cwd,
                preview: cached.preview,
                agent: self.scan_agent_metadata(path),
            };
        }

        let summary = self.scan_summary(path);
        let cached = CachedSessionSummary {
            session_id: summary.session_id.clone(),
            title: String::new(),
            preview: summary.preview.clone(),
            updated_at: modified_nanos(path).to_string(),
            cwd: summary.cwd.clone(),
        };
        let _ = cache.upsert("codex", session_key, &fingerprint, &cached);
        summary
    }

    fn scan_agent_metadata(&self, path: &Path) -> Option<CodexAgentMetadata> {
        if is_packed(path) {
            return self.scan_summary(path).agent;
        }
        let file = File::open(path).ok()?;
        for line in BufReader::new(file).lines().map_while(Result::ok) {
            let Ok(parsed) = serde_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            let payload = parsed.get("payload");
            if let Some(metadata) = payload.and_then(codex_agent_metadata) {
                return Some(metadata);
            }
            if parsed.get("type").and_then(Value::as_str) == Some("session_meta")
                || payload
                    .and_then(|value| value.get("type"))
                    .and_then(Value::as_str)
                    == Some("session_meta")
            {
                return None;
            }
        }
        None
    }

    fn includes_project_cwd(&self, cwd: &str) -> bool {
        let Some(project_root) = &self.project_root else {
            return true;
        };
        path_is_within_root(cwd, project_root)
    }

    fn searchable_content_entries(&self, session_key: &str) -> Vec<SessionContentEntry> {
        let mut entries = Vec::new();
        let mut indexed_bytes = 0usize;
        let mut msg_index = 0usize;

        let Ok(path) = self.resolve(session_key) else {
            return entries;
        };
        let _ = visit_bounded_jsonl_lines(
            &path,
            MAX_INDEX_SOURCE_LINE_BYTES,
            |raw_line| {
                let Ok(line) = serde_json::from_slice::<Value>(raw_line) else {
                    return true;
                };
                let Some(entry) = search_entry(&line, msg_index) else { return true; };
                msg_index += 1;
                push_bounded_index_entry(&mut entries, &mut indexed_bytes, entry)
            },
        );

        entries
    }
}

fn search_entry(line: &Value, msg_index: usize) -> Option<SessionContentEntry> {
    let payload = line.get("payload")?;
    let msg_type = payload.get("type").and_then(Value::as_str).unwrap_or("");
    let role = match msg_type {
        "message" => codex_message_role(payload)?,
        "reasoning" => "thinking",
        "user_message" => "user",
        "agent_message" => "assistant",
        "function_call"
        | "function_call_output"
        | "custom_tool_call"
        | "custom_tool_call_output"
        | "web_search_call"
        | "web_search_end"
        | "patch_apply_end" => "assistant",
        _ => return None,
    };
    let mut texts = Vec::new();

    if msg_type == "message" {
        for part in codex_message_text_parts(payload) {
            if should_include_response_message(role, &part.text) {
                texts.push(part.text);
            }
        }
    } else if msg_type == "reasoning" {
        if let Some(text) = codex_reasoning_text(payload) {
            texts.push(text);
        }
    } else if let Some(text) = payload.get("message").and_then(Value::as_str) {
        if !should_include_response_message(role, text) {
            return None;
        }
        texts.push(text.to_string());
    }
    if let Some(name) = payload.get("name").and_then(Value::as_str) {
        texts.push(name.to_string());
    }
    if let Some(output) = payload.get("output").and_then(Value::as_str) {
        texts.push(output.to_string());
    }
    if let Some(stdout) = payload.get("stdout").and_then(Value::as_str) {
        texts.push(stdout.to_string());
    }
    if let Some(stderr) = payload.get("stderr").and_then(Value::as_str) {
        texts.push(stderr.to_string());
    }
    if let Some(args) = payload.get("arguments") {
        texts.push(args.to_string());
    }
    if let Some(input) = payload.get("input") {
        texts.push(input.to_string());
    }

    (!texts.is_empty()).then(|| SessionContentEntry::joined_text(msg_index, role, texts))
}

impl PlatformAdapter for CodexPlatform {
    fn include_native_archives(&mut self) -> Vec<String> {
        if self.lab.is_some() { return Vec::new(); }
        let root = self.archive_root();
        self.native_archives.clear();
        collect_jsonl_recursive(&root, &mut self.native_archives);
        self.native_archives.iter().map(|p| self.key(p)).collect()
    }

    fn list_sessions(
        &self,
        alias_map: &HashMap<String, String>,
        limit: Option<usize>,
        offset: usize,
    ) -> SessionListResult {
        if self.native_archives.is_empty() && !self.sessions_root.exists() {
            return SessionListResult {
                total: 0,
                items: Vec::new(),
            };
        }

        let mut entries = self.session_files();
        entries.sort_by(|a, b| modified_nanos(b).cmp(&modified_nanos(a)));

        if self.project_root.is_none() {
            let total = entries.len();
            let page = if offset < total {
                let end = limit.map(|l| (offset + l).min(total)).unwrap_or(total);
                &entries[offset..end]
            } else {
                &[]
            };

            let items = page
                .iter()
                .map(|path| self.session_item(path, alias_map, None))
                .collect();
            return SessionListResult { total, items };
        }

        let items: Vec<SessionListItem> = entries
            .iter()
            .filter_map(|path| {
                let item = self.session_item(path, alias_map, None);
                if self.includes_project_cwd(&item.cwd) {
                    Some(item)
                } else {
                    None
                }
            })
            .collect();
        let total = items.len();
        let items = items
            .into_iter()
            .skip(offset)
            .take(limit.unwrap_or(usize::MAX))
            .collect();

        SessionListResult { total, items }
    }

    fn list_sessions_with_cache(
        &self,
        alias_map: &HashMap<String, String>,
        limit: Option<usize>,
        offset: usize,
        cache: Option<&SessionSummaryCache<'_>>,
    ) -> SessionListResult {
        if self.native_archives.is_empty() && !self.sessions_root.exists() {
            return SessionListResult {
                total: 0,
                items: Vec::new(),
            };
        }

        let mut entries = self.session_files();
        entries.sort_by(|a, b| modified_nanos(b).cmp(&modified_nanos(a)));

        if self.project_root.is_none() {
            let total = entries.len();
            let page = if offset < total {
                let end = limit.map(|l| (offset + l).min(total)).unwrap_or(total);
                &entries[offset..end]
            } else {
                &[]
            };

            let items = page
                .iter()
                .map(|path| self.session_item(path, alias_map, cache))
                .collect();
            return SessionListResult { total, items };
        }

        let items: Vec<SessionListItem> = entries
            .iter()
            .filter_map(|path| {
                let item = self.session_item(path, alias_map, cache);
                if self.includes_project_cwd(&item.cwd) {
                    Some(item)
                } else {
                    None
                }
            })
            .collect();
        let total = items.len();
        let items = items
            .into_iter()
            .skip(offset)
            .take(limit.unwrap_or(usize::MAX))
            .collect();

        SessionListResult { total, items }
    }

    fn list_session_keys(&self) -> Option<Vec<SessionKey>> {
        if (self.native_archives.is_empty() && !self.sessions_root.exists()) || self.project_root.is_some() {
            return None;
        }

        let entries = self.session_files();
        Some(
            entries
                .into_iter()
                .map(|path| {
                    let summary = self.scan_summary(&path);
                    SessionKey {
                        key: self.key(&path),
                        sort_key: modified_nanos(&path) as i128,
                        session_id: summary.session_id,
                        parent_session_id: summary
                            .agent
                            .and_then(|metadata| metadata.parent_session_id),
                    }
                })
                .collect(),
        )
    }

    fn session_list_item(
        &self,
        session_key: &str,
        alias_map: &HashMap<String, String>,
        cache: Option<&SessionSummaryCache<'_>>,
    ) -> Option<SessionListItem> {
        let path = &self.resolve(session_key).ok()?;
        if !packed::sample(path) && !path.exists() {
            return None;
        }
        let item = self.session_item(path, alias_map, cache);
        if self.project_root.is_some() && !self.includes_project_cwd(&item.cwd) {
            return None;
        }
        Some(item)
    }

    fn get_session_detail(
        &self,
        session_key: &str,
        alias_map: &HashMap<String, String>,
    ) -> Result<SessionDetail, String> {
        self.read_selection(session_key, alias_map, &|| false)
    }

    fn read_selection(
        &self,
        session_key: &str,
        alias_map: &HashMap<String, String>,
        cancelled: &dyn Fn() -> bool,
    ) -> Result<SessionDetail, String> {
        let path = &self.resolve(session_key)?;
        let alias = alias_map.get(session_key).cloned().unwrap_or_default();
        if is_packed(path) {
            return packed::detail(path, session_key, alias, cancelled);
        }
        let lines = self.read_jsonl(path);
        let mut detail = parser::detail(&lines, session_key, fallback_id(path), alias);
        // A later compaction may replay replacement history instead of this
        // message. Expose only the boundary, never copy the summary to the UI.
        if let Some(boundary) = lines.iter().rposition(|row| row["type"] == "compacted") {
            for block in &mut detail.blocks {
                if block.source_meta["lineIndex"].as_u64().is_some_and(|i| i < boundary as u64) {
                    block.source_meta["beforeCompaction"] = Value::Bool(true);
                }
            }
        }
        if !self.writable(path) {
            for block in &mut detail.blocks {
                block.editable = false;
                if self.lab.is_none() {
                    block.edit_target.clear();
                }
            }
        }
        if !cfg!(feature = "personal") && self.lab.is_none() && !self.is_archived(path) {
            detail.commands = build_commands("codex", &detail.session_id);
        }
        Ok(detail)
    }

    fn update_message(&self, edit_target: &str, new_content: &str) -> Result<String, String> {
        self.update_message_checked(edit_target, new_content, None)
    }

    fn update_message_checked(
        &self,
        edit_target: &str,
        new_content: &str,
        expected: Option<&str>,
    ) -> Result<String, String> {
        let parts: Vec<&str> = edit_target.split("::").collect();
        if parts.len() != 2 && parts.len() != 4 {
            return Err(format!("Invalid edit target: {edit_target}"));
        }

        let path = &self.resolve(parts[0])?;
        if !self.writable(path) {
            return Err("Read-only session source".into());
        }
        let line_index: usize = parts[1]
            .parse()
            .map_err(|error| format!("Invalid line index: {error}"))?;
        // Block line indices count the rows `read_jsonl` yields, which skips
        // blank and unparsable lines.
        let mut editor = JsonlEditor::open(path)?;
        let parsed_lines = editor.parsed_line_indices().to_vec();
        let Some(&raw_index) = parsed_lines.get(line_index) else {
            return Err("Line index out of range".to_string());
        };
        let direct_event = parts.len() == 2;
        let content_index: usize = if direct_event {
            0
        } else {
            parts[2]
                .parse()
                .map_err(|error| format!("Invalid content index: {error}"))?
        };
        let field_name = if direct_event { "" } else { parts[3] };

        let (old_content, role, ordinal) = editor.edit_line(raw_index, |row| {
            let ordinal = row.get("ordinal").and_then(Value::as_i64);
            let Some(payload) = row.get_mut("payload") else {
                return Err("Missing payload".to_string());
            };

            if direct_event {
                let role = match payload.get("type").and_then(Value::as_str) {
                    Some("user_message") => "user",
                    Some("agent_message") => "assistant",
                    _ => return Err("Invalid Codex event target".into()),
                };
                let old = payload.get("message").and_then(Value::as_str)
                    .ok_or("Missing Codex message text")?.to_owned();
                payload["message"] = Value::String(new_content.to_string());
                return Ok((old, role.to_owned(), ordinal));
            }

            if payload.get("type").and_then(Value::as_str) != Some("message") {
                return Err("Edit target does not point to a Codex message".to_string());
            }
            let role = codex_message_role(payload).ok_or("Invalid Codex role")?.to_owned();
            let part = codex_message_text_parts(payload).into_iter()
                .find(|part| part.content_index == content_index && part.field_name == field_name)
                .ok_or("Invalid Codex text target")?;
            let old_content = part.text;
            if field_name == "content" {
                payload["content"] = Value::String(new_content.to_owned());
            } else {
                payload["content"][content_index]["text"] = Value::String(new_content.to_owned());
            }
            Ok((old_content, role, ordinal))
        })?;

        if expected.is_some_and(|value| value != old_content) {
            return Err(crate::session_service::STALE_MESSAGE_ERROR.into());
        }

        let mirrors = sync_mirrored_messages(
            &mut editor,
            &parsed_lines,
            line_index,
            &role,
            &old_content,
            new_content,
        )?;

        let ordinals: Vec<_> = ordinal.into_iter()
            .chain(mirrors.iter().filter_map(|(_, value)| *value))
            .collect();
        let first_user = role == "user" && !parsed_lines[..line_index].iter().any(|&index| {
            if mirrors.iter().any(|(raw, _)| *raw == index) { return false; }
            let Some(line) = editor.line(index) else { return false };
            if !line.contains("user") { return false; }
            let Ok(row) = serde_json::from_str::<Value>(line) else { return false };
            let payload = &row["payload"];
            match payload["type"].as_str() {
                Some("message") if codex_message_role(payload) == Some("user") =>
                    codex_message_text_parts(payload).iter().any(|part|
                        should_include_response_message("user", &part.text)),
                Some("user_message") => payload["message"].as_str()
                    .is_some_and(|text| should_include_response_message("user", text)),
                _ => false,
            }
        });
        let thread_id = parsed_lines
            .first()
            .and_then(|first| editor.line(*first))
            .and_then(|line| serde_json::from_str::<Value>(line).ok())
            .and_then(|meta| {
                meta.pointer("/payload/id")
                    .and_then(Value::as_str)
                    .map(ToString::to_string)
            });
        let changes = editor.changes();
        let history_edit = thread_id.as_deref().map(|thread_id| CodexHistoryEdit {
            thread_id,
            ordinals: &ordinals,
            first_user,
            role: &role,
            old_content: &old_content,
            new_content,
            changes: &changes,
        });

        if let Some(lab) = self.lab.as_ref().filter(|lab| lab.mock_info.is_some()) {
            let root = lab.home.parent().ok_or("Missing mock source directory")?;
            crate::lab::check_profile(root)?;
            editor.commit_with_root(Some(&root.join("session-backups")))?;
            return Ok(old_content);
        }

        #[cfg(feature = "personal")]
        if !self.can_edit() { return Err("LOCAL_ACCESS_DENIED".into()); }
        match (self.sessions_root.parent(), history_edit) {
            (Some(codex_home), Some(history_edit)) => {
                commit_with_codex_history(codex_home, &history_edit, || editor.commit())?;
            }
            _ => editor.commit()?,
        }

        Ok(old_content)
    }

    fn matches_query(&self, session_key: &str, query: &str) -> bool {
        !self.content_search(session_key, query).is_empty()
    }

    fn warm_content_index(
        &self,
        session_key: &str,
        index: Option<&SessionContentIndex<'_>>,
    ) -> bool {
        let Some(index) = index else {
            return false;
        };
        let Ok(path) = self.resolve(session_key) else {
            return false;
        };
        if is_packed(&path) { return false; }
        let path = path.as_path();
        let Some(fingerprint) = SessionSummaryCache::fingerprint(path) else {
            return false;
        };
        if index.is_current("codex", session_key, &fingerprint) {
            return true;
        }
        let entries = self.searchable_content_entries(session_key);
        index
            .replace("codex", session_key, &fingerprint, &entries)
            .is_ok()
    }

    fn has_current_content_index(
        &self,
        session_key: &str,
        index: Option<&SessionContentIndex<'_>>,
    ) -> bool {
        let Ok(path) = self.resolve(session_key) else {
            return false;
        };
        if is_packed(&path) { return false; }
        let (Some(index), Some(fingerprint)) = (
            index,
            SessionSummaryCache::fingerprint(&path),
        ) else {
            return false;
        };
        index.is_current("codex", session_key, &fingerprint)
    }

    fn content_search(&self, session_key: &str, query: &str) -> Vec<ContentMatch> {
        let needle = query.trim().to_lowercase();
        if needle.is_empty() {
            return vec![];
        }

        let Ok(path) = self.resolve(session_key) else { return vec![]; };
        if is_packed(&path) { return packed::search(&path, &needle); }
        content_entries_to_matches(self.searchable_content_entries(session_key), &needle)
    }

    fn content_search_with_index(
        &self,
        session_key: &str,
        query: &str,
        index: Option<&SessionContentIndex<'_>>,
    ) -> Vec<ContentMatch> {
        let needle = query.trim().to_lowercase();
        if needle.is_empty() {
            return vec![];
        }

        let Some(index) = index else {
            return self.content_search(session_key, &needle);
        };
        let Ok(path) = self.resolve(session_key) else { return vec![] };
        if is_packed(&path) { return packed::search(&path, &needle); }
        let path = path.as_path();
        let Some(fingerprint) = SessionSummaryCache::fingerprint(path) else {
            return self.content_search(session_key, &needle);
        };

        if let Some(entries) = index.get_matches("codex", session_key, &fingerprint, &needle) {
            return content_entries_to_matches(entries, &needle);
        }

        let entries = self.searchable_content_entries(session_key);
        let matches = content_entries_to_matches(entries.clone(), &needle);
        let _ = index.replace("codex", session_key, &fingerprint, &entries);
        matches
    }
}

/// How far from an edited message its mirrored copies are looked for.
const CODEX_MIRROR_WINDOW: usize = 3;

/// Codex writes the same message more than once: the model-facing
/// `response_item` plus an event the UI replays (`user_message` /
/// `agent_message` in older rollouts, `item_completed` in newer ones). Keep
/// those copies in step with the edit.
fn sync_mirrored_messages(
    editor: &mut JsonlEditor,
    parsed_lines: &[usize],
    changed_line_index: usize,
    role: &str,
    old_content: &str,
    new_content: &str,
) -> Result<Vec<(usize, Option<i64>)>, String> {
    // A nearby response with identical text may be another turn. Only pair a
    // response with its event(s), never two independent responses or events.
    let mut mirrors = Vec::new();
    let mut matched = std::collections::HashSet::new();
    let target = editor.line(parsed_lines[changed_line_index]).ok_or("Missing target")?;
    let target: Value = serde_json::from_str(target).map_err(|err| err.to_string())?;
    let primary = target["payload"]["type"] == "message";
    let turn = target.pointer("/payload/turn_id").and_then(Value::as_str);
    let forward = changed_line_index + 1..parsed_lines.len();
    let backward = (0..changed_line_index).rev();
    for indices in [forward.take(CODEX_MIRROR_WINDOW).collect::<Vec<_>>(),
                    backward.take(CODEX_MIRROR_WINDOW).collect()] {
        for index in indices {
            let raw = parsed_lines[index];
            let earlier_response = primary && index < changed_line_index && index > 0 &&
                editor.line(parsed_lines[index - 1])
                    .and_then(|line| serde_json::from_str::<Value>(line).ok())
                    .is_some_and(|row| {
                        let payload = &row["payload"];
                        payload["type"] == "message" && codex_message_role(payload) == Some(role)
                            && codex_message_text_parts(payload).iter().any(|part| part.text == old_content)
                    });
            let stop = editor.edit_line(raw, |row| {
                let payload = &row["payload"];
                let kind = payload["type"].as_str().unwrap_or("").to_owned();
                if matches!(kind.as_str(), "task_started" | "task_complete" | "turn_context" | "turn_aborted")
                    || turn.zip(payload["turn_id"].as_str()).is_some_and(|(a,b)| a != b)
                {
                    return Ok(true);
                }
                let response = kind == "message";
                let event = matches!(kind.as_str(), "user_message" | "agent_message");
                if !response && !event && kind != "item_completed" {
                    return Ok(false);
                }
                if (response || event) && primary == response {
                    return Ok(true);
                }
                // In a response/event/response sequence the middle event already
                // belongs to the earlier response. Never steal its only mirror.
                if earlier_response {
                    return Ok(true);
                }
                if matched.contains(&kind) {
                    return Ok(true);
                }
                let before = row.clone();
                sync_mirrored_row(row, role, old_content, new_content);
                if *row != before {
                    matched.insert(kind);
                    mirrors.push((raw, row["ordinal"].as_i64()));
                    Ok(false)
                } else {
                    Ok(response || event)
                }
            })?;
            if stop { break; }
        }
    }

    if role != "assistant" {
        return Ok(mirrors);
    }
    // The turn summary repeats the final answer.
    for &raw_index in parsed_lines.iter().skip(changed_line_index + 1) {
        let is_summary = editor
            .line(raw_index)
            .is_some_and(|line| ["task_complete", "task_started", "turn_context", "turn_aborted", "message"]
                .iter().any(|kind| line.contains(kind)));
        if !is_summary {
            continue;
        }
        let reached_summary = editor.try_edit_line(raw_index, |row| {
            let Some(payload) = row.get_mut("payload") else {
                return Ok(None);
            };
            if matches!(payload["type"].as_str(), Some("task_started" | "turn_context" | "turn_aborted" | "message"))
                || turn.zip(payload["turn_id"].as_str()).is_some_and(|(a,b)| a != b)
            {
                return Ok(Some(()));
            }
            if payload.get("type").and_then(Value::as_str) != Some("task_complete") {
                return Ok(None);
            }
            if payload.get("last_agent_message").and_then(Value::as_str) == Some(old_content) {
                payload["last_agent_message"] = Value::String(new_content.to_string());
            }
            Ok(Some(()))
        })?;
        if reached_summary.is_some() {
            break;
        }
    }
    Ok(mirrors)
}

fn sync_mirrored_row(row: &mut Value, role: &str, old_content: &str, new_content: &str) {
    let Some(payload) = row.get_mut("payload") else {
        return;
    };
    match payload.get("type").and_then(Value::as_str) {
        Some("user_message") if role == "user" => {
            if payload.get("message").and_then(Value::as_str) == Some(old_content) {
                payload["message"] = Value::String(new_content.to_string());
            }
        }
        Some("agent_message") if role == "assistant" => {
            if payload.get("message").and_then(Value::as_str) == Some(old_content) {
                payload["message"] = Value::String(new_content.to_string());
            }
        }
        Some("message") => {
            if payload.get("role").and_then(Value::as_str) != Some(role) {
                return;
            }
            if let Some(content) = payload.get_mut("content") {
                update_mirrored_response_content(content, old_content, new_content);
            }
        }
        Some("item_completed") => {
            let Some(item) = payload.get_mut("item") else {
                return;
            };
            let item_role = match item.get("type").and_then(Value::as_str) {
                Some("UserMessage") => "user",
                Some("AgentMessage") => "assistant",
                _ => return,
            };
            if item_role != role {
                return;
            }
            if let Some(content) = item.get_mut("content") {
                update_mirrored_response_content(content, old_content, new_content);
            }
        }
        _ => {}
    }
}

// ─── Codex history index ───

/// What changed in a rollout, for the stores Codex derives from it.
struct CodexHistoryEdit<'a> {
    thread_id: &'a str,
    ordinals: &'a [i64],
    first_user: bool,
    role: &'a str,
    old_content: &'a str,
    new_content: &'a str,
    changes: &'a [LineChange],
}

/// Newest `<prefix>_<n>.sqlite` in the Codex home, e.g. `state_5.sqlite`.
fn newest_codex_database(codex_home: &Path, prefix: &str) -> Option<PathBuf> {
    fs::read_dir(codex_home)
        .ok()?
        .flatten()
        .filter_map(|entry| {
            let name = entry.file_name().to_string_lossy().into_owned();
            let version: u32 = name
                .strip_prefix(prefix)?
                .strip_prefix('_')?
                .strip_suffix(".sqlite")?
                .parse()
                .ok()?;
            #[cfg(feature = "personal")]
            if !crate::personal::regular(&entry.path()) { return None; }
            Some((version, entry.path()))
        })
        .max_by_key(|(version, _)| *version)
        .map(|(_, path)| path)
}

fn open_codex_database(path: &Path) -> Option<Connection> {
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .ok()?;
    conn.busy_timeout(Duration::from_secs(2)).ok()?;
    Some(conn)
}

/// Write the rollout through `commit`, keeping Codex's derived stores in step.
///
/// The Codex app does not render a thread from the rollout file. It reads a
/// projection (`thread_history_*.sqlite`) that stores a copy of each message
/// and byte offsets into the rollout, so an edit that only touches the
/// rollout reaches the model but never the app. The projection belongs to
/// Codex and its schema moves between versions, so syncing it is best
/// effort: a projection that cannot be updated never blocks the edit.
fn commit_with_codex_history(
    codex_home: &Path,
    edit: &CodexHistoryEdit<'_>,
    commit: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let mut history = newest_codex_database(codex_home, "thread_history")
        .and_then(|path| open_codex_database(&path));
    let staged = history.as_mut().and_then(|conn| {
        let tx = conn.transaction().ok()?;
        stage_codex_history(&tx, edit).ok()?;
        Some(tx)
    });

    // An uncommitted transaction rolls back when dropped, so a failed rollout
    // write leaves the projection untouched.
    commit()?;

    if let Some(tx) = staged {
        if let Err(error) = tx.commit() {
            eprintln!("codex history index not updated: {error}");
        }
    }
    sync_codex_thread_summary(codex_home, edit);
    Ok(())
}

fn stage_codex_history(
    tx: &rusqlite::Transaction<'_>,
    edit: &CodexHistoryEdit<'_>,
) -> rusqlite::Result<()> {
    let item_type = match edit.role {
        "user" => Some("userMessage"),
        "assistant" => Some("agentMessage"),
        _ => None,
    };
    if let Some(item_type) = item_type {
        for ordinal in edit.ordinals {
            let rows: Vec<(String, String, String)> = tx
                .prepare(
                    "SELECT turn_id, item_id, item_json FROM thread_items
                     WHERE thread_id = ?1 AND item_type = ?2 AND rollout_ordinal = ?3",
                )?
                .query_map(
                    params![edit.thread_id, item_type, ordinal],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )?
                .collect::<rusqlite::Result<_>>()?;

            for (turn_id, item_id, item_json) in rows {
                let Ok(old_item) = serde_json::from_str::<Value>(&item_json) else {
                    continue;
                };
                let mut new_item = old_item.clone();
                if new_item.get("text").and_then(Value::as_str) == Some(edit.old_content) {
                    new_item["text"] = Value::String(edit.new_content.to_string());
                }
                if let Some(content) = new_item.get_mut("content") {
                    update_mirrored_response_content(content, edit.old_content, edit.new_content);
                }
                if new_item == old_item {
                    continue;
                }
                let updated = splice_changed_strings(&item_json, &old_item, &new_item)
                    .unwrap_or_else(|| new_item.to_string());
                tx.execute(
                    "UPDATE thread_items SET item_json = ?1
                     WHERE thread_id = ?2 AND turn_id = ?3 AND item_id = ?4",
                    params![updated, edit.thread_id, turn_id, item_id],
                )?;
            }
        }
    }

    // Offsets are in pre-edit coordinates; shifting from the end of the file
    // backwards keeps every comparison valid.
    let mut changes = edit.changes.to_vec();
    changes.sort_by(|left, right| right.old_end.cmp(&left.old_end));
    for change in changes {
        let old_end = change.old_end as i64;
        for (table, column) in [
            ("thread_turns", "rollout_byte_offset"),
            ("thread_turns", "rollout_end_byte_offset"),
            ("thread_history_projection_state", "next_rollout_byte_offset"),
        ] {
            tx.execute(
                &format!(
                    "UPDATE {table} SET {column} = {column} + ?1
                     WHERE thread_id = ?2 AND {column} >= ?3"
                ),
                params![change.delta, edit.thread_id, old_end],
            )?;
        }
    }
    Ok(())
}

/// The thread list shows text copied from the first user message.
fn sync_codex_thread_summary(codex_home: &Path, edit: &CodexHistoryEdit<'_>) {
    if !edit.first_user || edit.old_content.is_empty() || edit.new_content.is_empty() {
        return;
    }
    let Some(conn) =
        newest_codex_database(codex_home, "state").and_then(|path| open_codex_database(&path))
    else {
        return;
    };
    for column in ["title", "first_user_message", "preview"] {
        let _ = conn.execute(
            &format!("UPDATE threads SET {column} = ?1 WHERE id = ?2 AND {column} = ?3"),
            params![edit.new_content, edit.thread_id, edit.old_content],
        );
    }
}

fn update_mirrored_response_content(content: &mut Value, old_content: &str, new_content: &str) {
    if content.as_str() == Some(old_content) {
        *content = Value::String(new_content.to_string());
        return;
    }

    let Some(items) = content.as_array_mut() else {
        return;
    };

    for item in items {
        if item.get("text").and_then(Value::as_str) == Some(old_content) {
            item["text"] = Value::String(new_content.to_string());
            return;
        }
    }
}

pub(crate) fn encode_path_key(path: &Path) -> String {
    path.canonicalize()
        .unwrap_or_else(|_| path.to_path_buf())
        .to_string_lossy()
        .replace('\\', "/")
}

fn modified_nanos(path: &Path) -> u128 {
    if packed::sample(path) { return 1_767_268_800_000_000_000; }
    fs::metadata(path)
        .and_then(|metadata| metadata.modified())
        .and_then(|time| {
            time.duration_since(SystemTime::UNIX_EPOCH)
                .map_err(std::io::Error::other)
        })
        .map(|duration| duration.as_nanos())
        .unwrap_or(0)
}

fn collect_jsonl_recursive(dir: &Path, out: &mut Vec<PathBuf>) {
    #[cfg(feature = "personal")]
    if !crate::lab::plain_metadata(dir).is_ok_and(|meta| meta.is_dir()) { return; }
    if !dir.symlink_metadata().is_ok_and(|m| m.is_dir()) { return; }
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };

    for entry in entries.flatten() {
        let path = entry.path();
        let Ok(kind) = entry.file_type() else { continue; };
        if kind.is_dir() {
            collect_jsonl_recursive(&path, out);
        } else if kind.is_file() && (path.extension().is_some_and(|ext| ext == "jsonl")
            || (is_packed(&path) && !path.with_extension("").exists())) {
            #[cfg(feature = "personal")]
            if !crate::personal::regular(&path) { continue; }
            out.push(path);
        }
    }
}

impl CodexPlatform {
    fn session_item(
        &self,
        path: &Path,
        alias_map: &HashMap<String, String>,
        cache: Option<&SessionSummaryCache<'_>>,
    ) -> SessionListItem {
        let session_key = self.key(path);
        let summary = self.cached_scan_summary(path, &session_key, cache);
        let alias = alias_map.get(&session_key).cloned().unwrap_or_default();

        let mut item = parser::list_item(summary, session_key, alias, modified_nanos(path).to_string(), self.writable(path));
        if is_packed(path) {
            item.source_label = "Zstd".into();
        } else if self.is_archived(path) {
            item.source_label = "Codex archive".into();
        }
        item
    }
}

fn path_is_within_root(path: &str, root: &Path) -> bool {
    let path = normalize_path_for_prefix(path);
    let root = normalize_path_for_prefix(&root.to_string_lossy());

    if path.is_empty() || root.is_empty() {
        return false;
    }

    path == root || path.starts_with(&format!("{root}/"))
}

fn normalize_path_for_prefix(path: &str) -> String {
    let mut value = path.trim().replace('\\', "/");
    while value.ends_with('/') {
        value.pop();
    }
    #[cfg(windows)]
    {
        value = value.to_lowercase();
    }
    value
}

#[cfg(test)]
#[path = "../../crates/session-core/fixtures/contract.rs"]
mod contract;

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn injected_agents_instructions_do_not_consume_a_message_or_shift_edit_targets() {
        for heading in ["# AGENTS.md instructions", "# AGENTS.md instructions for /lab"] {
            let text = format!("{heading}\r\n\r\n<INSTRUCTIONS>\r\nprivate settings\r\n</INSTRUCTIONS>");
            let rows = [
                json!({"payload":{"type":"message","role":"user","content":[{"text":text}]}}),
                json!({"payload":{"type":"user_message","message":text}}),
                json!({"payload":{"type":"user_message","message":"real question"}}),
            ];
            let raw = rows.iter().map(Value::to_string).collect::<Vec<_>>().join("\n");
            assert_eq!(parser::scan_summary(raw.as_bytes(), "test").preview, "real question");
            let blocks = parser::blocks(&rows, "key");
            assert_eq!(blocks.len(), 1);
            assert_eq!(blocks[0].edit_target, "key::2");
            assert!(search_entry(&rows[0], 0).is_none());
            assert!(search_entry(&rows[1], 1).is_none());
            assert!(should_include_response_message("assistant", &text));
            assert!(should_include_response_message("user", &format!("{text}\nExplain this.")));
            assert!(should_include_response_message("user", "# AGENTS.md instructions\nHow?"));
        }
    }

    #[test]
    fn local_codex_matches_shared_projection_and_preserves_edit_targets() {
        let home = std::env::temp_dir().join(format!("mf-local-{}", uuid::Uuid::new_v4()));
        let dir = home.join("sessions");
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("rollout-synthetic.jsonl"), contract::RECORD).unwrap();
        let platform = CodexPlatform::new(home.clone(), None);
        let item = platform.list_sessions(&HashMap::new(), None, 0).items.remove(0);
        let detail = platform.get_session_detail(&item.session_key, &HashMap::new()).unwrap();
        fs::remove_dir_all(home).unwrap();
        contract::assert_projection(&item, &detail);
        assert!(item.editable && detail.blocks[0].editable);
        assert_eq!(detail.blocks[0].edit_target, format!("{}::1::0::text", item.session_key));
        assert!(!detail.commands.is_empty());
    }

    #[test]
    fn parses_top_level_subagent_metadata_and_legacy_role_alias() {
        let metadata = codex_agent_metadata(&json!({
            "parent_thread_id": "parent",
            "agent_nickname": "Scout",
            "agent_type": "explorer",
            "agent_path": "root/scout",
            "thread_source": "subagent"
        }))
        .unwrap();

        assert_eq!(metadata.parent_session_id.as_deref(), Some("parent"));
        assert_eq!(metadata.nickname.as_deref(), Some("Scout"));
        assert_eq!(metadata.role.as_deref(), Some("explorer"));
        assert_eq!(metadata.path.as_deref(), Some("root/scout"));
    }

    #[test]
    fn parses_nested_thread_spawn_metadata() {
        let metadata = codex_agent_metadata(&json!({
            "source": { "subagent": { "thread_spawn": {
                "parent_thread_id": "parent",
                "depth": 2,
                "agent_nickname": "Builder",
                "agent_role": "worker",
                "agent_path": "root/builder"
            } } }
        }))
        .unwrap();

        assert_eq!(metadata.parent_session_id.as_deref(), Some("parent"));
        assert_eq!(metadata.depth, Some(2));
        assert_eq!(metadata.nickname.as_deref(), Some("Builder"));
        assert_eq!(metadata.role.as_deref(), Some("worker"));
    }

    #[test]
    fn agent_metadata_scan_skips_malformed_jsonl_rows() {
        let root = std::env::var("MEMORY_FORGE_TEST_TMP")
            .map(PathBuf::from)
            .unwrap_or_else(|_| std::env::temp_dir())
            .join(format!("codex-agent-scan-{}", std::process::id()));
        fs::create_dir_all(&root).expect("create test dir");
        let path = root.join("session.jsonl");
        fs::write(
            &path,
            "not json\n{\"payload\":{\"parent_thread_id\":\"parent\",\"thread_source\":\"subagent\"}}\n",
        )
        .expect("write session");

        let platform = CodexPlatform::new(root.clone(), None);
        let metadata = platform.scan_agent_metadata(&path).unwrap();
        fs::remove_dir_all(root).ok();

        assert_eq!(metadata.parent_session_id.as_deref(), Some("parent"));
    }

    #[test]
    fn blocks_merge_function_call_and_output_on_following_agent_message() {
        let lines = vec![
            json!({ "payload": { "type": "user_message", "message": "run tests" } }),
            json!({ "payload": { "type": "function_call", "call_id": "call_1", "name": "shell", "arguments": { "command": "cargo test" } } }),
            json!({ "payload": { "type": "function_call_output", "call_id": "call_1", "output": "ok" } }),
            json!({ "payload": { "type": "agent_message", "message": "Tests passed." } }),
        ];

        let blocks = parser::blocks(&lines, "session.jsonl");

        assert_eq!(blocks.len(), 2);
        assert!(blocks[0].tool_calls.is_empty());
        assert_eq!(blocks[1].role, "assistant");
        assert_eq!(blocks[1].tool_calls.len(), 1);
        assert_eq!(blocks[1].tool_calls[0].name, "shell");
        assert_eq!(blocks[1].tool_calls[0].kind, "function_call");
        assert_eq!(blocks[1].tool_calls[0].status, "completed");
        assert_eq!(
            blocks[1].tool_calls[0].input.as_deref(),
            Some("{\n  \"command\": \"cargo test\"\n}")
        );
        assert_eq!(blocks[1].tool_calls[0].output.as_deref(), Some("ok"));
    }

    #[test]
    fn blocks_attach_pending_function_calls_to_previous_agent_before_user_message() {
        let lines = vec![
            json!({ "payload": { "type": "agent_message", "message": "I will inspect it." } }),
            json!({ "payload": { "type": "function_call", "call_id": "call_1", "name": "shell", "arguments": { "command": "rg TODO" } } }),
            json!({ "payload": { "type": "function_call_output", "call_id": "call_1", "output": "todo found" } }),
            json!({ "payload": { "type": "user_message", "message": "continue" } }),
        ];

        let blocks = parser::blocks(&lines, "session.jsonl");

        assert_eq!(blocks.len(), 2);
        assert_eq!(blocks[0].role, "assistant");
        assert_eq!(blocks[0].tool_calls.len(), 1);
        assert_eq!(blocks[0].tool_calls[0].name, "shell");
        assert_eq!(blocks[0].tool_calls[0].status, "completed");
        assert_eq!(
            blocks[0].tool_calls[0].input.as_deref(),
            Some("{\n  \"command\": \"rg TODO\"\n}")
        );
        assert_eq!(
            blocks[0].tool_calls[0].output.as_deref(),
            Some("todo found")
        );
        assert_eq!(blocks[1].role, "user");
        assert!(blocks[1].tool_calls.is_empty());
    }

    #[test]
    fn blocks_parse_response_messages_reasoning_and_skip_mirrored_events() {
        let lines = vec![
            json!({ "payload": { "type": "message", "role": "developer", "content": [{ "type": "input_text", "text": "developer" }] } }),
            json!({ "payload": { "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "<environment_context>\nignored" }] } }),
            json!({ "payload": { "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "fix it" }] } }),
            json!({ "payload": { "type": "user_message", "message": "fix it" } }),
            json!({ "payload": { "type": "reasoning", "content": null, "summary": [{ "text": "checking the shape" }], "encrypted_content": "secret" } }),
            json!({ "payload": { "type": "agent_message", "message": "done" } }),
            json!({ "payload": { "type": "message", "role": "assistant", "content": [{ "type": "output_text", "text": "done" }] } }),
        ];

        let blocks = parser::blocks(&lines, "session.jsonl");

        assert_eq!(blocks.len(), 3);
        assert_eq!(blocks[0].role, "user");
        assert_eq!(blocks[0].content, "fix it");
        assert_eq!(blocks[0].edit_target, "session.jsonl::2::0::text");
        assert_eq!(blocks[1].role, "thinking");
        assert_eq!(blocks[1].content, "checking the shape");
        assert!(!blocks[1].editable);
        assert_eq!(blocks[2].role, "assistant");
        assert_eq!(blocks[2].content, "done");
    }

    #[test]
    fn update_message_syncs_response_item_with_mirrored_event_message() {
        let root = std::env::temp_dir().join(format!(
            "memory-forge-codex-update-test-{}",
            std::process::id()
        ));
        let sessions = root.join("sessions");
        fs::create_dir_all(&sessions).expect("create temp dir");
        let path = sessions.join("session.jsonl");
        let rows = vec![
            json!({ "payload": { "type": "message", "role": "user", "content": [{ "type": "input_text", "text": "old request" }] } }),
            json!({ "payload": { "type": "user_message", "message": "old request" } }),
        ];
        fs::write(
            &path,
            format!(
                "{}\n",
                rows.iter()
                    .map(serde_json::to_string)
                    .collect::<Result<Vec<_>, _>>()
                    .expect("serialize rows")
                    .join("\n")
            ),
        )
        .expect("write session");

        let platform = CodexPlatform::new(root.clone(), None);
        let edit_target = format!("{}::0::0::text", path.to_string_lossy());
        let old = platform
            .update_message(&edit_target, "new request")
            .expect("update response item");
        let updated = platform.read_jsonl(&path);

        fs::remove_dir_all(root).ok();

        assert_eq!(old, "old request");
        assert_eq!(
            updated[0]["payload"]["content"][0]["text"].as_str(),
            Some("new request")
        );
        assert_eq!(
            updated[1]["payload"]["message"].as_str(),
            Some("new request")
        );
    }

    #[test]
    fn path_filter_matches_project_root_boundaries() {
        assert!(path_is_within_root(
            r"F:\workspacevk\project-a",
            Path::new(r"F:\workspacevk")
        ));
        assert!(path_is_within_root(
            r"F:\workspacevk",
            Path::new(r"F:\workspacevk")
        ));
        assert!(!path_is_within_root(
            r"F:\workspacevk-other\project-a",
            Path::new(r"F:\workspacevk")
        ));
    }

    #[test]
    fn list_sessions_filters_by_configured_project_root() {
        let root = std::env::temp_dir().join(format!(
            "memory-forge-codex-root-test-{}",
            std::process::id()
        ));
        let codex_home = root.join("codex-home");
        let sessions_dir = codex_home.join("sessions").join("2026");
        let project_root = root.join("workspace");
        let project_a = project_root.join("project-a");
        let other_project = root.join("other").join("project-b");
        fs::create_dir_all(&sessions_dir).expect("create sessions dir");

        fs::write(
            sessions_dir.join("inside.jsonl"),
            serde_json::to_string(&json!({
                "payload": {
                    "type": "user_message",
                    "id": "inside",
                    "cwd": project_a.display().to_string(),
                    "message": "inside"
                }
            }))
            .expect("serialize inside session"),
        )
        .expect("write inside session");
        fs::write(
            sessions_dir.join("outside.jsonl"),
            serde_json::to_string(&json!({
                "payload": {
                    "type": "user_message",
                    "id": "outside",
                    "cwd": other_project.display().to_string(),
                    "message": "outside"
                }
            }))
            .expect("serialize outside session"),
        )
        .expect("write outside session");

        let platform = CodexPlatform::new(codex_home, Some(project_root));
        let result = platform.list_sessions(&HashMap::new(), None, 0);

        fs::remove_dir_all(root).ok();

        assert_eq!(result.total, 1);
        assert_eq!(result.items[0].session_id, "inside");
        assert_eq!(result.items[0].preview, "inside");
    }

    #[test]
    fn update_message_keeps_other_lines_and_syncs_codex_history_index() {
        let home = std::env::temp_dir().join(format!(
            "memory-forge-codex-history-test-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&home);
        let sessions = home.join("sessions");
        fs::create_dir_all(&sessions).expect("create temp dir");
        let path = sessions.join("rollout-test.jsonl");

        // Raw text on purpose: key order, number formatting and the line
        // that is not JSON must all survive the edit.
        let lines = [
            r#"{"timestamp":"t0","ordinal":0,"type":"session_meta","payload":{"id":"thread-1","create_time":1795068955.5778801}}"#,
            r#"{"timestamp":"t1","ordinal":1,"type":"response_item","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"old request"}]}}"#,
            r#"{"timestamp":"t2","ordinal":2,"type":"event_msg","payload":{"type":"item_completed","thread_id":"thread-1","item":{"type":"UserMessage","id":"item-user","content":[{"type":"text","text":"old request","text_elements":[]}]}}}"#,
            "this line is not json",
            r#"{"timestamp":"t3","ordinal":3,"type":"event_msg","payload":{"type":"task_started","started_at":1795068953}}"#,
        ];
        let original = format!("{}\n", lines.join("\n"));
        fs::write(&path, &original).expect("write rollout");
        let offset_of =
            |index: usize| lines[..index].iter().map(|line| line.len() + 1).sum::<usize>() as i64;
        let file_len = original.len() as i64;

        let item_json = r#"{"type":"userMessage","id":"item-user","clientId":null,"content":[{"type":"text","text":"old request","text_elements":[]}]}"#;
        let history = Connection::open(home.join("thread_history_1.sqlite")).expect("history db");
        history
            .execute_batch(
                "CREATE TABLE thread_items (thread_id TEXT NOT NULL, turn_id TEXT NOT NULL, item_id TEXT NOT NULL, rollout_ordinal INTEGER NOT NULL, item_json TEXT NOT NULL, item_type TEXT NOT NULL DEFAULT '', PRIMARY KEY (thread_id, turn_id, item_id));
                 CREATE TABLE thread_turns (thread_id TEXT NOT NULL, turn_id TEXT NOT NULL, rollout_byte_offset INTEGER, rollout_end_byte_offset INTEGER, PRIMARY KEY (thread_id, turn_id));
                 CREATE TABLE thread_history_projection_state (thread_id TEXT PRIMARY KEY, next_rollout_byte_offset INTEGER NOT NULL, next_rollout_ordinal INTEGER NOT NULL);",
            )
            .expect("history schema");
        history
            .execute(
                "INSERT INTO thread_items VALUES ('thread-1', 'turn-1', 'item-user', 2, ?1, 'userMessage')",
                params![item_json],
            )
            .expect("insert item");
        history.execute(
            "INSERT INTO thread_items VALUES ('thread-1', 'turn-2', 'repeat', 4, ?1, 'userMessage')",
            params![item_json],
        ).unwrap();
        history
            .execute(
                "INSERT INTO thread_turns VALUES ('thread-1', 'turn-1', ?1, ?2), ('thread-1', 'turn-2', ?3, ?4)",
                params![offset_of(1), offset_of(3), offset_of(4), file_len],
            )
            .expect("insert turns");
        history
            .execute(
                "INSERT INTO thread_history_projection_state VALUES ('thread-1', ?1, 4)",
                params![file_len],
            )
            .expect("insert projection state");
        drop(history);

        let state = Connection::open(home.join("state_5.sqlite")).expect("state db");
        state
            .execute_batch(
                "CREATE TABLE threads (id TEXT PRIMARY KEY, title TEXT NOT NULL, first_user_message TEXT NOT NULL, preview TEXT NOT NULL);
                 INSERT INTO threads VALUES ('thread-1', 'old request', 'old request', 'old request');",
            )
            .expect("state schema");
        drop(state);

        let platform = CodexPlatform::new(home.clone(), None);
        let edit_target = format!("{}::1::0::text", path.to_string_lossy());
        let old = platform
            .update_message(&edit_target, "new and longer request")
            .expect("update message");
        assert_eq!(old, "old request");

        // Two lines grew: the model-facing message and its UI mirror.
        let delta = 2 * ("new and longer request".len() - "old request".len()) as i64;
        let updated = fs::read_to_string(&path).expect("read rollout");
        assert_eq!(
            updated,
            original.replace("old request", "new and longer request")
        );

        let history = Connection::open(home.join("thread_history_1.sqlite")).expect("history db");
        let stored_item: String = history
            .query_row("SELECT item_json FROM thread_items WHERE item_id='item-user'", [], |row| row.get(0))
            .expect("read item");
        assert_eq!(
            stored_item,
            item_json.replace("old request", "new and longer request")
        );
        let repeated: String = history.query_row(
            "SELECT item_json FROM thread_items WHERE item_id='repeat'", [], |row| row.get(0)
        ).unwrap();
        assert_eq!(repeated, item_json);
        let turns: Vec<(i64, i64)> = history
            .prepare(
                "SELECT rollout_byte_offset, rollout_end_byte_offset FROM thread_turns ORDER BY turn_id",
            )
            .expect("prepare turns")
            .query_map([], |row| Ok((row.get(0)?, row.get(1)?)))
            .expect("query turns")
            .collect::<rusqlite::Result<_>>()
            .expect("read turns");
        assert_eq!(
            turns,
            vec![
                (offset_of(1), offset_of(3) + delta),
                (offset_of(4) + delta, file_len + delta),
            ]
        );
        let next_offset: i64 = history
            .query_row(
                "SELECT next_rollout_byte_offset FROM thread_history_projection_state",
                [],
                |row| row.get(0),
            )
            .expect("read projection state");
        assert_eq!(next_offset, file_len + delta);
        assert_eq!(next_offset as u64, fs::metadata(&path).expect("stat").len());
        drop(history);

        let state = Connection::open(home.join("state_5.sqlite")).expect("state db");
        let summary: (String, String, String) = state
            .query_row(
                "SELECT title, first_user_message, preview FROM threads",
                [],
                |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
            )
            .expect("read thread summary");
        drop(state);

        platform.update_message_checked(&edit_target, "old request", Some("new and longer request")).unwrap();
        assert_eq!(fs::read_to_string(&path).unwrap(), original);
        let history = Connection::open(home.join("thread_history_1.sqlite")).unwrap();
        let restored: (i64, i64, i64) = history.query_row(
            "SELECT rollout_byte_offset, rollout_end_byte_offset, next_rollout_byte_offset
             FROM thread_turns JOIN thread_history_projection_state USING(thread_id)
             WHERE turn_id='turn-2'", [], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        ).unwrap();
        assert_eq!(restored, (offset_of(4), file_len, file_len));
        drop(history);
        fs::remove_dir_all(&home).ok();

        assert_eq!(summary.0, "new and longer request");
        assert_eq!(summary.1, "new and longer request");
        assert_eq!(summary.2, "new and longer request");
    }
}
