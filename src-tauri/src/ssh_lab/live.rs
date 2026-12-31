//! Trust is selected in the profile editor. Recheck the plan and keys before dispatch.
use super::{
    process,
    protocol::{DynamicPlan, Mode, TrustControl},
    Action, Backend, Result, Value,
};
use base64::{engine::general_purpose::STANDARD_NO_PAD, Engine};
use tokio::sync::{mpsc, oneshot};

impl Backend {
    pub(super) async fn control(
        &self,
        mut plan: DynamicPlan,
        control: TrustControl,
    ) -> Result<Value> {
        if !self.enabled {
            return Err("SSH_LAB_DISABLED");
        }
        if self
            .profiles
            .dynamic_plan(&plan.source, plan.revision as i64)?
            != plan
        {
            return Err("SSH_STALE_CONNECTION");
        }
        if self.active.lock().map_err(|_| "SSH_INTERNAL")?.is_some() {
            return Err("SSH_BUSY");
        }
        plan.live.as_mut().ok_or("SSH_INVALID_REQUEST")?.control = Some(control);
        if cfg!(feature = "ssh-live") && !plan.live_only() {
            return Err("SSH_INVALID_REQUEST");
        }
        let (jobs, rx) = mpsc::channel(1);
        let (tx, reply) = oneshot::channel();
        jobs.try_send((
            Action::Test {
                b: None,
                mode: Mode::Sftp,
                execute: false,
            },
            tx,
            None,
        ))
        .map_err(|_| "SSH_INTERNAL")?;
        drop(jobs);
        process::run(
            self.dir.clone(),
            Some(plan),
            rx,
            #[cfg(test)]
            self.fixture,
        )
        .await;
        let result = reply.await.map_err(|_| "SSH_WORKER_CLOSED")??;
        match result.error.as_deref() {
            None => Ok(result.data),
            Some("HostUnknown") => Err("SSH_TRUST_UNKNOWN"),
            Some("TrustRevoked") => Err("SSH_TRUST_REVOKED"),
            Some("TrustUnsupported") => Err("SSH_TRUST_UNSUPPORTED"),
            Some("PublicMissing") => Err("SSH_PUBLIC_MISSING"),
            Some("Limit") => Err("SSH_TRUST_LIMIT"),
            Some("HostKeyChanged") => Err("SSH_TRUST_CONFLICT"),
            Some("LabInactive") => Err("LabInactive"),
            Some("Authentication") => Err("SSH_AUTH"),
            Some("UnsafePath") => Err("SSH_FILE_POLICY"),
            _ => Err("SSH_TRUST_INVALID"),
        }
    }
}

#[tauri::command]
pub(crate) async fn ssh_live_trust(
    backend: tauri::State<'_, Backend>,
    id: String,
    revision: i64,
    control: TrustControl,
) -> Result<Value> {
    if !super::profiles::valid_id(&id) {
        return Err("SSH_INVALID_REQUEST");
    }
    let plan = backend
        .profiles
        .dynamic_plan(&id.replacen("ssh-direct-", "ssh-live-", 1), revision)?;
    validate_trust(&plan, &control)?;
    backend.control(plan, control).await
}

pub(super) fn validate_trust(plan: &DynamicPlan, control: &TrustControl) -> Result<()> {
    if plan.live.is_none() {
        return Err("SSH_INVALID_REQUEST");
    }
    match control {
        TrustControl::Discover {} | TrustControl::ConfirmLocal { .. } => {
            if plan
                .live
                .as_ref()
                .and_then(|t| t.identity.as_deref())
                .is_some_and(|i| i == super::protocol::LAB_A_IDENTITY)
            {
                return Err("SSH_PLAN_KEY");
            }
            if let TrustControl::ConfirmLocal { host, user } = &control {
                for value in [host, user] {
                    let encoded = value.strip_prefix("SHA256:").ok_or("SSH_TRUST_INVALID")?;
                    if encoded.len() != 43 || STANDARD_NO_PAD.decode(encoded).is_err() {
                        return Err("SSH_TRUST_INVALID");
                    }
                }
                if host == user {
                    return Err("SSH_TRUST_INVALID");
                }
            }
        }
        TrustControl::LabKeys {}
            if plan.live.as_ref().and_then(|l| l.identity.as_deref())
                != Some(super::protocol::LAB_A_IDENTITY) =>
        {
            return Err("SSH_INVALID_REQUEST")
        }
        TrustControl::LabKeys {} | TrustControl::Inspect {} => {}
        TrustControl::Revoke { epoch } => {
            epoch.parse::<i64>().map_err(|_| "SSH_INVALID_REQUEST")?;
        }
        TrustControl::Confirm { host, public } => {
            // Ordinary profiles must confirm fingerprints rediscovered by the worker.
            if plan.live.as_ref().and_then(|t| t.identity.as_deref())
                != Some(super::protocol::LAB_A_IDENTITY)
            {
                return Err("SSH_INVALID_REQUEST");
            }
            if public.len() > 1022 || public.chars().any(char::is_control) {
                return Err("SSH_TRUST_INVALID");
            }
            let parts: Vec<_> = public.splitn(3, ' ').take(2).collect();
            let host = super::known_hosts::key_hash(host).map_err(|_| "SSH_TRUST_INVALID")?;
            let user = super::known_hosts::key_hash(&parts.join(" "))
                .map_err(|_| "SSH_TRUST_INVALID")?;
            if host == user {
                return Err("SSH_TRUST_INVALID");
            }
        }
    }
    Ok(())
}

// Preserve directive boundaries and line numbers for the static parser. Never
// forward comments or arguments to unknown, proxy or executable directives.
fn config_snapshot(text: &str) -> Result<String> {
    let mut output = String::new();
    for line in text.trim_start_matches('\u{feff}').lines() {
        let line = line.trim_start_matches([' ', '\t']);
        let key = line
            .split([' ', '\t', '='])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        if line.len() > 4096 || line.chars().any(|c| c.is_control() && c != '\t') {
            return Err("SSH_CONFIG_INVALID");
        }
        if line.is_empty() || line.starts_with('#') {
            output.push('\n');
            continue;
        }
        match key.as_str() {
            "host"
            | "hostname"
            | "user"
            | "port"
            | "identityfile"
            | "identitiesonly"
            | "serveraliveinterval"
            | "serveralivecountmax" => {
                if line.contains('#') {
                    return Err("SSH_CONFIG_INVALID");
                }
                output.push_str(line);
            }
            "match" | "include" => return Err("SSH_CONFIG_DYNAMIC"),
            "proxyjump" | "proxycommand" | "localcommand" | "remotecommand"
            | "knownhostscommand" => {
                output.push_str(&key);
                output.push_str(" blocked");
            }
            _ => output.push_str("Unsupported blocked"),
        }
        output.push('\n');
    }
    Ok(output)
}

#[tauri::command]
pub(crate) async fn ssh_personal_config(
    backend: tauri::State<'_, Backend>,
) -> Result<String> {
    use std::{fs, io::Read, path::PathBuf};
    if !backend.enabled {
        return Err("SSH_LAB_DISABLED");
    }
    tauri::async_runtime::spawn_blocking(|| {
        let error = "SSH_CONFIG_FILE";
        let root = PathBuf::from(std::env::var_os("USERPROFILE").ok_or(error)?);
        let path = root.join(".ssh/config");
        if !root.is_absolute() || root.to_string_lossy().starts_with(['\\', '/']) {
            return Err(error);
        }
        for p in path.ancestors().collect::<Vec<_>>().into_iter().rev() {
            let meta = fs::symlink_metadata(p).map_err(|_| error)?;
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                if meta.file_attributes() & 0x400 != 0 {
                    return Err(error);
                }
            }
            if meta.is_symlink() || (p == path && !meta.is_file()) {
                return Err(error);
            }
        }
        let mut text = String::new();
        let max = 256 * 1024;
        let file = fs::File::open(path).map_err(|_| error)?;
        #[cfg(windows)]
        if winapi_util::file::information(&file)
            .map_err(|_| error)?
            .number_of_links()
            != 1
        {
            return Err(error);
        }
        file.take(max + 1)
            .read_to_string(&mut text)
            .map_err(|_| error)?;
        if text.len() > max as usize {
            return Err("SSH_CONFIG_LIMIT");
        }
        config_snapshot(&text)
    })
    .await
    .map_err(|_| "SSH_INTERNAL")?
}

#[test]
fn personal_snapshot_retains_unsupported_scopes_without_command_arguments() {
    let config="# note\nHost demo\n HostName demo.invalid\n User demo\nHost other\n ProxyCommand secret-command\n SetEnv secret-value";
    let view = config_snapshot(config).unwrap();
    assert!(view.contains("HostName demo.invalid"));
    assert!(view.contains("proxycommand blocked"));
    assert!(!view.contains("secret") && !view.contains("note"));
    for syntax in [
        "Match exec unsafe",
        "Include more",
        "Host demo\n User name # comment",
    ] {
        assert!(config_snapshot(syntax).is_err());
    }
}
