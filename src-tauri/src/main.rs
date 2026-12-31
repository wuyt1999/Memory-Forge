// Standalone lab and release builds both launch directly from Explorer.
#![cfg_attr(
    any(not(debug_assertions), feature = "lab-standalone", feature = "personal"),
    windows_subsystem = "windows"
)]

mod database;
mod editor_targets;
mod embedded_terminal;
mod lab;
#[cfg(all(windows, any(feature = "ssh-lab", feature = "personal")))]
mod local_release;
#[cfg(any(feature = "personal", feature = "ssh-lab"))]
mod personal;
mod platforms;
#[cfg(test)]
mod real_data_audit;
mod session_service;
mod session_transfer;
mod settings;
mod shell;
mod sources;
#[cfg(any(feature = "ssh-lab", feature = "ssh-live"))]
mod ssh_lab;
mod terminal;
mod update_checker;

use database::{DbState, PromptCreate, PromptUpdate};
use session_service::DashboardSummary;
use sources::SessionSource;
use std::sync::Arc;
use settings::{AppSettingsPatch, SharedSettingsState};
use tauri::Manager;
use tauri_plugin_autostart::MacosLauncher;
use tauri_plugin_dialog::DialogExt;

// ─── Desktop Commands ───

#[tauri::command]
fn app_bootstrap(
    app: tauri::AppHandle,
    state: tauri::State<'_, SharedSettingsState>,
) -> Result<settings::DesktopSnapshot, String> {
    settings::bootstrap(&app, state.inner())
}

#[tauri::command]
fn app_settings_set(
    app: tauri::AppHandle,
    state: tauri::State<'_, SharedSettingsState>,
    patch: AppSettingsPatch,
) -> Result<settings::DesktopSnapshot, String> {
    settings::update_settings(&app, state.inner(), patch)
}

#[tauri::command]
fn app_show_main_window(app: tauri::AppHandle) {
    shell::show_main_window(&app);
}

#[tauri::command]
async fn check_update(app: tauri::AppHandle) -> Result<update_checker::UpdateInfo, String> {
    let version = app.config().version.clone().unwrap_or_default();
    tauri::async_runtime::spawn_blocking(move || update_checker::check_update(&version))
        .await
        .map_err(|e| format!("Task error: {e}"))?
}

#[tauri::command]
async fn dashboard_summary(source: SessionSource) -> Result<DashboardSummary, String> {
    let db_path = source.db.db_path.clone();
    let settings = source.settings;

    tauri::async_runtime::spawn_blocking(move || {
        let db = DbState::new(&db_path)?;
        session_service::dashboard_summary(&db, &settings)
    })
    .await
    .map_err(|e| format!("Task error: {e}"))?
}

#[tauri::command]
async fn session_list(
    source: SessionSource,
    platform: String,
    query: Option<String>,
    limit: Option<usize>,
    offset: Option<usize>,
    show_archived: Option<bool>,
) -> Result<session_service::SessionListResponse, String> {
    let db_path = source.db.db_path.clone();
    let settings = source.settings;
    tauri::async_runtime::spawn_blocking(move || {
        let db = DbState::new(&db_path)?;
        session_service::session_list(
            &db,
            &settings,
            &platform,
            query.as_deref(),
            limit,
            offset.unwrap_or(0),
            show_archived.unwrap_or(false),
        )
    })
    .await
    .map_err(|e| format!("Task error: {e}"))?
}

#[tauri::command]
async fn session_detail(
    source: SessionSource,
    platform: String,
    session_key: String,
    interactive: Option<bool>,
) -> Result<platforms::SessionDetail, String> {
    // Only sidebar selection supersedes a previous selection. Exports and
    // background reads do not participate in cancellation.
    use std::sync::atomic::{AtomicU64, Ordering};
    static SELECTION: AtomicU64 = AtomicU64::new(0);
    let generation = interactive.unwrap_or(false)
        .then(|| SELECTION.fetch_add(1, Ordering::Relaxed).wrapping_add(1));
    tauri::async_runtime::spawn_blocking(move || {
        if let Some(id) = generation {
            return session_service::selected_detail(
                &source.db, &source.settings, &platform, &session_key,
                &|| SELECTION.load(Ordering::Relaxed) != id,
            );
        }
        session_service::session_detail(
            &source.db, &source.settings, &platform, &session_key,
        )
    })
    .await
    .map_err(|e| format!("Task error: {e}"))?
}

#[tauri::command]
async fn session_execution_output(
    settings_state: tauri::State<'_, SharedSettingsState>,
    platform: String,
    session_key: String,
    edit_target: String,
) -> Result<String, String> {
    let settings = settings_state
        .settings
        .lock()
        .map_err(|_| "lock error".to_string())?
        .clone();
    tauri::async_runtime::spawn_blocking(move || {
        session_service::session_execution_output(&settings, &platform, &session_key, &edit_target)
    })
    .await
    .map_err(|e| format!("Task error: {e}"))?
}

#[tauri::command]
async fn session_execution_outputs(
    settings_state: tauri::State<'_, SharedSettingsState>,
    platform: String,
    session_key: String,
    edit_targets: Vec<String>,
) -> Result<std::collections::HashMap<String, String>, String> {
    let settings = settings_state
        .settings
        .lock()
        .map_err(|_| "lock error".to_string())?
        .clone();
    tauri::async_runtime::spawn_blocking(move || {
        session_service::session_execution_outputs(
            &settings,
            &platform,
            &session_key,
            &edit_targets,
        )
    })
    .await
    .map_err(|e| format!("Task error: {e}"))?
}

#[tauri::command]
async fn launch_session_terminal(
    settings_state: tauri::State<'_, SharedSettingsState>,
    command: String,
    cwd: Option<String>,
) -> Result<bool, String> {
    let preferred_terminal = settings_state
        .settings
        .lock()
        .map_err(|_| "lock error".to_string())?
        .preferred_terminal
        .clone();

    tauri::async_runtime::spawn_blocking(move || {
        terminal::launch_session_terminal(&command, cwd.as_deref(), preferred_terminal.as_deref())
    })
    .await
    .map_err(|e| format!("Task error: {e}"))??;

    Ok(true)
}

#[tauri::command]
fn list_editor_targets() -> Result<Vec<editor_targets::EditorTarget>, String> {
    Ok(editor_targets::list_available_editor_targets())
}

#[tauri::command]
async fn open_path_in_editor(editor_id: String, path: String) -> Result<bool, String> {
    tauri::async_runtime::spawn_blocking(move || {
        editor_targets::open_path_in_editor(&editor_id, &path)
    })
    .await
    .map_err(|e| format!("Task error: {e}"))??;

    Ok(true)
}

#[tauri::command]
fn session_set_alias(
    source: SessionSource,
    platform: String,
    session_key: String,
    title: String,
) -> Result<database::SessionAlias, String> {
    session_service::session_set_alias(&source.db, &platform, &session_key, &title)
}

#[tauri::command]
fn session_toggle_flag(
    source: SessionSource,
    platform: String,
    session_key: String,
    flag: String,
) -> Result<bool, String> {
    session_service::session_toggle_flag(&source.db, &platform, &session_key, &flag)
}

#[tauri::command]
fn session_batch_set_flag(
    source: SessionSource,
    platform: String,
    session_keys: Vec<String>,
    flag: String,
    set: bool,
) -> Result<usize, String> {
    session_service::session_batch_set_flag(&source.db, &platform, &session_keys, &flag, set)
}

#[cfg(all(windows, any(feature = "ssh-lab", feature = "personal")))]
#[tauri::command]
async fn session_local_probe(source: SessionSource, platform: String, session_key: String) -> Result<local_release::Probe, String> {
    if platform != "codex" { return Err("LOCAL_ACCESS_DENIED".into()); }
    tauri::async_runtime::spawn_blocking(move || local_release::probe(&source, &session_key))
        .await.map_err(|_| "本机会话检查未完成")?
}

#[tauri::command]
async fn session_edit_message(
    source: SessionSource,
    platform: String,
    message_id: String,
    content: String,
    session_key: String,
    expected_content: Option<String>,
    local_release: Option<String>,
) -> Result<(), String> {
    #[cfg(all(windows, any(feature = "ssh-lab", feature = "personal")))]
    if local_release::enabled(&source) && platform == "codex" {
        return tauri::async_runtime::spawn_blocking(move || local_release::edit(
            &source, &session_key, &message_id, expected_content.as_deref().ok_or("缺少原文")?,
            &content, local_release.as_deref(),
        )).await.map_err(|_| "未能确认保存结果，请刷新核对")?;
    }
    if local_release.is_some() { return Err("LOCAL_ACCESS_DENIED".into()); }
    session_service::session_edit_message(
        &source.db,
        &source.settings,
        &platform,
        &message_id,
        &content,
        &session_key,
        expected_content.as_deref(),
    )
}

#[tauri::command]
fn session_erase_tool_call(
    source: SessionSource,
    platform: String,
    tool_call_id: String,
    session_key: String,
) -> Result<(), String> {
    session_service::session_erase_tool_call(&source.db, &source.settings, &platform, &tool_call_id, &session_key)
}

#[tauri::command]
async fn session_turn_plan(source: SessionSource, session_key: String) -> Result<serde_json::Value, String> {
    tauri::async_runtime::spawn_blocking(move ||
        platforms::codex::packed_write::turns::plan(&source.settings, &session_key)
    ).await.map_err(|_| "无法生成轮次预览，请刷新核对")?
}

#[tauri::command]
async fn session_delete_turns(
    source: SessionSource,
    session_key: String,
    digest: String,
    turns: Vec<usize>,
    recompact: Option<bool>,
    local_release: Option<String>,
) -> Result<(), String> {
    tauri::async_runtime::spawn_blocking(move || {
        #[cfg(all(windows, any(feature = "ssh-lab", feature = "personal")))]
        if local_release::enabled(&source) {
            return local_release::delete_with_context(&source, &session_key, &digest, &turns, local_release.as_deref(), recompact.unwrap_or(false));
        }
        if local_release.is_some() { return Err("LOCAL_ACCESS_DENIED".into()); }
        platforms::codex::packed_write::turns::save_with_context(
            &source.db, &source.settings, &session_key, &digest, &turns, None, recompact.unwrap_or(false),
        )
    }).await.map_err(|_| "未能确认整轮删除结果，请刷新核对")?
}

#[tauri::command]
async fn session_erase_messages(
    source: SessionSource,
    platform: String,
    session_key: String,
    targets: Vec<session_service::EraseTarget>,
    local_release: Option<String>,
) -> Result<session_service::BatchEraseResult, String> {
    tauri::async_runtime::spawn_blocking(move || {
        #[cfg(all(windows, any(feature = "ssh-lab", feature = "personal")))]
        if local_release::enabled(&source) {
            if platform != "codex" { return Err("LOCAL_ACCESS_DENIED".into()); }
            return local_release::erase(&source, &session_key, &targets, local_release.as_deref());
        }
        if local_release.is_some() { return Err("LOCAL_ACCESS_DENIED".into()); }
        session_service::session_erase_messages(&source.db, &source.settings, &platform, &session_key, &targets)
    }).await.map_err(|_| "未能确认批量清空结果，请刷新核对")?
}

#[tauri::command]
fn session_edit_log(
    source: SessionSource,
    platform: String,
    session_key: String,
) -> Result<Vec<database::EditLog>, String> {
    session_service::session_edit_log(&source.db, &platform, &session_key)
}

#[tauri::command]
fn session_delete_edit_log(
    source: SessionSource,
    platform: String,
    session_key: String,
    edit_log_id: i64,
) -> Result<bool, String> {
    session_service::session_delete_edit_log(&source.db, &platform, &session_key, edit_log_id)
}

#[tauri::command]
fn session_clear_edit_logs(
    source: SessionSource,
    platform: String,
    session_key: String,
) -> Result<usize, String> {
    session_service::session_clear_edit_logs(&source.db, &platform, &session_key)
}

#[tauri::command]
fn session_restore_message(
    source: SessionSource,
    platform: String,
    edit_log_id: i64,
    session_key: String,
) -> Result<(), String> {
    let write = || session_service::session_restore_message(&source.db, &source.settings, &platform, edit_log_id, &session_key);
    #[cfg(all(windows, any(feature = "ssh-lab", feature = "personal")))]
    if local_release::enabled(&source) {
        return local_release::direct(&source, &session_key, write);
    }
    write()
}

/// Ask the user where to save an export. The path never comes from the
/// webview, so page content cannot pick where files are written.
fn pick_export_path(
    app: &tauri::AppHandle,
    default_name: &str,
    filter_name: &str,
    extension: &str,
) -> Result<Option<std::path::PathBuf>, String> {
    let file_name: String = default_name
        .chars()
        .map(|ch| match ch {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '-',
            ch if ch.is_control() => '-',
            ch => ch,
        })
        .collect();
    let Some(picked) = app
        .dialog()
        .file()
        .set_file_name(file_name)
        .add_filter(filter_name, &[extension])
        .blocking_save_file()
    else {
        return Ok(None);
    };
    picked
        .into_path()
        .map(Some)
        .map_err(|error| error.to_string())
}

/// Isolated editions only expose a local, user-selected plaintext copy.
#[tauri::command]
async fn codex_export_copy(
    app: tauri::AppHandle,
    source: SessionSource,
    session_key: String,
) -> Result<Option<session_transfer::RawJsonlExportResult>, String> {
    let Some(output) = pick_export_path(&app, "codex-session.jsonl", "JSONL", "jsonl")? else {
        return Ok(None);
    };
    tauri::async_runtime::spawn_blocking(move || {
        session_transfer::export_raw_jsonl(
            &source.settings, "codex", &session_key, &output.to_string_lossy(),
        )
    }).await.map_err(|e| e.to_string())?.map(Some)
}

/// Returns `None` when the user cancels the save dialog.
#[tauri::command]
async fn session_export_raw_jsonl(
    app: tauri::AppHandle,
    settings_state: tauri::State<'_, SharedSettingsState>,
    platform: String,
    session_key: String,
    default_name: String,
) -> Result<Option<session_transfer::RawJsonlExportResult>, String> {
    let settings = settings_state
        .settings
        .lock()
        .map_err(|_| "lock error".to_string())?
        .clone();
    let Some(output) = pick_export_path(&app, &default_name, "Session JSONL", "jsonl")? else {
        return Ok(None);
    };
    session_transfer::export_raw_jsonl(
        &settings,
        &platform,
        &session_key,
        &output.to_string_lossy(),
    )
    .map(Some)
}

// Selection export never opens a session file or accepts an output path from JS.
#[tauri::command]
async fn session_export_selection(
    app: tauri::AppHandle,
    default_name: String,
    content: String,
) -> Result<bool, String> {
    use std::io::Write;
    let Some(path) = pick_export_path(&app, &default_name, "Markdown", "md")? else {
        return Ok(false);
    };
    if !path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("md")) {
        return Err("请选择新的 .md 文件".into());
    }
    let mut out = std::fs::File::create_new(path).map_err(|_| "无法创建文件，请选择新的文件名。")?;
    out.write_all(content.as_bytes()).and_then(|_| out.sync_all()).map_err(|e| e.to_string())?;
    Ok(true)
}

#[tauri::command]
async fn session_export_markdown(
    app: tauri::AppHandle,
    default_name: String,
    content: String,
) -> Result<bool, String> {
    let Some(output) = pick_export_path(&app, &default_name, "Markdown", "md")? else {
        return Ok(false);
    };
    std::fs::write(&output, content)
        .map_err(|error| format!("failed to write '{}': {error}", output.display()))?;
    Ok(true)
}

#[tauri::command]
fn session_probe_jsonl_import(
    settings_state: tauri::State<'_, SharedSettingsState>,
    platform: String,
    input_path: String,
) -> Result<session_transfer::RawJsonlImportPreview, String> {
    let settings = settings_state
        .settings
        .lock()
        .map_err(|_| "lock error".to_string())?;
    session_transfer::probe_jsonl_import(&settings, &platform, &input_path)
}

#[tauri::command]
fn session_import_raw_jsonl(
    settings_state: tauri::State<'_, SharedSettingsState>,
    platform: String,
    input_path: String,
    conflict_policy: session_transfer::ImportConflictPolicy,
) -> Result<session_transfer::RawJsonlImportResult, String> {
    let settings = settings_state
        .settings
        .lock()
        .map_err(|_| "lock error".to_string())?;
    session_transfer::import_raw_jsonl(&settings, &platform, &input_path, conflict_policy)
}

// ─── Prompt Commands ───

#[tauri::command]
fn prompt_list(
    db: tauri::State<'_, Arc<DbState>>,
    search: Option<&str>,
    tag: Option<&str>,
) -> Result<Vec<database::Prompt>, String> {
    database::list_prompts(&db.conn, search, tag)
}

#[tauri::command]
fn prompt_create(
    db: tauri::State<'_, Arc<DbState>>,
    input: PromptCreate,
) -> Result<database::Prompt, String> {
    database::create_prompt(&db.conn, &input)
}

#[tauri::command]
fn prompt_update(
    db: tauri::State<'_, Arc<DbState>>,
    id: i64,
    input: PromptUpdate,
) -> Result<database::Prompt, String> {
    database::update_prompt(&db.conn, id, &input)
}

#[tauri::command]
fn prompt_delete(db: tauri::State<'_, Arc<DbState>>, id: i64) -> Result<(), String> {
    database::delete_prompt(&db.conn, id)
}

#[tauri::command]
fn prompt_use(db: tauri::State<'_, Arc<DbState>>, id: i64) -> Result<database::Prompt, String> {
    database::increment_prompt_use(&db.conn, id)
}

#[tauri::command]
fn prompt_export(db: tauri::State<'_, Arc<DbState>>) -> Result<Vec<database::Prompt>, String> {
    database::export_prompts(&db.conn)
}

#[tauri::command]
fn prompt_import(
    db: tauri::State<'_, Arc<DbState>>,
    prompts: Vec<PromptCreate>,
) -> Result<usize, String> {
    database::import_prompts(&db.conn, &prompts)
}

// ─── Main ───

fn main() {
    let mut context = tauri::generate_context!();
    let config = context.config();
    #[cfg(feature = "personal")]
    let smoke = personal::startup_check();
    let lab = lab::Lab::for_launch(&config.identifier, config.product_name.as_deref())
        .unwrap_or_else(|error| panic!("{error}"));
    #[cfg(feature = "personal")]
    personal::verify(config).expect("Invalid personal build");
    let isolated = lab.is_some() || cfg!(feature = "personal");
    #[cfg(any(feature = "lab-standalone", feature = "ssh-live"))]
    {
        assert!(
            isolated && config.build.dev_url.is_none(),
            "Invalid standalone lab configuration"
        );
        assert!(
            context.assets().get(&"index.html".into()).is_some(),
            "Missing lab UI"
        );
        // Verify the actual compiled context and P0 fixture checks before publishing.
        // A distinct exit status cannot be mistaken for a normal app shutdown.
        if let Some(arg) = std::env::args_os().nth(1) {
            if arg == lab::PROFILE.verify_arg() {
                std::process::exit(42);
            }
            if arg == "--verify-lab" || arg == "--verify-ssh-lab" {
                std::process::exit(43);
            }
        }
    }
    if isolated {
        for window in &mut context.config_mut().app.windows {
            window.title = lab::PROFILE.title().into();
            #[cfg(feature = "personal")]
            if smoke {
                window.visible = false;
            }
        }
    }
    let builder = tauri::Builder::default()
        .manage(embedded_terminal::EmbeddedTerminalState::default())
        .manage(SharedSettingsState::default())
        .plugin(tauri_plugin_single_instance::init(|app, _, _| {
            shell::show_main_window(app);
        }))
        .plugin(
            tauri_plugin_window_state::Builder::default()
                .with_state_flags(
                    tauri_plugin_window_state::StateFlags::all()
                        & !tauri_plugin_window_state::StateFlags::DECORATIONS,
                )
                .build(),
        );
    // Keep file pickers available for import and export.
    let builder = if !isolated || cfg!(any(feature = "ssh-lab", feature = "ssh-live")) {
        builder.plugin(tauri_plugin_dialog::init())
    } else {
        builder
    };
    let builder = if isolated {
        builder
    } else {
        builder
            .plugin(tauri_plugin_shell::init())
            .plugin(tauri_plugin_autostart::init(
                MacosLauncher::LaunchAgent,
                None::<Vec<&'static str>>,
            ))
    };
    builder
        .setup(move |app| {
            #[cfg(any(feature = "ssh-lab", feature = "ssh-live"))]
            if app.try_state::<tauri_plugin_dialog::Dialog<tauri::Wry>>().is_none() {
                return Err("SSH consent dialog unavailable".into());
            }
            #[cfg(not(target_os = "macos"))]
            if let Some(main_window) = app.get_webview_window("main") {
                let _ = main_window.set_decorations(false);
            }

            // Settings
            let state = app.state::<SharedSettingsState>();
            settings::initialize(
                app.handle(),
                state.inner(),
                lab,
                #[cfg(feature = "personal")]
                smoke,
            )?;
            shell::sync_close_to_tray_flag(settings::close_to_tray_enabled(state.inner()));
            if !isolated {
                if let Err(error) = shell::setup_tray(app.handle()) {
                    eprintln!("tray icon unavailable: {error}");
                }
            }

            // Database
            let data_dir = settings::ensure_data_dir(app.handle())?;
            platforms::safe_write::set_backup_root(data_dir.join("session-backups"));
            let db_path = data_dir.join("memory-forge.db");
            let db_state = DbState::new(db_path.to_string_lossy().as_ref())?;
            {
                let conn = db_state.conn.lock().unwrap();
                database::init_tables(&conn)?;
            }
            let db_state = Arc::new(db_state);
            app.manage(sources::Sources::new(&data_dir, db_state.clone(), isolated)?);
            #[cfg(any(feature = "ssh-lab", feature = "ssh-live"))]
            app.manage(ssh_lab::Backend::desktop(data_dir.clone(), isolated));
            app.manage(db_state);
            #[cfg(feature = "personal")]
            if smoke {
                let view = settings::bootstrap(app.handle(), state.inner())?;
                assert!(view.live_ssh && !view.simulations && view.sources.len() == 1);
                assert!(view.settings.codex_home.is_none() && !view.sources[0].can_edit);
                assert_eq!(view.version, "1.1.0");
                // Normal event-loop exit. Packaging also checks bootstrap output on disk.
                app.handle().exit(0);
            }

            Ok(())
        })
        .on_window_event(|window, event| {
            if matches!(event, tauri::WindowEvent::Destroyed) {
                #[cfg(any(feature = "ssh-lab", feature = "ssh-live"))]
                if window.label() == "main" {
                    window.state::<ssh_lab::Backend>().shutdown();
                }
                window
                    .state::<embedded_terminal::EmbeddedTerminalState>()
                    .stop_all();
            }
            shell::handle_window_event(window, event);
        })
        .invoke_handler(lab::guard(isolated, tauri::generate_handler![
            // Desktop
            app_bootstrap,
            #[cfg(any(feature = "personal", feature = "ssh-lab"))]
            personal::personal_access,
            #[cfg(not(feature = "ssh-live"))]
            sources::simulation::ssh_lab_control,
            #[cfg(any(feature = "ssh-lab", feature = "ssh-live"))]
            ssh_lab::ssh_lab_remote,
            #[cfg(any(feature = "ssh-lab", feature = "ssh-live"))]
            ssh_lab::profiles::ssh_direct_profiles,
            #[cfg(feature = "ssh-lab")]
            ssh_lab::profiles::ssh_inspect_host,
            #[cfg(feature = "ssh-lab")]
            ssh_lab::profiles::ssh_prepare_offline,
            #[cfg(any(feature = "ssh-lab", feature = "ssh-live"))]
            ssh_lab::live::ssh_live_trust,
            #[cfg(any(feature = "ssh-lab", feature = "ssh-live"))]
            ssh_lab::live::ssh_personal_config,
            #[cfg(not(feature = "ssh-live"))]
            sources::ssh_profile_list,
            #[cfg(not(feature = "ssh-live"))]
            sources::ssh_profile_create,
            #[cfg(not(feature = "ssh-live"))]
            sources::ssh_profile_update,
            #[cfg(not(feature = "ssh-live"))]
            sources::ssh_profile_delete,
            app_settings_set,
            app_show_main_window,
            check_update,
            dashboard_summary,
            session_list,
            session_detail,
            session_execution_output,
            session_execution_outputs,
            launch_session_terminal,
            embedded_terminal::start_embedded_terminal,
            embedded_terminal::write_embedded_terminal,
            embedded_terminal::resize_embedded_terminal,
            embedded_terminal::stop_embedded_terminal,
            list_editor_targets,
            open_path_in_editor,
            session_set_alias,
            session_toggle_flag,
            session_batch_set_flag,
            #[cfg(all(windows, any(feature = "ssh-lab", feature = "personal")))]
            session_local_probe,
            session_edit_message,
            session_erase_tool_call,
            session_erase_messages,
            session_turn_plan,
            session_delete_turns,
            session_edit_log,
            session_delete_edit_log,
            session_clear_edit_logs,
            session_restore_message,
            codex_export_copy,
            session_export_raw_jsonl,
            session_export_markdown,
            session_export_selection,
            session_probe_jsonl_import,
            session_import_raw_jsonl,
            // Prompts
            prompt_list,
            prompt_create,
            prompt_update,
            prompt_delete,
            prompt_use,
            prompt_export,
            prompt_import,
        ]))
        .run(context)
        .expect("error while running tauri application");
}
