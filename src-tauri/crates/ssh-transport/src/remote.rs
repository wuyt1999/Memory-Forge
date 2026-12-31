//! An immutable listing is bound to one connection attempt. Refresh by
//! constructing a new inventory, never by swapping transports under a page.
mod cache;
#[cfg(windows)]
mod inspection;
#[cfg(windows)]
pub use inspection::Change;
mod listing;
mod project;
mod stream;
mod titles;
use crate::{
    sftp::{ReadPlan, Revision},
    Connection, Error, Phase, Result,
};
pub use cache::{lab_identity, LabCache};
use memory_forge_session_core::{codex, SessionDetail, SessionListItem};
use sha2::{Digest, Sha256};
use std::collections::{HashMap, HashSet, VecDeque};

pub const MAX_SUMMARY: u64 = 256 * 1024;
pub const MAX_DETAIL: u64 = crate::sftp::MAX_SNAPSHOT;
pub const PAGE_SIZE: usize = 30;
const MAX_ENTRIES: usize = 100_000;
const MAX_DIRECTORIES: usize = 4096;
const MAX_DEPTH: usize = 16;
const MAX_CACHED: usize = 256;

struct Rollout {
    path: String,
    key: String,
    version: Revision,
    // SFTP v3 timestamps have only second granularity. Keep a fingerprint of
    // the previously observed prefix even after the display cache evicts it.
    prefix: Option<(usize, [u8; 32])>,
    changed: bool,
    // A revised entry cannot share metadata with the initial directory scan.
    revised: bool,
    // Only a verified write in this inventory can relax the recent-file delay.
    #[cfg(windows)]
    last_edit: Option<Box<inspection::RecentEdit>>,
    // After a denial, require a fresh prefix before trusting cached metadata again.
    denied: bool,
}

impl Rollout {
    fn fallback(&self) -> &str {
        self.path
            .rsplit('/')
            .next()
            .unwrap_or_default()
            .trim_end_matches(".zst")
            .trim_end_matches(".jsonl")
    }
}

pub struct Inventory {
    connection: Connection,
    files: Vec<Rollout>,
    skipped_directories: usize,
    by_key: HashMap<String, usize>,
    summaries: HashMap<usize, SessionListItem>,
    recency: VecDeque<usize>,
    cache: cache::Index,
    titles: HashMap<String, String>,
    lazy: bool,
    #[cfg(windows)]
    displayed: Option<(String, HashSet<[u8; 32]>)>,
    #[cfg(windows)]
    checked: Option<(String, String, Vec<String>, usize)>,
    cursors: [Option<stream::Cursor>; 2],
}

#[derive(Debug)]
pub struct Page {
    pub total: usize,
    pub next_offset: Option<usize>,
    pub items: Vec<SessionListItem>,
    /// Positions in this page, grouped by exact Linux cwd in first-seen order.
    pub groups: Vec<ProjectGroup>,
    pub unavailable: Vec<(String, Error)>,
}

#[derive(Debug)]
pub struct ProjectGroup {
    pub cwd: String,
    pub positions: Vec<usize>,
}

impl Inventory {
    /// Only READDIR metadata is fetched here. All directories must be examined
    /// because an older rollout can have the most recent modification time.
    pub async fn scan(connection: Connection) -> Result<Self> {
        let mut pending = vec![(String::new(), 0)];
        let mut directories = 1;
        let mut skipped_directories = 0;
        let mut path_bytes = 0;
        let mut files = Vec::new();
        let mut seen = HashSet::new();
        while let Some((parent, depth)) = pending.pop() {
            let entries = match connection.list(&parent).await {
                // A private or concurrently removed subtree must not hide
                // siblings. Root, transport and integrity failures stay fatal.
                Err(Error::Denied | Error::NotFound) if depth > 0 => {
                    skipped_directories += 1;
                    continue;
                }
                result => result?,
            };
            for entry in entries {
                let path = if parent.is_empty() {
                    entry.name
                } else {
                    format!("{parent}/{}", entry.name)
                };
                path_bytes += path.len();
                if path.len() > 4096 || seen.len() >= MAX_ENTRIES || path_bytes > 16 * 1024 * 1024 {
                    return Err(Error::Limit);
                }
                if !seen.insert(path.clone()) {
                    return Err(Error::Protocol);
                }
                if entry.directory && path.rsplit('/').next() == Some(".memory-forge-backups") {
                    continue;
                }
                if entry.directory {
                    directories += 1;
                    if depth >= MAX_DEPTH || directories > MAX_DIRECTORIES {
                        return Err(Error::Limit);
                    }
                    pending.push((path, depth + 1));
                    continue;
                }
                let version = Revision {
                    size: entry.size.ok_or(Error::Protocol)?,
                    modified: entry.modified.ok_or(Error::Protocol)?,
                };
                let key = crate::session_identity::locator(&connection.source_id, &path);
                files.push(Rollout {
                    path,
                    key,
                    version,
                    prefix: None,
                    changed: false,
                    revised: false,
                    #[cfg(windows)]
                    last_edit: None,
                    denied: false,
                });
            }
        }
        let files_plain: HashSet<String> = files
            .iter()
            .filter(|f| f.path.ends_with(".jsonl"))
            .map(|f| f.path.clone())
            .collect();
        // Compressed and plain twins have the same logical locator.
        files.retain(|f| {
            !f.path
                .strip_suffix(".zst")
                .is_some_and(|p| files_plain.contains(p))
        });
        files.sort_unstable_by(|a, b| {
            b.version
                .modified
                .cmp(&a.version.modified)
                .then_with(|| a.path.cmp(&b.path))
        });
        let by_key = files
            .iter()
            .enumerate()
            .map(|(i, file)| (file.key.clone(), i))
            .collect();
        connection.begin_browsing().await?;
        Ok(Self {
            connection,
            files,
            skipped_directories,
            by_key,
            summaries: HashMap::new(),
            recency: VecDeque::new(),
            cache: cache::Index::default(),
            titles: HashMap::new(),
            lazy: false,
            #[cfg(windows)]
            displayed: None,
            #[cfg(windows)]
            checked: None,
            cursors: [None, None],
        })
    }

    pub fn skipped_directories(&self) -> usize {
        self.skipped_directories
    }

    pub fn total(&self) -> usize {
        self.files.len()
    }

    /// Failures specific to a file do not hide other sessions. Advance using
    /// next_offset rather than items.len(), which excludes unavailable files.
    pub async fn page(&mut self, offset: usize, limit: usize) -> Result<Page> {
        if limit == 0 || limit > 100 {
            return Err(Error::Limit);
        }
        if self.connection.phase() != Phase::Ready {
            return Err(Error::Closed);
        }
        let end = offset.saturating_add(limit).min(self.total());
        let mut page = Page {
            total: self.total(),
            next_offset: (end < self.total()).then_some(end),
            items: Vec::new(),
            groups: Vec::new(),
            unavailable: Vec::new(),
        };
        self.cache.prepare(&self.files, offset, end).await;
        for index in offset..end {
            let result = if self.lazy {
                self.listing(index).await
            } else {
                self.list_summary(index).await
            };
            let item = match result {
                Ok(item) => item,
                Err(
                    e @ (Error::Denied
                    | Error::NotFound
                    | Error::Changed
                    | Error::UnsafePath
                    | Error::Limit
                    | Error::InvalidRecording),
                ) => {
                    self.cache.processed(index, true);
                    page.unavailable.push((self.files[index].key.clone(), e));
                    continue;
                }
                Err(e) => return Err(e),
            };
            self.cache.processed(index, false);
            let position = page.items.len();
            if let Some(group) = page.groups.iter_mut().find(|g| g.cwd == item.cwd) {
                group.positions.push(position);
            } else {
                page.groups.push(ProjectGroup {
                    cwd: item.cwd.clone(),
                    positions: vec![position],
                });
            }
            page.items.push(item);
        }
        self.cache.flush().await;
        Ok(page)
    }

    async fn fetch(&mut self, index: usize, plan: ReadPlan) -> Result<Vec<u8>> {
        let file = &mut self.files[index];
        if file.changed {
            return Err(Error::Changed);
        }
        let result = self.connection.snapshot(&file.path, plan).await;
        if matches!(
            result,
            Err(Error::Denied | Error::Changed | Error::NotFound | Error::UnsafePath)
        ) {
            file.denied = matches!(result, Err(Error::Denied));
            file.changed = !file.denied;
            self.summaries.remove(&index);
            self.recency.retain(|i| *i != index);
        }
        let bytes = result?;
        if matches!(plan, ReadPlan::Verify(_) | ReadPlan::Window(_, 1.., _)) {
            return Ok(bytes);
        }
        if let Some((len, hash)) = file.prefix {
            if bytes.len() < len || Sha256::digest(&bytes[..len])[..] != hash {
                self.cache.invalidate(&file.path).await;
                self.summaries.remove(&index);
                file.changed = true;
                return Err(Error::Changed);
            }
        }
        if matches!(plan, ReadPlan::Prefix { .. }) {
            file.denied = false;
            file.prefix = Some((bytes.len(), Sha256::digest(&bytes).into()));
        }
        Ok(bytes)
    }

    // Only retry a file that has never been exposed to the reader. Once a
    // prefix exists, changing the revision would invalidate a read or edit.
    async fn list_summary(&mut self, index: usize) -> Result<SessionListItem> {
        let file = &self.files[index];
        let fresh = file.prefix.is_none() && !file.changed && !file.denied;
        match self.summary(index).await {
            Err(Error::Changed) if fresh => {}
            result => return result,
        }
        let file = &self.files[index];
        let (parent, name) = file.path.rsplit_once('/').unwrap_or(("", &file.path));
        let entries = self.connection.list(parent).await?;
        let mut matches = entries.into_iter().filter(|entry| entry.name == name);
        let entry = matches.next().ok_or(Error::NotFound)?;
        if entry.directory || matches.next().is_some() {
            return Err(Error::UnsafePath);
        }
        let revision = Revision {
            size: entry.size.ok_or(Error::Protocol)?,
            modified: entry.modified.ok_or(Error::Protocol)?,
        };
        if revision == file.version {
            return Err(Error::Changed);
        }
        let file = &mut self.files[index];
        file.revised = true;
        file.version = revision;
        file.changed = false;
        self.summary(index).await
    }

    async fn summary(&mut self, index: usize) -> Result<SessionListItem> {
        // A previously displayed or prefetched summary is not proof of access.
        // Verify opens a read handle without transferring the contents again.
        if self.summaries.contains_key(&index) {
            self.fetch(index, ReadPlan::Verify(self.files[index].version))
                .await?;
            let item = self.summaries.get(&index).ok_or(Error::Changed)?;
            self.recency.retain(|i| *i != index);
            self.recency.push_back(index);
            return Ok(item.clone());
        }
        let file = &self.files[index];
        if let Some(meta) = self
            .cache
            .candidate(index)
            .filter(|_| !file.denied && !file.revised)
        {
            self.fetch(index, ReadPlan::Verify(file.version)).await?;
            let file = &mut self.files[index];
            file.prefix = Some((meta.prefix_length as usize, meta.prefix_sha256));
            self.cache.reused += 1;
            return Ok(self.display(
                index,
                codex::SummaryData {
                    session_id: meta.session_id,
                    cwd: meta.project_path,
                    preview: meta.preview.unwrap_or_default(),
                    agent: None,
                },
            ));
        }
        let plan = ReadPlan::Prefix {
            revision: self.files[index].version,
            limit: MAX_SUMMARY,
            initial: crate::sftp::MAX_CHUNK,
            complete: if self.files[index].path.ends_with(".zst") {
                stream::compressed_complete
            } else {
                summary_complete
            },
        };
        let bytes = self.fetch(index, plan).await?;
        let file = &self.files[index];
        let unpacked;
        let decoded = if file.path.ends_with(".zst") {
            unpacked = stream::preview(&bytes, bytes.len() as u64 == file.version.size)?;
            unpacked.as_slice()
        } else {
            &bytes
        };
        let prefix =
            if (bytes.len() as u64) < file.version.size || decoded.len() >= MAX_SUMMARY as usize {
                complete_lines(decoded)
            } else {
                decoded
            };
        let data = codex::scan_summary(prefix, file.fallback());
        if !file.revised {
            self.cache.record(index, file, &bytes, &data);
        }
        Ok(self.display(index, data))
    }

    fn display(&mut self, index: usize, data: codex::SummaryData) -> SessionListItem {
        let file = &self.files[index];
        let mut item = codex::list_item(
            data,
            file.key.clone(),
            String::new(),
            (u64::from(file.version.modified) * 1_000_000_000).to_string(),
            false,
        );
        if !item.preview.trim().is_empty() {
            item.display_title.clone_from(&item.preview);
        }
        if let Some(title) = self.titles.get(&item.session_id) {
            item.display_title.clone_from(title);
            item.alias_title.clone_from(title);
        }
        if file.path.ends_with(".zst") {
            item.source_label = "Zstd".into();
        }
        if self.recency.len() >= MAX_CACHED {
            if let Some(old) = self.recency.pop_front() {
                self.summaries.remove(&old);
            }
        }
        self.recency.push_back(index);
        self.summaries.insert(index, item.clone());
        item
    }

    /// Only keys from this inventory are accepted. A complete detail is never
    /// cached or written to disk. No local editor targets or resume commands.
    pub async fn detail(&mut self, key: &str) -> Result<SessionDetail> {
        let index = *self.by_key.get(key).ok_or(Error::UnknownSession)?;
        let file = &self.files[index];
        if file.path.ends_with(".zst") || file.version.size > MAX_DETAIL {
            return Err(Error::Limit);
        }
        let bytes = self.fetch(index, ReadPlan::Whole(file.version)).await?;
        let key = self.files[index].key.clone();
        let fallback = self.files[index].fallback().to_owned();
        tokio::task::spawn_blocking(move || decode(bytes, &key, &fallback))
            .await
            .map_err(|_| Error::InvalidRecording)?
    }
}

fn complete_lines(bytes: &[u8]) -> &[u8] {
    let end = bytes
        .iter()
        .rposition(|&b| b == b'\n')
        .map_or(0, |pos| pos + 1);
    &bytes[..end]
}

fn summary_complete(prefix: &[u8]) -> bool {
    let summary = codex::scan_summary(complete_lines(prefix), "");
    !summary.session_id.is_empty() && !summary.cwd.is_empty() && !summary.preview.is_empty()
}

pub fn decode(bytes: Vec<u8>, key: &str, fallback: &str) -> Result<SessionDetail> {
    let raw = std::str::from_utf8(&bytes).map_err(|_| Error::InvalidRecording)?;
    let mut lines = Vec::new();
    for row in codex::rows(raw) {
        if lines.len() == 100_000 {
            return Err(Error::Limit);
        }
        lines.push(row.map_err(|_| Error::InvalidRecording)?);
    }
    if !lines
        .iter()
        .any(|row| row.get("payload").is_some_and(|v| v.is_object()))
    {
        return Err(Error::InvalidRecording);
    }
    let preview = codex::scan_summary(bytes.as_slice(), fallback).preview;
    drop(bytes);
    let mut detail = codex::detail(&lines, key, fallback, String::new());
    if !preview.trim().is_empty() {
        detail.title = preview;
    }
    for block in &mut detail.blocks {
        block.editable = false;
        block.edit_target.clear();
    }
    Ok(detail)
}

#[cfg(test)]
mod tests;
