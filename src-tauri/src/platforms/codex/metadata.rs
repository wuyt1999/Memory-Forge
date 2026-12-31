//! One read-only metadata snapshot per list or detail request, never shared across sources.
#[cfg(test)]
#[path = "metadata_tests.rs"]
mod tests;

use crate::settings::AppSettings;
use memory_forge_session_core::{
    titles::{self, valid_name},
    SessionListItem,
};
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
    time::Duration,
};

#[derive(Default)]
struct Thread {
    name: Option<String>,
    project: Option<String>,
    path: Option<String>,
    archived: Option<bool>,
}

#[derive(Default)]
pub(crate) struct Catalog {
    index: titles::Names,
    threads: HashMap<String, Thread>,
    projects: HashMap<String, String>,
    roots: HashMap<String, Option<String>>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct Native {
    pub title: Option<String>,
    title_source: &'static str,
    title_conflict: bool,
    pub project_name: Option<String>,
    project_id: Option<String>,
    project_source: &'static str,
    archive_conflict: bool,
}

fn normalize(path: &str) -> String {
    let path = path.replace('\\', "/");
    let path = path.strip_prefix("//?/").unwrap_or(&path);
    let windows = path.as_bytes().get(1) == Some(&b':') || path.starts_with("//");
    let path = path.trim_end_matches('/');
    if windows {
        path.to_lowercase()
    } else {
        path.to_owned()
    }
}

fn regular(path: &Path) -> bool {
    #[cfg(any(feature = "personal", feature = "ssh-lab"))]
    if !crate::personal::regular(path) { return false; }
    path.symlink_metadata().is_ok_and(|m| m.is_file())
}

fn read_index(home: &Path) -> titles::Names {
    let path = home.join("session_index.jsonl");
    if !regular(&path) {
        return Default::default();
    }
    let mut bytes = Vec::new();
    if fs::File::open(path)
        .and_then(|f| f.take(titles::MAX_BYTES as u64 + 1).read_to_end(&mut bytes))
        .is_err()
    {
        return Default::default();
    }
    titles::parse(&bytes)
}

fn columns(conn: &Connection, table: &str) -> rusqlite::Result<HashSet<String>> {
    let mut stmt=conn.prepare("SELECT name FROM pragma_table_info(?1) WHERE EXISTS (SELECT 1 FROM sqlite_schema WHERE type='table' AND name=?1)")?;
    let rows = stmt.query_map([table], |r| r.get(0))?;
    rows.collect()
}

fn candidates(home: &Path) -> Vec<PathBuf> {
    let mut files: Vec<_> = fs::read_dir(home)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let name = e.file_name();
            let version = name
                .to_str()?
                .strip_prefix("state_")?
                .strip_suffix(".sqlite")?
                .parse::<u32>()
                .ok()?;
            regular(&e.path()).then(|| (version, e.path()))
        })
        .collect();
    files.sort_by(|a, b| b.0.cmp(&a.0));
    files.into_iter().map(|(_, p)| p).collect()
}

impl Catalog {
    pub fn for_source(platform: &str, settings: &AppSettings, only: Option<&str>) -> Self {
        if platform != "codex" {
            return Self::default();
        }
        if let Some(lab) = &settings.lab {
            let mut sample = Self::default();
            if lab.mock_info.is_none() {
                sample.index=titles::parse(br#"{"id":"019b76da-a800-7000-8000-000000000052","thread_name":"\u538b\u7f29\u6837\u4f8b \u00b7 \u51ac\u5b63\u89c2\u661f"}"#);
                sample.projects.insert("demo".into(), "星空研究室".into());
                sample
                    .roots
                    .insert("/lab/observatory".into(), Some("demo".into()));
            }
            return sample;
        }
        #[cfg(any(feature = "personal", feature = "ssh-lab"))]
        if (cfg!(feature = "personal") || settings.local_access.is_some())
            && crate::personal::require_root(settings, platform).is_err() { return Self::default(); }
        let Some(user) = dirs::home_dir() else {
            return Self::default();
        };
        Self::load(&super::home(settings, &user), only)
    }

    fn load(home: &Path, only: Option<&str>) -> Self {
        let index = read_index(home);
        for file in candidates(home).into_iter().take(8) {
            match Self::database(&file, only) {
                Ok(Some(mut catalog)) => {
                    catalog.index = index;
                    return catalog;
                }
                Ok(None) => continue,
                // A busy or unreadable current schema must not resurrect older entries.
                Err(_) => break,
            }
        }
        Self {
            index,
            ..Default::default()
        }
    }

    fn database(file: &Path, only: Option<&str>) -> rusqlite::Result<Option<Self>> {
        for suffix in ["-wal", "-shm", "-journal"] {
            let mut side = file.as_os_str().to_owned();
            side.push(suffix);
            if let Ok(m) = fs::symlink_metadata(&side) {
                if !m.is_file() {
                    return Err(rusqlite::Error::InvalidPath(file.into()));
                }
            }
        }
        let mut conn = Connection::open_with_flags(
            file,
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_NO_MUTEX
                | OpenFlags::SQLITE_OPEN_NOFOLLOW,
        )?;
        conn.busy_timeout(Duration::from_millis(60))?;
        conn.execute_batch("PRAGMA query_only=ON; PRAGMA trusted_schema=OFF;")?;
        let tx = conn.transaction()?;
        let cols = columns(&tx, "threads")?;
        if !cols.contains("id") || !(cols.contains("name") || cols.contains("project_id")) {
            return Ok(None);
        }
        let mut result = Self::default();
        let fields = ["name", "project_id", "rollout_path", "archived"].map(|col| {
            if cols.contains(col) {
                col
            } else {
                "NULL"
            }
        });
        let filter = if only.is_some() { "WHERE id=?1" } else { "" };
        {
            let mut stmt = tx.prepare(&format!(
                "SELECT id,{} FROM threads {filter} LIMIT 100000",
                fields.join(",")
            ))?;
            let mut rows = stmt.query(rusqlite::params_from_iter(only))?;
            while let Some(row) = rows.next()? {
                let Ok(id) = row.get::<_, String>(0) else {
                    continue;
                };
                if id.is_empty() || id.len() > 128 {
                    continue;
                }
                result.threads.insert(
                    id,
                    Thread {
                        name: row.get::<_, String>(1).ok().as_deref().and_then(valid_name),
                        project: row.get(2).ok(),
                        path: row.get(3).ok(),
                        archived: row.get(4).ok(),
                    },
                );
            }
        }
        let projects = columns(&tx, "projects")?;
        if projects.contains("id") && projects.contains("name") {
            let mut stmt = tx.prepare("SELECT id,name FROM projects LIMIT 10000")?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                if let (Ok(id), Ok(name)) = (row.get::<_, String>(0), row.get::<_, String>(1)) {
                    if let Some(name) = valid_name(&name) {
                        result.projects.insert(id, name);
                    }
                }
            }
        }
        let roots = columns(&tx, "project_roots")?;
        if roots.contains("project_id") && roots.contains("path") {
            let mut stmt = tx.prepare("SELECT project_id,path FROM project_roots LIMIT 50000")?;
            let mut rows = stmt.query([])?;
            while let Some(row) = rows.next()? {
                if let (Ok(id), Ok(path)) = (row.get::<_, String>(0), row.get::<_, String>(1)) {
                    if result.projects.contains_key(&id) && !path.is_empty() {
                        result
                            .roots
                            .entry(normalize(&path))
                            .and_modify(|old| {
                                if old.as_ref() != Some(&id) {
                                    *old = None
                                }
                            })
                            .or_insert(Some(id));
                    }
                }
            }
        }
        tx.commit()?;
        Ok(Some(result))
    }

    fn root(&self, cwd: &str) -> (Option<&String>, &'static str) {
        let cwd = normalize(cwd);
        let mut current = cwd.as_str();
        while !current.is_empty() {
            if let Some(id) = self.roots.get(current) {
                return (id.as_ref(), if id.is_some() { "root" } else { "ambiguous" });
            }
            let Some((parent, _)) = current.rsplit_once('/') else {
                break;
            };
            current = parent;
        }
        (None, "cwd")
    }

    pub fn resolve(&self, id: &str, key: &str, cwd: &str) -> Native {
        let thread = self.threads.get(id).filter(|t| {
            t.path.as_deref().is_none_or(|path| {
                let a = normalize(path);
                let b = normalize(key);
                a.trim_end_matches(".zst") == b.trim_end_matches(".zst")
            })
        });
        let db_name = thread.and_then(|t| t.name.as_ref());
        let (title, title_source) = match self.index.get(id) {
            Some(Some(value)) => (Some(value), "index"),
            Some(None) => (None, "cleared"),
            None if db_name.is_some() => (db_name, "state"),
            None => (None, "missing"),
        };
        let (project, project_source) = match thread
            .and_then(|t| t.project.as_ref())
            .filter(|id| self.projects.contains_key(*id))
        {
            Some(id) => (Some(id), "explicit"),
            None => self.root(cwd),
        };
        Native {
            title: title.cloned(),
            title_source,
            title_conflict: self.index.contains_key(id) && db_name.is_some() && title != db_name,
            project_name: project.and_then(|id| self.projects.get(id)).cloned(),
            project_id: project.cloned(),
            project_source,
            archive_conflict: thread
                .and_then(|t| t.archived)
                .is_some_and(|flag| flag != normalize(key).contains("/archived_sessions/")),
        }
    }

    pub fn decorate(&self, items: &mut [SessionListItem], out: &mut HashMap<String, Native>) {
        for item in items {
            if item.platform != "codex" {
                continue;
            }
            let meta = self.resolve(&item.session_id, &item.session_key, &item.cwd);
            if let Some(title) = &meta.title {
                if item.alias_title.is_empty() {
                    item.display_title.clone_from(title);
                }
            }
            out.insert(item.session_key.clone(), meta);
            if let Some(group) = &mut item.agent_group {
                self.decorate(&mut group.children, out);
            }
        }
    }
}
