//! Explicit Codex grants for personal builds and the isolated Dev local source.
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

// Only an absent preference gets a default. In particular, a stored
// {home: null} means the user explicitly chose SSH only.
pub(crate) fn default_local(settings: &mut AppSettings, home: &Path) {
    if settings.local_access.is_some() {
        return;
    }
    let Some(path) = home.to_str().filter(|path| validate(path).is_ok()) else {
        return;
    };
    settings.local_access = Some(Grant {
        home: Some(path.to_owned()),
        writable: true,
    });
}

// Never run the package smoke test against the operator's profile. These
// checks only attest to the normal Windows paths, they do not redirect them.
#[cfg(feature = "personal")]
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
    // Never resolve the default Codex directory during this smoke test.
    // Verify storage and refuse sandbox settings that enable local access.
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

#[cfg(feature = "personal")]
pub fn verify(config: &tauri::Config) -> Result<(), String> {
    if config.identifier != "io.yutian.memoryforge"
        || config.product_name.as_deref() != Some("Memory Forge")
        || config.version.as_deref() != Some("1.0.0")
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
        hide_empty_sessions: settings.hide_empty_sessions,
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

fn status(settings: &AppSettings) -> Status {
    let grant = settings.local_access.as_ref();
    let available = require_root(settings, "codex").is_ok();
    let writable = available && grant.is_some_and(|g| g.writable);
    Status {
        configured: grant.is_some(),
        suggested: dirs::home_dir()
            .map(|p| p.join(".codex").display().to_string())
            .unwrap_or_default(),
        home: grant.and_then(|g| g.home.clone()),
        available,
        writable,
    }
}

#[cfg(feature = "personal")]
pub fn snapshot(settings: &AppSettings, mut sources: Vec<SourceInfo>) -> (Status, Vec<SourceInfo>) {
    let access = status(settings);
    for local in sources.iter_mut().filter(|s| s.id == "local") {
        local.can_edit = access.writable;
        local.can_manage_metadata = access.available;
        local.local_tools = false;
    }
    (access, sources)
}

#[cfg(feature = "ssh-lab")]
pub const DEV_LOCAL: &str = "dev-local";

// Only an explicit sourceId can reach this view. Never repoint the lab itself.
#[cfg(feature = "ssh-lab")]
pub fn dev_settings(saved: &AppSettings, data_dir: &Path) -> Result<AppSettings, String> {
    let fixture = saved.lab.as_ref().filter(|lab| lab.mock_info.is_none()).ok_or(DENIED)?;
    let mut scoped = saved.clone();
    configure(&mut scoped);
    scoped.revoked = saved.revoked.clone();
    require_root(&scoped, "codex")?;
    let home = Path::new(scoped.codex_home.as_deref().ok_or(DENIED)?)
        .canonicalize().map_err(|_| INVALID)?;
    for protected in [fixture.home.as_path(), data_dir] {
        let root = protected.canonicalize().map_err(|_| INVALID)?;
        if home.starts_with(&root) || root.starts_with(&home) {
            return Err(DENIED.into());
        }
    }
    scoped.dev_backup = Some(data_dir.join("local-codex-backups"));
    Ok(scoped)
}

#[cfg(feature = "ssh-lab")]
pub fn dev_snapshot(saved: &AppSettings, mut sources: Vec<SourceInfo>, data_dir: &Path)
    -> (Status, Vec<SourceInfo>)
{
    let scoped = dev_settings(saved, data_dir).unwrap_or_else(|_| AppSettings {
        local_access: saved.local_access.clone(),
        ..Default::default()
    });
    let access = status(&scoped);
    sources.insert(0, SourceInfo {
        id: DEV_LOCAL.into(),
        kind: "local",
        label: String::new(),
        can_browse: access.available,
        can_manage_metadata: access.available,
        can_edit: access.writable,
        local_tools: false,
    });
    (access, sources)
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
    #[cfg(feature = "personal")]
    configure(&mut next);
    #[cfg(feature = "ssh-lab")]
    {
        let data_dir = settings::ensure_data_dir(&app)?;
        if next.local_access.as_ref().is_some_and(|g| g.home.is_some()) {
            dev_settings(&next, &data_dir)?;
        }
        next.revoked = Default::default();
    }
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
    record_path(home, path, edit).map(|_| ())
}

pub fn record_path(home: &Path, path: &Path, edit: bool) -> Result<PathBuf, String> {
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
    let cursor = crate::platforms::codex::recording_path(&cursor, edit);
    let real = cursor.canonicalize().map_err(|_| INVALID)?;
    if !(real.starts_with(&active) || (!edit && real.starts_with(&archive)))
        || !regular(&real)
        || (edit && real.extension().is_none_or(|e| e != "jsonl"))
    {
        return Err(DENIED.into());
    }
    Ok(cursor)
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
            if cfg!(feature = "ssh-lab") {
                return Err(DENIED.into());
            }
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
            | "codex_export_copy"
            | "session_edit_log"
            | "session_set_alias"
            | "session_toggle_flag"
            | "session_batch_set_flag" => false,
            "session_local_probe" if cfg!(all(windows, any(feature = "ssh-lab", feature = "personal"))) => true,
            "session_edit_message"
            | "session_restore_message"
            | "session_erase_messages"
            | "session_turn_plan"
            | "session_delete_turns"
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
            let key = Path::new(key.as_str().ok_or(DENIED)?);
            // The write grant was checked above. The service validates the
            // versioned target again, including on restore from the local log.
            let versioned = |value: &serde_json::Value| {
                value.as_str().is_some_and(crate::platforms::codex::packed_write::is_target)
            };
            let packed = match command {
                "session_local_probe" | "session_restore_message" | "session_turn_plan" | "session_delete_turns" => true,
                "session_edit_message" => versioned(&args["messageId"]),
                "session_erase_messages" => args["targets"].as_array().is_some_and(|rows| {
                    !rows.is_empty() && rows.iter().all(|row| versioned(&row["editTarget"]))
                }),
                _ => false,
            };
            if packed {
                let actual = record_path(Path::new(home), key, false)?;
                if !actual.starts_with(Path::new(home).canonicalize().map_err(|_| DENIED)?.join("sessions")) {
                    return Err(DENIED.into());
                }
            } else {
                check_record(Path::new(home), key, edit)?;
            }
        }
        self.open(&base, home)
    }
}

#[cfg(all(test, feature = "personal"))]
mod tests {
    use super::*;
    use std::fs;

    #[test]
    fn personal_identity_is_distinct() {
        let context: tauri::Context<tauri::Wry> = tauri::generate_context!();
        let config = context.config();
        verify(config).unwrap();
        assert_eq!(context.package_info().version.to_string(), "1.0.0");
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
    fn personal_default_folder_respects_saved_choices() {
        let home = profile("default");
        let mut settings = AppSettings::default();
        default_local(&mut settings, &home);
        assert!(settings.local_access.is_none());
        fs::create_dir_all(home.join("sessions")).unwrap();
        default_local(&mut settings, &home);
        configure(&mut settings);
        assert!(status(&settings).writable);
        assert_eq!(settings.codex_home.as_deref(), home.to_str());
        for path in [None, Some(profile("unavailable").display().to_string())] {
            settings.local_access = Some(Grant {
                home: path.clone(),
                writable: false,
            });
            default_local(&mut settings, &home);
            configure(&mut settings);
            assert_eq!(status(&settings).home, path);
            assert!(!status(&settings).available);
        }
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
        let logical = encode_path_key(&packed).trim_end_matches(".zst").to_owned();
        let read = serde_json::json!({"platform":"codex", "sessionKey":logical});
        catalog.resolve("codex_export_copy", &read, &mut settings, base.clone()).unwrap();
        let copy = root.join("copy.jsonl");
        crate::session_transfer::export_raw_jsonl(&settings, "codex", &logical, copy.to_str().unwrap()).unwrap();
        assert_eq!(fs::read(&copy).unwrap(), original);
        assert!(service::session_detail(&db,&settings,"codex",&logical).unwrap().blocks.iter().all(|b|!b.editable));
        assert!(catalog.resolve("session_local_probe", &args, &mut settings, base.clone()).is_err());
        settings.local_access.as_mut().unwrap().writable = true;
        #[cfg(windows)]
        assert!(catalog.resolve("session_local_probe", &args, &mut settings, base.clone()).is_ok());
        assert!(catalog.resolve("session_edit_message", &read, &mut settings, base.clone()).is_err());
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
        let bytes = fs::read(&packed).unwrap();
        let block = &service::session_detail(&db, &settings, "codex", &logical).unwrap().blocks[0];
        assert!(block.editable);
        let request = serde_json::json!({"platform":"codex","sessionKey":logical,"messageId":block.edit_target});
        catalog.resolve("session_edit_message", &request, &mut settings, base.clone()).unwrap();
        service::session_edit_message(&db,&settings,"codex",&block.edit_target,"updated",&logical,Some(&block.content)).unwrap();
        let logs = service::session_edit_log(&db,"codex",&logical).unwrap();
        catalog.resolve("session_restore_message", &read, &mut settings, base.clone()).unwrap();
        service::session_restore_message(&db,&settings,"codex",logs[0].id,&logical).unwrap();
        assert_eq!(fs::read(&packed).unwrap(),bytes);
        assert_eq!(fs::read_dir(&backup).unwrap().count(),6);
        for other in &others {
            assert_eq!(
                fs::read_to_string(other.join("settings.json")).unwrap(),
                "unchanged"
            );
            assert_eq!(fs::read_dir(other).unwrap().count(), 1);
        }
    }
}
