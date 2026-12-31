//! Fixed helper shipped inside the worker. The request never controls code,
//! the SSH command, credentials, home directory or relative path.
use super::*;
use crate::direct::{authorization::Authorized, Frozen};
use serde_json::{json, Value};
use std::{
    process::Stdio,
    time::{Duration, Instant},
};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

const PROGRAM: &[u8] = concat!(
    include_str!("projections.py"),
    "\n",
    include_str!("release.py"),
    "\n",
    include_str!("packed.py"),
    "\n",
    include_str!("recompact.py"),
    "\n",
    include_str!("turns.py"),
    "\n",
    include_str!("inspect.py")
)
.as_bytes();
#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct TurnPreview {
    prompt: String,
    time: String,
    hashes: Vec<String>,
    count: usize,
    blocked: bool,
    #[serde(default)]
    reason: Option<String>,
    #[serde(default)]
    compacted: bool,
    #[serde(default)]
    damaged: bool,
    #[serde(default)]
    load: usize,
    #[serde(default)]
    replay: usize,
    #[serde(default)]
    window: usize,
    #[serde(default)]
    summaries: usize,
    #[serde(default)]
    fallback: bool,
    #[serde(default)]
    opaque: bool,
}
#[derive(serde::Deserialize, serde::Serialize)]
#[serde(deny_unknown_fields)]
struct Receipt {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    turns: Option<Vec<TurnPreview>>,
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
    #[serde(default, rename = "editProof", skip_serializing_if = "Option::is_none")]
    edit_proof: Option<String>,
}

pub(super) struct RecentEdit {
    proof: String,
    received: Instant,
}

fn bind_recent_edit(file: &Rollout, change: &Change, request: &mut Value) {
    if !matches!(
        change,
        Change::Probe { editing: true } | Change::Edit { .. } | Change::DeleteTurns { .. }
    ) {
        return;
    }
    if let Some(edit) = &file.last_edit {
        if edit.received.elapsed() < Duration::from_secs(60) {
            request["lastEdit"] = json!(edit.proof);
        }
    }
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

#[test]
fn invalid_recording_exposes_only_bounded_line_numbers() {
    assert_eq!(
        receipt(br#"{"error":"InvalidRecording","line":2545}"#),
        Err(Error::InvalidRecordingAt(2545))
    );
    for line in [json!(0), json!("private"), json!(1_073_741_825)] {
        let reply = json!({"error":"InvalidRecording","line":line});
        assert_eq!(receipt(reply.to_string().as_bytes()), Err(Error::InvalidRecording));
    }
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
            "InvalidRecording" => match v["line"].as_u64() {
                Some(n @ 1..=1_073_741_824) => Error::InvalidRecordingAt(n as u32),
                _ => Error::InvalidRecording,
            },
            "Changed" => Error::Changed,
            "Limit" => Error::Limit,
            "TurnBytes" => Error::TurnBytes(v["value"].as_u64().ok_or(Error::HelperFailed)?),
            "TurnRows" => Error::TurnRows(v["value"].as_u64().ok_or(Error::HelperFailed)?),
            "TurnLine" => Error::TurnLine(v["value"].as_u64().ok_or(Error::HelperFailed)?),
            "TurnCount" => Error::TurnCount(v["value"].as_u64().ok_or(Error::HelperFailed)?),
            "TurnHashes" => Error::TurnHashes(v["value"].as_u64().ok_or(Error::HelperFailed)?),
            "TurnHistory" => Error::TurnHistory(v["value"].as_u64().ok_or(Error::HelperFailed)?),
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
            "ZstdUnavailable" => Error::ZstdUnavailable,
            "TurnBoundary" => Error::TurnBoundary,
            "ReplayLimit" => Error::ReplayLimit,
            "RecompactFailed" => Error::RecompactFailed,
            "ReplayOpaque" => Error::ReplayOpaque,
            "ReplaySegment" => Error::ReplaySegment,
            "ReplayEnvironment" => Error::ReplayEnvironment,
            "ReplayTimeout" => Error::ReplayTimeout,
            "ReplayRequest" => Error::ReplayRequest,
            "ReplaySummary" => Error::ReplaySummary,
            "ReplayNativeResult" => Error::ReplayNativeResult,
            "TurnSchema" => Error::TurnSchema,
            "TurnRealtime" => Error::TurnRealtime,
            "TurnCoordinates" => Error::TurnCoordinates,
            "ZstdLimit" => Error::ZstdLimit,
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
    if r.turns.as_ref().is_some_and(|rows| rows.is_empty() || rows.len() > 2000 || rows.iter().any(|t|
        t.reason.as_deref().is_some_and(|r| !matches!(r, "near" | "damage" | "tool" | "summary")) || t.count > 200000 || t.count < 2 || t.time.len() > 192 || t.prompt.len() > 720
            || t.hashes.len() > 128 || !t.hashes.iter().all(|s| hash(s)))) {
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
fn apply_revision(file: &mut Rollout, data: &mut Value, request: &Value) -> Result<()> {
    let r: WriteRevision =
        serde_json::from_value(data["revision"].clone()).map_err(|_| Error::HelperFailed)?;
    if !(1..=1024 * 1024 * 1024).contains(&r.size)
        || !hash(&r.before)
        || !hash(&r.prefix)
        || r.edit_proof.as_deref().is_some_and(|proof| !hash(proof))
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
    // Keep the proof in the connection worker only. It is neither an
    // authorization to clear nor a replacement for the backup digest.
    data["revision"]
        .as_object_mut()
        .ok_or(Error::HelperFailed)?
        .remove("editProof");
    file.last_edit = r
        .edit_proof
        .filter(|_| request["op"] == "edit")
        .map(|proof| {
            Box::new(RecentEdit {
                proof,
                received: Instant::now(),
            })
        });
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
    TurnPlan,
    DeleteTurns { digest: String, turns: Vec<u32>, release: bool, recompact: bool },
    Probe {
        editing: bool,
    },
    Inspect,
    Edit {
        digest: Option<String>,
        role: String,
        additional: Vec<(String, String)>,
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
// The caller caps the entire stream, including all stage lines. Keep the
// final JSON intact for the existing receipt checks (including trailing data).
async fn helper_output(
    stream: impl tokio::io::AsyncRead + Unpin,
    modifying: bool,
    mut progress: impl FnMut(&str) -> std::io::Result<()>,
) -> std::io::Result<Vec<u8>> {
    use tokio::io::{AsyncBufReadExt, BufReader};
    let mut output = BufReader::new(stream);
    let mut data = Vec::new();
    if modifying {
        loop {
            output.read_until(b'\n', &mut data).await?;
            let [b'@', stage @ .., b'\n'] = &data[..] else {
                break;
            };
            progress(std::str::from_utf8(stage).map_err(std::io::Error::other)?)?;
            data.clear();
        }
    }
    output.read_to_end(&mut data).await?;
    Ok(data)
}

#[cfg(test)]
#[tokio::test]
async fn stages_are_not_receipts() {
    let mut seen = Vec::new();
    let data = helper_output(&b"@checking\n@verify\n{}\n"[..], true, |s| {
        seen.push(s.to_owned());
        Ok(())
    })
    .await
    .unwrap();
    assert_eq!(seen, ["checking", "verify"]);
    assert_eq!(data, b"{}\n");
    let truncated = helper_output(&b"@verify\n"[..], true, |_| Ok(()))
        .await
        .unwrap();
    assert!(receipt(&truncated).is_err());
    let probe = helper_output(&b"@checking\n{}"[..], false, |_| panic!())
        .await
        .unwrap();
    assert!(probe_reply(&probe).is_err());
}

impl Inventory {
    pub async fn transaction(
        &mut self,
        key: &str,
        change: Change,
        plan: &Frozen,
        grant: &Authorized,
        progress: impl FnMut(&str) -> std::io::Result<()> + Send,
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
        let packed = file.path.ends_with(".jsonl.zst");
        if file.denied || (!packed && !file.path.ends_with(".jsonl")) {
            return Err(Error::SessionAccess);
        }
        if matches!(change, Change::TurnPlan | Change::DeleteTurns { .. }) && file.version.size > 1 << 30 {
            return Err(Error::TurnBytes(file.version.size));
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
        bind_recent_edit(file, &change, &mut request);
        let probing = matches!(change, Change::Probe { .. });
        let planning = matches!(change, Change::TurnPlan);
        let modifying = !matches!(change, Change::TurnPlan | Change::Inspect | Change::Probe { .. });
        let verified = if probing { None } else { self.checked.take() };
        match change {
            Change::Probe { .. } => request["op"] = json!("probe"),
            Change::Inspect => request["op"] = json!("inspect"),
            Change::TurnPlan => {
                request["op"] = json!("inspect");
                request["turnPlan"] = json!(true);
            }
            Change::DeleteTurns { digest, turns, release, recompact } => {
                if recompact { request["recompact"] = json!(true); }
                if packed && release {
                    return Err(Error::InvalidBinding);
                }
                request["release"] = json!(release);
                if !verified.is_some_and(|(k,d,_,n)| k == key && d == digest && turns.len() < n
                    && !turns.is_empty() && turns.iter().all(|i| (*i as usize) < n)) {
                    return Err(Error::Changed);
                }
                request["op"] = json!("edit");
                request["digest"] = json!(digest);
                request["clear"] = json!(true);
                request["text"] = json!("");
                request["turns"] = json!(turns);
            }
            Change::Edit {
                digest,
                role,
                additional,
                old,
                text,
                release,
            } => {
                if packed && (release || digest.is_none()) {
                    return Err(Error::InvalidBinding);
                }
                let bound = match digest.as_ref() {
                    Some(expected) => verified.is_some_and(|(k, d, _, n)| n == 0 && k == key && d == *expected),
                    None => !text.trim().is_empty(),
                };
                if !bound || !ids.contains(&signature(&role, &old)) {
                    return Err(Error::Changed);
                }
                if !additional.is_empty() {
                    if !text.is_empty() || digest.is_none() || additional.len() >= 64 {
                        return Err(Error::InvalidBinding);
                    }
                    let mut seen = std::collections::HashSet::from([signature(&role, &old)]);
                    for (r, value) in &additional {
                        let id = signature(r, value);
                        if !ids.contains(&id) || !seen.insert(id) {
                            return Err(Error::Ambiguous);
                        }
                    }
                    request["additional"] = json!(additional);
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
                    .is_some_and(|(k, d, list, _)| k == key && d == digest && list.contains(&backup))
                {
                    return Err(Error::Changed);
                }
                request["op"] = json!("restore");
                request["digest"] = json!(digest);
                request["backup"] = json!(backup);
            }
        }
        if modifying {
            request["progress"] = json!(true);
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
            let limit = if planning { 8 * 1024 * 1024 } else { 8192 };
            let output = child.stdout.take().ok_or(Error::Launch)?.take(limit as u64 + 1);
            let send = async move {
                input
                    .write_all(format!("{}\n", PROGRAM.len()).as_bytes())
                    .await?;
                input.write_all(PROGRAM).await?;
                input.write_all(encoded.as_bytes()).await?;
                drop(input);
                Ok::<(), std::io::Error>(())
            };
            let (_, data) = tokio::try_join!(send, helper_output(output, modifying, progress))
                .map_err(|_| Error::HelperFailed)?;
            if data.len() > limit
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
        // The helper has a 600s cumulative budget for all paid passes.
        let seconds = if request["recompact"] == true {
            720
        } else if request["release"] == true {
            165
        } else {
            90
        };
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
                    | Error::TurnBoundary
                    | Error::ReplayLimit
                    | Error::RecompactFailed
                    | Error::ReplayOpaque
                    | Error::ReplaySegment
                    | Error::ReplayEnvironment
                    | Error::ReplayTimeout
                    | Error::ReplayRequest
                    | Error::ReplaySummary
                    | Error::ReplayNativeResult
                    | Error::TurnSchema
                    | Error::TurnRealtime
                    | Error::TurnCoordinates
                    | Error::TurnBytes(_)
                    | Error::TurnRows(_)
                    | Error::TurnLine(_)
                    | Error::TurnCount(_)
                    | Error::TurnHashes(_)
                    | Error::TurnHistory(_)
                    | Error::ZstdLimit
                    | Error::ZstdUnavailable
                    | Error::ProjectionConflict
                    | Error::SessionMetadata
                    | Error::BackupMode
                    | Error::InvalidRecording
                    | Error::InvalidRecordingAt(_)
                    | Error::Limit)
            )
        {
            self.files[index].last_edit = None;
            self.files[index].changed = true;
            self.displayed = None;
            self.summaries.remove(&index);
            for cursor in &mut self.cursors {
                if cursor.as_ref().is_some_and(|c| c.belongs_to(key)) {
                    *cursor = None;
                }
            }
        }
        let mut data = outcome?;
        if modifying {
            apply_revision(&mut self.files[index], &mut data, &request)?;
            self.recency.retain(|i| *i != index);
        } else if !probing {
            let r: Receipt =
                serde_json::from_value(data.clone()).map_err(|_| Error::HelperFailed)?;
            if planning != r.turns.is_some() { return Err(Error::HelperFailed); }
            self.checked = Some((key.to_owned(), r.digest, r.backups, r.turns.map_or(0, |v| v.len())));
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
    assert_eq!(receipt(br#"{"error":"ZstdLimit"}"#), Err(Error::ZstdLimit));
    assert_eq!(receipt(br#"{"error":"TurnBytes","value":1073741825}"#), Err(Error::TurnBytes(1073741825)));
    assert_eq!(receipt(br#"{"error":"TurnBytes","value":"not numeric"}"#), Err(Error::HelperFailed));
    assert_eq!(
        receipt(br#"{"error":"ZstdUnavailable"}"#),
        Err(Error::ZstdUnavailable)
    );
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
        last_edit: None,
        denied: false,
    };
    let a = "a".repeat(64);
    let b = "b".repeat(64);
    let proof = json!({"digest":b,"backups":[a],"revision":{"before":a,"size":17,"modified":23,"prefix":b}});
    let mut data = receipt(proof.to_string().as_bytes()).unwrap();
    assert!(apply_revision(&mut file, &mut data, &json!({"digest":b})).is_err());
    let mut bad = data.clone();
    bad["backups"] = json!([]);
    assert!(apply_revision(&mut file, &mut bad, &json!({})).is_err());
    assert!(file.changed);
    assert_eq!(file.version.size, 1);
    assert!(file.last_edit.is_none());
    data["revision"]["editProof"] = json!("invalid");
    assert!(apply_revision(&mut file, &mut data, &json!({"op":"edit"})).is_err());
    assert!(file.last_edit.is_none());
    data["revision"]["editProof"] = json!("c".repeat(64));
    apply_revision(&mut file, &mut data, &json!({"op":"edit"})).unwrap();
    assert!(data["revision"].get("editProof").is_none());
    assert!(!file.changed && file.revised);
    assert_eq!(file.version.size, 17);
    assert_eq!(file.version.modified, 23);
    assert_eq!(file.prefix, Some((17, [0xbb; 32])));
    let probe = Change::Probe { editing: true };
    let attach = |f: &Rollout, op: &Change| {
        let mut req = json!({});
        bind_recent_edit(f, op, &mut req);
        req
    };
    let expected = json!({"lastEdit":"c".repeat(64)});
    assert_eq!(attach(&file, &probe), expected);
    for text in ["new", ""] {
        let change = Change::Edit {
            digest: text.is_empty().then(|| b.clone()),
            role: "user".into(),
            old: "old".into(),
            additional: Vec::new(),
            text: text.into(),
            release: false,
        };
        assert_eq!(attach(&file, &change), expected);
    }
    assert_eq!(attach(&file, &Change::Inspect), json!({}));
    assert_eq!(attach(&file, &Change::Probe { editing: false }), json!({}));
    assert_eq!(
        attach(
            &file,
            &Change::Restore {
                digest: b,
                backup: a
            }
        ),
        json!({})
    );
    file.last_edit.as_mut().unwrap().received -= Duration::from_secs(61);
    assert_eq!(attach(&file, &probe), json!({}));
    apply_revision(
        &mut file,
        &mut data,
        &json!({"op":"restore","backup":"b".repeat(64)}),
    )
    .unwrap();
    assert!(file.last_edit.is_none());
}
