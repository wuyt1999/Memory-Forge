//! Desktop session IDs are independent of transport and connection generation.
//! A locator is internal. Only a session registered in this inventory can be read.
use crate::{Error, Result};
use sha2::{Digest, Sha256};
use std::collections::HashMap;

pub fn locator(source: &str, path: &str) -> String {
    let logical = path
        .strip_suffix(".jsonl.zst")
        .map(|base| format!("{base}.jsonl"));
    let mut digest = Sha256::new();
    digest.update(source.as_bytes());
    digest.update(b"\0codex\0");
    digest.update(logical.as_deref().unwrap_or(path).as_bytes());
    format!("{:x}", digest.finalize())
}

fn key(locator: &str, thread: &str) -> String {
    let mut digest = Sha256::new();
    digest.update(b"mf-remote-session-v1\0");
    digest.update(locator.as_bytes());
    digest.update([0]);
    digest.update(thread.as_bytes());
    format!("{:x}", digest.finalize())
}

/// Maps public keys to private transport positions. Rebuild on every refresh.
pub struct Catalog<T> {
    deferred: HashMap<String, Option<String>>,
    current: HashMap<String, String>,
    rows: HashMap<String, (String, T)>,
}
impl<T> Default for Catalog<T> {
    fn default() -> Self {
        Self {
            deferred: HashMap::new(),
            current: HashMap::new(),
            rows: HashMap::new(),
        }
    }
}
impl<T> Catalog<T> {
    pub fn register(&mut self, locator: String, thread: &str, position: T) -> String {
        let id = key(&locator, thread);
        if let Some(old) = self.current.insert(locator.clone(), id.clone()) {
            self.rows.remove(&old);
        }
        self.rows.insert(id.clone(), (locator, position));
        id
    }

    // Pin the first verified thread for nonstandard filenames without UUIDs.
    pub fn defer(&mut self, id: &str) {
        self.deferred.entry(id.to_owned()).or_default();
    }

    pub fn verify_read(&mut self, id: &str, thread: &str) -> Result<()> {
        self.resolve(id)?;
        if let Some(bound) = self.deferred.get_mut(id) {
            return if bound.get_or_insert_with(|| thread.to_owned()) == thread {
                Ok(())
            } else {
                Err(Error::Changed)
            };
        }
        self.verify(id, thread)
    }

    pub fn revoke(&mut self, locator: &str) {
        if let Some(old) = self.current.remove(locator) {
            self.rows.remove(&old);
        }
    }

    pub fn resolve(&self, id: &str) -> Result<&T> {
        self.rows
            .get(id)
            .map(|(_, pos)| pos)
            .ok_or(Error::UnknownSession)
    }

    pub fn verify(&self, id: &str, thread: &str) -> Result<()> {
        let (locator, _) = self.rows.get(id).ok_or(Error::UnknownSession)?;
        if key(locator, thread) != id {
            return Err(Error::Changed);
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn deferred_thread_is_bound_once_per_inventory() {
        let mut catalog = Catalog::default();
        let id = catalog.register("path".into(), "stem", ());
        catalog.defer(&id);
        catalog.verify_read(&id, "thread").unwrap();
        catalog.defer(&id);
        assert!(matches!(
            catalog.verify_read(&id, "other"),
            Err(Error::Changed)
        ));
        catalog.revoke("path");
        assert!(catalog.verify_read(&id, "thread").is_err());
    }

    #[test]
    fn logical_session_survives_transport_and_format_but_not_replacement() {
        let path = "2026/测试.jsonl";
        let file = locator("ssh-test", path);
        let mut a = Catalog::default();
        let id = a.register(file.clone(), "thread", 42);
        let mut b = Catalog::default();
        assert_eq!(
            b.register(
                locator("ssh-test", "2026/测试.jsonl.zst"),
                "thread",
                "native"
            ),
            id
        );
        assert_ne!(locator("ssh-other", path), file);
        assert_ne!(locator("ssh-test", "2026/Other.jsonl"), file);
        assert_eq!(a.verify(&id, "replacement"), Err(Error::Changed));
        let new = a.register(file.clone(), "replacement", 42);
        assert_ne!(new, id);
        assert_eq!(a.resolve(&id), Err(Error::UnknownSession));
        assert_eq!(a.resolve(&file), Err(Error::UnknownSession));
        a.revoke(&file);
        assert_eq!(a.resolve(&new), Err(Error::UnknownSession));
    }
}
