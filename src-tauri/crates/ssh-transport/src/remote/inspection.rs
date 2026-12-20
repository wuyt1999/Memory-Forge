//! Fixed helper shipped inside the worker. The request never controls code,
//! the SSH command, credentials, home directory or relative path.
use super::*;
use crate::direct::{authorization::Authorized, Frozen};
use serde_json::{json, Value};
use std::{process::Stdio, time::Duration};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const PROGRAM: &[u8] = concat!(
    include_str!("projections.py"),
    "\n",
    include_str!("release.py"),
    "\n",
    include_str!("inspect.py")
)
.as_bytes();
#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    digest: String,
    backups: Vec<String>,
    #[serde(default, rename = "backupTimes", skip_serializing_if = "Option::is_none")]
    backup_times: Option<Vec<u64>>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    revision: Option<WriteRevision>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    compacted: Option<bool>,
}
#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct WriteRevision {
    before: String,
    size: u64,
    modified: u32,
    prefix: String,
}

fn hash(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|c| c.is_ascii_hexdigit())
}
// A probe can never grant a digest or a backup handle.
fn probe_reply(bytes: &[u8]) -> Result<Value> {
    let v: Value = serde_json::from_slice(bytes).map_err(|_| Error::HelperFailed)?;
    if v.get("error").is_some() {
        return Err(receipt(bytes).err().unwrap_or(Error::HelperFailed));
    }
    let valid = match v["status"].as_str() {
        Some("free" | "occupied") => v.as_object().is_some_and(|o| o.len() == 1),
        Some("recent") => {
            v.as_object().is_some_and(|o| o.len() == 2)
                && matches!(v["seconds"].as_u64(), Some(1..=60))
        }
        _ => false,
    };
    valid.then_some(v).ok_or(Error::HelperFailed)
}

#[test]
fn probe_is_bounded_and_never_supplies_write_authority() {
    assert!(probe_reply(br#"{"status":"free"}"#).is_ok());
    assert!(probe_reply(br#"{"status":"occupied"}"#).is_ok());
    assert!(probe_reply(br#"{"status":"recent","seconds":60}"#).is_ok());
    assert!(probe_reply(br#"{"status":"recent","seconds":61}"#).is_err());
    assert!(probe_reply(br#"{"status":"free","digest":"bad"}"#).is_err());
    assert_eq!(probe_reply(br#"{"error":"Changed"}"#), Err(Error::Changed));
}

fn receipt(bytes: &[u8]) -> Result<Value> {
    let v: Value = serde_json::from_slice(bytes).map_err(|_| Error::HelperFailed)?;
    if let Some(e) = v["error"].as_str() {
        return Err(match e {
            "ReleaseUnavailable" => Error::ReleaseUnavailable,
            "ReleaseBusy" => Error::ReleaseBusy,
            "ReleaseRelated" => Error::ReleaseRelated,
            "ReleasePending" => Error::ReleasePending,
            "ReleaseStopped" => Error::ReleaseStopped,
            "Active" => Error::Active,
            "Ambiguous" => Error::Ambiguous,
            "InvalidRecording" => Error::InvalidRecording,
            "Changed" => Error::Changed,
            "Limit" => Error::Limit,
            "SessionOwner" => Error::SessionOwner,
            "DirectoryMode" => Error::DirectoryMode,
            "FileMode" => Error::FileMode,
            "FileLinks" => Error::FileLinks,
            "SessionRoot" => Error::SessionRoot,
            "SessionAccess" => Error::SessionAccess,
            "SessionPath" => Error::SessionPath,
            "ProjectionConflict" => Error::ProjectionConflict,
            "ProjectionPending" => Error::ProjectionPending,
            "SessionUnsupported" => Error::SessionUnsupported,
            "SessionIO" => Error::SessionIO,
            "SessionMetadata" => Error::SessionMetadata,
            "BackupMode" => Error::BackupMode,
            "Denied" => Error::Denied,
            _ => Error::HelperFailed,
        });
    }
    let r: Receipt = serde_json::from_value(v).map_err(|_| Error::HelperFailed)?;
    if !hash(&r.digest) || r.backups.len() > 32 || r.backups.iter().any(|b| !hash(b)) {
        return Err(Error::HelperFailed);
    }
    if r.backup_times.as_ref().is_some_and(|times| {
        times.len() != r.backups.len() || times.iter().any(|ms| *ms > 253_402_300_799_999)
    }) {
        return Err(Error::HelperFailed);
    }
    Ok(json!(r))
}

fn verify_write(data: &Value, before: &str, restore: Option<&str>) -> Result<()> {
    let after = data["digest"].as_str().ok_or(Error::HelperFailed)?;
    if after == before
        || restore.is_some_and(|expected| expected != after)
        || data["backups"] != json!([before])
    {
        return Err(Error::HelperFailed);
    }
    Ok(())
}

// Only a complete proof makes the changed file readable again. Other
// inventory entries retain their order and connection-scoped handles.
fn apply_revision(file: &mut Rollout, data: &Value, request: &Value) -> Result<()> {
    let r: WriteRevision =
        serde_json::from_value(data["revision"].clone()).map_err(|_| Error::HelperFailed)?;
    if !(1..=1024 * 1024 * 1024).contains(&r.size)
        || !hash(&r.before)
        || !hash(&r.prefix)
        || request["digest"].as_str().is_some_and(|s| s != r.before)
    {
        return Err(Error::HelperFailed);
    }
    verify_write(data, &r.before, request["backup"].as_str())?;
    let mut prefix = [0u8; 32];
    for (i, byte) in prefix.iter_mut().enumerate() {
        *byte =
            u8::from_str_radix(&r.prefix[i * 2..i * 2 + 2], 16).map_err(|_| Error::HelperFailed)?;
    }
    file.version = Revision {
        size: r.size,
        modified: r.modified,
    };
    file.prefix = Some((r.size.min(4096) as usize, prefix));
    file.revised = true;
    file.changed = false;
    Ok(())
}

pub enum Change {
    Probe,
    Inspect,
    Edit {
        digest: Option<String>,
        role: String,
        old: String,
        text: String,
        release: bool,
    },
    Restore {
        digest: String,
        backup: String,
    },
}
pub(super) fn signature(role: &str, text: &str) -> [u8; 32] {
    Sha256::new()
        .chain_update(role)
        .chain_update([0])
        .chain_update(text)
        .finalize()
        .into()
}
impl Inventory {
    pub async fn transaction(
        &mut self,
        key: &str,
        change: Change,
        plan: &Frozen,
        grant: &Authorized,
    ) -> Result<Value> {
        if !self.connection.source_id.starts_with("ssh-live-")
            || self
                .connection
                .source_id
                .replacen("ssh-live-", "ssh-direct-", 1)
                != plan.source_id()
        {
            return Err(Error::InvalidBinding);
        }
        let index = *self.by_key.get(key).ok_or(Error::UnknownSession)?;
        let item = self.summary(index).await?;
        let file = &self.files[index];
        if file.changed {
            return Err(Error::Changed);
        }
        if !file.path.ends_with(".jsonl") || file.denied {
            return Err(Error::SessionAccess);
        }
        let (length, prefix) = file.prefix.ok_or(Error::Changed)?;
        let mut request = json!({
            "path":file.path,
            "home":plan.home(),
            "size":file.version.size,
            "mtime":file.version.modified,
            "length":length,
            "prefix":format!("{:x}",sha2::digest::Output::<Sha256>::from(prefix)),
            "thread":item.session_id
        });
        let (shown, ids) = self.displayed.as_ref().ok_or(Error::Changed)?;
        if shown != key {
            return Err(Error::Changed);
        }
        let probing = matches!(change, Change::Probe);
        let modifying = !matches!(change, Change::Inspect | Change::Probe);
        let verified = if probing { None } else { self.checked.take() };
        match change {
            Change::Probe => request["op"] = json!("probe"),
            Change::Inspect => request["op"] = json!("inspect"),
            Change::Edit {
                digest,
                role,
                old,
                text,
                release,
            } => {
                let bound = match digest.as_ref() {
                    Some(expected) => verified.is_some_and(|(k, d, _)| k == key && d == *expected),
                    None => !text.trim().is_empty(),
                };
                if !bound || !ids.contains(&signature(&role, &old)) {
                    return Err(Error::Changed);
                }
                request["op"] = json!("edit");
                request["digest"] = json!(digest);
                request["role"] = json!(role);
                request["release"] = json!(release);
                request["old"] = json!(old);
                request["clear"] = json!(text.is_empty());
                request["text"] = json!(text);
            }
            Change::Restore { digest, backup } => {
                if !verified
                    .is_some_and(|(k, d, list)| k == key && d == digest && list.contains(&backup))
                {
                    return Err(Error::Changed);
                }
                request["op"] = json!("restore");
                request["digest"] = json!(digest);
                request["backup"] = json!(backup);
            }
        }
        if modifying {
            self.cache.invalidate(&file.path).await;
        }
        let mut cmd = grant.session_helper(plan)?;
        let encoded = request.to_string();
        let task = async {
            let mut child = cmd
                .stdin(Stdio::piped())
                .stdout(Stdio::piped())
                .stderr(Stdio::null())
                .kill_on_drop(true)
                .spawn()
                .map_err(|_| Error::Launch)?;
            let mut input = child.stdin.take().ok_or(Error::Launch)?;
            let mut output = child.stdout.take().ok_or(Error::Launch)?.take(8193);
            let mut data = Vec::new();
            let send = async move {
                input
                    .write_all(format!("{}\n", PROGRAM.len()).as_bytes())
                    .await?;
                input.write_all(PROGRAM).await?;
                input.write_all(encoded.as_bytes()).await?;
                drop(input);
                Ok::<(), std::io::Error>(())
            };
            tokio::try_join!(send, output.read_to_end(&mut data))
                .map_err(|_| Error::HelperFailed)?;
            if data.len() > 8192
                || !child
                    .wait()
                    .await
                    .map_err(|_| Error::HelperFailed)?
                    .success()
            {
                return Err(Error::HelperFailed);
            }
            if probing {
                probe_reply(&data)
            } else {
                receipt(&data)
            }
        };
        let seconds = if request["release"] == true { 165 } else { 90 };
        let outcome = tokio::time::timeout(Duration::from_secs(seconds), task)
            .await
            .unwrap_or(Err(Error::Timeout));
        // A refusal before mutation leaves the visible revision usable. A lost
        // acknowledgement must never be treated as a safe retry.
        if modifying
            && !matches!(
                outcome,
                Err(Error::ReleaseUnavailable
                    | Error::ReleaseBusy
                    | Error::ReleaseRelated
                    | Error::Active
                    | Error::Ambiguous
                    | Error::SessionRoot
                    | Error::DirectoryMode
                    | Error::FileMode
                    | Error::SessionOwner
                    | Error::ProjectionConflict
                    | Error::SessionMetadata
                    | Error::BackupMode
                    | Error::InvalidRecording
                    | Error::Limit)
            )
        {
            self.files[index].changed = true;
            self.displayed = None;
            self.summaries.remove(&index);
            for cursor in &mut self.cursors {
                if cursor.as_ref().is_some_and(|c| c.belongs_to(key)) {
                    *cursor = None;
                }
            }
        }
        let data = outcome?;
        if modifying {
            apply_revision(&mut self.files[index], &data, &request)?;
            self.recency.retain(|i| *i != index);
        } else if !probing {
            let r: Receipt =
                serde_json::from_value(data.clone()).map_err(|_| Error::HelperFailed)?;
            self.checked = Some((key.to_owned(), r.digest, r.backups));
        }
        Ok(data)
    }
}
#[test]
fn inspection_reports_only_known_permission_reasons() {
    assert_eq!(
        receipt(br#"{"error":"DirectoryMode"}"#),
        Err(Error::DirectoryMode)
    );
    assert_eq!(receipt(br#"{"error":"FileMode"}"#), Err(Error::FileMode));
    assert_eq!(
        receipt(br#"{"error":"unexpected path"}"#),
        Err(Error::HelperFailed)
    );
}

#[test]
fn backup_times_are_optional_and_bound_to_the_list() {
    let mut data = json!({"digest":"a".repeat(64),"backups":["b".repeat(64)],"backupTimes":[1730000000000_u64]});
    assert_eq!(receipt(data.to_string().as_bytes()).unwrap(), data);
    for times in [json!([]), json!([-1]), json!([u64::MAX])] {
        data["backupTimes"] = times;
        assert!(receipt(data.to_string().as_bytes()).is_err());
    }
}

#[test]
fn rejects_untrusted_helper_output() {
    assert!(receipt(br#"{"digest":"bad","backups":[]}"#).is_err());
    assert!(receipt(
        json!({"digest":"0".repeat(64),"backups":[],"path":"secret"})
            .to_string()
            .as_bytes()
    )
    .is_err());
    assert!(receipt(
        json!({"digest":"a".repeat(64),"backups":[]})
            .to_string()
            .as_bytes()
    )
    .is_ok());
}

#[test]
fn remote_write_proof_is_bound_to_the_before_image_and_requested_restore() {
    let a = "a".repeat(64);
    let b = "b".repeat(64);
    let c = "c".repeat(64);
    let raw = json!({"digest":b,"backups":[a],"compacted":true});
    let data = receipt(raw.to_string().as_bytes()).unwrap();
    assert_eq!(data["compacted"], true);
    assert!(verify_write(&data, &a, None).is_ok());
    assert!(verify_write(&data, &a, Some(&b)).is_ok());
    assert!(verify_write(&data, &a, Some(&c)).is_err());
    assert!(verify_write(&data, &c, None).is_err());
    assert!(verify_write(&data, &b, None).is_err());
    assert!(receipt(
        json!({"digest":b,"backups":[a],"compacted":"yes"})
            .to_string()
            .as_bytes()
    )
    .is_err());
}

#[test]
fn inline_save_only_rebinds_a_proven_revision() {
    let mut file = Rollout {
        path: "test.jsonl".into(),
        key: "thread".into(),
        version: Revision {
            size: 1,
            modified: 1,
        },
        prefix: Some((1, [0; 32])),
        changed: true,
        revised: false,
        denied: false,
    };
    let a = "a".repeat(64);
    let b = "b".repeat(64);
    let proof = json!({"digest":b,"backups":[a],"revision":{"before":a,"size":17,"modified":23,"prefix":b}});
    let data = receipt(proof.to_string().as_bytes()).unwrap();
    assert!(apply_revision(&mut file, &data, &json!({"digest":b})).is_err());
    let mut bad = data.clone();
    bad["backups"] = json!([]);
    assert!(apply_revision(&mut file, &bad, &json!({})).is_err());
    assert!(file.changed);
    assert_eq!(file.version.size, 1);
    apply_revision(&mut file, &data, &json!({"op":"edit"})).unwrap();
    assert!(!file.changed && file.revised);
    assert_eq!(file.version.size, 17);
    assert_eq!(file.version.modified, 23);
    assert_eq!(file.prefix, Some((17, [0xbb; 32])));
}
