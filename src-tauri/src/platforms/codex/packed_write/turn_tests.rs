use super::*;

#[test]
fn replay_65_turns_prunes_only_dependent_checkpoints_and_restores() {
    use packed_write::turns::{plan, save_turns, save_with_context};
    use serde_json::json;
    for packed in [false, true] {
        let mut f = Case::new();
        if !packed {
            fs::remove_file(&f.path).unwrap();
            f.path = f.path.with_extension("");
        }
        let encode = |s: &str| {
            if packed {
                zstd::stream::encode_all(s.as_bytes(), 1).unwrap()
            } else {
                s.as_bytes().to_vec()
            }
        };
        let checkpoint = |value: &str| {
            format!(
                "{}\n{}\n",
                json!({"type":"compacted","payload":{"message":value,"replacement_history":[{"type":"message","role":"user","content":[{"type":"input_text","text":value}]}]}}),
                json!({"type":"event_msg","payload":{"type":"context_compacted"}})
            )
        };
        let event = |value: Value| format!("{}\n", json!({"type":"event_msg","payload":value}));
        let mut raw = String::from("{\"type\":\"session_meta\",\"payload\":{\"id\":\"t\"}}\n");
        let mut expected = raw.clone();
        let db = f.open("thread_history");
        db.execute_batch("CREATE TABLE thread_turns(thread_id,turn_id,rollout_ordinal,rollout_byte_offset,rollout_end_byte_offset);
          CREATE TABLE thread_items(thread_id,turn_id,rollout_ordinal,item_type);
          CREATE TABLE thread_history_projection_state(thread_id,next_rollout_byte_offset,next_rollout_ordinal);").unwrap();
        for n in 1..=65 {
            let id = n.to_string();
            let start = raw.len();
            let index = raw.lines().count();
            let prefix = event(json!({"type":"task_started","turn_id":id}))
                + &event(json!({"type":"user_message","message":format!("question-{n}")}));
            let suffix = event(json!({"type":"agent_message","message":format!("answer-{n}")}))
                + &event(json!({"type":"task_complete","turn_id":id}));
            raw.push_str(&prefix);
            if n == 62 {
                db.execute(
                    "INSERT INTO thread_items VALUES('t','62',?1,'contextCompaction')",
                    [index + 3],
                )
                .unwrap();
                raw.push_str(&checkpoint("private-reworded"));
            }
            db.execute(
                "INSERT INTO thread_items VALUES('t',?1,?2,'agentMessage')",
                params![id, raw.lines().count()],
            )
            .unwrap();
            raw.push_str(&suffix);
            db.execute(
                "INSERT INTO thread_turns VALUES('t',?1,?2,?3,?4)",
                params![id, index, start, raw.len()],
            )
            .unwrap();
            if !(58..=61).contains(&n) {
                expected.push_str(&prefix);
                expected.push_str(&suffix);
            }
            if n == 56 {
                raw.push_str(&checkpoint("trusted"));
                expected.push_str(&checkpoint("trusted"));
            }
            if n == 58 {
                raw.push_str(&checkpoint("private"));
            }
        }
        db.execute(
            "INSERT INTO thread_history_projection_state VALUES ('t',?1,?2)",
            params![raw.len(), raw.lines().count()],
        )
        .unwrap();
        let before = encode(&raw);
        fs::write(&f.path, &before).unwrap();
        let view = plan(&f.settings, &f.key).unwrap();
        let row = &view["turns"][57];
        assert_eq!(row["blocked"], false);
        assert_eq!(row["summaries"], 2);
        let hash = view["digest"].as_str().unwrap();
        let ids = &[57, 58, 59, 60];
        assert!(save_with_context(&f.db, &f.settings, &f.key, hash, ids, None, true).is_err());
        let run = || save_turns(&f.db, &f.settings, &f.key, hash, ids, None);
        db.execute(
            "UPDATE thread_items SET item_type='unknown' WHERE item_type='contextCompaction'",
            [],
        )
        .unwrap();
        assert!(run().is_err());
        assert_eq!(f.bytes(), before);
        db.execute(
            "UPDATE thread_items SET item_type='contextCompaction' WHERE item_type='unknown'",
            [],
        )
        .unwrap();
        run().unwrap();
        let bytes = if packed {
            zstd::stream::decode_all(f.bytes().as_slice()).unwrap()
        } else {
            f.bytes()
        };
        assert_eq!(bytes, expected.as_bytes());
        assert_eq!(
            db.query_row("SELECT count(*) FROM thread_items", [], |r| r
                .get::<_, usize>(0))
                .unwrap(),
            61
        );
        assert_eq!(db.query_row("SELECT next_rollout_byte_offset,next_rollout_ordinal FROM thread_history_projection_state",[],|r|Ok((r.get::<_,usize>(0)?,r.get::<_,usize>(1)?))).unwrap(),(expected.len(),expected.lines().count()));
        assert_eq!(
            plan(&f.settings, &f.key).unwrap()["turns"]
                .as_array()
                .unwrap()
                .len(),
            61
        );
        f.undo(f.logs()[0].id).unwrap();
        assert_eq!(f.bytes(), before);
        assert_eq!(
            db.query_row("SELECT count(*) FROM thread_items", [], |r| r
                .get::<_, usize>(0))
                .unwrap(),
            66
        );
        let oversized = raw.replace("answer-65", &"large".repeat(16000));
        fs::write(&f.path, encode(&oversized)).unwrap();
        let view = plan(&f.settings, &f.key).unwrap();
        let hash = view["digest"].as_str().unwrap();
        let err = save_turns(&f.db, &f.settings, &f.key, hash, ids, None).unwrap_err();
        assert!(err.contains("未确认"), "{err}");
        assert_eq!(f.bytes(), encode(&oversized));
        db.execute(
            "UPDATE thread_turns SET rollout_end_byte_offset=?1 WHERE turn_id='65'",
            [oversized.len()],
        )
        .unwrap();
        db.execute(
            "UPDATE thread_history_projection_state SET next_rollout_byte_offset=?1",
            [oversized.len()],
        )
        .unwrap();
        save_with_context(&f.db, &f.settings, &f.key, hash, ids, None, true).unwrap();
        let result = if packed {
            zstd::stream::decode_all(f.bytes().as_slice()).unwrap()
        } else {
            f.bytes()
        };
        assert!(String::from_utf8(result)
            .unwrap()
            .contains("synthetic-clean"));
        let latest = f.logs().iter().map(|l| l.id).max().unwrap();
        f.undo(latest).unwrap();
        assert_eq!(f.bytes(), encode(&oversized));
    }
}

#[test]
fn plain_and_packed_whole_turns_roundtrip() {
    use packed_write::turns::{plan, save_turns};
    for packed in [false, true] {
        let mut f = Case::new();
        if !packed {
            fs::remove_file(&f.path).unwrap();
            f.path = f.path.with_extension("");
        }
        let meta = "{\"type\":\"session_meta\",\"payload\":{\"id\":\"t\"}}\n";
        let turn = |id: &str, msg: &str| {
            let events = [
                serde_json::json!({"type":"task_started","turn_id":id}),
                serde_json::json!({"type":"user_message","message":msg}),
                serde_json::json!({"type":"exec_command_end","output":format!("tool-{id}")}),
                serde_json::json!({"type":"agent_message","message":format!("answer-{id}")}),
                serde_json::json!({"type":"task_complete","turn_id":id}),
            ];
            events
                .into_iter()
                .map(|e| {
                    format!(
                        "{}\r\n",
                        serde_json::json!({"type":"event_msg","payload":e})
                    )
                })
                .collect::<String>()
        };
        let a = turn("a", "旧提问");
        let b = turn("b", "");
        let c = turn("c", "剩余");
        let raw = format!("{meta}{a}{b}{c}");
        let short = format!("{meta}{c}");
        let encode = |s: &str| {
            if packed {
                zstd::stream::encode_all(s.as_bytes(), 1).unwrap()
            } else {
                s.as_bytes().to_vec()
            }
        };
        let before = encode(&raw);
        fs::write(&f.path, &before).unwrap();
        let hist = f.open("thread_history");
        let state = f.open("state");
        hist.execute_batch("CREATE TABLE thread_turns(thread_id,turn_id,rollout_byte_offset,rollout_end_byte_offset);
        CREATE TABLE thread_items(thread_id,turn_id,rollout_ordinal);
        CREATE TABLE thread_history_projection_state(thread_id,next_rollout_byte_offset);
        INSERT INTO thread_items VALUES('other','b',88);").unwrap();
        let mut pos = meta.len();
        for (n, (id, s)) in [("a", &a), ("b", &b), ("c", &c)].iter().enumerate() {
            hist.execute(
                "INSERT INTO thread_turns VALUES('t',?1,?2,?3)",
                params![id, pos, pos + s.len()],
            )
            .unwrap();
            hist.execute(
                "INSERT INTO thread_items VALUES('t',?1,?2)",
                params![id, n * 5 + 2],
            )
            .unwrap();
            pos += s.len();
        }
        hist.execute(
            "INSERT INTO thread_history_projection_state VALUES('t',?1)",
            [pos],
        )
        .unwrap();
        state
            .execute_batch("CREATE TABLE threads(id,rollout_path,first_user_message,preview,title)")
            .unwrap();
        state
            .execute(
                "INSERT INTO threads VALUES('t',?1,'旧提问','旧提问','custom')",
                [&f.key],
            )
            .unwrap();
        let preview = plan(&f.settings, &f.key).unwrap();
        assert_eq!(preview["turns"][1]["prompt"], "");
        let version = preview["digest"].as_str().unwrap();
        let run =
            |indices: &[usize]| save_turns(&f.db, &f.settings, &f.key, version, indices, None);
        for invalid in [&[0, 0][..], &[0, 1, 2], &[3], &[]] {
            assert!(run(invalid).is_err());
        }
        let summary = || {
            state
                .query_row(
                    "SELECT first_user_message,preview,title FROM threads",
                    [],
                    |r| {
                        Ok((
                            r.get::<_, String>(0)?,
                            r.get::<_, String>(1)?,
                            r.get::<_, String>(2)?,
                        ))
                    },
                )
                .unwrap()
        };
        let offset = || {
            hist.query_row(
                "SELECT next_rollout_byte_offset FROM thread_history_projection_state",
                [],
                |r| r.get::<_, usize>(0),
            )
            .unwrap()
        };
        packed_write::INTERRUPT.with(|v| v.set(true));
        assert!(run(&[0, 1]).is_err());
        assert_eq!(f.bytes(), before);
        assert_eq!(offset(), raw.len());
        assert!(f.logs().is_empty());
        run(&[0, 1]).unwrap();
        assert!(run(&[0, 1]).is_err());
        let after = f.bytes();
        let data = if packed {
            zstd::stream::decode_all(after.as_slice()).unwrap()
        } else {
            after.clone()
        };
        assert_eq!(data, short.as_bytes());
        assert_eq!(summary(), ("剩余".into(), "剩余".into(), "custom".into()));
        assert_eq!(offset(), short.len());
        assert_eq!(
            hist.query_row(
                "SELECT rollout_ordinal FROM thread_items WHERE thread_id='t'",
                [],
                |r| r.get::<_, i64>(0)
            )
            .unwrap(),
            2
        );
        assert_eq!(
            hist.query_row("SELECT count(*) FROM thread_turns", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            1
        );
        let log = f.logs()[0].id;
        hist.execute(
            "UPDATE thread_items SET rollout_ordinal=99 WHERE thread_id='t'",
            [],
        )
        .unwrap();
        assert!(f.undo(log).is_err());
        assert_eq!(f.bytes(), after);
        hist.execute(
            "UPDATE thread_items SET rollout_ordinal=2 WHERE thread_id='t'",
            [],
        )
        .unwrap();
        f.undo(log).unwrap();
        assert_eq!(f.bytes(), before);
        assert_eq!(offset(), raw.len());
        assert_eq!(
            summary(),
            ("旧提问".into(), "旧提问".into(), "custom".into())
        );
        assert_eq!(
            hist.query_row("SELECT count(*) FROM thread_items", [], |r| r
                .get::<_, i64>(0))
                .unwrap(),
            4
        );
        for end in [
            "{\"type\":\"compacted\",\"payload\":{}}\n",
            "{\"type\":\"event_msg\",\"payload\":{\"type\":\"task_started\",\"turn_id\":\"x\"}}\n",
            &a,
        ] {
            fs::write(&f.path, encode(&format!("{raw}{end}"))).unwrap();
            if let Ok(view) = plan(&f.settings, &f.key) {
                assert_eq!(view["turns"][0]["blocked"], true);
                assert!(save_turns(
                    &f.db,
                    &f.settings,
                    &f.key,
                    view["digest"].as_str().unwrap(),
                    &[0],
                    None
                )
                .is_err());
            }
        }
    }
}

#[test]
fn whole_turns_projection_compatibility() {
    use packed_write::turns::{plan, save_turns};
    for packed in [false, true] {
        let mut f = Case::new();
        if !packed {
            fs::remove_file(&f.path).unwrap();
            f.path = f.path.with_extension("");
        }
        let encode = |s: &str| {
            if packed {
                zstd::stream::encode_all(s.as_bytes(), 1).unwrap()
            } else {
                s.as_bytes().to_vec()
            }
        };
        let meta = "{\"type\":\"session_meta\",\"payload\":{\"id\":\"t\"}}\n";
        let event = |kind: &str, id: &str| {
            format!(
                "{}\n",
                serde_json::json!({
                    "type":"event_msg","payload":{"type":kind,"turn_id":id}
                })
            )
        };
        let turn = |id: &str| {
            event("task_started", id)
                + &event("user_message", id)
                + &event("agent_message", id)
                + &event("task_complete", id)
        };
        let late = |id: &str| {
            format!(
                "{}\n",
                serde_json::json!({
                    "type":"event_msg","payload":{"type":"item_completed","turn_id":id,
                    "item":{"type":"CommandExecution","id":"command"}}
                })
            )
        };
        let broken = "{\"type\":\"response_item\",\"payload\":{\"type\":\"reasoning\",\"encrypted_content\":\"cut\n";
        let a = turn("a");
        let b = turn("b") + &late("b");
        let c = turn("c");
        let marker = "{\"type\":\"compacted\",\"payload\":{\"message\":\"summary\"}}\n";
        for extra in [
            late("other"),
            format!("{marker}{}", late("a")),
            late("a").replace("CommandExecution", "UserMessage"),
        ] {
            fs::write(&f.path, encode(&format!("{meta}{a}{extra}{c}"))).unwrap();
            assert!(plan(&f.settings, &f.key).is_err());
        }
        let bad = a.replacen('\n', &format!("\n{broken}"), 1);
        fs::write(&f.path, encode(&format!("{meta}{bad}{c}"))).unwrap();
        if packed {
            assert!(plan(&f.settings, &f.key).is_err());
        }
        let prefix = format!("{meta}{}{marker}", if packed { a } else { bad });
        let raw = format!("{prefix}{b}{c}");
        let original = encode(&raw);
        fs::write(&f.path, &original).unwrap();
        let hist = f.open("thread_history");
        hist.execute_batch("CREATE TABLE thread_turns(thread_id,turn_id,rollout_ordinal,rollout_byte_offset,rollout_end_byte_offset);
        CREATE TABLE thread_items(thread_id,turn_id,rollout_ordinal,body);
        CREATE TABLE thread_history_projection_state(thread_id,next_rollout_byte_offset,next_rollout_ordinal);
        CREATE TABLE thread_realtime_items(thread_id);
        CREATE TRIGGER cleanup AFTER DELETE ON thread_history_projection_state
          BEGIN DELETE FROM thread_realtime_items WHERE thread_id = OLD.thread_id; END;
        INSERT INTO thread_realtime_items VALUES ('other'),('t');
        INSERT INTO thread_items VALUES ('t','b',7,'late'), ('t','c',12,'last');").unwrap();
        hist.execute(
            "INSERT INTO thread_turns VALUES('t','b',6,?1,?2),('t','c',11,?2,?3)",
            params![prefix.len(), prefix.len() + b.len(), raw.len()],
        )
        .unwrap();
        hist.execute(
            "INSERT INTO thread_history_projection_state VALUES('t',?1,15)",
            [raw.len()],
        )
        .unwrap();
        if !packed {
            hist.execute(
                "INSERT INTO thread_items VALUES('t','a',2,?1)",
                ["x".repeat(21 * 1024 * 1024)],
            )
            .unwrap();
        }
        let view = plan(&f.settings, &f.key).unwrap();
        assert_eq!(view["turns"][0]["compacted"], true);
        assert_eq!(view["turns"][0]["damaged"], !packed);
        assert_eq!(view["turns"][1]["count"], 5);
        let run = || {
            save_turns(
                &f.db,
                &f.settings,
                &f.key,
                view["digest"].as_str().unwrap(),
                &[1],
                None,
            )
        };
        assert!(run().unwrap_err().contains("实时"));
        hist.execute_batch(
            "DELETE FROM thread_realtime_items WHERE thread_id='t';
            CREATE TRIGGER unexpected AFTER DELETE ON thread_items BEGIN SELECT 1; END;",
        )
        .unwrap();
        assert!(run().unwrap_err().contains("触发器"));
        hist.execute_batch("DROP TRIGGER unexpected;").unwrap();
        if !packed {
            hist.execute_batch(
                "UPDATE thread_history_projection_state SET next_rollout_ordinal=14",
            )
            .unwrap();
            assert!(run().unwrap_err().contains("游标"));
            hist.execute_batch(
                "UPDATE thread_history_projection_state SET next_rollout_ordinal=15",
            )
            .unwrap();
        }
        assert_eq!(f.bytes(), original);
        run().unwrap();
        let short = format!("{prefix}{c}");
        let after = if packed {
            zstd::stream::decode_all(&f.bytes()[..]).unwrap()
        } else {
            f.bytes()
        };
        assert_eq!(after, short.as_bytes());
        let cursor = || {
            hist.query_row("SELECT next_rollout_byte_offset,next_rollout_ordinal FROM thread_history_projection_state",[],|row| Ok((row.get::<_,usize>(0)?,row.get::<_,usize>(1)?))).unwrap()
        };
        assert_eq!(cursor(), (short.len(), 10));
        assert_eq!(
            hist.query_row(
                "SELECT rollout_ordinal FROM thread_turns WHERE turn_id='c'",
                [],
                |row| row.get::<_, usize>(0)
            )
            .unwrap(),
            6
        );
        f.undo(f.logs()[0].id).unwrap();
        assert_eq!(f.bytes(), original);
        assert_eq!(cursor(), (raw.len(), 15));
        assert_eq!(
            hist.query_row("SELECT thread_id FROM thread_realtime_items", [], |row| row
                .get::<_, String>(0))
                .unwrap(),
            "other"
        );
    }
}

#[test]
fn whole_turns_reject_oversize_files_before_reading() {
    let mut f = Case::new();
    fs::remove_file(&f.path).unwrap();
    f.path = f.path.with_extension("");
    File::create(&f.path)
        .unwrap()
        .set_len(1024 * 1024 * 1024 + 1)
        .unwrap();
    let error = packed_write::turns::plan(&f.settings, &f.key).unwrap_err();
    assert!(error.contains("1073741825") && error.contains("1 GiB"));
    assert!(f.logs().is_empty());
}

#[test]
#[ignore = "explicit large-file whole-turn matrix, up to 4 GiB of temporary storage"]
fn large_turn_matrix() {
    use packed_write::turns::{plan, save_turns};
    use std::io::Write;
    for mb in [100usize, 500, 1024] {
        for packed in [false, true] {
            let start = std::time::Instant::now();
            let mut f = Case::new();
            if !packed {
                fs::remove_file(&f.path).unwrap();
                f.path = f.path.with_extension("");
            }
            let meta = "{\"type\":\"session_meta\",\"payload\":{\"id\":\"t\"}}\n";
            let turn = |id: &str| {
                format!("{{\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_started\",\"turn_id\":\"{id}\"}}}}\n{{\"type\":\"event_msg\",\"payload\":{{\"type\":\"user_message\",\"message\":\"{id}\"}}}}\n{{\"type\":\"event_msg\",\"payload\":{{\"type\":\"task_complete\",\"turn_id\":\"{id}\"}}}}\r\n")
            };
            let a = turn("a");
            let end = turn("b") + &turn("c");
            let prefix = "{\"type\":\"turn_context\",\"payload\":{\"type\":\"function_call_output\",\"padding\":\"";
            let suffix = "\"}}\n";
            let total = mb * 1024 * 1024;
            let mut remain = total - meta.len() - a.len() - end.len();
            let mut output: Box<dyn Write> = if packed {
                Box::new(
                    zstd::stream::write::Encoder::new(File::create(&f.path).unwrap(), 1)
                        .unwrap()
                        .auto_finish(),
                )
            } else {
                Box::new(File::create(&f.path).unwrap())
            };
            output.write_all(meta.as_bytes()).unwrap();
            output.write_all(a.as_bytes()).unwrap();
            let mut data = vec![b'x'; 1000 * 1024];
            if mb == 100 && packed {
                let mut state = 17u32;
                for b in &mut data {
                    state = state.wrapping_mul(1664525).wrapping_add(1013904223);
                    *b = b'0' + (state >> 27) as u8;
                }
            }
            while remain > 0 {
                let n = remain.min(1000 * 1024);
                output.write_all(prefix.as_bytes()).unwrap();
                output
                    .write_all(&data[..n - prefix.len() - suffix.len()])
                    .unwrap();
                output.write_all(suffix.as_bytes()).unwrap();
                remain -= n;
            }
            output.write_all(end.as_bytes()).unwrap();
            drop(output);
            let stored = f.path.metadata().unwrap().len();
            if mb == 100 {
                assert!(stored > 32 * 1024 * 1024);
                let detail = f.read();
                assert_eq!(detail.blocks[0].source_meta["displayLimited"], true);
                assert!(detail.blocks.iter().all(|block| !block.editable));
            }
            let hist = f.open("thread_history");
            hist.execute_batch("CREATE TABLE thread_turns(thread_id,turn_id,rollout_byte_offset,rollout_end_byte_offset);
                CREATE TABLE thread_items(thread_id,turn_id,rollout_ordinal);
                CREATE TABLE thread_history_projection_state(thread_id,next_rollout_byte_offset);").unwrap();
            hist.execute(
                "INSERT INTO thread_history_projection_state VALUES('t',?1)",
                [total],
            )
            .unwrap();
            let cursor = || {
                hist.query_row(
                    "SELECT next_rollout_byte_offset FROM thread_history_projection_state",
                    [],
                    |r| r.get::<_, usize>(0),
                )
                .unwrap()
            };
            let view = plan(&f.settings, &f.key).unwrap();
            let hash = view["digest"].as_str().unwrap();
            assert_eq!(view["turns"].as_array().unwrap().len(), 3);
            save_turns(&f.db, &f.settings, &f.key, hash, &[0, 2], None).unwrap();
            assert_eq!(cursor(), total - a.len() - turn("c").len());
            let next = plan(&f.settings, &f.key).unwrap();
            assert_eq!(next["turns"][0]["prompt"], "b");
            assert_eq!(next["turns"].as_array().unwrap().len(), 1);
            f.undo(f.logs()[0].id).unwrap();
            assert!(fs::read_dir(f.home.join("session-backups"))
                .unwrap()
                .flatten()
                .all(|entry| !entry.path().to_string_lossy().ends_with(".tmp")));
            assert_eq!(cursor(), total);
            assert_eq!(plan(&f.settings, &f.key).unwrap()["digest"], hash);
            eprintln!(
                "local {mb} MiB packed={packed} disk={stored} roundtrip OK {:?}",
                start.elapsed()
            );
        }
    }
}

#[test]
fn replay_long_history_fences_damage_and_preserves_named_outputs() {
    use packed_write::turns::{plan, save_turns, save_with_context};
    use serde_json::json;
    for packed in [false, true] {
        let mut f = Case::new();
        if !packed {
            fs::remove_file(&f.path).unwrap();
            f.path = f.path.with_extension("");
        }
        let row =
            |kind: &str, payload: Value| format!("{}\n", json!({"type":kind,"payload":payload}));
        let mut raw = row("session_meta", json!({"id":"t"}));
        let mut expected = raw.clone();
        for i in 1..=71 {
            let id = i.to_string();
            let mut body = row("event_msg", json!({"type":"task_started","turn_id":id}));
            body += &row("token_usage_record", json!({"turn_id":id,"usage":{}}));
            body += &row("world_state", json!({}));
            body += &row(
                "event_msg",
                json!({"type":"token_count","info":{"model_context_window":256000}}),
            );
            body += &row(
                "response_item",
                json!({"type":"message","role":"user","content":format!("question-{i}")}),
            );
            if i == 8 && !packed {
                body += "{\"type\":\"response_item\",\"payload\":{\"type\":\"reasoning\",\"encrypted_content\":\"cut\n";
            }
            if i == 1 || (58..=61).contains(&i) {
                body += &row(
                    "response_item",
                    json!({"type":"function_call_output","id":id,"name":"fixture","output":"result"}),
                );
            }
            if i >= 62 {
                for _ in 0..5 {
                    body += &row(
                        "response_item",
                        json!({"type":"message","role":"assistant","content":"z".repeat(91000)}),
                    );
                }
            }
            body += &row("event_msg", json!({"type":"task_complete","turn_id":id}));
            raw += &body;
            if !(58..=61).contains(&i) {
                expected += &body;
            }
            if [
                4, 7, 10, 12, 14, 17, 20, 23, 26, 28, 32, 34, 37, 40, 45, 47, 53, 56, 58, 62, 67,
                70,
            ]
            .contains(&i)
            {
                let label = if i <= 56 { "trusted" } else { "private" };
                let mark = row("compacted", json!({"message":label}));
                raw += &mark;
                if i <= 56 {
                    expected += &mark;
                }
            }
        }
        let original = if packed {
            zstd::stream::encode_all(raw.as_bytes(), 1).unwrap()
        } else {
            raw.into_bytes()
        };
        fs::write(&f.path, &original).unwrap();
        let view = plan(&f.settings, &f.key).unwrap();
        let turns = view["turns"].as_array().unwrap();
        assert_eq!(turns.len(), 71);
        assert_eq!(turns[57]["summaries"], 4);
        assert!(turns[57]["replay"].as_u64().unwrap() > 4500000);
        if !packed {
            assert_eq!(turns[0]["reason"], "damage");
            assert_eq!(turns[7]["reason"], "near");
            assert_eq!(turns[9]["reason"], "damage");
        }
        assert!(turns[if packed { 0 } else { 10 }..]
            .iter()
            .all(|t| t["blocked"] == false));
        let version = view["digest"].as_str().unwrap();
        let ids = &[57, 58, 59, 60];
        assert!(save_turns(&f.db, &f.settings, &f.key, version, ids, None).is_err());
        assert_eq!(f.bytes(), original);
        save_with_context(&f.db, &f.settings, &f.key, version, ids, None, true).unwrap();
        let actual = if packed {
            zstd::stream::decode_all(f.bytes().as_slice()).unwrap()
        } else {
            f.bytes()
        };
        assert_eq!(
            actual.strip_prefix(expected.as_bytes()).unwrap(),
            b"{\"type\":\"compacted\",\"payload\":{\"message\":\"synthetic-clean\"}}\n"
        );
        assert_eq!(
            plan(&f.settings, &f.key).unwrap()["turns"]
                .as_array()
                .unwrap()
                .len(),
            67
        );
        f.undo(f.logs()[0].id).unwrap();
        assert_eq!(f.bytes(), original);
    }
}

#[test]
fn piecewise_ordinals_survive_consecutive_cuts_and_undo() {
    use packed_write::turns::{plan, save_turns};
    use serde_json::json;
    for packed in [false, true] {
        let mut f = Case::new();
        if !packed {
            fs::remove_file(&f.path).unwrap();
            f.path = f.path.with_extension("");
        }
        let db = f.open("thread_history");
        db.execute_batch("CREATE TABLE thread_turns(thread_id,turn_id,rollout_ordinal,rollout_byte_offset,rollout_end_byte_offset,rollout_end_ordinal);
            CREATE TABLE thread_items(thread_id,turn_id,rollout_ordinal,item_type,updated_at_ordinal);
            CREATE TABLE thread_history_projection_state(thread_id,next_rollout_byte_offset,next_rollout_ordinal,items_revision,items_revision_byte_offset);").unwrap();
        let row = |ordinal: usize, kind: &str, payload: Value| {
            format!(
                "{}\r\n",
                json!({"ordinal":ordinal,"type":kind,"payload":payload})
            )
        };
        let mut raw = row(0, "session_meta", json!({"id":"t"}));
        let mut seq = 1usize;
        let mut coords = vec![];
        for n in 1..=71 {
            if n == 64 {
                seq += 38;
            }
            let id = n.to_string();
            let start = raw.len();
            coords.push((start, seq));
            raw += &row(
                seq,
                "event_msg",
                json!({"type":"task_started","turn_id":id}),
            );
            if n == 8 && !packed {
                raw+="{\"type\":\"response_item\",\"payload\":{\"type\":\"reasoning\",\"encrypted_content\":\"cut\n";
            }
            raw += &row(
                seq + 1,
                "event_msg",
                json!({"ordinal":999,"type":"user_message","message":id}),
            );
            db.execute(
                "INSERT INTO thread_items VALUES ('t',?1,?2,'userMessage',?2)",
                params![id, seq + 1],
            )
            .unwrap();
            let mark = matches!(n, 56 | 58 | 62 | 67 | 70);
            if mark {
                raw += &row(seq + 2, "compacted", json!({"message":"checkpoint"}));
                db.execute(
                    "INSERT INTO thread_items VALUES ('t',?1,?2,'contextCompaction',?2)",
                    params![id, seq + 2],
                )
                .unwrap();
            }
            raw += &row(
                seq + 2 + usize::from(mark),
                "event_msg",
                json!({"type":"task_complete","turn_id":id}),
            );
            db.execute(
                "INSERT INTO thread_turns VALUES ('t',?1,?2,?3,?4,?5)",
                params![id, seq, start, raw.len(), seq + 2 + usize::from(mark)],
            )
            .unwrap();
            seq += 3 + usize::from(mark);
        }
        db.execute(
            "INSERT INTO thread_history_projection_state VALUES ('t',?1,?2,'old',?1)",
            params![raw.len(), seq],
        )
        .unwrap();
        let original = if packed {
            zstd::stream::encode_all(raw.as_bytes(), 1).unwrap()
        } else {
            raw.as_bytes().to_vec()
        };
        fs::write(&f.path, &original).unwrap();
        let version = || {
            plan(&f.settings, &f.key).unwrap()["digest"]
                .as_str()
                .unwrap()
                .to_owned()
        };
        let cursor = || {
            db.query_row("SELECT next_rollout_byte_offset,next_rollout_ordinal FROM thread_history_projection_state",[],|r|Ok((r.get::<_,usize>(0)?,r.get::<_,usize>(1)?))).unwrap()
        };
        let cut = |ids: &[usize]| {
            save_turns(&f.db, &f.settings, &f.key, &version(), ids, None).unwrap();
            f.logs().iter().map(|l| l.id).max().unwrap()
        };
        let pos = |n: usize| {
            db.query_row(
                "SELECT rollout_ordinal FROM thread_turns WHERE turn_id=?1",
                [n.to_string()],
                |r| r.get::<_, usize>(0),
            )
            .unwrap()
        };
        for (table, field, id) in [
            ("thread_turns", "rollout_byte_offset", "64"),
            ("thread_turns", "rollout_ordinal", "69"),
            ("thread_items", "rollout_ordinal", "71"),
        ] {
            let update = |delta: i64| {
                db.execute(
                    &format!("UPDATE {table} SET {field}={field}+?1 WHERE turn_id=?2"),
                    params![delta, id],
                )
                .unwrap()
            };
            update(3);
            assert!(
                save_turns(&f.db, &f.settings, &f.key, &version(), &[70], None)
                    .unwrap_err()
                    .contains("游标")
            );
            update(-3);
            assert_eq!(f.bytes(), original);
            assert!(f.logs().is_empty());
        }
        let verify = |restored: bool| {
            let (end, next) = cursor();
            let (token,offset):(String,usize)=db.query_row("SELECT items_revision,items_revision_byte_offset FROM thread_history_projection_state",[],|r| Ok((r.get(0)?,r.get(1)?))).unwrap();
            assert_eq!(token == "old", restored);
            assert_eq!(offset, end);
            let content = if packed {
                f.raw()
            } else {
                fs::read_to_string(&f.path).unwrap()
            };
            assert_eq!(content.len(), end);
            for line in content.lines().filter(|s| !s.contains("encrypted_content")) {
                let v: Value = serde_json::from_str(line).unwrap();
                let p = &v["payload"];
                let n = v["ordinal"].as_u64().unwrap() as usize;
                assert!(n < next);
                if p["type"] == "user_message" {
                    assert_eq!(p["ordinal"], 999);
                }
                if p["type"] == "task_complete" {
                    let end: usize = db
                        .query_row(
                            "SELECT rollout_end_ordinal FROM thread_turns WHERE turn_id=?1",
                            [p["turn_id"].as_str().unwrap()],
                            |r| r.get(0),
                        )
                        .unwrap();
                    assert_eq!(end, n);
                }
            }
            assert_eq!(db.query_row("SELECT count(*) FROM thread_items WHERE updated_at_ordinal!=rollout_ordinal OR updated_at_ordinal>=?1",[next],|r|r.get::<_,usize>(0)).unwrap(),0);
        };
        let last = cut(&[70]);
        verify(false);
        assert_eq!(cursor(), coords[70]);
        let tail = f.bytes();
        let second = cut(&[69]);
        assert_eq!(cursor(), coords[69]);
        f.undo(second).unwrap();
        assert_eq!(f.bytes(), tail);
        assert_eq!(cursor(), coords[70]);
        let middle = cut(&[57, 58, 59, 60]);
        verify(false);
        assert_eq!(pos(62), coords[61].1 - 13);
        assert_eq!(pos(64), coords[63].1 - 14);
        assert_eq!(pos(70), coords[69].1 - 15);
        assert_eq!(cursor().1, coords[70].1 - 16);
        assert_eq!(
            db.query_row(
                "SELECT count(*) FROM thread_items WHERE item_type='contextCompaction'",
                [],
                |r| r.get::<_, usize>(0)
            )
            .unwrap(),
            1
        );
        f.undo(middle).unwrap();
        assert_eq!(f.bytes(), tail);
        f.undo(last).unwrap();
        assert_eq!(f.bytes(), original);
        assert_eq!(cursor(), (raw.len(), seq));
        verify(true);
        // Plain fixture has an earlier damaged row without a checkpoint.
        if packed {
            let width = cut(&[27]);
            verify(false);
            assert!(f.raw().contains("\"ordinal\": 97,"));
            f.undo(width).unwrap();
            assert_eq!(f.bytes(), original);
        }
        let suffix = cut(&(63..71).collect::<Vec<_>>());
        assert_eq!(cursor(), (coords[63].0, coords[63].1 - 38));
        let previous = cut(&[62]);
        assert_eq!(cursor(), coords[62]);
        f.undo(previous).unwrap();
        f.undo(suffix).unwrap();
        assert_eq!(cursor(), (raw.len(), seq));
        assert_eq!(f.bytes(), original);
        for n in 1..=71 {
            assert_eq!(pos(n), coords[n - 1].1);
        }
    }
}

#[test]
fn native_checkpoint_tail_keeps_the_exact_prefix_without_compacting() {
    use packed_write::turns::{plan, save_turns, save_with_context};
    use serde_json::json;
    for packed in [false, true] {
        let mut f = Case::new();
        if !packed {
            fs::remove_file(&f.path).unwrap();
            f.path = f.path.with_extension("");
        }
        let encode = |text: &str| {
            if packed {
                zstd::stream::encode_all(text.as_bytes(), 1).unwrap()
            } else {
                text.as_bytes().to_vec()
            }
        };
        let event = |p: Value| format!("{}\r\n", json!({"type":"event_msg","payload":p}));
        let mut raw = String::from("{\"type\":\"session_meta\",\"payload\":{\"id\":\"t\"}}\r\n");
        let mut kept = String::new();
        let db = f.open("thread_history");
        db.execute_batch("CREATE TABLE thread_turns(thread_id,turn_id,rollout_ordinal,rollout_byte_offset,rollout_end_byte_offset);
             CREATE TABLE thread_items(thread_id,turn_id,rollout_ordinal,item_type);
             CREATE TABLE thread_history_projection_state(thread_id,next_rollout_byte_offset,next_rollout_ordinal,items_revision,items_revision_byte_offset);").unwrap();
        let mut seq = 1;
        for n in 1..=76 {
            let id = n.to_string();
            let start = raw.len();
            let mut body = event(json!({"type":"task_started","turn_id":id}));
            if n == 72 || n == 75 {
                let key = if n == 72 {
                    "native-safe"
                } else {
                    "native-removed"
                };
                body += &format!(
                    "{}\r\n",
                    json!({"type":"compacted","payload":{"message":"","replacement_history":[{"type":"compaction","encrypted_content":key}],"retained_context":{"tag":key}}})
                );
                body += &event(json!({"type":"context_compacted"}));
                db.execute(
                    "INSERT INTO thread_items VALUES ('t',?1,?2,'contextCompaction')",
                    params![id, seq + 1],
                )
                .unwrap();
            }
            body += &event(json!({"type":"token_count","info":{"model_context_window":4096}}));
            body += &event(
                json!({"type":"user_message","message":if n==74 {"x".repeat(200_000)} else {format!("question-{id}")}}),
            );
            body += &event(json!({"type":"task_complete","turn_id":id}));
            raw += &body;
            db.execute(
                "INSERT INTO thread_turns VALUES ('t',?1,?2,?3,?4)",
                params![id, seq, start, raw.len()],
            )
            .unwrap();
            seq += body.lines().count();
            if n == 74 {
                kept = raw.clone();
            }
            if n == 75 {
                let settings = event(json!({"type":"thread_settings_applied"}));
                raw += &settings;
                kept += &settings;
                seq += 1;
            }
        }
        db.execute(
            "INSERT INTO thread_history_projection_state VALUES ('t',?1,?2,'before',?1)",
            params![raw.len(), seq],
        )
        .unwrap();
        let original = encode(&raw);
        fs::write(&f.path, &original).unwrap();
        let view = plan(&f.settings, &f.key).unwrap();
        let digest = view["digest"].as_str().unwrap();
        let target = &view["turns"][74];
        assert_eq!(target["fallback"], true);
        assert_eq!(target["opaque"], true);
        assert_eq!(target["summaries"], 1);
        assert!(target["replay"].as_u64().unwrap() > 4096 * 48);
        assert_eq!(view["turns"][71]["fallback"], false);
        for ids in [&[74][..], &[72, 74, 75], &[71, 72, 73, 74, 75]] {
            assert!(
                save_with_context(&f.db, &f.settings, &f.key, digest, ids, None, true).is_err()
            );
        }
        assert!(
            save_with_context(&f.db, &f.settings, &f.key, digest, &[74, 75], None, true).is_err()
        );
        assert_eq!(f.bytes(), original);
        assert!(f.logs().is_empty());
        save_turns(&f.db, &f.settings, &f.key, digest, &[74, 75], None).unwrap();
        let decoded = if packed {
            f.raw()
        } else {
            fs::read_to_string(&f.path).unwrap()
        };
        assert_eq!(decoded, kept);
        assert_eq!(
            db.query_row("SELECT turn_id FROM thread_items", [], |r| r
                .get::<_, String>(0))
                .unwrap(),
            "72"
        );
        assert_eq!(db.query_row("SELECT next_rollout_byte_offset,items_revision_byte_offset FROM thread_history_projection_state",[],|r|Ok((r.get::<_,usize>(0)?,r.get::<_,usize>(1)?))).unwrap(),(kept.len(),kept.len()));
        assert_eq!(
            plan(&f.settings, &f.key).unwrap()["turns"]
                .as_array()
                .unwrap()
                .len(),
            74
        );
        f.undo(f.logs()[0].id).unwrap();
        assert_eq!(f.bytes(), original);
        assert_eq!(
            db.query_row("SELECT count(*) FROM thread_items", [], |r| r
                .get::<_, usize>(0))
                .unwrap(),
            2
        );
    }
}
