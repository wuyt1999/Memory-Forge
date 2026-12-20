//! Personal builds use a positive, Codex-only grant. A missing grant is SSH-only.
use crate::{
    database::{self, DbState},
    lab,
    settings::{self, AppSettings},
    sources::SourceInfo,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::{
    path::{Component, Path, PathBuf},
    sync::atomic::Ordering,
    sync::{Arc, Mutex},
};
use tauri::Manager;

const INVALID: &str = "LOCAL_DIRECTORY_UNAVAILABLE";
const DENIED: &str = "LOCAL_ACCESS_DENIED";

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Grant {
    home: Option<String>,
    pub(crate) writable: bool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Status {
    configured: bool,
    suggested: String,
    home: Option<String>,
    available: bool,
    pub(crate) writable: bool,
}

// Never run the package smoke test against the operator's profile. These
// checks only attest to the normal Windows paths, they do not redirect them.
pub fn startup_check() -> bool {
    if std::env::args_os().nth(1).as_deref()
        != Some(std::ffi::OsStr::new("--verify-personal-startup"))
    {
        return false;
    }
    let root = std::env::current_dir().expect("Missing package sandbox");
    assert_eq!(root.parent(), Some(std::env::temp_dir().as_path()));
    assert!(root
        .file_name()
        .unwrap()
        .to_string_lossy()
        .starts_with("mf-win64-"));
    let user = root.join("profile");
    let roaming = user.join("AppData/Roaming");
    // FOLDERID_Profile stays tied to the signed-in account on Windows.
    // Only the suggested path uses it. Verify actual application storage and
    // reject any sandbox settings that could authorize local conversations.
    assert_eq!(
        std::env::var_os("USERPROFILE").as_deref(),
        Some(user.as_os_str())
    );
    assert_eq!(dirs::data_dir().as_deref(), Some(roaming.as_path()));
    assert_eq!(dirs::config_dir().as_deref(), Some(roaming.as_path()));
    assert_eq!(dirs::data_local_dir(), Some(user.join("AppData/Local")));
    let settings = roaming.join("io.yutian.memoryforge/settings.json");
    for path in [
        root,
        user.clone(),
        user.join("AppData"),
        roaming,
        user.join("AppData/Local"),
    ] {
        directory(&path).expect("Invalid package sandbox");
    }
    if settings.try_exists().expect("Check sandbox settings") {
        assert!(regular(&settings));
        let saved: AppSettings = serde_json::from_slice(&std::fs::read(settings).unwrap()).unwrap();
        assert!(saved
            .local_access
            .is_none_or(|grant| grant.home.is_none() && !grant.writable));
    }
    true
}

pub fn verify(config: &tauri::Config) -> Result<(), String> {
    if config.identifier != "io.yutian.memoryforge"
        || config.product_name.as_deref() != Some("Memory Forge")
        || config.version.as_deref() != Some("0.1.0-beta.2")
        || config.build.dev_url.is_some()
    {
        return Err("Invalid personal identity or UI".into());
    }
    Ok(())
}

fn directory(path: &Path) -> Result<(), String> {
    if !lab::plain_metadata(path).is_ok_and(|m| m.is_dir()) {
        return Err(INVALID.into());
    }
    Ok(())
}

fn validate(raw: &str) -> Result<(), String> {
    let path = Path::new(raw);
    if !path.is_absolute()
        || raw.chars().any(char::is_control)
        || path.components().any(|part| part == Component::ParentDir)
    {
        return Err(INVALID.into());
    }
    #[cfg(windows)]
    if !matches!(path.components().next(), Some(Component::Prefix(p))
        if matches!(p.kind(), std::path::Prefix::Disk(_)))
    {
        return Err(INVALID.into());
    }
    for part in path.ancestors() {
        directory(part)?;
    }
    directory(&path.join("sessions"))?;
    let archive = path.join("archived_sessions");
    if archive.try_exists().map_err(|_| INVALID)? {
        directory(&archive)?;
    }
    Ok(())
}

pub fn configure(settings: &mut AppSettings) {
    let grant = settings.local_access.clone();
    // Never reuse an old platform override, project filter or autostart flag.
    *settings = AppSettings {
        theme: settings.theme.clone(),
        locale: settings.locale.clone(),
        reduce_motion: settings.reduce_motion,
        fold_codex_replies: settings.fold_codex_replies,
        hide_untitled_remote: settings.hide_untitled_remote,
        close_to_tray_on_close: false,
        visible_platforms: vec!["codex".into()],
        navigation_items: Some(vec!["codex".into()]),
        codex_home: grant
            .as_ref()
            .and_then(|g| g.home.clone())
            .filter(|path| validate(path).is_ok()),
        local_access: grant,
        ..Default::default()
    };
}

pub fn require_root(settings: &AppSettings, platform: &str) -> Result<(), String> {
    if settings.revoked.load(Ordering::Acquire) {
        return Err(DENIED.into());
    }
    let home = settings.codex_home.as_deref().ok_or(DENIED)?;
    if platform != "codex"
        || settings
            .local_access
            .as_ref()
            .and_then(|g| g.home.as_deref())
            != Some(home)
    {
        return Err(DENIED.into());
    }
    validate(home)
}

pub fn snapshot(settings: &AppSettings, mut sources: Vec<SourceInfo>) -> (Status, Vec<SourceInfo>) {
    let grant = settings.local_access.as_ref();
    let available = require_root(settings, "codex").is_ok();
    let writable = available && grant.is_some_and(|g| g.writable);
    for local in sources.iter_mut().filter(|s| s.id == "local") {
        local.can_edit = writable;
        local.can_manage_metadata = available;
        local.local_tools = false;
    }
    (
        Status {
            configured: grant.is_some(),
            suggested: dirs::home_dir()
                .map(|p| p.join(".codex").display().to_string())
                .unwrap_or_default(),
            home: grant.and_then(|g| g.home.clone()),
            available,
            writable,
        },
        sources,
    )
}

#[tauri::command]
pub async fn personal_access(
    app: tauri::AppHandle,
    home: Option<String>,
    writable: bool,
) -> Result<(), String> {
    let grant = Grant { home, writable };
    if let Some(raw) = &grant.home {
        if raw.chars().any(char::is_control) || raw.len() > 4096 {
            return Err(INVALID.into());
        }
        validate(raw)?;
    } else if writable {
        return Err(DENIED.into());
    }
    let shared = app.state::<settings::SharedSettingsState>();
    let mut saved = shared.settings.lock().map_err(|_| DENIED)?;
    let mut next = saved.clone();
    next.local_access = Some(grant);
    configure(&mut next);
    settings::persist_settings(&app, &next)?;
    // Existing jobs hold a clone of the previous grant, including its cancellation flag.
    saved.revoked.store(true, Ordering::Release);
    *saved = next;
    Ok(())
}

pub fn regular(path: &Path) -> bool {
    lab::plain_metadata(path)
        .is_ok_and(|meta| meta.is_file() && lab::check_links(path, &meta).is_ok())
}

pub fn check_record(home: &Path, path: &Path, edit: bool) -> Result<(), String> {
    let root = home.canonicalize().map_err(|_| INVALID)?;
    let active = root.join("sessions");
    let archive = root.join("archived_sessions");
    // Session keys are canonical Windows paths encoded with forward slashes.
    // Reject out-of-scope paths before touching them, including UNC paths.
    let normalized = |p: &Path| p.to_string_lossy().replace('\\', "/");
    let name = normalized(path);
    let prefix = format!("{}/", normalized(&root));
    let suffix = name.strip_prefix(&prefix).ok_or(DENIED)?;
    if suffix.contains(':')
        || suffix.split('/').any(|s| matches!(s, "" | "." | ".."))
        || !(suffix.starts_with("sessions/") || (!edit && suffix.starts_with("archived_sessions/")))
        || !(suffix.ends_with(".jsonl") || (!edit && suffix.ends_with(".jsonl.zst")))
    {
        return Err(DENIED.into());
    }
    let mut cursor = root.clone();
    let mut parts = suffix.split('/').peekable();
    while let Some(part) = parts.next() {
        cursor.push(part);
        if parts.peek().is_some() {
            directory(&cursor)?;
        }
    }
    let real = cursor.canonicalize().map_err(|_| INVALID)?;
    if !(real.starts_with(&active) || (!edit && real.starts_with(&archive)))
        || !regular(&real)
        || (edit && real.extension().is_none_or(|e| e != "jsonl"))
    {
        return Err(DENIED.into());
    }
    Ok(())
}

#[derive(Default)]
pub struct Catalog(Mutex<Option<(PathBuf, Arc<DbState>)>>);

impl Catalog {
    fn open(&self, base: &DbState, home: &str) -> Result<Arc<DbState>, String> {
        let root = Path::new(home).canonicalize().map_err(|_| INVALID)?;
        let mut slot = self.0.lock().map_err(|_| DENIED)?;
        if let Some((key, db)) = slot.as_ref() {
            if *key == root {
                return Ok(db.clone());
            }
        }
        let digest = Sha256::digest(root.to_string_lossy().as_bytes());
        let path = Path::new(&base.db_path).with_file_name(format!("codex-{digest:x}.db"));
        if path.try_exists().map_err(|_| INVALID)? && !regular(&path) {
            return Err(INVALID.into());
        }
        let db = Arc::new(DbState::new(path.to_str().ok_or(INVALID)?)?);
        database::init_tables(&*db.conn.lock().map_err(|_| DENIED)?).map_err(|e| e.to_string())?;
        *slot = Some((root, db.clone()));
        Ok(db)
    }

    pub fn resolve(
        &self,
        command: &str,
        args: &serde_json::Value,
        settings: &mut AppSettings,
        base: Arc<DbState>,
    ) -> Result<Arc<DbState>, String> {
        if command != "dashboard_summary"
            && args.get("platform").and_then(|v| v.as_str()) != Some("codex")
        {
            return Err(DENIED.into());
        }
        if require_root(settings, "codex").is_err() {
            if matches!(command, "session_list" | "dashboard_summary") {
                settings.codex_home = None;
                settings.visible_platforms.clear();
                return Ok(base);
            }
            return Err(DENIED.into());
        }
        let home = settings.codex_home.as_deref().ok_or(DENIED)?;
        let edit = match command {
            "dashboard_summary"
            | "session_list"
            | "session_detail"
            | "session_edit_log"
            | "session_set_alias"
            | "session_toggle_flag"
            | "session_batch_set_flag" => false,
            "session_edit_message"
            | "session_restore_message"
            | "session_erase_messages"
            | "session_delete_edit_log"
            | "session_clear_edit_logs" => true,
            _ => return Err(DENIED.into()),
        };
        if edit && !settings.local_access.as_ref().is_some_and(|g| g.writable) {
            return Err(DENIED.into());
        }
        for key in args.get("sessionKey").into_iter().chain(
            args.get("sessionKeys")
                .and_then(|v| v.as_array())
                .into_iter()
                .flatten(),
        ) {
            check_record(
                Path::new(home),
                Path::new(key.as_str().ok_or(DENIED)?),
                edit,
            )?;
        }
        self.open(&base, home)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn personal_identity_is_distinct() {
        let context: tauri::Context<tauri::Wry> = tauri::generate_context!();
        let config = context.config();
        verify(config).unwrap();
        assert_eq!(context.package_info().version.to_string(), "0.1.0-beta.2");
        assert!(context.assets().get(&"index.html".into()).is_some());
        for id in [
            "com.voidcraft.memoryforge",
            "dev.memoryforge.sshlab",
            "dev.memoryforge.candidate",
        ] {
            assert!(lab::Lab::for_launch(id, Some("Memory Forge")).is_err());
        }
    }

    fn profile(name: &str) -> PathBuf {
        PathBuf::from(env!("MF_CANDIDATE_ROOT")).join(name)
    }

    #[test]
    fn personal_grants_fail_closed_and_separate_catalogs() {
        let catalog = Catalog::default();
        let base = Arc::new(DbState::new(profile("base.db").to_str().unwrap()).unwrap());
        let mut settings = AppSettings {
            codex_home: Some("stale".into()),
            ..Default::default()
        };
        configure(&mut settings);
        let args = serde_json::json!({"platform":"codex"});
        assert!(require_root(&settings, "codex").is_err());
        assert!(catalog
            .resolve("session_detail", &args, &mut settings, base.clone())
            .is_err());
        let home = profile("one");
        fs::create_dir_all(home.join("sessions")).unwrap();
        settings.local_access = Some(Grant {
            home: Some(home.display().to_string()),
            writable: false,
        });
        let mut restarted: AppSettings =
            serde_json::from_slice(&serde_json::to_vec(&settings).unwrap()).unwrap();
        configure(&mut restarted);
        assert!(require_root(&restarted, "codex").is_ok());
        assert!(require_root(&restarted, "claude").is_err());
        for op in [
            "session_edit_message",
            "session_restore_message",
            "session_erase_messages",
            "session_clear_edit_logs",
        ] {
            assert!(catalog
                .resolve(op, &args, &mut restarted, base.clone())
                .is_err());
        }
        let first = catalog
            .resolve("session_list", &args, &mut restarted, base.clone())
            .unwrap();
        fs::rename(&home, profile("two")).unwrap();
        assert!(catalog
            .resolve("session_detail", &args, &mut restarted, base.clone())
            .is_err());
        configure(&mut restarted);
        assert!(restarted.codex_home.is_none());
        restarted.local_access = Some(Grant {
            home: Some(profile("two").display().to_string()),
            writable: false,
        });
        configure(&mut restarted);
        let second = catalog
            .resolve("session_list", &args, &mut restarted, base)
            .unwrap();
        assert_ne!(first.db_path, second.db_path);
        let job = restarted.clone();
        restarted.revoked.store(true, Ordering::Release);
        assert!(require_root(&job, "codex").is_err());
        assert!(validate("../bad").is_err());
    }

    #[test]
    fn personal_local_edit_backup_restore_and_compression() {
        use crate::{
            platforms::{codex::encode_path_key, safe_write},
            session_service as service,
        };
        let root = profile("io.yutian.memoryforge");
        let backup = root.join("session-backups");
        fs::create_dir(&root).unwrap();
        let others = [
            profile("com.voidcraft.memoryforge"),
            profile("dev.memoryforge.sshlab"),
        ];
        for other in &others {
            fs::create_dir(other).unwrap();
            fs::write(other.join("settings.json"), "unchanged").unwrap();
        }
        let home = profile("fixtures");
        let file = home.join("sessions/garden.jsonl");
        let original = fs::read(&file).unwrap();
        let packed = home.join("sessions/extra.jsonl.zst");
        fs::write(&packed, zstd::stream::encode_all(&original[..], 1).unwrap()).unwrap();
        let key = encode_path_key(&file);
        let mut settings = AppSettings {
            local_access: Some(Grant {
                home: Some(home.display().to_string()),
                writable: false,
            }),
            ..Default::default()
        };
        configure(&mut settings);
        let catalog = Catalog::default();
        let base = Arc::new(DbState::new(root.join("base.db").to_str().unwrap()).unwrap());
        let args = serde_json::json!({"platform":"codex", "sessionKey":key});
        let db = catalog
            .resolve("session_detail", &args, &mut settings, base.clone())
            .unwrap();
        assert!(
            !service::session_detail(&db, &settings, "codex", &key)
                .unwrap()
                .blocks[0]
                .editable
        );
        settings.local_access.as_mut().unwrap().writable = true;
        let db = catalog
            .resolve("session_edit_message", &args, &mut settings, base.clone())
            .unwrap();
        let compressed =
            service::session_detail(&db, &settings, "codex", &encode_path_key(&packed)).unwrap();
        assert!(!compressed.blocks.is_empty() && compressed.blocks.iter().all(|b| !b.editable));
        assert!(check_record(&home, &packed, true).is_err());
        let linked = home.join("sessions/linked.jsonl");
        fs::hard_link(others[0].join("settings.json"), &linked).unwrap();
        assert!(check_record(&home, Path::new(&encode_path_key(&linked)), false).is_err());
        assert!(check_record(&home, &others[0].join("settings.json"), false).is_err());
        safe_write::set_backup_root(backup.clone());
        let block = &service::session_detail(&db, &settings, "codex", &key)
            .unwrap()
            .blocks[0];
        assert!(service::session_edit_message(
            &db,
            &settings,
            "codex",
            &block.edit_target,
            "changed",
            &key,
            Some("stale")
        )
        .is_err());
        for _ in 0..2 {
            service::session_edit_message(
                &db,
                &settings,
                "codex",
                &block.edit_target,
                "changed",
                &key,
                Some(&block.content),
            )
            .unwrap();
            let log = service::session_edit_log(&db, "codex", &key).unwrap();
            service::session_restore_message(&db, &settings, "codex", log[0].id, &key).unwrap();
        }
        assert_eq!(fs::read(&file).unwrap(), original);
        assert_eq!(fs::read_dir(&backup).unwrap().count(), 4);
        for other in &others {
            assert_eq!(
                fs::read_to_string(other.join("settings.json")).unwrap(),
                "unchanged"
            );
            assert_eq!(fs::read_dir(other).unwrap().count(), 1);
        }
    }
}
