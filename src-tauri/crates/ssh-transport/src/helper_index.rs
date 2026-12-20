//! One verified Helper connection and its private cache. Only the currently
//! borrowed inventory can resolve paths or schedule work against its snapshot.
use memory_forge_helper_client::{Client, Output, Snapshot};
use memory_forge_remote_cache::{
    Cache, CachePolicy, Coverage, Identity, Metadata, Record, ScanCancel, SyncReport,
};
use memory_forge_remote_protocol::{Item, MAX_PAGE};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashMap, HashSet},
    path::Path,
    sync::{Arc, Mutex},
};

const BATCH: usize = 16;
#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Client(#[from] memory_forge_helper_client::Error),
    #[error(transparent)]
    Cache(#[from] memory_forge_remote_cache::Error),
    #[error("inconsistent Helper snapshot")]
    Changed,
    #[error("cache worker unavailable")]
    Worker,
}
type Result<T> = std::result::Result<T, Error>;

pub struct Source {
    client: Client,
    db: Arc<Mutex<Cache>>,
    policy: CachePolicy,
}
struct Guard(ScanCancel);
impl Drop for Guard {
    fn drop(&mut self) {
        self.0.cancel();
    }
}

pub struct Inventory<'a> {
    source: &'a Source,
    snapshot: Snapshot,
    pub skipped_directories: u32,
    pub unavailable: usize,
    items: HashMap<String, Item>,
    paths: Vec<String>,
    offsets: HashMap<String, u32>,
    report: Arc<SyncReport>,
    background: tokio::sync::Mutex<()>,
    work: Mutex<BTreeSet<String>>,
    _guard: Guard,
}

impl Source {
    /// The backend must derive both identity and client from the same verified endpoint.
    pub async fn open(
        client: Client,
        root: &Path,
        identity: Identity,
        policy: CachePolicy,
    ) -> Result<Self> {
        let root = root.to_owned();
        let db =
            tokio::task::spawn_blocking(move || Cache::open_with_policy(&root, &identity, policy))
                .await
                .map_err(|_| Error::Worker)??;
        Ok(Self {
            client,
            db: Arc::new(Mutex::new(db)),
            policy,
        })
    }
    async fn with_cache<T: Send + 'static>(
        &self,
        op: impl FnOnce(&mut Cache) -> memory_forge_remote_cache::Result<T> + Send + 'static,
    ) -> Result<T> {
        let db = self.db.clone();
        tokio::task::spawn_blocking(move || {
            let mut cache = db.lock().map_err(|_| Error::Worker)?;
            Ok(op(&mut cache)?)
        })
        .await
        .map_err(|_| Error::Worker)?
    }
    pub async fn disconnect(self) -> Result<()> {
        self.client.disconnect().await?;
        Ok(())
    }

    /// A dropped future abandons the walk. No page is committed on its own.
    pub async fn refresh(&mut self) -> Result<Inventory<'_>> {
        let mut scan = self.with_cache(|db| Ok(db.begin_scan())).await?;
        let guard = Guard(scan.cancellation());
        let mut snapshot = None;
        let mut counts = None;
        let mut offset = 0;
        let mut partial = false;
        let mut keys = HashSet::new();
        let mut entries = HashMap::new();
        let mut paths = Vec::new();
        let mut offsets = HashMap::new();
        let snapshot = loop {
            let Output::Page {
                snapshot: next,
                total,
                skipped_directories,
                items,
            } = self
                .client
                .page(snapshot.as_ref(), offset, MAX_PAGE as u16, false)?
                .wait()
                .await?
            else {
                return Err(Error::Changed);
            };
            if counts
                .replace((total, skipped_directories))
                .is_some_and(|old| old != (total, skipped_directories))
            {
                return Err(Error::Changed);
            }
            partial |= skipped_directories != 0;
            for item in items {
                let position = offset;
                offset += 1;
                let key = match &item {
                    Item::Available { key, .. } | Item::Unavailable { key, .. } => key,
                };
                if !keys.insert(key.clone()) {
                    return Err(Error::Changed);
                }
                let Item::Available {
                    relative_path,
                    revision,
                    size,
                    modified_ns,
                    ..
                } = &item
                else {
                    partial = true;
                    continue;
                };
                let modified = seconds(*modified_ns)?;
                let mut hash = Sha256::new();
                hash.update(modified_ns.to_be_bytes());
                hash.update(revision);
                scan.observe_helper(relative_path, *size, modified, hash.finalize().into())?;
                offsets.insert(relative_path.clone(), position);
                paths.push(relative_path.clone());
                entries.insert(relative_path.clone(), item);
            }
            if offset == total {
                break next;
            }
            snapshot = Some(next);
        };
        let coverage = if partial {
            Coverage::Partial
        } else {
            Coverage::Complete
        };
        let report = self
            .with_cache(move |db| db.commit_scan(scan, coverage))
            .await?;
        let work = report.needs_metadata().map(str::to_owned).collect();
        Ok(Inventory {
            source: self,
            snapshot,
            items: entries,
            skipped_directories: counts.ok_or(Error::Changed)?.1,
            unavailable: offset as usize - paths.len(),
            paths,
            offsets,
            report: Arc::new(report),
            background: tokio::sync::Mutex::new(()),
            work: Mutex::new(work),
            _guard: guard,
        })
    }
}

fn seconds(ns: i64) -> Result<u32> {
    ns.div_euclid(1_000_000_000)
        .try_into()
        .map_err(|_| Error::Changed)
}

impl Inventory<'_> {
    pub fn pending(&self) -> Result<usize> {
        Ok(self.work.lock().map_err(|_| Error::Worker)?.len())
    }
    pub fn modified(&self, path: &str) -> Option<i64> {
        match self.items.get(path)? {
            Item::Available { modified_ns, .. } => Some(*modified_ns),
            _ => None,
        }
    }
    pub fn closed(&self) -> bool {
        self.source.client.is_closed()
    }
    pub fn report(&self) -> &SyncReport {
        &self.report
    }
    pub fn paths(&self) -> &[String] {
        &self.paths
    }
    /// Re-open cached candidates on the current snapshot before returning previews.
    /// Original offsets include inaccessible entries omitted from the visible list.
    pub async fn verified_previews(&self, paths: &[String]) -> Result<HashMap<String, Metadata>> {
        if paths.len() > MAX_PAGE || self.closed() {
            return Err(Error::Changed);
        }
        let mut candidates = Vec::new();
        for path in paths {
            candidates.push((*self.offsets.get(path).ok_or(Error::Changed)?, path.clone()));
        }
        let mut hits = self
            .source
            .with_cache(move |db| {
                let mut hits = Vec::new();
                for (offset, path) in candidates {
                    if let Some(meta) = db
                        .lookup(&path, None)?
                        .and_then(|r| r.metadata)
                        .filter(|m| m.preview.is_some())
                    {
                        hits.push((offset, path, meta));
                    }
                }
                Ok(hits)
            })
            .await?;
        hits.sort_by_key(|h| h.0);
        let mut verified = HashMap::new();
        let mut hits = hits.into_iter();
        while let Some((start, _, _)) = hits.as_slice().first() {
            let start = *start;
            let end = hits
                .as_slice()
                .iter()
                .take_while(|h| h.0 - start < MAX_PAGE as u32)
                .last()
                .ok_or(Error::Changed)?
                .0;
            let Output::Page {
                items,
                total,
                skipped_directories,
                ..
            } = self
                .source
                .client
                .page(Some(&self.snapshot), start, (end - start + 1) as u16, false)?
                .wait()
                .await?
            else {
                return Err(Error::Changed);
            };
            if total as usize != self.paths.len() + self.unavailable
                || skipped_directories != self.skipped_directories
            {
                return Err(Error::Changed);
            }
            while hits.as_slice().first().is_some_and(|h| h.0 <= end) {
                let (pos, path, meta) = hits.next().ok_or(Error::Changed)?;
                let Some(Item::Available {
                    key,
                    relative_path,
                    revision,
                    size,
                    modified_ns,
                    ..
                }) = items.get((pos - start) as usize)
                else {
                    continue;
                };
                let Item::Available {
                    key: k,
                    revision: v,
                    size: n,
                    modified_ns: ns,
                    ..
                } = &self.items[&path]
                else {
                    return Err(Error::Changed);
                };
                if relative_path != &path
                    || key != k
                    || revision != v
                    || size != n
                    || modified_ns != ns
                {
                    return Err(Error::Changed);
                }
                verified.insert(path, meta);
            }
        }
        Ok(verified)
    }

    /// Internal candidate only, not evidence of current read permission.
    pub async fn metadata(&self, path: &str) -> Result<Option<Metadata>> {
        if !self.items.contains_key(path) || self.source.client.is_closed() {
            return Err(Error::Changed);
        }
        let path = path.to_owned();
        self.source
            .with_cache(move |db| Ok(db.lookup(&path, None)?.and_then(|r| r.metadata)))
            .await
    }

    /// This uses the client's foreground queue, independent of the background job.
    pub async fn detail(&self, path: &str) -> Result<Vec<u8>> {
        let item = self.items.get(path).ok_or(Error::Changed)?;
        let Output::Detail(bytes) = self
            .source
            .client
            .detail(&self.snapshot, item)?
            .wait()
            .await?
        else {
            return Err(Error::Changed);
        };
        if let Some(meta) = self.metadata(path).await? {
            let prefix = bytes
                .get(..meta.prefix_length as usize)
                .ok_or(Error::Changed)?
                .to_vec();
            let path = path.to_owned();
            if self
                .source
                .with_cache(move |db| db.lookup(&path, Some(&prefix)))
                .await?
                .is_none()
            {
                return Err(Error::Changed);
            }
        }
        Ok(bytes)
    }

    /// One bounded low-priority request at a time. Dropping this future cancels
    /// its pending request. Advance only after a complete, verified transaction.
    pub async fn index_next(&self) -> Result<Option<Batch>> {
        let _job = self.background.lock().await;
        let paths: Vec<_> = self
            .work
            .lock()
            .map_err(|_| Error::Worker)?
            .iter()
            .take(BATCH)
            .cloned()
            .collect();
        if paths.is_empty() {
            return Ok(None);
        }
        let (_, stored) = self.fetch(&paths, false).await?;
        Ok(Some(Batch {
            stored,
            skipped: paths.len() - stored,
        }))
    }

    /// Preserve agent relationships and per-item errors in the foreground.
    /// Only structural fields and policy-approved previews enter the cache.
    pub async fn visible(&self, paths: &[String]) -> Result<Vec<Item>> {
        if paths.is_empty()
            || paths.len() > BATCH
            || paths.iter().collect::<HashSet<_>>().len() != paths.len()
        {
            return Err(Error::Changed);
        }
        Ok(self.fetch(paths, true).await?.0)
    }

    async fn fetch(&self, paths: &[String], foreground: bool) -> Result<(Vec<Item>, usize)> {
        let mut keys = Vec::new();
        for path in paths {
            let Item::Available { key, .. } = self.items.get(path).ok_or(Error::Changed)? else {
                return Err(Error::Changed);
            };
            keys.push(key.clone());
        }
        let pending = if foreground {
            self.source.client.visible(&self.snapshot, keys)?
        } else {
            self.source.client.background(&self.snapshot, keys)?
        };
        let Output::Summaries(rows) = pending.wait().await? else {
            return Err(Error::Changed);
        };
        if rows.len() != paths.len() {
            return Err(Error::Changed);
        }
        let mut records = Vec::new();
        for (path, row) in paths.iter().zip(&rows) {
            // Protocol has already checked key order, cardinality and hash syntax.
            if matches!(row, Item::Unavailable { .. }) {
                continue;
            }
            let Item::Available {
                revision,
                relative_path,
                size,
                modified_ns,
                summary: Some(s),
                ..
            } = row
            else {
                return Err(Error::Changed);
            };
            let Item::Available {
                revision: expected,
                size: len,
                modified_ns: ns,
                ..
            } = &self.items[path]
            else {
                return Err(Error::Changed);
            };
            if relative_path != path || revision != expected || size != len || modified_ns != ns {
                return Err(Error::Changed);
            }
            // The shared cache cannot represent parent/child relationships.
            if s.agent.is_some() {
                continue;
            }
            let mut digest = [0; 32];
            for (i, byte) in digest.iter_mut().enumerate() {
                *byte = u8::from_str_radix(&s.prefix_sha256[2 * i..2 * i + 2], 16)
                    .map_err(|_| Error::Changed)?;
            }
            records.push(Record {
                relative_path: relative_path.clone(),
                file_size: *size,
                modified_at: seconds(*modified_ns)?,
                metadata: Some(Metadata {
                    session_id: s.session_id.clone(),
                    project_path: s.cwd.clone(),
                    parser_version: self.source.policy.parser_version,
                    prefix_length: s.prefix_length,
                    prefix_sha256: digest,
                    preview: (!s.preview.is_empty()).then(|| s.preview.clone()),
                }),
            });
        }
        let stored = records.len();
        let report = self.report.clone();
        self.source
            .with_cache(move |db| db.store_metadata(&report, &records))
            .await?;
        let mut work = self.work.lock().map_err(|_| Error::Worker)?;
        for path in paths {
            work.remove(path);
        }
        Ok((rows, stored))
    }

    pub async fn index_remaining(&self) -> Result<Batch> {
        let mut total = Batch::default();
        while let Some(batch) = self.index_next().await? {
            total.stored += batch.stored;
            total.skipped += batch.skipped;
            tokio::task::yield_now().await;
        }
        Ok(total)
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Batch {
    pub stored: usize,
    pub skipped: usize,
}
