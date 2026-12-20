//! Live SSH listings are hints only. Never populate the verified summary
//! store or a read cursor from a filename, title index or project hint.
use super::*;

pub(super) fn thread_hint(stem: &str) -> Option<&str> {
    let id = stem.get(stem.len().checked_sub(36)?..)?;
    if stem.len() != 36 && !stem.strip_suffix(id)?.ends_with('-') {
        return None;
    }
    id.bytes()
        .enumerate()
        .all(|(i, b)| match i {
            8 | 13 | 18 | 23 => b == b'-',
            _ => b.is_ascii_hexdigit(),
        })
        .then_some(id)
}

impl Inventory {
    pub async fn start_listing(&mut self) -> Result<bool> {
        self.lazy = true;
        self.cache.stop_indexing();
        self.load_titles().await
    }

    pub fn deferred_identity(&self, key: &str) -> bool {
        self.lazy
            && self
                .by_key
                .get(key)
                .is_some_and(|&i| thread_hint(self.files[i].fallback()).is_none())
    }

    pub(super) async fn listing(&mut self, index: usize) -> Result<SessionListItem> {
        let file = &self.files[index];
        let stem = file.fallback();
        let id = thread_hint(stem).unwrap_or(stem).to_owned();
        let title = self.titles.get(&id).cloned().unwrap_or_default();
        let mut item = codex::list_item(
            codex::SummaryData {
                session_id: id,
                cwd: String::new(),
                preview: String::new(),
                agent: None,
            },
            file.key.clone(),
            title,
            (u64::from(file.version.modified) * 1_000_000_000).to_string(),
            false,
        );
        if file.path.ends_with(".zst") {
            item.source_label = "Zstd".into();
        }
        // Recheck access before exposing a cached path. Do not transfer a prefix.
        if let Some(meta) = self.cache.project_hint(index).filter(|m| {
            !file.denied
                && !file.revised
                && m.session_id == item.session_id
                && !m.project_path.is_empty()
        }) {
            self.fetch(index, ReadPlan::Verify(file.version)).await?;
            item.cwd = meta.project_path;
            self.cache.reused += 1;
        }
        Ok(item)
    }

    pub(super) async fn opened_summary(&mut self, key: &str) -> Result<SessionListItem> {
        let index = *self.by_key.get(key).ok_or(Error::UnknownSession)?;
        let item = self.list_summary(index).await?;
        self.cache.flush().await;
        Ok(item)
    }
}

#[test]
fn rollout_identity_only_accepts_uuid_suffixes() {
    let id = "019f5a65-18c9-7bfc-aefa-2908ed700abc";
    assert_eq!(
        thread_hint(&format!("rollout-2026-07-28T10-22-55-{id}")),
        Some(id)
    );
    assert_eq!(thread_hint("rollout-测试"), None);
    assert_eq!(thread_hint(&format!("bad{id}")), None);
}
