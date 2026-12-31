use super::*;
use serde_json::json;
use std::{fs, time::Duration};

struct Fixture(Backend);
impl Fixture {
    fn new(mode: &'static str) -> Self {
        let dir = std::env::temp_dir().join(format!("mf-desktop-{}", Uuid::new_v4()));
        let mut backend = Backend::new(dir, false);
        backend.enabled = true;
        backend.fixture = Some(mode);
        Self(backend)
    }
    async fn call(&self, action: Value, generation: Option<&str>) -> Response {
        let mut req = request(action, generation);
        if matches!(
            req.action,
            Action::Window { .. }
                | Action::Page { .. }
                | Action::Detail { .. }
                | Action::IndexStep { .. }
        ) {
            req.snapshot_id = self
                .0
                .active
                .lock()
                .unwrap()
                .as_ref()
                .and_then(|link| link.snapshot_id.clone());
        }
        self.0.request(req).await.unwrap()
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        self.0.shutdown();
        let path = self.0.dir.clone();
        // A running Windows image is briefly locked after closing its input.
        for _ in 0..80 {
            if !path.exists() || fs::remove_dir_all(&path).is_ok() {
                return;
            }
            std::thread::sleep(Duration::from_millis(25));
        }
        panic!("worker did not release temporary image");
    }
}

#[test]
fn checking_status_never_starts_the_transport() {
    tauri::async_runtime::block_on(async {
        let root = std::env::temp_dir().join(Uuid::new_v4().to_string());
        let backend = Backend::new(root.clone(), true);
        let state = backend
            .request(request(json!({"op":"status"}), None))
            .await
            .unwrap();
        assert_eq!(
            state.reply.phase,
            if cfg!(windows) {
                "disconnected"
            } else {
                "disabled"
            }
        );
        assert!(state.generation.is_none() && !root.exists());
    });
}

fn request(action: Value, generation: Option<&str>) -> Request {
    serde_json::from_value(json!({"version":DESKTOP_VERSION,"sourceId":SOURCE,"action":action,"generation":generation}))
        .unwrap()
}

#[test]
fn non_isolated_lab_does_not_materialize_or_start_a_worker() {
    tauri::async_runtime::block_on(async {
        let root = std::env::temp_dir().join(Uuid::new_v4().to_string());
        let backend = Backend::new(root.clone(), false);
        assert_eq!(
            backend
                .request(request(json!({"op":"status"}), None))
                .await
                .unwrap()
                .reply
                .phase,
            "disabled"
        );
        for op in ["test", "connect", "refresh"] {
            assert_eq!(
                backend
                    .request(request(json!({"op":op}), None))
                    .await
                    .unwrap_err(),
                "SSH_LAB_DISABLED"
            );
        }
        assert!(!root.exists());
    });
}

#[test]
fn ipc_rejects_aliases_paths_edits_simulated_ids_and_invalid_pages() {
    for action in [
        json!({"op":"connect","alias":"other"}),
        json!({"op":"detail","key":"x","path":"/tmp/x"}),
        json!({"op":"edit"}),
    ] {
        assert!(serde_json::from_value::<Request>(
            json!({"version":DESKTOP_VERSION,"sourceId":SOURCE,"action":action})
        )
        .is_err());
    }
    tauri::async_runtime::block_on(async {
        let f = Fixture::new("rollout-pages");
        for action in [
            json!({"op":"page","offset":0,"limit":101}),
            json!({"op":"page","offset":0,"limit":0}),
            json!({"op":"detail","key":"../local"}),
        ] {
            assert_eq!(
                f.0.request(request(action, None)).await.unwrap_err(),
                "SSH_INVALID_REQUEST"
            );
        }
        let mut req = request(json!({"op":"connect"}), None);
        req.source_id = format!("ssh-{}", Uuid::new_v4());
        assert_eq!(f.0.request(req).await.unwrap_err(), "SSH_INVALID_REQUEST");
        assert!(!f.0.dir.exists());
    });
}

#[test]
fn desktop_crosses_two_process_boundaries_to_read_only_registered_sessions() {
    tauri::async_runtime::block_on(async {
        let f = Fixture::new("rollout-pages");
        let test = f.call(json!({"op":"test"}), None).await;
        assert_eq!(test.reply.phase, "disconnected");
        assert!(test.reply.error.is_none() && test.generation.is_none());
        let connected = f.call(json!({"op":"connect"}), None).await;
        assert_eq!(connected.reply.phase, "ready");
        let gen = connected.generation.as_deref();
        assert_eq!(
            f.call(json!({"op":"refresh"}), gen).await.reply.data["total"],
            3
        );
        let page = f.call(json!({"op":"page","offset":0,"limit":2}), gen).await;
        assert_eq!(page.reply.data["nextOffset"], 2);
        let item = &page.reply.data["items"][0];
        assert_eq!(item["preview"], "first");
        assert_eq!(item["editable"], false);
        let detail = f
            .call(json!({"op":"detail","key":item["sessionKey"]}), gen)
            .await;
        let blocks = detail.reply.data["blocks"].as_array().unwrap();
        assert!(!blocks.is_empty());
        assert!(blocks
            .iter()
            .all(|b| b["editable"] == false && b["editTarget"] == ""));
        let unknown = f
            .call(json!({"op":"detail","key":"f".repeat(64)}), gen)
            .await;
        assert_eq!(unknown.reply.error.as_deref(), Some("UnknownSession"));
        f.call(json!({"op":"disconnect"}), gen).await;
        let new = f.call(json!({"op":"connect"}), None).await;
        assert_ne!(new.generation, connected.generation);
        for op in ["refresh", "disconnect"] {
            assert_eq!(
                f.0.request(request(json!({"op":op}), gen))
                    .await
                    .unwrap_err(),
                "SSH_STALE_CONNECTION"
            );
        }
        assert_eq!(
            f.call(json!({"op":"status"}), None).await.reply.phase,
            "ready"
        );
        f.call(json!({"op":"disconnect"}), new.generation.as_deref())
            .await;
    });
}

#[test]
fn unreadable_entries_preserve_offsets_and_do_not_close_the_source() {
    tauri::async_runtime::block_on(async {
        let f = Fixture::new("rollout-denied");
        let opened = f.call(json!({"op":"connect"}), None).await;
        let ticket = opened.generation.as_deref();
        let page = json!({"op":"page","offset":0,"limit":2});
        let before =
            f.0.request(request(page.clone(), ticket))
                .await
                .unwrap_err();
        assert_eq!(before, "SSH_STALE_SNAPSHOT");
        f.call(json!({"op":"refresh"}), ticket).await;
        let first = f.call(page, ticket).await;
        assert_eq!(first.reply.data["items"].as_array().unwrap().len(), 1);
        assert_eq!(first.reply.data["unavailable"][0]["error"], "Denied");
        assert_eq!(first.reply.data["nextOffset"], 2);
        let next = f
            .call(json!({"op":"page","offset":2,"limit":2}), ticket)
            .await;
        assert_eq!(next.reply.data["items"][0]["preview"], "third");
        assert_eq!(next.reply.phase, "ready");
        f.call(json!({"op":"disconnect"}), ticket).await;
    });
}

#[test]
fn failed_handshake_does_not_expose_stderr() {
    tauri::async_runtime::block_on(async {
        let f = Fixture::new("auth");
        let result = f.call(json!({"op":"connect"}), None).await;
        assert_eq!(result.reply.error.as_deref(), Some("Authentication"));
        assert!(!serde_json::to_string(&result)
            .unwrap()
            .contains("PRIVATE_FIXTURE_TEXT"));
        assert!(result.generation.is_none());
    });
}

#[test]
fn disconnect_interrupts_an_outstanding_handshake() {
    tauri::async_runtime::block_on(async {
        let f = std::sync::Arc::new(Fixture::new("stall-init"));
        let other = f.clone();
        let pending = tokio::spawn(async move {
            other
                .0
                .request(request(json!({"op":"connect"}), None))
                .await
        });
        tokio::time::sleep(Duration::from_millis(250)).await;
        let status = f.call(json!({"op":"status"}), None).await;
        assert_eq!(status.reply.phase, "connecting");
        f.call(json!({"op":"disconnect"}), status.generation.as_deref())
            .await;
        let result = tokio::time::timeout(Duration::from_secs(3), pending)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(result.unwrap_err(), "SSH_STALE_CONNECTION");
    });
}

fn lab_b(value: Value, ticket: Option<&str>) -> Request {
    let mut req = request(value, ticket);
    req.source_id = SOURCE_B.into();
    req
}
#[test]
fn lab_routes_are_explicit_and_cannot_cross_sources() {
    tauri::async_runtime::block_on(async {
        let f = Fixture::new("rollout-pages");
        for invalid in [
            json!({"op":"connect","mode":"helper","b":true}),
            json!({"op":"connect","execute":true}),
        ] {
            assert_eq!(
                f.0.request(request(invalid, None)).await.unwrap_err(),
                "SSH_INVALID_REQUEST"
            );
        }
        assert_eq!(
            f.call(json!({"op":"connect","mode":"helper"}), None)
                .await
                .reply
                .error
                .as_deref(),
            Some("HelperUnsupported")
        );
        let r =
            f.0.request(lab_b(
                json!({"op":"connect","b":true,"mode":"helper"}),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.reply.error.as_deref(), Some("HelperConsent"));
        for mode in ["auto", "sftp"] {
            let r =
                f.0.request(lab_b(json!({"op":"connect","b":true,"mode":mode}), None))
                    .await
                    .unwrap();
            assert_eq!(r.reply.data["transport"], "sftp");
            assert_eq!(r.reply.data["fallback"].is_null(), mode == "sftp");
            let gen = r.generation.as_deref();
            for op in ["refresh", "disconnect", "status"] {
                assert_eq!(
                    f.0.request(request(json!({"op":op}), gen))
                        .await
                        .unwrap_err(),
                    "SSH_STALE_CONNECTION"
                );
            }
            f.0.request(lab_b(json!({"op":"disconnect"}), gen))
                .await
                .unwrap();
        }
    });
}
#[test]
fn helper_mismatch_never_falls_back() {
    tauri::async_runtime::block_on(async {
        let f = Fixture::new("bad-version");
        let r =
            f.0.request(lab_b(json!({"op":"connect","b":true,"execute":true}), None))
                .await
                .unwrap();
        assert_eq!(r.reply.error.as_deref(), Some("HelperFailed"));
        assert!(r.generation.is_none());
    });
}
#[test]
fn desktop_helper_browses_and_indexes_offline() {
    tauri::async_runtime::block_on(async {
        let f = Fixture::new("desktop");
        let r =
            f.0.request(lab_b(
                json!({"op":"connect","b":true,"mode":"helper","execute":true}),
                None,
            ))
            .await
            .unwrap();
        assert_eq!(r.reply.data["transport"], "helper", "{:?}", r.reply.error);
        let gen = r.generation.as_deref();
        assert_eq!(
            f.0.request(lab_b(json!({"op":"status"}), gen))
                .await
                .unwrap()
                .reply
                .data["transport"],
            "helper"
        );
        let refreshed =
            f.0.request(lab_b(json!({"op":"refresh"}), gen))
                .await
                .unwrap();
        assert_eq!(refreshed.reply.data["total"], 101);
        let call = |a| {
            let mut req = lab_b(a, gen);
            req.snapshot_id = refreshed.snapshot_id.clone();
            f.0.request(req)
        };
        let page = call(json!({"op":"page","offset":0,"limit":30}))
            .await
            .unwrap()
            .reply
            .data;
        assert_eq!(page["cache"]["pending"], 71);
        assert_eq!(page["cache"]["mode"], "strict");
        assert_eq!(page["nextOffset"], 30);
        let key = &page["items"][0]["sessionKey"];
        let detail = call(json!({"op":"detail","key":key})).await.unwrap().reply;
        assert!(detail.error.is_none(), "{:?}", detail.error);
        let blocks = detail.data["blocks"].as_array().unwrap();
        assert!(
            !blocks.is_empty()
                && blocks
                    .iter()
                    .all(|b| b["editable"] == false && b["editTarget"] == "")
        );
        assert_eq!(
            call(json!({"op":"indexStep"})).await.unwrap().reply.data["pending"],
            55
        );
        f.0.request(lab_b(json!({"op":"disconnect"}), gen))
            .await
            .unwrap();
    });
}

#[test]
fn snapshot_is_mandatory_and_cannot_cross_a_refresh_or_reconnect() {
    tauri::async_runtime::block_on(async {
        let f = Fixture::new("rollout-pages");
        let mut bad = request(json!({"op":"connect"}), None);
        bad.version = 99;
        assert_eq!(
            f.0.request(bad).await.unwrap_err(),
            "SSH_UNSUPPORTED_VERSION"
        );
        assert!(!f.0.dir.exists());
        let opened = f.call(json!({"op":"connect"}), None).await;
        assert!(
            opened.capabilities.can_browse
                && !opened.capabilities.helper
                && !opened.capabilities.can_edit
        );
        let ticket = opened.generation.as_deref();
        let first = f
            .call(json!({"op":"refresh"}), ticket)
            .await
            .snapshot_id
            .unwrap();
        let page = f
            .call(json!({"op":"page","offset":0,"limit":1}), ticket)
            .await;
        let key = page.reply.data["items"][0]["sessionKey"].clone();
        assert_eq!(page.snapshot_id.as_ref(), Some(&first));
        let second = f
            .call(json!({"op":"refresh"}), ticket)
            .await
            .snapshot_id
            .unwrap();
        assert_ne!(first, second);
        for action in [
            json!({"op":"page","offset":0,"limit":1}),
            json!({"op":"detail","key":key}),
            json!({"op":"indexStep"}),
        ] {
            for stale in [None, Some(first.clone())] {
                let mut req = request(action.clone(), ticket);
                req.snapshot_id = stale;
                assert_eq!(f.0.request(req).await.unwrap_err(), "SSH_STALE_SNAPSHOT");
            }
        }
        assert_eq!(
            f.call(json!({"op":"detail","key":key}), ticket)
                .await
                .reply
                .error
                .as_deref(),
            Some("UnknownSession")
        );
        f.call(json!({"op":"disconnect"}), ticket).await;
        let opened = f.call(json!({"op":"connect"}), None).await;
        let mut req = request(
            json!({"op":"detail","key":key}),
            opened.generation.as_deref(),
        );
        req.snapshot_id = Some(second);
        assert_eq!(f.0.request(req).await.unwrap_err(), "SSH_STALE_SNAPSHOT");
    });
}

#[test]
fn same_source_and_thread_have_the_same_desktop_key_across_transports() {
    tauri::async_runtime::block_on(async {
        let f = Fixture::new("rollout-pages");
        let mut keys = Vec::new();
        for mode in ["sftp", "helper"] {
            let r =
                f.0.request(lab_b(
                    json!({"op":"connect","mode":mode,"execute":mode=="helper"}),
                    None,
                ))
                .await
                .unwrap();
            assert!(r.capabilities.helper);
            assert_eq!(r.reply.data["transport"], mode);
            let ticket = r.generation.as_deref();
            let snap =
                f.0.request(lab_b(json!({"op":"refresh"}), ticket))
                    .await
                    .unwrap()
                    .snapshot_id;
            let mut req = lab_b(json!({"op":"page","offset":0,"limit":1}), ticket);
            req.snapshot_id = snap;
            let page = f.0.request(req).await.unwrap();
            let row = &page.reply.data["items"][0];
            assert_eq!(row["sessionId"], "same-thread");
            keys.push(row["sessionKey"].as_str().unwrap().to_owned());
            f.0.request(lab_b(json!({"op":"disconnect"}), ticket))
                .await
                .unwrap();
        }
        assert_eq!(keys[0], keys[1]);
    });
}

#[test]
fn dynamic_preview_is_bound_to_saved_revision_and_never_uses_lab_or_helper() {
    tauri::async_runtime::block_on(async {
        let f = Fixture::new("auth");
        let row=f.0.profiles.apply(serde_json::from_value(json!({"op":"create","input":{
            "label":"preview","host":"example.invalid","user":"demo","port":22,"authentication":"agent","cache":"strict"
        }})).unwrap()).unwrap().remove(0);
        let source = serde_json::to_value(row).unwrap()["id"]
            .as_str()
            .unwrap()
            .replacen("ssh-direct-", "ssh-preview-", 1);
        let call = |action: Value, generation: Option<&str>| {
            let mut req = request(action, generation);
            req.source_id = source.clone();
            req.preview_revision = Some(1);
            req
        };
        let open = json!({"op":"connect","mode":"sftp"});
        let mut stale = call(open.clone(), None);
        stale.preview_revision = Some(2);
        assert_eq!(
            f.0.request(stale).await.unwrap_err(),
            "SSH_STALE_CONNECTION"
        );
        for bad in [
            json!({"op":"connect"}),
            json!({"op":"connect","mode":"helper","execute":true}),
            json!({"op":"connect","mode":"sftp","standard":true}),
        ] {
            assert!(f.0.request(call(bad, None)).await.is_err());
        }
        let test =
            f.0.request(call(json!({"op":"test","mode":"sftp"}), None))
                .await
                .unwrap();
        assert_eq!(test.reply.phase, "disconnected");
        assert!(test.reply.error.is_none());
        let root = f.0.dir.join("preview-v1");
        assert_eq!(test.reply.data["cacheMode"], "probe");
        assert!(!root.join("agent").exists());
        let connected = f.0.request(call(open.clone(), None)).await.unwrap();
        assert_eq!(connected.reply.data["cacheMode"], "strict", "{connected:?}");
        assert_eq!(connected.reply.data["credential"], "agent");
        assert!(connected.reply.data["fingerprint"]
            .as_str()
            .unwrap()
            .starts_with("SHA256:"));
        assert_eq!(connected.reply.data["synthetic"], true);
        let ticket = connected.generation.as_deref();
        let listing =
            f.0.request(call(json!({"op":"refresh"}), ticket))
                .await
                .unwrap();
        assert_eq!(listing.reply.data["total"], 1, "{listing:?}");
        let mut page = call(json!({"op":"page","offset":0,"limit":10}), ticket);
        page.snapshot_id = listing.snapshot_id.clone();
        let page = f.0.request(page).await.unwrap();
        assert_eq!(page.reply.data["cache"]["mode"], "strict");
        let database = root
            .join("agent/remote")
            .join(source.replacen("ssh-preview-", "ssh-direct-", 1))
            .join("cache/metadata.sqlite");
        {
            let db = rusqlite::Connection::open_with_flags(
                &database,
                rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY,
            )
            .unwrap();
            let counts:(i64,i64)=db.query_row("SELECT (SELECT count(*) FROM session_metadata),(SELECT count(*) FROM session_previews)",[],|row|Ok((row.get(0)?,row.get(1)?))).unwrap();
            assert_eq!(counts, (1, 0));
        }
        let key = page.reply.data["items"][0]["sessionKey"]
            .as_str()
            .unwrap_or_else(|| panic!("{page:?}"));
        let mut detail = call(json!({"op":"detail","key":key}), ticket);
        detail.snapshot_id = listing.snapshot_id;
        let result = f.0.request(detail).await.unwrap();
        assert!(
            result.reply.data.to_string().contains("Offline sample"),
            "{result:?}"
        );
        f.0.request(call(json!({"op":"disconnect"}), ticket))
            .await
            .unwrap();
        assert!(f
            .0
            .request(call(json!({"op":"refresh"}), ticket))
            .await
            .is_err());
        let mut reconnected = None;
        for _ in 0..30 {
            let result = f.0.request(call(open.clone(), None)).await.unwrap();
            if result.reply.data["cacheMode"] == "strict" {
                reconnected = Some(result);
                break;
            }
            f.0.shutdown();
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let second = reconnected.unwrap();
        let ticket = second.generation.as_deref();
        f.0.request(call(json!({"op":"refresh"}), ticket))
            .await
            .unwrap();
        let mut page = call(json!({"op":"page","offset":0,"limit":10}), ticket);
        page.snapshot_id =
            f.0.active
                .lock()
                .unwrap()
                .as_ref()
                .unwrap()
                .snapshot_id
                .clone();
        let page = f.0.request(page).await.unwrap();
        assert_eq!(page.reply.data["cache"]["added"], 0);
        let pin = root.join(&source).join("pin");
        fs::write(&pin, "@revoked synthetic").unwrap();
        let revoked =
            f.0.request(call(json!({"op":"status"}), ticket))
                .await
                .unwrap();
        assert_eq!(revoked.reply.phase, "failed");
        assert!(revoked.generation.is_none());
        assert!(f
            .0
            .request(call(json!({"op":"refresh"}), ticket))
            .await
            .is_err());
        let denied = f.0.request(call(open, None)).await.unwrap();
        assert_eq!(denied.reply.phase, "failed");
        assert_eq!(fs::read_to_string(pin).unwrap(), "@revoked synthetic");
    });
}

#[test]
fn preview_file_auth_memory_only_and_late_profile_or_credential_revocation() {
    tauri::async_runtime::block_on(async {
        let f = Fixture::new("auth");
        let input = json!({"label":"demo","host":"demo.invalid","port":2222,"user":"sample","cache":"memory","authentication":"keyFile"});
        let row =
            f.0.profiles
                .apply(serde_json::from_value(json!({"op":"create","input":input})).unwrap())
                .unwrap()
                .remove(0);
        let id = serde_json::to_value(row).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let source = id.replacen("ssh-direct-", "ssh-preview-", 1);
        let call = |op: &str, ticket: Option<&str>| {
            let action = if op == "connect" {
                json!({"op":op,"mode":"sftp"})
            } else {
                json!({"op":op})
            };
            let mut req = request(action, ticket);
            req.source_id = source.clone();
            req.preview_revision = Some(1);
            req
        };
        let root = f.0.dir.join("preview-v1");
        let connected = f.0.request(call("connect", None)).await.unwrap();
        assert_eq!(connected.reply.data["cacheMode"], "memory", "{connected:?}");
        assert_eq!(connected.reply.data["credential"], "keyFile");
        let ticket = connected.generation.as_deref();
        f.0.request(call("refresh", ticket)).await.unwrap();
        assert!(!root.join("key-file").exists());
        let reference = root.join(&source).join("identity");
        fs::remove_file(&reference).unwrap();
        let failed = f.0.request(call("status", ticket)).await.unwrap();
        assert_eq!(failed.reply.error.as_deref(), Some("Authentication"));
        assert!(failed.generation.is_none());
        let failed = f.0.request(call("connect", None)).await.unwrap();
        assert_eq!(failed.reply.error.as_deref(), Some("Authentication"));
        fs::write(&reference, "OFFLINE PLACEHOLDER").unwrap();
        let next = f.0.request(call("connect", None)).await.unwrap();
        assert!(next.generation.is_some());
        f.0.profiles
            .apply(
                serde_json::from_value(json!({"op":"update","id":id,"revision":1,"input":input}))
                    .unwrap(),
            )
            .unwrap();
        assert_eq!(
            f.0.request(call("refresh", next.generation.as_deref()))
                .await
                .unwrap_err(),
            "SSH_STALE_CONNECTION"
        );
        assert!(f.0.active.lock().unwrap().is_none());
        assert!(!root.join("key-file").exists());
    });
}

#[test]
fn preview_plan_is_backend_only_and_switching_auth_isolates_cache() {
    tauri::async_runtime::block_on(async {
        let f = Fixture::new("auth");
        let mut input = json!({"label":"one","host":"test.invalid","port":22,"user":"tester","cache":"strict","authentication":"agent"});
        let row =
            f.0.profiles
                .apply(serde_json::from_value(json!({"op":"create","input":input})).unwrap())
                .unwrap()
                .remove(0);
        let id = serde_json::to_value(row).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let source = id.replacen("ssh-direct-", "ssh-preview-", 1);
        let mut req = json!({"version":1,"sourceId":source,"previewRevision":1,"action":{"op":"connect","mode":"sftp"}});
        for field in [
            "plan",
            "pinFile",
            "endpoint",
            "credential",
            "approval",
            "memoryOnly",
        ] {
            let mut forged = req.clone();
            forged[field] = json!(true);
            assert!(serde_json::from_value::<Request>(forged).is_err());
        }
        let first =
            f.0.request(serde_json::from_value(req.clone()).unwrap())
                .await
                .unwrap();
        assert_eq!(first.reply.data["cacheMode"], "strict");
        f.0.shutdown();
        input["authentication"] = json!("keyFile");
        f.0.profiles
            .apply(
                serde_json::from_value(json!({"op":"update","id":id,"revision":1,"input":input}))
                    .unwrap(),
            )
            .unwrap();
        assert_eq!(
            f.0.request(serde_json::from_value(req.clone()).unwrap())
                .await
                .unwrap_err(),
            "SSH_STALE_CONNECTION"
        );
        req["previewRevision"] = json!(2);
        let second =
            f.0.request(serde_json::from_value(req).unwrap())
                .await
                .unwrap();
        assert_eq!(second.reply.data["credential"], "keyFile");
        assert_eq!(second.reply.data["cacheMode"], "strict");
        let binding = |mode: &str| {
            let file =
                f.0.dir
                    .join("preview-v1")
                    .join(mode)
                    .join("remote")
                    .join(&id)
                    .join("cache/metadata.sqlite");
            rusqlite::Connection::open_with_flags(file, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)
                .unwrap()
                .query_row("SELECT binding_hash FROM cache_identity", [], |row| {
                    row.get::<_, Vec<u8>>(0)
                })
                .unwrap()
        };
        assert_ne!(binding("agent"), binding("key-file"));
    });
}

fn live_input() -> Value {
    json!({"label":"Lab-A direct","host":"127.0.0.1","port":22222,"user":"mf-test","authentication":"keyFile","cache":"strict"})
}

#[test]
fn dynamic_lab_rejects_every_other_target_before_launch() {
    tauri::async_runtime::block_on(async {
        for (field, value) in [
            ("host", json!("example.invalid")),
            ("port", json!(22)),
            ("user", json!("other")),
            ("authentication", json!("agent")),
            ("codexHome", json!("/other")),
        ] {
            let f = Fixture::new("auth");
            let mut input = live_input();
            input[field] = value;
            let row =
                f.0.profiles
                    .apply(serde_json::from_value(json!({"op":"create","input":input})).unwrap())
                    .unwrap()
                    .remove(0);
            let mut req = request(json!({"op":"connect","mode":"sftp"}), None);
            req.source_id = serde_json::to_value(row).unwrap()["id"]
                .as_str()
                .unwrap()
                .into();
            req.preview_revision = Some(1);
            let generic = req.source_id.replacen("ssh-direct-", "ssh-live-", 1);
            let plan = f.0.profiles.dynamic_plan(&generic, 1);
            if field == "authentication" {
                assert!(plan.unwrap().live.unwrap().identity.is_none());
            } else {
                assert_eq!(plan.err(), Some("SSH_PLAN_KEY"));
            }
            assert_eq!(f.0.request(req).await.unwrap_err(), "SSH_INVALID_REQUEST");
            assert!(f.0.active.lock().unwrap().is_none());
        }
    });
}

#[test]
#[ignore = "explicit managed WSL Lab-A only"]
fn managed_dynamic_live() {
    for generic in [false, true] {
        check_live_route(generic);
    }
}
fn check_live_route(generic: bool) {
    assert_eq!(
        std::env::var("MF_DIRECT_LIVE").as_deref(),
        Ok("MemoryForge-Lab-A")
    );
    tauri::async_runtime::block_on(async {
        let f = Fixture::new("direct-live");
        let row =
            f.0.profiles
                .apply(serde_json::from_value(json!({"op":"create","input":live_input()})).unwrap())
                .unwrap()
                .remove(0);
        let source = serde_json::to_value(row).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let source = if generic {
            let source = source.replacen("ssh-direct-", "ssh-live-", 1);
            let root = PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap())
                .join("MemoryForge-Lab/ssh");
            let host = fs::read_to_string(root.join("known_hosts")).unwrap();
            let public = fs::read_to_string(root.join("keys/mf-lab-a.pub")).unwrap();
            let op = protocol::TrustControl::Confirm {
                host: host
                    .trim_end()
                    .strip_prefix("[127.0.0.1]:22222 ")
                    .unwrap()
                    .into(),
                public: public.trim_end().into(),
            };
            let plan = f.0.profiles.dynamic_plan(&source, 1).unwrap();
            assert_eq!(
                plan.live.as_ref().unwrap().identity.as_deref(),
                Some(protocol::LAB_A_IDENTITY)
            );
            let keys =
                f.0.control(plan.clone(), protocol::TrustControl::LabKeys {})
                    .await
                    .unwrap();
            assert_eq!(
                keys["host"],
                host.trim_end().strip_prefix("[127.0.0.1]:22222 ").unwrap()
            );
            assert_eq!(keys["public"], public.trim_end());
            f.0.control(plan, op).await.unwrap();
            source
        } else {
            source
        };
        let call = |action: Value, ticket: Option<&str>| {
            let mut req = request(action, ticket);
            req.source_id = source.clone();
            req.preview_revision = Some(1);
            req
        };
        let probe =
            f.0.request(call(json!({"op":"test","mode":"sftp"}), None))
                .await
                .unwrap();
        assert_eq!(probe.reply.error, None, "{probe:?}");
        assert_eq!(probe.reply.data["synthetic"], false);
        assert!(!f.0.dir.join("lab-direct-v1").exists());
        assert!(!f.0.dir.join("live-v1").exists());
        let mut previous = None;
        for pass in 0..2 {
            let connected =
                f.0.request(call(json!({"op":"connect","mode":"sftp"}), None))
                    .await
                    .unwrap();
            assert_eq!(connected.reply.data["cacheMode"], "strict", "{connected:?}");
            assert_eq!(connected.source_id, source);
            assert_eq!(f.0.dir.join("live-v1").exists(), generic);
            assert!(!connected.capabilities.can_edit && !connected.capabilities.helper);
            let ticket = connected.generation.as_deref();
            let listing =
                f.0.request(call(json!({"op":"refresh"}), ticket))
                    .await
                    .unwrap();
            assert_eq!(listing.reply.data["total"], 10);
            let mut keys = std::collections::HashSet::new();
            for offset in [0, 4, 8] {
                let mut page = call(json!({"op":"page","offset":offset,"limit":4}), ticket);
                page.snapshot_id = listing.snapshot_id.clone();
                let page = f.0.request(page).await.unwrap();
                assert_eq!(
                    page.reply.data["cache"]["added"],
                    if pass == 0 { 10 } else { 0 }
                );
                for item in page.reply.data["items"].as_array().unwrap() {
                    assert_eq!(item["editable"], false);
                    assert_eq!(item["cwd"], "/lab/合成项目 A");
                    let key = item["sessionKey"].as_str().unwrap();
                    assert!(keys.insert(key.to_owned()));
                    let mut detail = call(json!({"op":"detail","key":key}), ticket);
                    detail.snapshot_id = listing.snapshot_id.clone();
                    let detail = f.0.request(detail).await.unwrap();
                    let blocks = detail.reply.data["blocks"].as_array().unwrap();
                    assert_eq!(blocks.len(), 2);
                    assert!(blocks.iter().all(|b| b["editable"] == false));
                    assert_eq!(blocks[0]["content"], item["displayTitle"]);
                }
            }
            assert_eq!(keys.len(), 10);
            if let Some(old) = previous {
                assert_eq!(keys, old);
            }
            previous = Some(keys);
            f.0.request(call(json!({"op":"disconnect"}), ticket))
                .await
                .unwrap();
            assert!(f
                .0
                .request(call(json!({"op":"refresh"}), ticket))
                .await
                .is_err());
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    });
}

#[test]
fn planned_profile_checks_trust_identity_revision_and_custom_sftp_root() {
    tauri::async_runtime::block_on(async {
        let f = Fixture::new("auth");
        let mut input = json!({"label":"test","host":"demo.invalid","user":"tester","port":2222,
            "codexHome":"/data/测试 甲","authentication":"keyFile","cache":"strict","serverAliveInterval":15,"serverAliveCountMax":2});
        let row =
            f.0.profiles
                .apply(serde_json::from_value(json!({"op":"create","input":input})).unwrap())
                .unwrap()
                .remove(0);
        let id = serde_json::to_value(row).unwrap()["id"]
            .as_str()
            .unwrap()
            .to_owned();
        let source = id.replacen("ssh-direct-", "ssh-plan-", 1);
        let valid="[demo.invalid]:2222 ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcHBwcH";
        let prepare = |revision: i64, document: &str| {
            f.0.profiles.prepare_offline(
                serde_json::from_value(json!({"id":id,"revision":revision,"document":document}))
                    .unwrap(),
            )
        };
        let update = |revision: i64, value: Value| {
            f.0.profiles
                .apply(
                    serde_json::from_value(
                        json!({"op":"update","id":id,"revision":revision,"input":value}),
                    )
                    .unwrap(),
                )
                .unwrap()
        };
        let call = |action: Value, generation: Option<&str>| {
            let mut req = request(action, generation);
            req.source_id = source.clone();
            req.preview_revision = Some(3);
            req
        };
        assert_eq!(prepare(1, valid).unwrap_err(), "SSH_PLAN_KEY");
        input["identityFile"] = json!("~/.ssh/absent_demo_key");
        input["identitiesOnly"] = json!(false);
        update(1, input.clone());
        assert_eq!(prepare(2, valid).unwrap_err(), "SSH_PLAN_POLICY");
        input["identitiesOnly"] = json!(true);
        update(2, input.clone());
        let open = json!({"op":"connect","mode":"sftp"});
        assert_eq!(
            f.0.request(call(open.clone(), None)).await.unwrap_err(),
            "SSH_PLAN_REQUIRED"
        );
        assert_eq!(
            prepare(3, &format!("@revoked {valid}")).unwrap_err(),
            "SSH_TRUST_REVOKED"
        );
        assert_eq!(prepare(3,"[demo.invalid]:2222 ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIAgICAgICAgICAgICAgICAgICAgICAgICAgICAgICAgI").unwrap_err(),"SSH_PLAN_MISMATCH");
        let expected = prepare(3, valid).unwrap();
        let plan = f.0.profiles.dynamic_plan(&source, 3).unwrap();
        assert!(!serde_json::to_string(&plan)
            .unwrap()
            .contains("absent_demo_key"));
        assert_eq!(plan.offline.as_ref().unwrap().interval, Some(15));
        let probe =
            f.0.request(call(json!({"op":"test","mode":"sftp"}), None))
                .await
                .unwrap();
        assert_eq!(probe.reply.data["cacheMode"], "probe", "{probe:?}");
        let conn = f.0.request(call(open, None)).await.unwrap();
        assert_eq!(conn.reply.data["fingerprint"], expected.fingerprint);
        assert_eq!(conn.reply.data["synthetic"], true);
        assert_eq!(conn.reply.data["cacheMode"], "strict");
        let ticket = conn.generation.as_deref();
        let listing =
            f.0.request(call(json!({"op":"refresh"}), ticket))
                .await
                .unwrap();
        assert_eq!(listing.reply.data["total"], 1, "{listing:?}");
        let mut req = call(json!({"op":"page","offset":0,"limit":1}), ticket);
        req.snapshot_id = listing.snapshot_id;
        let page = f.0.request(req).await.unwrap();
        assert_eq!(page.reply.data["items"][0]["editable"], false);
        assert!(!f.0.dir.join("lab-direct-v1").exists());
        assert!(!f.0.dir.join("preview-v1").exists());
        f.0.request(call(json!({"op":"disconnect"}), ticket))
            .await
            .unwrap();
        update(3, input);
        assert_eq!(
            f.0.profiles.dynamic_plan(&source, 4).err(),
            Some("SSH_PLAN_REQUIRED")
        );
    });
}

#[test]
fn generic_ssh_trust_probe_browse_reconnect_and_revoke_offline() {
    generic_roundtrip(false);
}

#[test]
fn generic_ssh_key_file_and_memory_cache_offline() {
    generic_roundtrip(true);
}

fn generic_roundtrip(file: bool) {
    tauri::async_runtime::block_on(async {
        use protocol::TrustControl;
        let f = Fixture::new("auth");
        let mut input = json!({"label":"Generic","host":"generic.invalid","user":"tester","port":2222,
            "codexHome":"/data/测试 甲","authentication":"agent","cache":"strict","serverAliveInterval":15});
        let mock = f.0.dir.join("trust-v1").join(".ssh");
        if file {
            input["authentication"] = json!("keyFile");
            input["cache"] = json!("memory");
            input["identityFile"] = json!(mock.join("fixture"));
        }
        let row =
            f.0.profiles
                .apply(serde_json::from_value(json!({"op":"create","input":input})).unwrap())
                .unwrap()
                .remove(0);
        let id = serde_json::to_value(row).unwrap()["id"]
            .as_str()
            .unwrap()
            .replace("ssh-direct-", "ssh-live-");
        let plan = || f.0.profiles.dynamic_plan(&id, 1).unwrap();
        let call = |action: Value, generation: Option<&str>| {
            let mut req = request(action, generation);
            req.source_id = id.clone();
            req.preview_revision = Some(1);
            req
        };
        let test = || call(json!({"op":"test","mode":"sftp"}), None);
        assert_eq!(
            f.0.request(test()).await.unwrap().reply.error.as_deref(),
            Some("HostUnknown")
        );
        let key = |n: u8| {
            use base64::Engine;
            let mut bytes = b"\0\0\0\x0bssh-ed25519\0\0\0\x20".to_vec();
            bytes.extend([n; 32]);
            format!(
                "ssh-ed25519 {}",
                base64::engine::general_purpose::STANDARD.encode(bytes)
            )
        };
        let confirm = || TrustControl::Confirm {
            host: key(7),
            public: key(9),
        };
        if file {
            fs::create_dir(&mock).unwrap();
            fs::write(mock.join("fixture"), "not a private key").unwrap();
            fs::write(mock.join("fixture.pub"), key(3)).unwrap();
            assert_eq!(
                f.0.control(plan(), confirm()).await.unwrap_err(),
                "SSH_AUTH"
            );
            fs::write(mock.join("fixture.pub"), key(9)).unwrap();
        }
        let saved = if file {
            let hosts = mock.clone();
            let record = |n| format!("[generic.invalid]:2222 {}", key(n));
            let path = hosts.join("known_hosts");
            fs::write(&path, record(7)).unwrap();
            let matched =
                f.0.control(plan(), TrustControl::Discover {})
                    .await
                    .unwrap();
            assert_eq!(matched.as_object().unwrap().len(), 2);
            assert!(!matched.to_string().contains("ssh-ed25519"));
            let accept = || TrustControl::ConfirmLocal {
                host: matched["host"].as_str().unwrap().into(),
                user: matched["user"].as_str().unwrap().into(),
            };
            fs::write(&path, record(8)).unwrap();
            assert_eq!(
                f.0.control(plan(), accept()).await.unwrap_err(),
                "SSH_TRUST_CONFLICT"
            );
            fs::write(&path, record(7)).unwrap();
            let saved = f.0.control(plan(), accept()).await.unwrap();
            fs::write(&path, format!("@revoked {}", record(7))).unwrap();
            assert!(f.0.request(test()).await.unwrap().reply.error.is_some());
            fs::write(&path, record(7)).unwrap();
            saved
        } else {
            f.0.control(plan(), confirm()).await.unwrap()
        };
        assert_eq!(
            f.0.control(plan(), TrustControl::Inspect {}).await.unwrap(),
            saved
        );
        assert_eq!(
            f.0.control(plan(), confirm()).await.unwrap_err(),
            "SSH_TRUST_CONFLICT"
        );
        let probe = f.0.request(test()).await.unwrap();
        assert_eq!(probe.reply.data["cacheMode"], "probe", "{probe:?}");
        assert!(!f.0.dir.join("live-v1").exists());
        for _ in 0..2 {
            let conn =
                f.0.request(call(json!({"op":"connect","mode":"sftp"}), None))
                    .await
                    .unwrap();
            assert_eq!(conn.reply.data["synthetic"], true, "{conn:?}");
            assert_eq!(
                conn.reply.data["cacheMode"],
                if file { "memory" } else { "strict" }
            );
            assert_eq!(
                conn.reply.data["credential"],
                if file { "keyFile" } else { "agent" }
            );
            if file {
                assert!(!f.0.dir.join("live-v1").exists());
            }
            assert_eq!(
                f.0.control(plan(), TrustControl::Inspect {})
                    .await
                    .unwrap_err(),
                "SSH_BUSY"
            );
            let ticket = conn.generation.as_deref();
            let refresh =
                f.0.request(call(json!({"op":"refresh"}), ticket))
                    .await
                    .unwrap();
            assert_eq!(refresh.reply.data["total"], 1);
            let mut req = call(json!({"op":"page","offset":0,"limit":1}), ticket);
            req.snapshot_id = refresh.snapshot_id;
            let page = f.0.request(req).await.unwrap();
            assert_eq!(page.reply.data["items"][0]["editable"], false);
            f.0.request(call(json!({"op":"disconnect"}), ticket))
                .await
                .unwrap();
        }
        f.0.control(
            plan(),
            TrustControl::Revoke {
                epoch: saved["epoch"].as_str().unwrap().to_owned(),
            },
        )
        .await
        .unwrap();
        assert_eq!(
            f.0.request(test()).await.unwrap().reply.error.as_deref(),
            Some("HostUnknown")
        );
    });
}
#[test]
fn trust_actions_require_a_live_target_and_distinct_valid_keys() {
    use super::{live::validate_trust, protocol::TrustControl};
    let f = Fixture::new("auth");
    let row =
        f.0.profiles
            .apply(
                serde_json::from_value(serde_json::json!({"op":"create","input":live_input()}))
                    .unwrap(),
            )
            .unwrap()
            .remove(0);
    let id = serde_json::to_value(row).unwrap()["id"]
        .as_str()
        .unwrap()
        .to_owned();
    let build = |route: &str| {
        f.0.profiles
            .dynamic_plan(&id.replace("ssh-direct-", route), 1)
            .unwrap()
    };
    let live = build("ssh-live-");
    let inspect = TrustControl::Inspect {};
    assert!(validate_trust(&build("ssh-preview-"), &inspect).is_err());
    assert!(validate_trust(&live, &inspect).is_ok());
    use base64::{engine::general_purpose::STANDARD, Engine};
    let key = |byte: u8| {
        let mut raw = b"\0\0\0\x0bssh-ed25519\0\0\0\x20".to_vec();
        raw.extend([byte; 32]);
        format!("ssh-ed25519 {}", STANDARD.encode(raw))
    };
    let confirm = |public| TrustControl::Confirm { host: key(1), public };
    assert!(validate_trust(&live, &confirm(key(2))).is_ok());
    let mut agent = build("ssh-live-");
    agent.live.as_mut().unwrap().identity = None;
    agent.key_file = false;
    assert!(validate_trust(&agent, &TrustControl::Discover {}).is_ok());
    assert!(validate_trust(&agent, &confirm(key(2))).is_err());
    for public in ["bad".to_string(), key(1), key(0)] {
        assert_eq!(validate_trust(&live, &confirm(public)), Err("SSH_TRUST_INVALID"));
    }
}

#[test]
fn transactions_reject_raw_paths_unbound_sources_and_oversized_text() {
    let mut action = json!({"op":"edit","key":"a".repeat(64),"digest":"b".repeat(64),"role":"user","old":"hello","text":"world"});
    let valid = |a: &Value| serde_json::from_value::<Action>(a.clone()).is_ok_and(|a| a.valid());
    assert!(valid(&action));
    let mut clear = action.clone();
    clear["text"] = json!("");
    assert!(!valid(&clear));
    clear["clear"] = json!(true);
    assert!(valid(&clear));
    let mut batch = clear.clone();
    batch["additional"] = json!([["assistant", "second"]]);
    batch["release"] = json!(true);
    assert!(valid(&batch));
    batch["clear"] = json!(false);
    batch["text"] = json!("changed");
    assert!(!valid(&batch));
    batch["additional"] = json!(vec![["user", "text"]; 64]);
    batch["clear"] = json!(true);
    batch["text"] = json!("");
    assert!(!valid(&batch));
    let mut unbound = clear.clone();
    unbound.as_object_mut().unwrap().remove("digest");
    assert!(!valid(&unbound));
    clear["text"] = json!("different");
    assert!(!valid(&clear));
    tauri::async_runtime::block_on(async {
        let f = Fixture::new("rollout-pages");
        assert_eq!(
            f.0.request(request(action.clone(), None))
                .await
                .unwrap_err(),
            "SSH_INVALID_REQUEST"
        );
    });
    for (field, value) in [
        ("path", "x".to_owned()),
        ("role", "system".to_owned()),
        ("digest", "a".to_owned()),
        ("text", "x".repeat(16385)),
        ("text", "hello".to_owned()),
    ] {
        let mut bad = action.clone();
        bad[field] = json!(value);
        assert!(!valid(&bad));
    }
    action = json!({"op":"restore","key":"a".repeat(64),"digest":"b".repeat(64),"backup":"../a"});
    assert!(!valid(&action));
}

#[test]
fn paging_preserves_thread_identity_when_later_rows_have_their_own_ids() {
    tauri::async_runtime::block_on(async {
        let f = Fixture::new("rollout-stream");
        let connected = f.call(json!({"op":"connect"}), None).await;
        let gen = connected.generation.as_deref();
        f.call(json!({"op":"refresh"}), gen).await;
        let list = f.call(json!({"op":"page","offset":0,"limit":3}), gen).await;
        let item = &list.reply.data["items"][1];
        assert_eq!(item["preview"], "first");
        for (search, reverse) in [(false, false), (true, false), (false, true)] {
            for page in 0..2 {
                let response = f
                    .call(
                        json!({"op":"window","key":item["sessionKey"],"page":page,"search":search,"reverse":reverse}),
                        gen,
                    )
                    .await;
                assert_eq!(response.reply.error, None, "page {page}, search {search}");
                let data = response.reply.data;
                assert_eq!(data["detail"]["sessionId"], item["sessionId"]);
                assert_eq!(data["more"], page == 0);
                assert_eq!(
                    data["detail"]["blocks"][0]["content"],
                    if (page == 0) != reverse {
                        "first"
                    } else {
                        "last"
                    }
                );
            }
        }
        f.call(json!({"op":"disconnect"}), gen).await;
    });
}

#[test]
fn destructive_actions_require_valid_digests_and_live_sources() {
    let key = "a".repeat(64);
    let digest = "b".repeat(64);
    let backend = Fixture::new("destructive");
    for turns in [json!([]), json!([1,1]), json!([2000]), json!(vec![1;65])] {
        let action: Action = serde_json::from_value(json!({
            "op":"deleteTurns", "key":key, "digest":digest, "turns":turns
        })).unwrap();
        assert!(!action.valid());
    }
    for mut value in [
        json!({"op":"edit","key":key,"digest":digest,"role":"user","old":"before","text":"","clear":true}),
        json!({"op":"edit","key":key,"digest":digest,"role":"user","old":"before","text":"","clear":true,"release":true}),
        json!({"op":"restore","key":key,"digest":digest,"backup":"c".repeat(64)}),
        json!({"op":"deleteTurns","key":key,"digest":digest,"turns":[0,2]}),
        json!({"op":"deleteTurns","key":key,"digest":digest,"turns":[0,2],"release":true}),
    ] {
        let action: Action = serde_json::from_value(value.clone()).unwrap();
        assert!(action.valid());
        let result = tauri::async_runtime::block_on(backend.0.request(request(value.clone(), None)));
        assert!(matches!(result, Err("SSH_INVALID_REQUEST")));
        value.as_object_mut().unwrap().remove("digest");
        assert!(!serde_json::from_value::<Action>(value).is_ok_and(|a| a.valid()));
    }
    let release_with_digest: Action = serde_json::from_value(json!({
        "op":"edit","key":key,"digest":digest,"role":"user",
        "old":"before","text":"new","release":true
    })).unwrap();
    assert!(!release_with_digest.valid());
    let invalid: Action =
        serde_json::from_value(json!({"op":"restore","key":"x","digest":"y","backup":"z"}))
            .unwrap();
    assert!(!invalid.valid());
}

#[cfg(feature = "ssh-live")]
#[test]
fn candidate_rejects_test_sources_before_worker_launch() {
    tauri::async_runtime::block_on(async {
        let root = PathBuf::from(env!("MF_CANDIDATE_ROOT")).join("desktop");
        let backend = Backend::desktop(root.clone(), true);
        let id = Uuid::new_v4();
        for prefix in ["ssh-plan-", "ssh-preview-", "ssh-direct-", ""] {
            let mut req = request(json!({"op":"status"}), None);
            if !prefix.is_empty() {
                req.source_id = format!("{prefix}{id}");
                req.preview_revision = Some(1);
            }
            assert_eq!(backend.request(req).await.unwrap_err(), "SSH_INVALID_REQUEST");
        }
        let mut req = request(json!({"op":"disconnect"}), Some("expired"));
        req.source_id = format!("ssh-live-{id}");
        req.preview_revision = Some(1);
        let plan = protocol::DynamicPlan {
            source: req.source_id.clone(), revision: 1, port: 22, endpoint: [0; 32],
            key_file: false, memory_only: true, offline: None,
            live: Some(protocol::LiveTarget {
                host: "example.invalid".into(), login: "fixture".into(), home: None,
                identity: None, interval: None, count: None, control: None,
            }),
        };
        assert!(plan.live_only());
        let mut invalid = plan.clone();
        invalid.live.as_mut().unwrap().control = Some(protocol::TrustControl::LabKeys {});
        assert!(!invalid.live_only());
        let (jobs, _rx) = mpsc::channel(1);
        *backend.active.lock().unwrap() = Some(Link {
            snapshot_id: None, source_id: req.source_id.clone(), generation: "new".into(),
            jobs, task: tokio::spawn(std::future::pending()), plan: Some(plan), starting: false,
        });
        assert_eq!(backend.request(req).await.unwrap_err(), "SSH_STALE_CONNECTION");
        assert_eq!(backend.active.lock().unwrap().as_ref().unwrap().generation, "new");
        assert!(!root.exists());
    });
}
