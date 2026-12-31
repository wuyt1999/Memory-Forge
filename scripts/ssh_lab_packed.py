"""Optional Linux filesystem integration. Uses only a stopped MemoryForge-Lab-A."""
import json
from pathlib import Path

import ssh_lab as lab


def exercise(program, parity, large=False):
    import contextlib
    import hashlib
    import json
    import os
    import sqlite3
    import subprocess
    import sys
    import tempfile

    assert os.getuid() != 0 and Path("/etc/mf-lab-id").read_text().strip() == "MemoryForge-Lab-A"
    os.umask(0o077)
    namespace = {"__name__": "fixture"}
    exec(compile(program, "fixture", "exec"), namespace)
    codec = namespace["PackedSession"]()
    thread = "22222222-3333-4444-8555-666666666666"
    question, answer = "合成测试 🌿", "Synthetic reply"
    rows = [
        dict(type="session_meta", payload=dict(id=thread)),
        dict(type="response_item", payload=dict(type="message", role="user", content=question)),
        dict(type="event_msg", payload=dict(type="user_message", message=question)),
        dict(type="response_item", payload=dict(type="message", role="assistant", content=answer)),
        dict(type="event_msg", payload=dict(type="user_message", message="untouched")),
    ]
    raw = b"".join(json.dumps(row, ensure_ascii=False).encode() + b"\r\n" for row in rows)
    # Concatenated frames, split inside a row, must undo byte-for-byte.
    initial = codec.encode(raw[:23]) + codec.encode(raw[23:])

    def sha(data):
        return hashlib.sha256(data).hexdigest()

    def call(op, **extra):
        with path.open("rb") as recording:
            head = recording.read(4096)
        request = dict(op=op, home=str(home), path=path.name, thread=thread, size=path.stat().st_size,
                       length=len(head), prefix=sha(head), mtime=int(path.stat().st_mtime))
        request.update(extra)
        # Use the same stdin framing and interpreter flags as session_helper over SSH.
        loader = 'import sys;exec(compile(sys.stdin.buffer.read(int(sys.stdin.buffer.readline())),"mf-helper","exec"))'
        source = program.encode()
        packet = str(len(source)).encode() + b"\n" + source + json.dumps(request).encode()
        result = subprocess.run([sys.executable, "-I", "-B", "-c", loader],
                                input=packet, check=True,
                                capture_output=True, timeout=90 if large else 20)
        return json.loads(result.stdout)

    if large:
        import base64
        import resource
        import shutil
        import time
        assert shutil.disk_usage("/tmp").free > 6 * 1024**3
        meta = raw.splitlines(keepends=True)[0]

        def turn(tid):
            return b"".join(json.dumps(dict(type="event_msg", payload=p)).encode() + b"\r\n"
                for p in [dict(type="task_started", turn_id=tid), dict(type="user_message", message=tid),
                          dict(type="task_complete", turn_id=tid)])

        a, b, c = (turn(i) for i in ("a", "b", "c"))
        for mb in (100, 500, 1024):
            for packed in (False, True):
                with tempfile.TemporaryDirectory(prefix="mf-turn-large-", dir="/tmp") as folder:
                    start = time.monotonic()
                    home = Path(folder)
                    sessions = home / "sessions"
                    sessions.mkdir()
                    path = sessions / ("rollout-" + thread + (".jsonl.zst" if packed else ".jsonl"))
                    total = mb * 1024**2
                    pad = base64.b64encode(os.urandom(786432)) if mb == 100 else b"x" * 1048576
                    remaining = total - len(meta + a + b + c)
                    prefix, suffix = b'{"type":"turn_context","payload":{"pad":"', b'"}}\n'
                    with path.open("wb") as f:
                        def emit(data):
                            f.write(codec.frame(data) if packed else data)
                        emit(meta + a)
                        while remaining:
                            length = min(remaining, 1048576)
                            emit(prefix + pad[:length-len(prefix)-len(suffix)] + suffix)
                            remaining -= length
                        emit(b + c)
                    os.utime(path, (100,100))
                    stored = path.stat().st_size
                    assert mb != 100 or stored > 32 * 1024**2
                    hist = home / "thread_history_1.sqlite"
                    with contextlib.closing(sqlite3.connect(hist)) as db:
                        db.executescript("""
                            CREATE TABLE thread_items(thread_id,turn_id,rollout_ordinal);
                            CREATE TABLE thread_turns(thread_id,turn_id,rollout_byte_offset,rollout_end_byte_offset);
                            CREATE TABLE thread_history_projection_state(thread_id,next_rollout_byte_offset);
                        """)
                        db.execute("INSERT INTO thread_history_projection_state VALUES(?,?)", (thread,total))
                        db.commit()

                        def offset():
                            return db.execute("SELECT next_rollout_byte_offset FROM thread_history_projection_state").fetchone()[0]

                        plan = call("inspect", turnPlan=True)
                        assert [t["prompt"] for t in plan.get("turns", [])] == ["a","b","c"], plan
                        result = call("edit", digest=plan["digest"], turns=[0,2], clear=True, text="")
                        assert result.get("backups") == [plan["digest"]], result
                        assert offset() == total - len(a+c)
                        view = call("inspect", turnPlan=True)
                        assert [t["prompt"] for t in view.get("turns", [])] == ["b"], view
                        os.utime(path, (100,100))
                        undo = call("restore", digest=result["digest"], backup=plan["digest"])
                        assert undo.get("digest") == plan["digest"] and offset() == total, undo
                        with path.open("rb") as restored:
                            assert namespace["digest"](restored) == plan["digest"]
                    rss = resource.getrusage(resource.RUSAGE_CHILDREN).ru_maxrss
                    assert rss < 256*1024, rss
                    print(f"Linux {mb} MiB packed={packed} disk={stored} max RSS {rss} KiB OK {time.monotonic()-start:.2f}s")
        return

    def write(data):
        path.write_bytes(data)
        os.utime(path, (100, 100))

    def verify(q, a):
        raw_now = codec.decode(path.read_bytes())
        with contextlib.closing(sqlite3.connect(hist)) as db:
            items = db.execute("SELECT item_json FROM thread_items ORDER BY rollout_ordinal")
            assert [json.loads(item)["text"] for (item,) in items] == [q, a]
            assert db.execute("SELECT rollout_end_byte_offset FROM thread_turns").fetchone() == (len(raw_now),)
            assert db.execute("SELECT next_rollout_byte_offset FROM thread_history_projection_state").fetchone() == (len(raw_now),)
            assert db.execute("PRAGMA integrity_check").fetchone() == ("ok",)
        with contextlib.closing(sqlite3.connect(state)) as db:
            assert db.execute("SELECT first_user_message,preview,title FROM threads").fetchone() == (q, q, "custom")
        assert b"untouched" in raw_now and not path.with_suffix("").exists()

    with tempfile.TemporaryDirectory(prefix="mf-packed-", dir="/tmp") as folder:
        home = Path(folder)
        sessions = home / "sessions"
        sessions.mkdir()
        path = sessions / "rollout.jsonl.zst"
        hist, state = home / "thread_history_1.sqlite", home / "state_1.sqlite"
        with contextlib.closing(sqlite3.connect(hist)) as db:
            db.executescript("""
              CREATE TABLE thread_items(thread_id,turn_id,item_id,rollout_ordinal,item_type,item_json);
              CREATE TABLE thread_turns(thread_id,rollout_byte_offset,rollout_end_byte_offset);
              CREATE TABLE thread_history_projection_state(thread_id,next_rollout_byte_offset);
            """)
            for index, kind, text in [(2, "userMessage", question), (3, "agentMessage", answer)]:
                db.execute("INSERT INTO thread_items VALUES (?,'a',?,?,?,?)",
                           (thread, str(index), index, kind, json.dumps(dict(text=text))))
            db.execute("INSERT INTO thread_turns VALUES (?,0,?)", (thread, len(raw)))
            db.execute("INSERT INTO thread_history_projection_state VALUES (?,?)", (thread, len(raw)))
            db.commit()
        with contextlib.closing(sqlite3.connect(state)) as db:
            db.execute("CREATE TABLE threads(id,rollout_path,first_user_message,preview,title)")
            db.execute("INSERT INTO threads VALUES (?,?,?,?,'custom')",
                       (thread, str(path.with_suffix("")), question, question))
            db.commit()

        change = dict(role="user", old=question, text="", clear=True, additional=[["assistant", answer]])
        duplicate = codec.encode(raw + raw.splitlines(keepends=True)[1])
        for broken, reason in [(duplicate, "Ambiguous"),
                               (initial[:-1], "InvalidRecording"),
                               (codec.encode(raw + b'{"payload":{"type":"task_started"}}\n'), "Active"),
                               (codec.encode(b"x" * 1000)[:-3], "InvalidRecording")]:
            write(broken)
            result = call("edit", digest=sha(broken), **change)
            assert result.get("error") == reason and path.read_bytes() == broken, result
        write(initial)
        before = call("inspect")["digest"]
        assert before == sha(initial)
        assert call("edit", digest=before, thread="different", **change)["error"] == "Changed"
        path.with_suffix("").write_bytes(b"plain")
        assert call("edit", digest=before, **change)["error"] == "Changed"
        path.with_suffix("").unlink()
        with path.open("ab"):
            assert call("probe") == {"status": "occupied"}
            assert call("edit", digest=before, **change)["error"] == "Active"
        assert call("edit", digest=before, release=True, **change)["error"] == "Denied"
        assert call("edit", digest="0" * 64, **change)["error"] == "Changed"
        assert call("edit", digest=before, **dict(change, additional=[["assistant", "absent"]]))["error"] == "Changed"
        assert path.read_bytes() == initial and not list(sessions.rglob("*.bak"))
        verify(question, answer)
        result = call("edit", digest=before, **change)
        assert result.get("backups") == [before], result
        assert result["digest"] == sha(path.read_bytes()) != before
        verify("", "")
        assert question.encode() not in codec.decode(path.read_bytes())
        assert call("inspect")["backups"] == [before]
        backups = list(sessions.rglob("*.bak"))
        assert len(backups) == 1 and backups[0].read_bytes() == initial
        proof = result["revision"]["editProof"]
        assert call("probe", lastEdit=proof)["status"] == "free"
        os.utime(path, (100, 100))
        backups[0].write_bytes(initial[:-1])
        assert call("restore", digest=result["digest"], backup=before)["error"] == "Changed"
        assert sha(path.read_bytes()) == result["digest"]
        verify("", "")
        backups[0].write_bytes(initial)
        restored = call("restore", digest=result["digest"], backup=before)
        assert restored.get("digest") == before and path.read_bytes() == initial, restored
        verify(question, answer)
        for role, old in [("user", question), ("assistant", answer)]:
            os.utime(path, (100, 100))
            replacement = "updated " + role + " " + chr(0x661f)
            edit = dict(role=role, old=old, text=replacement, clear=False)
            assert call("edit", **edit)["error"] == "Denied"
            assert call("edit", digest=before, release=True, **edit)["error"] == "Denied"
            assert call("edit", digest="0"*64, **edit)["error"] == "Changed"
            changed = call("edit", digest=call("inspect")["digest"], **edit)
            assert changed.get("digest") == sha(path.read_bytes()) != before, changed
            verify(replacement if role == "user" else question, replacement if role == "assistant" else answer)
            os.utime(path, (100, 100))
            restored = call("restore", digest=changed["digest"], backup=before)
            assert restored.get("digest") == before and path.read_bytes() == initial, restored
            verify(question, answer)
        print("Zstd single edits: both roles, mirrors, projections, guards and exact restore OK")
        assert not list(sessions.rglob("*.pending")) and not list(sessions.glob(".mf-*"))
    print("Linux Zstd: occupied/twin/stale/damage guards, batch, SQLite and exact restore OK")

    for compressed in (False, True):
        with tempfile.TemporaryDirectory(prefix="mf-parity-", dir="/tmp") as folder:
            home = Path(folder)
            (home / "sessions").mkdir()
            path = home / "sessions" / ("rollout-" + thread + (".jsonl.zst" if compressed else ".jsonl"))
            data = parity.replace('"id":"t"', '"id":"' + thread + '"').encode()
            binary = codec.encode(data) if compressed else data
            write(binary)
            (home / "session_index.jsonl").write_text(json.dumps(dict(id=thread, thread_name="alpha")))
            with contextlib.closing(sqlite3.connect(home / "thread_history_1.sqlite", isolation_level=None)) as db, \
                    contextlib.closing(sqlite3.connect(home / "state_5.sqlite", isolation_level=None)) as state_db:
                db.executescript("""
                    CREATE TABLE thread_items(thread_id,turn_id,item_id,rollout_ordinal,item_type,item_json);
                    CREATE TABLE thread_turns(thread_id,turn_id,rollout_ordinal,rollout_byte_offset,rollout_end_byte_offset);
                    CREATE TABLE thread_history_projection_state(thread_id,next_rollout_byte_offset,items_revision,items_revision_byte_offset);
                """)
                db.execute("INSERT INTO thread_turns VALUES(?,'a',38,?,?)",(thread,data.index(b"\n")+1,len(data)))
                db.execute("INSERT INTO thread_history_projection_state VALUES(?,?,'before',?)",(thread,len(data),len(data)))
                for i, item, kind, text in [(41,"q","userMessage","alpha"), (44,"r","agentMessage","beta")]:
                    db.execute("INSERT INTO thread_items VALUES(?,'a',?,?,?,?)",(thread,item,i,kind,json.dumps(dict(text=text))))
                state_db.execute("CREATE TABLE threads(id,rollout_path,first_user_message,preview,title)")
                state_db.execute("INSERT INTO threads VALUES(?,?,'alpha','alpha','alpha')",(thread,str(path)))
                plan = call("inspect", turnPlan=True)
                assert [t["prompt"] for t in plan["turns"]] == ["alpha","下一轮","first"], plan
                def parity_check(q, a, size):
                    items = db.execute("SELECT item_json FROM thread_items ORDER BY rollout_ordinal").fetchall()
                    assert [json.loads(v)["text"] for v, in items] == [q, a]
                    assert state_db.execute("SELECT first_user_message,preview,title FROM threads").fetchone() == (q,q,"alpha")
                    cursor, revision, revision_end = db.execute(
                        "SELECT next_rollout_byte_offset,items_revision,items_revision_byte_offset FROM thread_history_projection_state").fetchone()
                    assert size == cursor == revision_end and (revision=="before") == bool(q)
                result = call("edit", digest=sha(binary), role="user", old="alpha", text="", clear=True, additional=[["assistant","beta"]])
                assert "digest" in result, result
                cleared = data.replace(b"alpha",b"").replace(b"beta",b"")
                assert (codec.decode(path.read_bytes()) if compressed else path.read_bytes()) == cleared
                parity_check("", "", len(cleared))
                os.utime(path,(100,100))
                restored = call("restore", digest=result["digest"], backup=sha(binary))
                assert path.read_bytes() == binary, restored
                parity_check("alpha","beta",len(data))
            print("Shared parity fixture: titles, final answer, ordinal gap and batch restore OK", compressed)
        with tempfile.TemporaryDirectory(prefix="mf-turns-", dir="/tmp") as folder:
            home = Path(folder)
            sessions = home / "sessions"
            sessions.mkdir()
            path = sessions / ("rollout-" + thread + (".jsonl.zst" if compressed else ".jsonl"))
            encode = codec.encode if compressed else bytes
            meta = raw.splitlines(keepends=True)[0]

            def event(kind, **extra):
                return json.dumps(dict(type="event_msg", payload=dict(type=kind, **extra))).encode() + b"\n"

            def turn(tid, prompt):
                return (event("task_started", turn_id=tid) + event("user_message", message=prompt)
                        + event("exec_command_end", output="tool-" + tid)
                        + event("agent_message", message="reply-" + tid) + event("task_complete", turn_id=tid))

            a, b, d = turn("a", "question"), turn("b", ""), turn("d", "kept")
            full = meta + a + b + d
            original = encode(full)
            change = dict(turns=[0, 1], text="", clear=True)
            # Native checkpoint inside a turn, then an oversized retained
            # suffix. No temporary app-server or paid model is available.
            def native(label):
                return json.dumps(dict(type="compacted",payload=dict(message="",
                    replacement_history=[dict(type="compaction",encrypted_content=label)],
                    retained_context=dict(tag=label)))).encode()+b"\n"+event("context_compacted")

            def covered(number, label):
                start = event("task_started", turn_id=str(number))
                return start + native(label) + event("task_complete", turn_id=str(number))

            settings = event("thread_settings_applied")
            kept = meta + b"".join(turn(str(i),"x"*100000 if i==71 else "question") for i in range(1,72))
            kept += covered(72,"native-safe") + turn("73","kept") + turn("74","x"*1800000)
            suffix = covered(75,"native-removed") + settings*3 + turn("76","last")
            sample = encode(kept+suffix)
            write(sample)
            view = call("inspect", turnPlan=True)
            assert len(view["turns"])==76 and view["turns"][74]["fallback"] and view["turns"][74]["opaque"]
            assert not view["turns"][71]["fallback"]
            args = dict(digest=view["digest"], text="", clear=True)
            for ids in ([74], [72,74,75], [71,72,73,74,75]):
                rejected = call("edit", turns=ids, **args)
                assert rejected.get("error")=="ReplayOpaque", (ids,rejected)
            assert call("edit", turns=[74,75], recompact=True, **args)["error"]=="ReplayLimit"
            assert path.read_bytes()==sample
            done = call("edit", turns=[74,75], **args)
            assert "revision" in done, done
            assert (codec.decode(path.read_bytes()) if compressed else path.read_bytes()) == kept+settings*3
            assert len(call("inspect",turnPlan=True)["turns"])==74
            os.utime(path,(100,100))
            restored = call("restore",digest=done["digest"],backup=view["digest"])
            assert path.read_bytes()==sample, restored
            print("76 turns: retain native base, delete tail without model, restore OK", compressed)
            # An isolated, known truncated reasoning row cannot be deleted
            # or alter the physical ordinal of a later safe turn.
            broken = b'{"type":"response_item","payload":{"type":"reasoning","encrypted_content":"cut\n'
            first, rest = a.split(b"\n", 1)
            partial = meta + first + b"\n" + broken + rest
            write(encode(partial + b + d))
            checked = call("inspect", turnPlan=True)
            if compressed:
                assert checked["error"] == "InvalidRecording", checked
            else:
                assert [t["blocked"] for t in checked["turns"]] == [True, False, False], checked
                denied = call("edit", digest=checked["digest"], **change)
                assert denied["error"] == "TurnBoundary"
                done = call("edit", digest=checked["digest"], turns=[2], clear=True, text="")
                assert path.read_bytes() == partial + b, done
                os.utime(path, (100, 100))
                call("restore", digest=done["digest"], backup=checked["digest"])
                assert path.read_bytes() == partial + b + d
            # Reproduce a late command, an earlier damaged row omitted by the
            # indexer, a compacted prefix and a large history snapshot together.
            late = event("item_completed", turn_id="25", item=dict(type="CommandExecution", id="job"))
            prefix = [turn(str(i), "test") for i in range(1, 66)]
            if not compressed:
                prefix[7] = prefix[7].replace(b"\n", b"\n" + broken, 1)
            prefix[24] += late
            def checkpoint(label):
                return (json.dumps(dict(type="compacted", payload=dict(message=label,
                        replacement_history=[dict(type="message", role="user", content=label)]))).encode()
                        + b"\n" + event("context_compacted"))
            prefix[55] += checkpoint("trusted")
            prefix[57] += checkpoint("private")
            prefix[61] = prefix[61].replace(b"\n", b"\n" + checkpoint("private-reworded"), 1)
            hist = home / "thread_history_1.sqlite"
            for extra in [late, late.replace(b'"25"', b'"24"'), event("token_count") + late,
                          late.replace(b'CommandExecution', b'UserMessage')]:
                invalid = meta + (a if extra == late else turn("25", "test")) + extra + d
                write(encode(invalid))
                assert call("inspect", turnPlan=True)["error"] == "TurnBoundary"
            big = meta + b"".join(prefix)
            initial_big = encode(big)
            write(initial_big)
            preview = call("inspect", turnPlan=True)
            assert [t["blocked"] for t in preview["turns"]] == ([False]*65 if compressed else [True]*56 + [False]*9)
            assert preview["turns"][24]["count"] == 6
            assert preview["turns"][7]["damaged"] == (not compressed)
            with contextlib.closing(sqlite3.connect(hist)) as db:
                db.executescript("""
                    CREATE TABLE thread_items(thread_id,turn_id,rollout_ordinal,body);
                    CREATE TABLE thread_turns(thread_id,turn_id,rollout_ordinal,rollout_byte_offset,rollout_end_byte_offset);
                    CREATE TABLE thread_history_projection_state(thread_id,next_rollout_byte_offset,next_rollout_ordinal);
                    CREATE TABLE thread_realtime_items(thread_id);
                    CREATE TRIGGER cleanup AFTER DELETE ON thread_history_projection_state
                    BEGIN DELETE FROM thread_realtime_items WHERE thread_id = OLD.thread_id; END;
                    INSERT INTO thread_realtime_items VALUES ('other');
                """)
                pos, ordno = len(meta), 1
                for i, body in enumerate(prefix, 1):
                    db.execute("INSERT INTO thread_turns VALUES(?,?,?,?,?)", (thread,str(i),ordno,pos,pos+len(body)-(len(checkpoint("private")) if i==58 else 0)))
                    # A large retained snapshot, even when deleting just the tail.
                    db.execute("INSERT INTO thread_items VALUES(?,?,?,?)",
                               (thread,str(i),ordno+(3 if i==62 else 1),"x"*350000))
                    pos += len(body)
                    ordno += body.count(b"\n") - int(broken in body)
                db.execute("INSERT INTO thread_history_projection_state VALUES (?,?,?)", (thread,pos,ordno))
                db.commit()
                def remove_tail():
                    return call("edit", digest=preview["digest"], turns=[62,64], clear=True, text="")
                db.execute("CREATE TRIGGER other AFTER DELETE ON thread_items BEGIN SELECT 1; END")
                assert remove_tail()["error"] == "TurnSchema"
                db.execute("DROP TRIGGER other")
                db.execute("INSERT INTO thread_realtime_items VALUES (?)", (thread,))
                db.commit()
                assert remove_tail()["error"] == "TurnRealtime"
                db.execute("DELETE FROM thread_realtime_items WHERE thread_id=?", (thread,))
                db.execute("UPDATE thread_history_projection_state SET next_rollout_ordinal=?",(ordno-2,))
                db.commit()
                if not compressed:
                    assert remove_tail()["error"] == "TurnCoordinates"
                assert path.read_bytes() == initial_big
                db.execute("UPDATE thread_history_projection_state SET next_rollout_ordinal=?",(ordno,))
                db.commit()
                if not compressed:
                    db.execute("UPDATE thread_turns SET rollout_byte_offset=rollout_byte_offset+1 WHERE turn_id='63'")
                    db.commit()
                    assert remove_tail()["error"] == "TurnCoordinates"
                    db.execute("UPDATE thread_turns SET rollout_byte_offset=rollout_byte_offset-1 WHERE turn_id='63'")
                    db.commit()
                result = remove_tail()
                assert "revision" in result, result
                shortened = meta + b"".join(prefix[:62]) + prefix[63]
                assert (codec.decode(path.read_bytes()) if compressed else path.read_bytes()) == shortened
                assert db.execute("SELECT rollout_ordinal FROM thread_turns WHERE turn_id='64'").fetchone() == (ordno-15,)
                assert db.execute("SELECT next_rollout_byte_offset,next_rollout_ordinal FROM thread_history_projection_state").fetchone() == (len(shortened),ordno-10)
                os.utime(path, (100, 100))
                restored = call("restore", digest=result["digest"], backup=preview["digest"])
                assert path.read_bytes() == initial_big, restored
                assert db.execute("SELECT count(*) FROM thread_items").fetchone() == (65,)
                assert db.execute("SELECT * FROM thread_realtime_items").fetchall() == [("other",)]
                assert db.execute("SELECT next_rollout_byte_offset,next_rollout_ordinal FROM thread_history_projection_state").fetchone() == (pos,ordno)
                os.utime(path, (100, 100))
                ids = [57, 58, 59, 60]
                assert preview["turns"][57]["summaries"] == 2
                assert call("edit", digest=preview["digest"], turns=ids, clear=True, text="",
                            recompact=True)["error"] == "ReplayLimit"
                cut = call("edit", digest=preview["digest"], turns=ids, clear=True, text="")
                assert "revision" in cut, cut
                clean = meta + b"".join(prefix[:57] + prefix[61:]).replace(checkpoint("private-reworded"), b"")
                assert (codec.decode(path.read_bytes()) if compressed else path.read_bytes()) == clean
                assert b"private" not in clean and b"trusted" in clean
                assert db.execute("SELECT count(*) FROM thread_turns").fetchone() == (61,)
                assert db.execute("SELECT next_rollout_byte_offset,next_rollout_ordinal FROM thread_history_projection_state").fetchone() == (len(clean), ordno-24)
                os.utime(path, (100, 100))
                restored = call("restore", digest=cut["digest"], backup=preview["digest"])
                assert path.read_bytes() == initial_big, restored
                assert db.execute("SELECT count(*) FROM thread_items").fetchone() == (65,)
            hist.unlink()
            # Exercise token gating and a synthetic checkpoint on the actual
            # streaming transaction path. No Codex executable is launched.
            from unittest.mock import patch
            import io
            new_base = meta + a + checkpoint("trusted") + b + checkpoint("private") + turn("d", "z"*80000)
            config = dict(op="edit", thread=thread, turns=[1], clear=True, text="", digest="a"*64)
            def staged():
                with io.BytesIO(encode(new_base)) as source, io.BytesIO() as target:
                    namespace["stage_turns"](config,source,target,codec if compressed else None)
                    return codec.decode(target.getvalue()) if compressed else target.getvalue()
            try:
                staged()
                raise AssertionError("Missing consent")
            except namespace["Refused"] as exc:
                assert str(exc) == "ReplayLimit"
            config["recompact"] = True
            def simulate(lines, home, executable, window, guard):
                payload = b"".join(lines)
                assert payload.startswith(checkpoint("trusted")) and b"private" not in payload
                assert b"question" not in payload
                return checkpoint("clean").splitlines(keepends=True)[0]
            with patch.dict(namespace, codex_checkpoint=simulate), patch("shutil.which", return_value=sys.executable):
                rebuilt = staged()
            assert b"clean" in rebuilt and b"private" not in rebuilt
            namespace["verify_turn_change"](thread,io.BytesIO(new_base),io.BytesIO(rebuilt),[1],None,config["_checkpoint"])
            print("65 turns, late completion, 21 MiB DB, trigger, cursor, undo OK; compressed:", compressed)
            # Exercise a long cleaned replay, with real file/backup transactions
            # but a synthetic replacement for the paid compaction subprocess.
            def item(**payload):
                return json.dumps(dict(type="response_item", payload=payload)).encode() + b"\n"

            def long_turn(i):
                body = event("task_started", turn_id=str(i))
                body += b'{"type":"world_state","payload":{}}\n'
                body += b'{"type":"token_usage_record","payload":{"usage":{}}}\n'
                body += event("token_count", info={"model_context_window":256000})
                if i == 8 and not compressed:
                    body += broken
                body += item(type="message", role="user", content="prompt-%d" % i)
                for j in range({1:1,58:5,59:2,60:3,61:2}.get(i,0)):
                    body += item(type="function_call_output", id=f"{i}-{j}", name="fixture", output="output")
                if i >= 62 and i not in (68,69):
                    for j in range(6):
                        body += item(type="message", role="assistant", content="x"*91000)
                return body + event("task_complete", turn_id=str(i))
            fixture = expected = meta
            anchors = []
            ordinal = 1
            removed_rows = 0
            for i in range(1,72):
                body = long_turn(i)
                if i == 64:
                    ordinal += 38
                # Newer Codex rows carry explicit ordinals. Preserve nested keys
                # and spacing, including the gap before turn 64.
                kept_body = body
                if i >= 62:
                    def numbered(delta):
                        return b"".join(b'{"ordinal":%d,' % (ordinal+j-delta) + line[1:]
                                        for j,line in enumerate(body.splitlines(keepends=True)))
                    kept_body = numbered(removed_rows)
                    body = numbered(0)
                anchors.append((thread,str(i),ordinal,len(fixture),len(fixture)+len(body)))
                ordinal += body.count(b"\n") - int(broken in body)
                if i in [4,7,10,12,14,17,20,23,26,28,32,34,37,40,45,47,53,56]:
                    body += checkpoint("trusted")
                    ordinal += 2
                fixture += body
                if not 58 <= i <= 61:
                    expected += kept_body if i >= 62 else body
                else:
                    removed_rows += body.count(b"\n")
                if i in [58,62,67,70]:
                    removed_rows += 2
                    fixture += checkpoint("private")
                    ordinal += 2
            # Use a temporary default profile for the helper path checks.
            previous_home = home
            home = previous_home / ".codex"
            sessions = home / "sessions"
            sessions.mkdir(parents=True)
            previous_path = path
            path = sessions / path.name
            raw_long = encode(fixture)
            write(raw_long)
            plan = call("inspect", turnPlan=True)
            assert len(plan["turns"]) == 71 and plan["turns"][57]["summaries"] == 4
            assert not any(t["blocked"] for t in plan["turns"][10:])
            if not compressed:
                assert plan["turns"][7]["reason"] == "near" and plan["turns"][9]["reason"] == "damage"
            history = home / "thread_history_1.sqlite"
            with contextlib.closing(sqlite3.connect(history)) as db:
                db.executescript("""
                  CREATE TABLE thread_turns(thread_id,turn_id,rollout_ordinal,rollout_byte_offset,rollout_end_byte_offset);
                  CREATE TABLE thread_items(thread_id,turn_id,rollout_ordinal);
                  CREATE TABLE thread_history_projection_state(thread_id,next_rollout_byte_offset,next_rollout_ordinal);
                """)
                db.executemany("INSERT INTO thread_turns VALUES(?,?,?,?,?)", anchors)
                db.executemany("INSERT INTO thread_items VALUES(?,?,?)", [(thread,t,n+1) for _,t,n,_,_ in anchors])
                db.execute("INSERT INTO thread_history_projection_state VALUES(?,?,?)",(thread,len(fixture),ordinal))
                db.executescript("""
                    ALTER TABLE thread_items ADD COLUMN updated_at_ordinal;
                    UPDATE thread_items SET updated_at_ordinal=rollout_ordinal+1;
                    ALTER TABLE thread_turns ADD COLUMN rollout_end_ordinal;
                    ALTER TABLE thread_history_projection_state ADD COLUMN items_revision;
                    ALTER TABLE thread_history_projection_state ADD COLUMN items_revision_byte_offset;
                    UPDATE thread_history_projection_state SET items_revision='before',items_revision_byte_offset=next_rollout_byte_offset;
                """)
                db.executemany("UPDATE thread_turns SET rollout_end_ordinal=? WHERE turn_id=?",
                    [(n+fixture[a:b].count(b"\n")-1-int(broken in fixture[a:b]), t) for _,t,n,a,b in anchors])
                db.commit()

            def positions():
                with contextlib.closing(sqlite3.connect(history)) as db:
                    assert not db.execute("SELECT 1 FROM thread_items WHERE updated_at_ordinal!=rollout_ordinal+1").fetchone()
                    end, cursor, revision, offset = db.execute(
                        "SELECT next_rollout_byte_offset,next_rollout_ordinal,items_revision,items_revision_byte_offset FROM thread_history_projection_state").fetchone()
                    assert end == offset and (revision=="before") == (end==len(fixture))
                    last, last_end = db.execute("SELECT turn_id,rollout_end_ordinal FROM thread_turns ORDER BY rollout_ordinal DESC LIMIT 1").fetchone()
                    assert last_end == cursor - (3 if last=="70" else 1)
                    return (db.execute("SELECT thread_id,turn_id,rollout_ordinal,rollout_byte_offset,rollout_end_byte_offset FROM thread_turns ORDER BY rollout_ordinal").fetchall(),
                            db.execute("SELECT next_rollout_byte_offset,next_rollout_ordinal FROM thread_history_projection_state").fetchone())
            initial_positions = positions()
            assert initial_positions == (anchors, (len(fixture),ordinal))
            tail_result = call("edit", digest=sha(raw_long), turns=[70], clear=True, text="")
            assert positions()==(anchors[:-1],(anchors[-1][3],anchors[-1][2])), tail_result
            tail_bytes = path.read_bytes()
            os.utime(path,(100,100))
            second = call("edit", digest=sha(tail_bytes), turns=[69], clear=True, text="")
            assert positions()==(anchors[:-2],(anchors[-2][3],anchors[-2][2])), second
            os.utime(path,(100,100))
            call("restore",digest=second["digest"], backup=sha(tail_bytes))
            assert path.read_bytes()==tail_bytes
            os.utime(path,(100,100))
            call("restore",digest=tail_result["digest"],backup=sha(raw_long))
            assert path.read_bytes()==raw_long and positions()==initial_positions
            os.utime(path,(100,100))
            head = raw_long[:4096]
            request = dict(op="edit", home=str(home), path=path.name, thread=thread, size=len(raw_long),
                           length=len(head), prefix=sha(head), mtime=100, turns=ids, digest=sha(raw_long),
                           clear=True, text="", recompact=True)
            attempts = []
            def compact(batch, host, cli, timeout):
                data = b"".join(batch)
                assert len(data) <= 768000 and b"private" not in data and b"prompt-58" not in data
                assert (b"trusted" if not attempts else b"result-%d" % len(attempts)) in data
                attempts.append(len(batch))
                if fail and len(attempts) == 2:
                    raise ValueError("Simulated interruption")
                return checkpoint("result-%d" % len(attempts)).splitlines(keepends=True)[0]
            with patch.dict(namespace, compact_batch=compact), patch("shutil.which", return_value=sys.executable), \
                    patch.object(Path, "home", return_value=previous_home):
                # Reject index conflicts before even the first paid segment.
                fail = True
                with contextlib.closing(sqlite3.connect(history)) as db:
                    db.execute("UPDATE thread_turns SET rollout_ordinal=1 WHERE turn_id='64'")
                    db.commit()
                    try:
                        namespace["run"](dict(request))
                        raise AssertionError("Accepted overlapping turns")
                    except namespace["Refused"] as exc:
                        assert str(exc) == "TurnCoordinates" and not attempts, exc
                    db.execute("UPDATE thread_turns SET rollout_ordinal=? WHERE turn_id='64'",(anchors[63][2],))
                    db.commit()
                try:
                    namespace["run"](dict(request))
                    raise AssertionError("Unexpected publication")
                except namespace["Refused"] as exc:
                    assert str(exc) == "RecompactFailed" and len(attempts) == 2, exc
                assert path.read_bytes() == raw_long and not list(sessions.glob(".mf-*"))
                attempts.clear()
                fail = False
                done = namespace["run"](dict(request))
            assert 2 < len(attempts) <= 24
            clean = codec.decode(path.read_bytes()) if compressed else path.read_bytes()
            assert clean == expected + checkpoint("result-%d" % len(attempts)).splitlines(keepends=True)[0]
            assert len(call("inspect", turnPlan=True)["turns"]) == 67
            assert positions()[1] == (len(expected),ordinal-removed_rows)
            os.utime(path, (100,100))
            restored = call("restore", digest=done["digest"], backup=plan["digest"])
            assert path.read_bytes() == raw_long and positions()==initial_positions, restored
            print("71 turns, 22 checkpoints, 58-61 removal, failure and restore OK", compressed, len(attempts))
            home, sessions, path = previous_home, previous_path.parent, previous_path
            write(encode(partial + first + b"\n" + broken + rest))
            assert call("inspect", turnPlan=True)["error"] in ("InvalidRecording", "TurnBoundary")
            for bad, reason in [(full + event("task_started", turn_id="active"), "Active"),
                                (full + b'{"type":"compacted","payload":{}}\n', "TurnBoundary"),
                                (full + a, "TurnBoundary")]:
                write(encode(bad))
                result = call("edit", digest=sha(path.read_bytes()), **change)
                assert result.get("error") == reason, result
            write(original)
            plan = call("inspect", turnPlan=True)
            assert [t["prompt"] for t in plan["turns"]] == ["question", "", "kept"], plan
            hist, state = home / "thread_history_1.sqlite", home / "state_5.sqlite"
            with contextlib.closing(sqlite3.connect(hist)) as db:
                db.executescript("""
                  CREATE TABLE thread_items(thread_id,turn_id,rollout_ordinal);
                  CREATE TABLE thread_turns(thread_id,turn_id,rollout_byte_offset,rollout_end_byte_offset);
                  CREATE TABLE thread_history_projection_state(thread_id,next_rollout_byte_offset);
                  INSERT INTO thread_items VALUES ('other','b',77);
                """)
                start = len(meta)
                for n, (tid, content) in enumerate(zip("abd", (a,b,d))):
                    db.execute("INSERT INTO thread_turns VALUES (?,?,?,?)", (thread,tid,start,start+len(content)))
                    db.execute("INSERT INTO thread_items VALUES (?,?,?)", (thread,tid,2+n*5))
                    start += len(content)
                db.execute("INSERT INTO thread_history_projection_state VALUES (?,?)", (thread,start))
                db.commit()
            with contextlib.closing(sqlite3.connect(state)) as db:
                db.execute("CREATE TABLE threads(id,rollout_path,first_user_message,preview,title)")
                db.execute("INSERT INTO threads VALUES (?,?,'question','question','custom')", (thread,str(path)))
                db.commit()
            (home / "session_index.jsonl").write_text(json.dumps(dict(id=thread, thread_name="question")))
            with contextlib.closing(sqlite3.connect(state)) as db:
                db.execute("UPDATE threads SET title='question'")
                db.commit()
            result = call("edit", digest=plan["digest"], **change)
            assert "revision" in result, result
            assert (codec.decode(path.read_bytes()) if compressed else path.read_bytes()) == meta + d
            with contextlib.closing(sqlite3.connect(hist)) as db:
                assert db.execute("SELECT * FROM thread_turns").fetchall() == [(thread,"d",len(meta),len(meta+d))]
                assert db.execute("SELECT * FROM thread_items").fetchall() == [("other","b",77),(thread,"d",2)]
                assert db.execute("SELECT next_rollout_byte_offset FROM thread_history_projection_state").fetchone() == (len(meta+d),)
            with contextlib.closing(sqlite3.connect(state)) as db:
                assert db.execute("SELECT first_user_message,preview,title FROM threads").fetchone() == ("kept","kept","question")
            os.utime(path, (100, 100))
            undo = call("restore", digest=result["digest"], backup=sha(original))
            assert path.read_bytes() == original, undo
            with contextlib.closing(sqlite3.connect(hist)) as db:
                assert db.execute("SELECT count(*) FROM thread_turns").fetchone() == (3,)
                assert db.execute("SELECT next_rollout_byte_offset FROM thread_history_projection_state").fetchone() == (len(full),)
            with contextlib.closing(sqlite3.connect(state)) as db:
                assert db.execute("SELECT first_user_message,preview,title FROM threads").fetchone() == ("question","question","question")
            # Hold a real Linux writer. Only the Codex RPC peer is simulated.
            from unittest.mock import patch
            archived = home / "archived_sessions" / path.name
            archived.parent.mkdir()
            os.utime(path, (100, 100))
            with contextlib.closing(sqlite3.connect(hist)) as db:
                db.executescript("""
                  ALTER TABLE thread_turns ADD COLUMN status TEXT DEFAULT 'completed';
                  ALTER TABLE thread_turns ADD COLUMN completed_at INTEGER DEFAULT 1;
                  ALTER TABLE thread_turns ADD COLUMN rollout_ordinal INTEGER;
                  UPDATE thread_turns SET rollout_ordinal = CASE turn_id WHEN 'a' THEN 1 WHEN 'b' THEN 6 ELSE 11 END;
                """)
            with contextlib.closing(sqlite3.connect(state)) as db:
                db.executescript("""
                  CREATE TABLE thread_spawn_edges(parent_thread_id);
                  ALTER TABLE threads ADD COLUMN archived INTEGER DEFAULT 0;
                  ALTER TABLE threads ADD COLUMN is_pinned INTEGER DEFAULT 0;
                  ALTER TABLE threads ADD COLUMN project_id;
                  ALTER TABLE threads ADD COLUMN cwd;
                  ALTER TABLE threads ADD COLUMN name;
                  ALTER TABLE threads ADD COLUMN thread_section_id;
                  ALTER TABLE threads ADD COLUMN section_position;
                  ALTER TABLE threads ADD COLUMN attached_thread_parent_id;
                """)
            calls = []
            def rpc(method):
                calls.append(method)
                if method == "thread/read":
                    return {"thread":dict(id=thread, path=str(path), status=dict(type="idle"))}
                if method == "thread/archive":
                    writer.close()
                    path.rename(archived)
                else:
                    assert method == "thread/unarchive"
                    archived.rename(path)
                    os.utime(path, None)  # Codex can touch mtime during recovery.

            def timed_write():
                import time
                start = time.monotonic()
                with tempfile.TemporaryFile(mode="w+") as trace, contextlib.redirect_stdout(trace):
                    result = namespace["run"](dict(request, progress=True))
                    trace.seek(0)
                    stages = trace.read().splitlines()
                elapsed = time.monotonic() - start
                assert stages == ["@checking", "@backup", "@archive", "@unarchive", "@recheck",
                                  "@prepare", "@database", "@write", "@verify"], stages
                assert elapsed < 15, elapsed
                assert call("probe")["status"] == "recent"
                assert call("edit", resumed=True, **change)["error"] == "Denied"
                print(f"Linux synthetic release: {len(stages)} stages in {elapsed:.3f}s")
                return result

            request = dict(op="edit", home=str(home), path=path.name, thread=thread,
                           size=len(original), length=len(original), prefix=sha(original),
                           mtime=100, digest=sha(original), release=True, **change)
            with path.open("ab") as writer, patch.dict(namespace,
                    release_endpoint=lambda _: "fixture",
                    release_client=lambda *_: contextlib.nullcontext(rpc)):
                assert call("probe") == {"status": "occupied"}
                if compressed:
                    assert call("edit", digest=sha(original), release=True, **change)["error"] == "Denied"
                    assert path.read_bytes() == original and not calls
                    continue
                with contextlib.closing(sqlite3.connect(hist)) as db:
                    db.execute("UPDATE thread_turns SET rollout_byte_offset=0 WHERE turn_id='b'")
                    db.commit()
                    try:
                        namespace["run"](dict(request))
                        raise AssertionError("Archived with conflicting coordinates")
                    except namespace["Refused"] as exc:
                        assert str(exc) == "TurnCoordinates" and not calls, exc
                    db.execute("UPDATE thread_turns SET rollout_byte_offset=? WHERE turn_id='b'", (len(meta+a),))
                    db.commit()
                result = timed_write()
            assert calls == ["thread/read", "thread/archive", "thread/unarchive"], calls
            assert path.read_bytes() == meta + d and not archived.exists()
            assert not list(sessions.rglob("*.release")) and not list(sessions.rglob("*.pending"))
            assert next(sessions.rglob("*.pre-release")).read_bytes() == original
            os.utime(path, (100, 100))
            restored = call("restore", digest=result["digest"], backup=sha(original))
            assert path.read_bytes() == original, restored
            # Repeat for a range of messages in two different turns, then
            # verify the original event bytes and history cursor are restored.
            with contextlib.closing(sqlite3.connect(hist)) as db:
                db.executescript("""
                  ALTER TABLE thread_items ADD COLUMN item_id;
                  ALTER TABLE thread_items ADD COLUMN item_type;
                  ALTER TABLE thread_items ADD COLUMN item_json;
                """)
                for tid, ordinal in (("b", 9), ("d", 14)):
                    db.execute("INSERT INTO thread_items VALUES (?,?,?,?,'agentMessage',?)",
                               (thread, tid, ordinal, "item-" + tid, json.dumps(dict(text="reply-" + tid))))
                db.commit()
            calls.clear()
            os.utime(path, (100, 100))
            request.pop("turns")
            request.update(role="assistant", old="reply-b", additional=[["assistant", "reply-d"]])
            with path.open("ab") as writer, patch.dict(namespace,
                    release_endpoint=lambda _: "fixture",
                    release_client=lambda *_: contextlib.nullcontext(rpc)):
                result = timed_write()
            assert calls == ["thread/read", "thread/archive", "thread/unarchive"], calls
            cleared = path.read_bytes()
            assert b"reply-a" in cleared and b"reply-b" not in cleared and b"reply-d" not in cleared
            os.utime(path, (100, 100))
            restored = call("restore", digest=result["digest"], backup=sha(original))
            assert path.read_bytes() == original, restored
            with contextlib.closing(sqlite3.connect(hist)) as db:
                assert db.execute("SELECT next_rollout_byte_offset FROM thread_history_projection_state").fetchone() == (len(full),)
                replies = db.execute("SELECT item_json FROM thread_items WHERE item_type='agentMessage' ORDER BY rollout_ordinal")
                assert [json.loads(row[0])["text"] for row in replies] == ["reply-b", "reply-d"]
            print("Linux held JSONL: simulated Codex RPC, one archive cycle per deletion or batch and exact restore OK")

            # A held native suffix must preflight before even the first RPC.
            # The small revision here also checks rollout ordinal and byte cursors.
            prefix = [covered(72,"native-safe"), turn("74","x"*100000)]
            data = prefix + [covered(75,"native-removed"),turn("76","last")]
            sample = meta + b"".join(data)
            write(sample)
            with contextlib.closing(sqlite3.connect(hist)) as db:
                db.execute("DELETE FROM thread_turns WHERE thread_id=?",(thread,))
                db.execute("DELETE FROM thread_items WHERE thread_id=?",(thread,))
                db.execute("ALTER TABLE thread_history_projection_state ADD COLUMN next_rollout_ordinal")
                pos,seq = len(meta),1
                for tid,body in zip(("72","74","75","76"),data):
                    db.execute("INSERT INTO thread_turns VALUES(?,?,?,?,'completed',1,?)",
                               (thread,tid,pos,pos+len(body),seq))
                    pos+=len(body)
                    seq+=body.count(b"\n")
                db.execute("UPDATE thread_history_projection_state SET next_rollout_byte_offset=?,next_rollout_ordinal=?",
                           (pos,seq))
                db.commit()
            request = dict(op="edit",home=str(home),path=path.name,thread=thread,mtime=100,
                           size=len(sample),length=4096,prefix=sha(sample[:4096]),digest=sha(sample),
                           release=True,turns=[2,3],clear=True,text="")
            calls.clear()
            with path.open("ab") as writer, patch.dict(namespace,
                    release_endpoint=lambda _: "fixture",
                    release_client=lambda *_: contextlib.nullcontext(rpc),
                    codex_checkpoint=lambda *_: (_ for _ in ()).throw(AssertionError("Unexpected compaction"))):
                try:
                    namespace["run"](dict(request,turns=[2],recompact=True))
                    raise AssertionError("Incompatible replay accepted")
                except namespace["Refused"] as exc:
                    assert str(exc)=="ReplayOpaque" and not calls, (exc,calls)
                result=timed_write()
            assert calls==["thread/read","thread/archive","thread/unarchive"]
            assert path.read_bytes()==meta+b"".join(prefix)
            os.utime(path,(100,100))
            restored=call("restore",digest=result["digest"],backup=sha(sample))
            assert path.read_bytes()==sample,restored
            print("Held native suffix: blocked incompatible request before RPC, one archive cycle, no model, restore OK")
    print("Linux whole-turn plain and Zstd: refusal, preview, deletion, DB offsets and restore OK")


def main():
    import inspect
    import argparse
    parser = argparse.ArgumentParser()
    parser.add_argument("--large", action="store_true")
    large = parser.parse_args().large
    if not __debug__:
        raise RuntimeError("Assertions required")
    lab.local_paths()
    lab.require(lab.NAME == "MemoryForge-Lab-A" and lab.registered() and not lab.running(),
                "Use an installed, stopped Lab-A only")
    root = Path(__file__).resolve().parents[1] / "src-tauri/crates/ssh-transport/src/remote"
    program = "\n".join((root / name).read_text(encoding="utf8")
                        for name in ("projections.py", "release.py", "packed.py", "recompact.py", "turns.py", "inspect.py"))
    parity = (root.parents[3] / "src/platforms/codex/parity.jsonl").read_text(encoding="utf8")
    script = "from pathlib import Path\n" + inspect.getsource(exercise) + "\nexercise(" + json.dumps(program) + "," + json.dumps(parity) + f", large={large})"
    try:
        lab.guest("check")
        lab.require(lab.guest("status") == "idle", "Lab-A must be idle")
        print(lab.run(lab.WSL, "--distribution", lab.NAME, "--user", "mf-test", "--cd", "/",
                      "--exec", "/usr/bin/python3", "-I", "-B", "-", data=script.encode(), timeout=600 if large else 90))
    finally:
        if lab.running() and lab.guest("status") == "idle":
            lab.run(lab.WSL, "--terminate", lab.NAME, encoding="utf-16le")
        lab.require(not lab.running(), "Lab-A still running")


if __name__ == "__main__":
    main()
