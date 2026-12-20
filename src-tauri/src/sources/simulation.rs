//! Synthetic, process-local SSH UI exercises. This module has no network,
//! shell, SSH configuration or transport API. Inputs select a stored UUID only.
use super::{Entry, Profile, ProfileInput, SourceInfo, Sources};
use crate::{
    database::{init_tables, DbState},
    lab::Lab,
};
use serde::Deserialize;
use std::{
    collections::HashMap,
    sync::{Arc, Mutex, MutexGuard},
};

#[derive(Deserialize, Clone, Copy, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Action {
    Test,
    Connect,
    Disconnect,
}

#[derive(Deserialize, Clone, Copy)]
#[serde(rename_all = "camelCase")]
pub(crate) enum Scenario {
    Success,
    Authentication,
    Timeout,
    Interrupted,
}

#[derive(Default)]
pub(super) struct Simulations(Mutex<HashMap<String, Entry>>);

impl Simulations {
    fn lock(&self) -> Result<MutexGuard<'_, HashMap<String, Entry>>, String> {
        self.0.lock().map_err(|_| "SSH_LAB_UNAVAILABLE".into())
    }
}

impl Sources {
    pub(super) fn ssh_catalog(&self) -> Result<Vec<SourceInfo>, String> {
        let active = self.simulations.lock()?;
        let profiles = self.store()?.list()?;
        Ok(profiles
            .into_iter()
            .map(|profile| {
                let connected = active.contains_key(&profile.id);
                let mut info = SourceInfo::offline(profile);
                info.can_browse = connected;
                info.can_manage_metadata = connected;
                info
            })
            .collect())
    }

    pub(super) fn simulation_entry(&self, id: &str, command: &str) -> Result<Entry, String> {
        let active = self.simulations.lock()?;
        let profile = self
            .store()?
            .list()?
            .into_iter()
            .find(|p| p.id == id)
            .ok_or("Unknown session source")?;
        if let Some(entry) = active.get(id) {
            return Ok(entry.clone());
        }
        SourceInfo::offline(profile).authorize(command)?;
        Err("SSH_NOT_CONNECTED".into())
    }

    pub(super) fn update_profile(
        &self,
        id: &str,
        revision: i64,
        input: ProfileInput,
    ) -> Result<Profile, String> {
        let mut active = self.simulations.lock()?;
        let profile = self.store()?.save(Some((id, revision)), input)?;
        if profile.id != id {
            active.remove(id);
        }
        Ok(profile)
    }

    pub(super) fn delete_profile(&self, id: &str, revision: i64) -> Result<(), String> {
        let mut active = self.simulations.lock()?;
        self.store()?.delete(id, revision)?;
        active.remove(id);
        Ok(())
    }

    pub(super) fn simulate(
        &self,
        id: &str,
        revision: i64,
        action: Action,
        scenario: Scenario,
    ) -> Result<(), String> {
        let mut active = self.simulations.lock()?;
        let store = self.store()?;
        let profile = store
            .list()?
            .into_iter()
            .find(|p| p.id == id && p.revision == revision)
            .ok_or("SSH_PROFILE_CONFLICT")?;
        if action == Action::Disconnect {
            active.remove(id);
            return Ok(());
        }
        match scenario {
            Scenario::Authentication => return Err("SSH_LAB_AUTH".into()),
            Scenario::Timeout => return Err("SSH_LAB_TIMEOUT".into()),
            Scenario::Interrupted => {
                if action == Action::Connect {
                    active.remove(id);
                }
                return Err("SSH_LAB_INTERRUPTED".into());
            }
            Scenario::Success => {}
        }
        if action == Action::Test || active.contains_key(id) {
            return Ok(());
        }

        // This path comes exclusively from the validated local registry. The
        // configured Linux home and alias never participate in fixture I/O.
        let root = store.simulation_root(&profile);
        let mut info = SourceInfo::offline(profile);
        info.can_browse = true;
        info.can_manage_metadata = true;
        info.label = format!("Demo {}", &info.id[4..12]);
        let lab = Lab::mock(&root, info.clone()).map_err(|_| "SSH_LAB_UNAVAILABLE")?;
        let db = DbState::new(":memory:").map_err(|_| "SSH_LAB_UNAVAILABLE")?;
        init_tables(&*db.conn.lock().map_err(|_| "SSH_LAB_UNAVAILABLE")?)
            .map_err(|_| "SSH_LAB_UNAVAILABLE")?;
        active.insert(
            info.id.clone(),
            Entry {
                info,
                db: Arc::new(db),
                lab: Some(lab),
            },
        );
        Ok(())
    }
}

#[tauri::command]
pub(crate) fn ssh_lab_control(
    sources: tauri::State<'_, Sources>,
    id: String,
    revision: i64,
    action: Action,
    scenario: Scenario,
) -> Result<(), String> {
    sources.simulate(&id, revision, action, scenario)
}
