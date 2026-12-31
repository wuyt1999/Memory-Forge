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
mod summary;
mod mirrors;
mod packed_projection;
pub(crate) mod packed_write;
pub(crate) use packed::export_copy;

pub(super) fn home(settings: &crate::settings::AppSettings, user: &Path) -> PathBuf {
    settings.codex_home.as_ref().map(PathBuf::from)
        .or_else(|| std::env::var_os("CODEX_HOME").map(PathBuf::from))
        .unwrap_or_else(|| user.join(".codex"))
}
#[cfg(test)]
mod packed_tests;
#[cfg(test)]
mod packed_write_tests;
#[cfg(test)]
pub(crate) mod reload_tests;
#[cfg(test)]
mod edit_tests;
use packed::is_packed;

pub struct CodexPlatform {
    #[cfg(any(feature = "personal", feature = "ssh-lab"))]
    pub(super) grant_write: bool,
    #[cfg(feature = "ssh-lab")]
    pub(super) dev_backup: Option<PathBuf>,
    #[cfg(any(feature = "personal", feature = "ssh-lab"))]
    pub(super) revoked: std::sync::Arc<std::sync::atomic::AtomicBool>,
    native_archives: Vec<PathBuf>,
    lab: Option<crate::lab::Lab>,
    sessions_root: PathBuf,
    project_root: Option<PathBuf>,
}

// Never fall through to a second file on permission errors or for writes.
pub(crate) fn recording_path(key: &Path, edit: bool) -> PathBuf {
    if !edit && key.extension().is_some_and(|e| e == "jsonl")
        && key.symlink_metadata().is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    {
        return key.with_extension("jsonl.zst");
    }
    key.to_owned()
}

fn fallback_id(path: &Path) -> &str {
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("unknown");
    if is_packed(path) { stem.trim_end_matches(".jsonl") } else { stem }
}

impl CodexPlatform {
    pub fn new(codex_home: PathBuf, project_root: Option<PathBuf>) -> Self {
        Self {
            #[cfg(any(feature = "personal", feature = "ssh-lab"))]
            grant_write: !cfg!(feature = "personal"),
            #[cfg(feature = "ssh-lab")]
            dev_backup: None,
            #[cfg(any(feature = "personal", feature = "ssh-lab"))]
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
            #[cfg(any(feature = "personal", feature = "ssh-lab"))]
            grant_write: !cfg!(feature = "personal"),
            #[cfg(feature = "ssh-lab")]
            dev_backup: None,
            #[cfg(any(feature = "personal", feature = "ssh-lab"))]
            revoked: Default::default(),
            native_archives: Vec::new(),
            lab: Some(lab),
        }
    }

    fn uses_local_grant(&self) -> bool {
        #[cfg(feature = "ssh-lab")]
        return self.dev_backup.is_some();
        #[cfg(not(feature = "ssh-lab"))]
        cfg!(feature = "personal")
    }

    fn can_edit(&self) -> bool {
        #[cfg(any(feature = "personal", feature = "ssh-lab"))]
        if !self.grant_write || self.revoked.load(std::sync::atomic::Ordering::Acquire) { return false; }
        self.lab
            .as_ref()
            .and_then(|lab| lab.mock_info.as_ref())
            .is_none_or(|info| info.can_edit)
    }

    fn key(&self, path: &Path) -> String {
        if let Some(lab) = &self.lab {
            return lab.key(path);
        }
        let physical = encode_path_key(path);
        physical.strip_suffix(".jsonl.zst")
            .map_or_else(|| physical.clone(), |stem| format!("{stem}.jsonl"))
    }

    pub(crate) fn resolve(&self, key: &str) -> Result<PathBuf, String> {
        #[cfg(any(feature = "personal", feature = "ssh-lab"))]
        if self.revoked.load(std::sync::atomic::Ordering::Acquire) { return Err("LOCAL_ACCESS_DENIED".into()); }
        match &self.lab {
            Some(lab) => lab.resolve_path(key),
            None => {
                #[cfg(any(feature = "personal", feature = "ssh-lab"))]
                let path = if self.uses_local_grant() {
                    crate::personal::record_path(
                        self.sessions_root.parent().ok_or("Missing root")?, Path::new(key), false,
                    )?
                } else {
                    recording_path(Path::new(key), false)
                };
                #[cfg(not(any(feature = "personal", feature = "ssh-lab")))]
                let path = recording_path(Path::new(key), false);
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

    fn can_cut_packed(&self, path: &Path) -> bool {
        self.can_edit() && is_packed(path) && !packed::sample(path) && !self.is_archived(path)
            && self.lab.as_ref().is_none_or(|lab| lab.mock_info.is_none())
    }

    fn can_pack(&self, path: &Path) -> bool {
        self.can_cut_packed(path) && path.metadata().is_ok_and(|m| m.len() <= packed_write::MAX_FILE)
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
            return packed::detail(path, session_key, alias, cancelled, self.can_pack(path) && self.key(path) == session_key);
        }
        if path.metadata().is_ok_and(|m| m.len() > packed_write::MAX_TEXT as u64) {
            let mut detail = packed::detail(path, session_key, alias, cancelled, self.writable(path))?;
            if !self.uses_local_grant() && self.lab.is_none() && !self.is_archived(path) {
                detail.commands = build_commands("codex", &detail.session_id);
            }
            return Ok(detail);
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
        if !self.uses_local_grant() && self.lab.is_none() && !self.is_archived(path) {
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
        let mut editor = JsonlEditor::open(path)?;
        let raw_len = editor.original_len();
        let edit = prepare(&mut editor, &parts, new_content, expected)?;

        if let Some(lab) = self.lab.as_ref().filter(|lab| lab.mock_info.is_some()) {
            let root = lab.home.parent().ok_or("Missing mock source directory")?;
            crate::lab::check_profile(root)?;
            editor.commit_with_root(Some(&root.join("session-backups")))?;
            return Ok(edit.old_content);
        }

        #[cfg(any(feature = "personal", feature = "ssh-lab"))]
        if !self.can_edit() { return Err("LOCAL_ACCESS_DENIED".into()); }
        let commit = || {
            #[cfg(feature = "ssh-lab")]
            if let Some(root) = &self.dev_backup {
                crate::lab::check_profile(root)?;
                if !self.can_edit() { return Err("LOCAL_ACCESS_DENIED".into()); }
                return editor.commit_with_root(Some(root));
            }
            editor.commit()
        };
        match (self.sessions_root.parent(), edit.thread_id.as_deref()) {
            (Some(home), Some(thread)) => {
                commit_with_codex_history(home, path, thread, &edit, new_content, raw_len, commit)?;
            }
            _ => commit()?,
        }

        Ok(edit.old_content)
    }

    fn matches_query(&self, session_key: &str, query: &str) -> bool {
        !self.content_search(session_key, query).is_empty()
    }

    fn indexable_session(&self, key: &str) -> bool {
        self.resolve(key).is_ok_and(|path| !is_packed(&path))
    }

    fn is_empty_session(&self, key: &str) -> bool {
        let Ok(path) = self.resolve(key) else { return false };
        if is_packed(&path) || self.lab.as_ref().is_some_and(|lab| lab.mock_info.is_some()) {
            return false;
        }
        // Only positively identified metadata-only recordings are empty.
        super::probe_empty_transcript(&path, || {
            let Ok(text) = fs::read_to_string(&path) else { return false };
            let mut metadata = false;
            for line in text.lines().filter(|line| !line.trim().is_empty()) {
                let Ok(row) = serde_json::from_str::<Value>(line) else { return false };
                match row["type"].as_str() {
                    Some("session_meta") if row["payload"]["id"].is_string() => metadata = true,
                    Some("turn_context") if row["payload"].is_object() => {}
                    _ => return false,
                }
            }
            metadata
        })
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

fn matching_text<'a>(content: &'a mut Value, old: &str) -> Option<&'a mut Value> {
    if content.as_str() == Some(old) {
        return Some(content);
    }
    // Mirrored arrays can have a different shape. Never guess between equal parts.
    let mut matches = content
        .as_array_mut()?
        .iter_mut()
        .filter_map(|part| part.get_mut("text"))
        .filter(|text| text.as_str() == Some(old));
    let text = matches.next()?;
    matches.next().is_none().then_some(text)
}

// ─── Codex history index ───

/// What changed in a rollout, for the stores Codex derives from it.
struct Prepared {
    thread_id: Option<String>,
    scope: mirrors::Scope,
    first_user: bool,
    role: String,
    old_content: String,
    changes: Vec<LineChange>,
}

fn prepare(
    editor: &mut JsonlEditor, parts: &[&str], new_content: &str, expected: Option<&str>,
) -> Result<Prepared, String> {
    let line_index: usize = parts[1].parse().map_err(|_| "Invalid Codex line")?;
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

    let first_user = summary::is_first(editor, &parsed_lines, line_index, content_index);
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

    let thread_id = parsed_lines
        .first()
        .and_then(|first| editor.line(*first))
        .and_then(|line| serde_json::from_str::<Value>(line).ok())
        .and_then(|meta| {
            meta.pointer("/payload/id")
                .and_then(Value::as_str)
                .map(ToString::to_string)
        });
    if !should_include_response_message(&role, new_content) {
        return Err("不能将消息改成隐藏的系统上下文。".into());
    }
    let mut scope = mirrors::sync(editor, &parsed_lines, line_index, thread_id.as_deref(), &role, &old_content, new_content)?;
    scope.locate(editor)?;
    if scope.ordinals.is_empty() && old_content.is_empty() {
        scope.ordinals.extend(ordinal);
    }
    let changes = editor.changes();
    Ok(Prepared { thread_id, scope, first_user, role, old_content, changes })
}

/// Both local formats use the same ownership checks and byte coordinates.
/// Stage SQLite changes before publishing the file so conflicts stop the edit.
fn commit_with_codex_history(
    home: &Path,
    path: &Path,
    thread: &str,
    edit: &Prepared,
    text: &str,
    raw_len: usize,
    commit: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    use packed_projection as projection;
    let mut conn = Connection::open_in_memory().map_err(|e| e.to_string())?;
    conn.busy_timeout(Duration::from_secs(2))
        .map_err(|e| e.to_string())?;
    conn.execute_batch("PRAGMA trusted_schema=OFF")
        .map_err(|e| e.to_string())?;
    let files = packed_write::attach(&conn, home)?;
    if files.is_empty() {
        return commit();
    }
    let tx = conn
        .transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)
        .map_err(|e| e.to_string())?;
    let mut changes = Vec::new();
    if files.iter().any(|n| n.starts_with("state_")) {
        changes = projection::state(&tx, thread, path, edit, text)?;
        changes.retain(|c| {
            !matches!(c, projection::Change::Summary {field,..} if field=="title")
                || summary::can_sync_title(home, thread)
        });
    }
    if files.iter().any(|n| n.starts_with("thread_history_")) {
        changes.extend(projection::history(&tx, thread, edit, text)?);
        changes.extend(projection::offsets(&tx, thread, edit, raw_len)?);
    }
    for change in changes {
        change.apply(&tx, thread)?;
    }
    commit()?;
    tx.commit().map_err(|e| {
        format!("会话已写入，历史库提交结果不确定。请保留备份并刷新核对，勿直接重试。{e}")
    })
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
    #[cfg(any(feature = "personal", feature = "ssh-lab"))]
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
            #[cfg(any(feature = "personal", feature = "ssh-lab"))]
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
            item.editable = self.can_cut_packed(path);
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
    fn blocks_preserve_codex_phases_parts_and_turn_boundaries() {
        let lines = vec![
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"a"}}),
            json!({"type":"response_item","payload":{"type":"message","role":"assistant","phase":"commentary","content":[{"type":"output_text","text":"checking"}]}}),
            json!({"type":"response_item","payload":{"type":"function_call","call_id":"x","name":"shell","arguments":"{}"}}),
            json!({"type":"response_item","payload":{"type":"message","role":"assistant","phase":"final_answer","content":[{"type":"output_text","text":"one"},{"type":"output_text","text":"two"}]}}),
            json!({"type":"event_msg","payload":{"type":"task_complete","turn_id":"a"}}),
            json!({"type":"event_msg","payload":{"type":"task_started","turn_id":"b"}}),
            json!({"type":"response_item","payload":{"type":"function_call","call_id":"y","name":"shell","arguments":"{}"}}),
            json!({"type":"event_msg","payload":{"type":"turn_aborted","turn_id":"b"}}),
            json!({"type":"event_msg","payload":{"type":"agent_message","message":"later","phase":"commentary"}}),
        ];
        let blocks = parser::blocks(&lines, "key");
        assert_eq!(blocks.len(), 5);
        assert_eq!(blocks[0].source_meta["phase"], "commentary");
        assert_eq!(blocks[0].source_meta["startsTurn"], true);
        assert_eq!(blocks[1].source_meta["phase"], "final_answer");
        assert_eq!(blocks[1].tool_calls.len(), 1);
        assert_eq!(blocks[2].source_meta["continuesMessage"], true);
        assert_eq!(blocks[2].source_meta["endsTurn"], true);
        assert_eq!(blocks[2].edit_target, "key::3::1::text");
        assert!(blocks[2].tool_calls.is_empty());
        assert!(!blocks[3].editable && blocks[3].edit_target.is_empty());
        assert_eq!(blocks[3].tool_calls.len(), 1);
        assert_eq!(blocks[4].source_meta["startsTurn"], true);
        assert_eq!(blocks[4].source_meta["phase"], "commentary");
    }

    #[test]
    fn blocks_keep_legacy_tool_only_turn_between_its_users() {
        let lines = vec![
            json!({"payload":{"type":"agent_message","message":"earlier"}}),
            json!({"payload":{"type":"user_message","message":"run"}}),
            json!({"payload":{"type":"function_call","call_id":"x","name":"shell","arguments":"{}"}}),
            json!({"payload":{"type":"message","role":"user","content":"next"}}),
            json!({"payload":{"type":"agent_message","message":"later"}}),
        ];
        let blocks = parser::blocks(&lines, "key");
        assert_eq!(blocks.len(), 5);
        assert!(blocks[0].tool_calls.is_empty());
        assert_eq!(blocks[2].source_meta["toolsOnly"], true);
        assert_eq!(blocks[2].tool_calls.len(), 1);
        assert_eq!(blocks[3].content, "next");
        assert!(blocks[4].tool_calls.is_empty());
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
