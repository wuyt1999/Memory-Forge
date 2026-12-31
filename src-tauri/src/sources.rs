//! Resolve each IPC request independently. There is no process-wide active host.
mod profiles;
pub(crate) mod simulation;
use crate::database::{init_tables, DbState};
use crate::lab::Lab;
use crate::settings::{AppSettings, SharedSettingsState};
use profiles::{Profile, ProfileInput, Store};
use serde::Serialize;
use serde_json::Value;
use std::path::Path;
use std::sync::Arc;
use tauri::ipc::{CommandArg, CommandItem, InvokeBody, InvokeError};

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SourceInfo {
    pub id: String,
    pub kind: &'static str,
    pub label: String,
    pub can_browse: bool,
    pub can_manage_metadata: bool,
    pub can_edit: bool,
    pub local_tools: bool,
}

fn builtins(isolated: bool) -> Vec<SourceInfo> {
    let mut sources = vec![SourceInfo {
        id: "local".into(),
        kind: "local",
        label: String::new(),
        can_browse: true,
        can_manage_metadata: true,
        can_edit: true,
        local_tools: !isolated,
    }];
    if crate::lab::simulations(isolated) {
        for (id, label, can_edit) in [("mock-a", "A", true), ("mock-b", "B", false)] {
            sources.push(SourceInfo {
                id: id.into(),
                label: label.into(),
                can_browse: true,
                can_manage_metadata: true,
                kind: "mock",
                can_edit,
                local_tools: false,
            });
        }
    }
    sources
}

impl SourceInfo {
    fn offline(profile: Profile) -> Self {
        Self {
            id: profile.id,
            kind: "ssh",
            label: profile.config.label,
            can_browse: false,
            can_manage_metadata: false,
            can_edit: false,
            local_tools: false,
        }
    }

    fn authorize(&self, command: &str) -> Result<(), String> {
        if self.kind == "local" {
            return Ok(());
        }
        match command {
            "dashboard_summary" | "session_list" | "session_detail" | "session_edit_log"
                if self.can_browse =>
            {
                Ok(())
            }
            "session_toggle_flag" | "session_batch_set_flag" | "session_set_alias"
                if self.can_manage_metadata =>
            {
                Ok(())
            }
            "session_edit_message"
            | "session_erase_messages"
            | "session_turn_plan"
            | "session_delete_turns"
            | "session_restore_message"
            | "session_delete_edit_log"
            | "session_clear_edit_logs"
                if self.can_edit =>
            {
                Ok(())
            }
            "dashboard_summary" | "session_list" | "session_detail" | "session_edit_log" => {
                Err("SSH_NOT_CONNECTED".into())
            }
            _ => Err(format!("Source {} does not allow {command}", self.id)),
        }
    }
}

#[derive(Clone)]
struct Entry {
    info: SourceInfo,
    db: Arc<DbState>,
    lab: Option<Lab>,
}

pub struct Sources {
    #[cfg(any(feature = "personal", feature = "ssh-lab"))]
    personal: crate::personal::Catalog,
    entries: Vec<Entry>,
    simulations: simulation::Simulations,
    profiles: Option<Store>,
}

pub struct SessionSource {
    pub db: Arc<DbState>,
    pub settings: AppSettings,
}

impl Sources {
    pub fn new(data_dir: &Path, local: Arc<DbState>, isolated: bool) -> Result<Self, String> {
        let mut entries = Vec::new();
        for info in builtins(isolated) {
            let (db, lab) = if info.kind == "local" {
                (Arc::clone(&local), None)
            } else {
                // Never construct a filesystem path from a client-supplied source ID.
                let root = data_dir.join(&info.id);
                let lab = Lab::mock(&root, info.clone())?;
                let db = DbState::new(&root.join("memory-forge.db").to_string_lossy())?;
                init_tables(&*db.conn.lock().map_err(|e| e.to_string())?)
                    .map_err(|e| e.to_string())?;
                (Arc::new(db), Some(lab))
            };
            entries.push(Entry { info, db, lab });
        }
        Ok(Self {
            entries,
            #[cfg(any(feature = "personal", feature = "ssh-lab"))]
            personal: Default::default(),
            simulations: simulation::Simulations::default(),
            profiles: crate::lab::simulations(isolated).then(|| Store::new(data_dir.join("remote"))),
        })
    }

    fn store(&self) -> Result<&Store, String> {
        self.profiles
            .as_ref()
            .ok_or_else(|| "SSH_PROFILES_DISABLED".into())
    }

    pub fn catalog(&self) -> (Vec<SourceInfo>, bool) {
        let mut sources: Vec<_> = self.entries.iter().map(|e| e.info.clone()).collect();
        if self.profiles.is_some() {
            match self.ssh_catalog() {
                Ok(profiles) => sources.extend(profiles),
                Err(_) => return (sources, true),
            }
        }
        (sources, false)
    }

    fn resolve(
        &self,
        command: &str,
        args: &Value,
        mut settings: AppSettings,
    ) -> Result<SessionSource, String> {
        // Unscoped calls are kept for the original local desktop client only.
        let id = match args.get("sourceId") {
            None => "local",
            Some(value) => value.as_str().ok_or("Invalid source ID")?,
        };
        #[cfg(feature = "personal")]
        if id != "local" {
            return Err("Unknown personal source".into());
        }
        #[cfg(feature = "ssh-lab")]
        if id == crate::personal::DEV_LOCAL {
            let base = &self.entries.first().ok_or("Missing local source")?.db;
            let data_dir = Path::new(&base.db_path).parent().ok_or("Missing Dev directory")?;
            let mut scoped = crate::personal::dev_settings(&settings, data_dir)?;
            let db = self.personal.resolve(command, args, &mut scoped, base.clone())?;
            return Ok(SessionSource { db, settings: scoped });
        }
        #[cfg(feature = "ssh-lab")]
        {
            if id == "local" && self.profiles.is_some() && settings.lab.is_none() {
                return Err("Missing Dev fixtures".into());
            }
            settings.local_access = None;
        }
        let simulated;
        let entry = if id.starts_with("ssh-") {
            simulated = self.simulation_entry(id, command)?;
            &simulated
        } else {
            self.entries
                .iter()
                .find(|e| e.info.id == id)
                .ok_or("Unknown session source")?
        };
        entry.info.authorize(command)?;
        if let Some(lab) = &entry.lab {
            settings = lab.settings(&settings);
        }
        if let Some(lab) = &settings.lab {
            if args.get("platform").is_some_and(|v| v != "codex") {
                return Err("Only Codex is enabled in the lab".into());
            }
            if let Some(key) = args.get("sessionKey") {
                lab.check_key(key.as_str().ok_or("Invalid session key")?)?;
            }
            if let Some(keys) = args.get("sessionKeys").and_then(Value::as_array) {
                for key in keys {
                    lab.check_key(key.as_str().ok_or("Invalid session key")?)?;
                }
            }
        }
        #[cfg(feature = "personal")]
        let db = self.personal.resolve(command, args, &mut settings, entry.db.clone())?;
        #[cfg(not(feature = "personal"))]
        let db = entry.db.clone();
        Ok(SessionSource {
            db,
            settings,
        })
    }
}

// Tauri extracts the immutable source binding before dispatching the command.
// A switch in another tab cannot redirect a queued request or background job.
impl<'a, R: tauri::Runtime> CommandArg<'a, R> for SessionSource {
    fn from_command(item: CommandItem<'a, R>) -> Result<Self, InvokeError> {
        let state = item.message.state_ref();
        let registry = state
            .try_get::<Sources>()
            .ok_or("Session sources unavailable")?;
        let shared = state
            .try_get::<SharedSettingsState>()
            .ok_or("Settings unavailable")?;
        let settings = shared.settings.lock().map_err(|e| e.to_string())?.clone();
        match item.message.payload() {
            InvokeBody::Json(args) => registry
                .resolve(item.name, args, settings)
                .map_err(Into::into),
            _ => Err("Expected a JSON session request".into()),
        }
    }
}

// Profile management is application-scoped. It never dispatches a session request.
#[tauri::command]
pub(crate) fn ssh_profile_list(sources: tauri::State<'_, Sources>) -> Result<Vec<Profile>, String> {
    sources.store()?.list()
}

#[tauri::command]
pub(crate) fn ssh_profile_create(
    sources: tauri::State<'_, Sources>,
    input: ProfileInput,
) -> Result<Profile, String> {
    sources.store()?.save(None, input)
}

#[tauri::command]
pub(crate) fn ssh_profile_update(
    sources: tauri::State<'_, Sources>,
    id: String,
    revision: i64,
    input: ProfileInput,
) -> Result<Profile, String> {
    sources.update_profile(&id, revision, input)
}

#[tauri::command]
pub(crate) fn ssh_profile_delete(
    sources: tauri::State<'_, Sources>,
    id: String,
    revision: i64,
) -> Result<(), String> {
    sources.delete_profile(&id, revision)
}

#[cfg(test)]
mod tests;

#[cfg(all(test, feature = "ssh-live"))]
#[test]
fn candidate_catalog_keeps_only_isolated_local_data() {
    let sources = builtins(true);
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].kind, "local");
    assert!(!sources[0].local_tools);
}
