//! Development builds must never resolve a platform's normal home directory.
use std::fs;
use std::path::{Path, PathBuf};

use crate::settings::AppSettings;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Profile {
    Dev,
    SshLab,
    Candidate,
    Personal,
}

#[cfg(all(feature = "ssh-live", feature = "lab-standalone"))]
compile_error!("Candidate and laboratory builds are mutually exclusive");

pub(crate) fn live_ssh(isolated: bool) -> bool {
    cfg!(windows) && (cfg!(feature = "ssh-live") || (isolated && cfg!(feature = "ssh-lab")))
}

pub(crate) fn simulations(isolated: bool) -> bool {
    isolated && !cfg!(feature = "ssh-live")
}

pub(crate) const PROFILE: Profile = if cfg!(feature = "personal") {
    Profile::Personal
} else if cfg!(feature = "ssh-live") {
    Profile::Candidate
} else if cfg!(feature = "ssh-lab") {
    Profile::SshLab
} else {
    Profile::Dev
};

impl Profile {
    fn identifier(self) -> &'static str {
        match self {
            Self::Dev => "dev.memoryforge.lab",
            Self::SshLab => "dev.memoryforge.sshlab",
            Self::Candidate => "dev.memoryforge.candidate",
            Self::Personal => "io.yutian.memoryforge",
        }
    }

    pub(crate) fn title(self) -> &'static str {
        match self {
            Self::Dev => "Memory Forge Debug",
            Self::SshLab => "Memory Forge Dev",
            Self::Candidate => "Memory Forge Candidate",
            Self::Personal => "Memory Forge",
        }
    }

    fn fixtures(self) -> &'static str {
        match self {
            Self::Dev => ".memory-forge-lab-v1",
            Self::SshLab => ".memory-forge-ssh-lab-v1",
            Self::Candidate => "fixtures",
            Self::Personal => "unused",
        }
    }

    fn matches(self, identifier: &str, name: Option<&str>) -> bool {
        identifier == self.identifier() && name == Some(self.title())
    }

    #[cfg(any(feature = "lab-standalone", feature = "ssh-live", test))]
    pub(crate) fn verify_arg(self) -> &'static str {
        match self {
            Self::Dev => "--verify-lab",
            Self::SshLab => "--verify-ssh-lab",
            Self::Candidate => "--verify-candidate",
            Self::Personal => "--verify-personal",
        }
    }
}

// Stable virtual key for both the embedded preview and its private editable copy.
const PACKED_FILE: &str = "observatory.jsonl.zst";
pub(crate) const PACKED_SAMPLE: &str = "mf-lab:observatory.jsonl.zst";
const FILES: [&str; 2] = ["garden.jsonl", "library.jsonl"];
const INVALID: &str =
    "Invalid lab fixtures. Expected the two lab:init sessions and optional synthetic Zstd fixture";

#[derive(Clone, Debug)]
pub struct Lab {
    pub home: PathBuf,
    pub mock_info: Option<crate::sources::SourceInfo>,
}

impl Lab {
    pub fn for_launch(identifier: &str, name: Option<&str>) -> Result<Option<Self>, String> {
        if identifier == Profile::Personal.identifier() && PROFILE != Profile::Personal {
            return Err("Personal identity requires a personal build".into());
        }
        if cfg!(all(
            feature = "custom-protocol",
            not(any(feature = "lab-standalone", feature = "ssh-live")),
            not(debug_assertions)
        )) && [Profile::Dev, Profile::SshLab, Profile::Candidate]
            .iter()
            .all(|p| identifier != p.identifier() && name != Some(p.title()))
        {
            return Ok(None);
        }
        if !PROFILE.matches(identifier, name) {
            return Err("Build and isolated application identity do not match".into());
        }
        #[cfg(windows)]
        if std::env::var_os("WEBVIEW2_USER_DATA_FOLDER").is_some() {
            return Err("Remove WEBVIEW2_USER_DATA_FOLDER from the lab process".into());
        }
        for base in [dirs::config_dir(), dirs::data_dir(), dirs::data_local_dir()] {
            check_profile(
                &base
                    .ok_or("Cannot locate development storage")?
                    .join(PROFILE.identifier()),
            )?;
        }
        #[cfg(feature = "personal")]
        return Ok(None);
        #[cfg(not(feature = "personal"))]
        Self::fixtures_for_launch()
    }

    #[cfg(not(feature = "personal"))]
    fn fixtures_for_launch() -> Result<Option<Self>, String> {
        // P9.1 only accepts a build-bound, disposable fixture directory.
        #[cfg(feature = "ssh-live")]
        let home = {
            let root = PathBuf::from(env!("MF_CANDIDATE_ROOT"));
            if root.parent() != Some(std::env::temp_dir().as_path())
                || !root.file_name().is_some_and(|n| n.to_string_lossy().starts_with("mf-p91-"))
            {
                return Err(INVALID.into());
            }
            plain_metadata(&root)?;
            root
        };
        #[cfg(not(feature = "ssh-live"))]
        let home = dirs::home_dir().ok_or("No user home for lab fixtures")?;
        let lab = Self {
            home: home.join(PROFILE.fixtures()),
            mock_info: None,
        };
        lab.validate()?;
        lab.seed_packed()?;
        Ok(Some(lab))
    }

    pub fn mock(root: &Path, info: crate::sources::SourceInfo) -> Result<Self, String> {
        check_profile(root)?;
        let home = root.join("fixtures");
        match fs::create_dir(root) {
            Ok(()) => {
                fs::create_dir(&home).map_err(|e| e.to_string())?;
                let sessions = home.join("sessions");
                fs::create_dir(&sessions).map_err(|e| e.to_string())?;
                for name in FILES {
                    let project = name.trim_end_matches(".jsonl");
                    let rows = [
                        serde_json::json!({"type":"session_meta","payload":{
                            "id": format!("lab-{project}"), "cwd": format!("/lab/{project}")
                        }}),
                        serde_json::json!({"type":"event_msg","payload":{
                            "type":"user_message", "message": format!("[{}] {project} · 测试会话", info.label)
                        }}),
                        serde_json::json!({"type":"event_msg","payload":{
                            "type":"agent_message", "message": format!("Mock {} / {project} / 示例回复", info.label)
                        }}),
                    ];
                    let text = rows
                        .iter()
                        .map(ToString::to_string)
                        .collect::<Vec<_>>()
                        .join("\n")
                        + "\n";
                    use std::io::Write;
                    fs::OpenOptions::new()
                        .write(true)
                        .create_new(true)
                        .open(sessions.join(name))
                        .and_then(|mut f| f.write_all(text.as_bytes()))
                        .map_err(|e| e.to_string())?;
                }
            }
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.to_string()),
        }
        let lab = Self {
            home,
            mock_info: Some(info),
        };
        lab.validate()?;
        Ok(lab)
    }

    pub fn key(&self, path: &Path) -> String {
        if self.mock_info.is_none() && (path == Path::new(PACKED_SAMPLE) || path == self.packed_path()) {
            return PACKED_SAMPLE.into();
        }
        if self.mock_info.is_some() {
            // Both hosts intentionally expose the very same logical keys.
            format!(
                "sessions/{}",
                path.file_name().unwrap_or_default().to_string_lossy()
            )
        } else {
            crate::platforms::codex::encode_path_key(path)
        }
    }

    pub fn settings(&self, saved: &AppSettings) -> AppSettings {
        // Only appearance settings survive a restart. Paths never come from JSON.
        AppSettings {
            lab: Some(self.clone()),
            theme: saved.theme.clone(),
            locale: saved.locale.clone(),
            reduce_motion: saved.reduce_motion,
            fold_codex_replies: saved.fold_codex_replies,
            hide_untitled_remote: saved.hide_untitled_remote,
            hide_empty_sessions: saved.hide_empty_sessions,
            close_to_tray_on_close: false,
            visible_platforms: vec!["codex".into()],
            navigation_items: Some(vec!["codex".into()]),
            codex_home: Some(self.home.to_string_lossy().into_owned()),
            ..Default::default()
        }
    }

    fn packed_path(&self) -> PathBuf {
        self.home.join("sessions").join(PACKED_FILE)
    }

    fn seed_packed(&self) -> Result<(), String> {
        use std::io::Write;
        self.validate()?;
        let path = self.packed_path();
        if self.mock_info.is_none() && !path.try_exists().map_err(|_| INVALID)? {
            let raw = include_bytes!("platforms/codex/observatory.jsonl");
            let packed = zstd::stream::encode_all(&raw[..], 3).map_err(|e| e.to_string())?;
            let mut file = fs::File::create_new(path).map_err(|e| e.to_string())?;
            file.write_all(&packed).and_then(|_| file.sync_all()).map_err(|e| e.to_string())?;
        }
        self.validate()
    }

    pub fn validate(&self) -> Result<(), String> {
        if self.mock_info.is_some() {
            plain_metadata(self.home.parent().ok_or(INVALID)?)?;
        }
        let sessions = self.home.join("sessions");
        check_directory(&self.home, &["sessions"])?;
        let mut names = FILES.to_vec();
        if self.mock_info.is_none() && self.packed_path().symlink_metadata().is_ok() {
            names.push(PACKED_FILE);
        }
        check_directory(&sessions, &names)?;
        for name in names {
            let path = sessions.join(name);
            let meta = plain_metadata(&path)?;
            if !meta.is_file() || meta.len() == 0 {
                return Err(INVALID.into());
            }
            check_links(&path, &meta)?;
        }
        Ok(())
    }

    pub fn session_files(&self) -> Vec<PathBuf> {
        let mut files: Vec<_> = FILES
            .iter()
            .map(|name| self.home.join("sessions").join(name))
            .collect();
        if self.mock_info.is_none() {
            files.push(if self.packed_path().exists() { self.packed_path() } else { PathBuf::from(PACKED_SAMPLE) });
        }
        files
    }

    pub fn check_key(&self, key: &str) -> Result<(), String> {
        self.resolve_path(key).map(|_| ())
    }

    pub fn resolve_path(&self, key: &str) -> Result<PathBuf, String> {
        self.validate()?;
        self.session_files()
            .into_iter()
            .find(|p| self.key(p) == key)
            .ok_or_else(|| "Session outside the development fixtures".into())
    }
}

pub(crate) fn check_links(_path: &Path, _meta: &fs::Metadata) -> Result<(), String> {
    #[cfg(unix)]
    let links = std::os::unix::fs::MetadataExt::nlink(_meta);
    #[cfg(windows)]
    let links = fs::File::open(_path)
        .and_then(|file| winapi_util::file::information(&file))
        .map_err(|e| e.to_string())?
        .number_of_links();
    #[cfg(any(unix, windows))]
    if links != 1 {
        return Err("Hard links are not allowed in lab profiles".into());
    }
    Ok(())
}

// Check existing app storage before Tauri initializes WebView or window-state.
pub(crate) fn check_profile(root: &Path) -> Result<(), String> {
    const UNSAFE: &str = "Unexpected file or link in the development profile";
    match fs::symlink_metadata(root) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        _ if !plain_metadata(root)?.is_dir() => return Err(UNSAFE.into()),
        _ => {}
    }
    for entry in fs::read_dir(root).map_err(|e| e.to_string())? {
        let path = entry.map_err(|e| e.to_string())?.path();
        let meta = plain_metadata(&path).map_err(|_| UNSAFE.to_string())?;
        if meta.is_file() {
            check_links(&path, &meta)?;
        } else if !meta.is_dir() {
            return Err(UNSAFE.into());
        }
        if path
            .file_name()
            .is_some_and(|name| name == "session-backups")
        {
            check_profile(&path)?;
        }
    }
    Ok(())
}

pub(crate) fn plain_metadata(path: &Path) -> Result<fs::Metadata, String> {
    let meta = fs::symlink_metadata(path).map_err(|e| format!("{INVALID} ({e})"))?;
    if meta.is_symlink() {
        return Err(INVALID.into());
    }
    #[cfg(windows)]
    if std::os::windows::fs::MetadataExt::file_attributes(&meta) & 0x400 != 0 {
        // FILE_ATTRIBUTE_REPARSE_POINT includes directory junctions.
        return Err(INVALID.into());
    }
    Ok(meta)
}

fn check_directory(path: &Path, expected: &[&str]) -> Result<(), String> {
    if !plain_metadata(path)?.is_dir() {
        return Err(INVALID.into());
    }
    let mut count = 0;
    for entry in fs::read_dir(path).map_err(|e| e.to_string())? {
        let name = entry.map_err(|e| e.to_string())?.file_name();
        if !expected.iter().any(|s| name == *s) {
            return Err(INVALID.into());
        }
        count += 1;
    }
    if count != expected.len() {
        return Err(INVALID.into());
    }
    Ok(())
}

pub fn check_target(settings: &AppSettings, key: &str, target: &str) -> Result<(), String> {
    if let Some(lab) = &settings.lab {
        lab.check_key(key)?;
        if target.split_once("::").map(|(path, _)| path) != Some(key) {
            return Err("Lab edit target does not belong to the selected session".into());
        }
    }
    Ok(())
}

fn allowed(command: &str) -> bool {
    match command {
        "session_local_probe" => return cfg!(all(windows, any(feature = "ssh-lab", feature = "personal"))),
        "personal_access" => return cfg!(any(feature = "personal", feature = "ssh-lab")),
        "ssh_lab_remote" | "ssh_direct_profiles" | "ssh_live_trust" | "ssh_personal_config" => {
            return live_ssh(true);
        }
        "ssh_lab_control" | "ssh_profile_list" | "ssh_profile_create" | "ssh_profile_update"
        | "ssh_profile_delete" => return simulations(true),
        "ssh_inspect_host" | "ssh_prepare_offline" => return cfg!(feature = "ssh-lab"),
        _ => {}
    }
    matches!(
        command,
        "app_bootstrap"
            | "app_settings_set"
            | "app_show_main_window"
            | "dashboard_summary"
            | "session_list"
            | "session_detail"
            | "codex_export_copy"
            | "session_export_selection"
            | "session_set_alias"
            | "session_toggle_flag"
            | "session_batch_set_flag"
            | "session_edit_message"
            | "session_erase_messages"
            | "session_turn_plan"
            | "session_delete_turns"
            | "session_edit_log"
            | "session_delete_edit_log"
            | "session_clear_edit_logs"
            | "session_restore_message"
            | "prompt_list"
            | "prompt_create"
            | "prompt_update"
            | "prompt_delete"
            | "prompt_use"
    )
}

pub fn guard<R: tauri::Runtime>(
    isolated: bool,
    handler: impl Fn(tauri::ipc::Invoke<R>) -> bool,
) -> impl Fn(tauri::ipc::Invoke<R>) -> bool {
    move |invoke| {
        if isolated && !allowed(invoke.message.command()) {
            invoke.resolver.reject("Command disabled in lab profiles");
            return true;
        }
        handler(invoke)
    }
}

#[cfg(test)]
mod tests;
