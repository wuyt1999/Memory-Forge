use crate::{Cache, Error, Record, Result, SyncReport};
use rusqlite::TransactionBehavior;
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum CacheMode {
    Strict,
    Standard,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CachePolicy {
    pub mode: CacheMode,
    pub parser_version: u32,
    pub max_entries: usize,
    pub max_bytes: usize,
}

impl Default for CachePolicy {
    fn default() -> Self {
        Self {
            mode: CacheMode::Strict,
            parser_version: 1,
            max_entries: 1024,
            max_bytes: 16 * 1024 * 1024,
        }
    }
}

impl CachePolicy {
    pub(crate) fn validate(self) -> Result<()> {
        if self.parser_version == 0 {
            return Err(Error::InvalidInput);
        }
        Ok(())
    }

    pub(crate) fn preview(self, text: Option<&str>) -> Option<String> {
        if self.mode == CacheMode::Strict {
            return None;
        }
        let value: String = text?.chars().take(120).take_while(|c| *c != '\0').collect();
        (!value.is_empty()).then_some(value)
    }
}

/// Per-open-cache counters, never persisted. Only lookup() counts as a request.
#[derive(Default, Debug, Clone, Copy, PartialEq, Eq)]
pub struct CacheStats {
    pub memory_hits: u64,
    pub sqlite_hits: u64,
    pub misses: u64,
    pub evictions: u64,
    pub prefix_checks: u64,
    pub prefix_changes: u64,
    pub parser_invalidations: u64,
    pub entries: usize,
    pub estimated_bytes: usize,
}

impl CacheStats {
    pub fn hit_rate(self) -> Option<f64> {
        let hits = self.memory_hits + self.sqlite_hits;
        let requests = hits + self.misses;
        (requests > 0).then(|| hits as f64 / requests as f64)
    }
}

#[derive(Default)]
pub(crate) struct HotCache {
    pub policy: CachePolicy,
    items: HashMap<String, (Record, u64, usize)>,
    order: BTreeMap<u64, String>,
    tick: u64,
    stats: CacheStats,
}

impl HotCache {
    fn clear(&mut self) {
        self.items.clear();
        self.order.clear();
        self.stats.estimated_bytes = 0;
    }

    pub fn remove(&mut self, path: &str) {
        if let Some((_, stamp, weight)) = self.items.remove(path) {
            self.order.remove(&stamp);
            self.stats.estimated_bytes -= weight;
        }
    }

    pub fn after_scan(&mut self, report: &SyncReport) {
        if report.unverified > 0 {
            // Partial reports omit the names of hidden files.
            self.clear();
            return;
        }
        for path in report
            .modified
            .iter()
            .chain(&report.reappeared)
            .chain(&report.missing)
            .chain(&report.removed)
        {
            self.remove(path);
        }
    }

    fn touch(&mut self, path: &str) -> Option<Record> {
        let (record, stamp, _) = self.items.get_mut(path)?;
        let key = self.order.remove(stamp).expect("LRU index");
        self.tick += 1;
        *stamp = self.tick;
        self.order.insert(*stamp, key);
        Some(record.clone())
    }

    fn insert(&mut self, row: &Record) {
        let Some(meta) = &row.metadata else { return };
        // Account for three copies of the key plus owned fields, not allocator overhead.
        let weight = std::mem::size_of::<Record>()
            + 2 * std::mem::size_of::<String>()
            + 3 * row.relative_path.len()
            + meta.project_path.len()
            + meta.session_id.len()
            + meta.preview.as_ref().map_or(0, String::len);
        if self.policy.max_entries == 0 || weight > self.policy.max_bytes {
            return;
        }
        while self.items.len() >= self.policy.max_entries
            || self.stats.estimated_bytes > self.policy.max_bytes - weight
        {
            let (_, key) = self.order.pop_first().expect("nonempty LRU");
            let (_, _, bytes) = self.items.remove(&key).expect("LRU entry");
            self.stats.estimated_bytes -= bytes;
            self.stats.evictions += 1;
        }
        self.tick += 1;
        self.items
            .insert(row.relative_path.clone(), (row.clone(), self.tick, weight));
        self.order.insert(self.tick, row.relative_path.clone());
        self.stats.estimated_bytes += weight;
    }
}

impl Cache {
    /// The host supplies the policy on every open. Default is strict, even
    /// when the previous owner opted into preview persistence.
    pub fn set_policy(&mut self, policy: CachePolicy) -> Result<()> {
        policy.validate()?;
        let tx = self
            .db
            .transaction_with_behavior(TransactionBehavior::Immediate)?;
        if policy.mode == CacheMode::Strict {
            tx.execute("DELETE FROM session_previews", [])?;
        }
        let invalid = tx.execute(
            "DELETE FROM session_metadata WHERE parser_version <> ?1",
            [policy.parser_version],
        )?;
        tx.commit()?;
        self.current = None;
        self.hot.clear();
        self.hot.policy = policy;
        self.hot.stats.parser_invalidations += invalid as u64;
        Ok(())
    }

    pub fn stats(&self) -> CacheStats {
        CacheStats {
            entries: self.hot.items.len(),
            ..self.hot.stats
        }
    }

    /// Only call for a currently authorized inventory entry. None for prefix
    /// permits a candidate hit. Some requires at least the saved prefix length.
    pub fn lookup(&mut self, path: &str, prefix: Option<&[u8]>) -> Result<Option<Record>> {
        let cached = self.hot.touch(path);
        let memory = cached.is_some();
        let candidate = match cached {
            Some(row) => Some(row),
            None => self.get(path)?,
        };
        let Some(row) = candidate.filter(|r| r.metadata.is_some()) else {
            self.hot.stats.misses += 1;
            return Ok(None);
        };
        let meta = row.metadata.as_ref().expect("metadata checked");
        if let Some(bytes) = prefix {
            let sample = bytes
                .get(..meta.prefix_length as usize)
                .ok_or(Error::InvalidInput)?;
            self.hot.stats.prefix_checks += 1;
            if Sha256::digest(sample)[..] != meta.prefix_sha256 {
                self.hot.remove(path);
                self.current = None;
                self.db.execute(
                    "DELETE FROM session_metadata WHERE relative_path=?1",
                    [path],
                )?;
                self.hot.stats.prefix_changes += 1;
                self.hot.stats.misses += 1;
                return Ok(None);
            }
        }
        if memory {
            self.hot.stats.memory_hits += 1;
        } else {
            self.hot.stats.sqlite_hits += 1;
            self.hot.insert(&row);
        }
        Ok(Some(row))
    }
}
