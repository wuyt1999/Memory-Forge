"""Offline checks. Never launch WSL, OpenSSH or a network listener here."""

import ast
import hashlib
import io
import json
import stat
from types import SimpleNamespace
from pathlib import Path
import tarfile
import tempfile
import unittest
from unittest.mock import Mock, patch

import ssh_lab as lab
import ssh_lab_b as helper_lab
import ssh_lab_network as network
import ssh_lab_b_network as benchmark


class SessionSafetyTests(unittest.TestCase):
    def setUp(self):
        # Exercise the shipped Python functions with synthetic stat values on Windows.
        source = Path(__file__).resolve().parents[1] / "src-tauri/crates/ssh-transport/src/remote/inspect.py"
        tree = ast.parse(source.read_text(encoding="utf-8") + "\n" + source.with_name("turns.py").read_text(encoding="utf-8"))
        names = {"visible_prompt", "private_tree", "regular", "Refused", "require", "parts", "rewrite", "unique", "verify_before",
                 "InvalidRow", "truncated_reasoning", "recording_row", "track_activity"}
        tree.body = [node for node in tree.body if getattr(node, "name", "") in names]
        self.os = Mock()
        self.os.getuid.return_value = self.os.getgid.return_value = 1001
        self.api = dict(os=self.os, stat=stat, json=json, MAX=65536, ROW=32768)
        exec(compile(tree, str(source), "exec"), self.api)

    def test_inline_digest_is_computed_under_lock_only_for_nonempty_edits(self):
        check = self.api["verify_before"]
        old = "a" * 64
        check(dict(op="edit", text="new"), old)
        check(dict(op="restore", digest=old), old)
        check(dict(op="edit", clear=True, text="", digest=old), old)
        for request in [dict(op="edit", text=" "), dict(op="restore"),
                        dict(op="edit", clear=True, text=""),
                        dict(op="edit", text="new", digest="b" * 64)]:
            with self.assertRaisesRegex(self.api["Refused"], "Changed"):
                check(request, old)

    def test_group_writes_require_private_ancestors_and_single_owned_file(self):
        def node(mode, uid=1001, gid=1001, links=1):
            return SimpleNamespace(st_mode=mode, st_uid=uid, st_gid=gid, st_nlink=links, st_size=12)

        private = self.api["private_tree"]
        nodes = [node(mode) for mode in (0o700, 0o700, 0o775, 0o775)]
        self.assertTrue(private(nodes, 1001, 1001))
        for unsafe in (node(0o777), node(0o775, uid=9), node(0o775, gid=9)):
            self.assertFalse(private(nodes + [unsafe], 1001, 1001))
        self.assertFalse(private(nodes[2:], 1001, 1001))
        self.os.fstat.return_value = node(stat.S_IFREG | 0o664)
        self.api["regular"](4, True)
        with self.assertRaises(self.api["Refused"]):
            self.api["regular"](4)
        for bad in (node(0o100666), node(0o100664, links=2), node(0o100664, gid=9), node(0o100664, uid=9)):
            self.os.fstat.return_value = bad
            with self.assertRaises(self.api["Refused"]):
                self.api["regular"](4, True)

    def test_clear_preserves_rows_and_rejects_ambiguous_targets(self):
        req = dict(thread="t", role="user", old="before", text="", clear=True)
        rows = [{"type":"session_meta","payload":{"id":"t"}},
                {"payload":{"type":"user_message","message":"before"}},
                {"payload":{"type":"message","role":"user","content":"before"}}]
        def run(data):
            raw = io.BytesIO(b"".join(json.dumps(r).encode() + b"\n" for r in data))
            out = io.BytesIO()
            self.api["rewrite"](raw, out, req)
            return out.getvalue()
        self.assertNotIn(b"before", run(rows))
        self.assertEqual(len(run(rows).splitlines()), 3)
        with self.assertRaisesRegex(self.api["Refused"], "Ambiguous"):
            run(rows + [rows[1]])


    def test_batch_refuses_unfinished_or_mismatched_activity(self):
        rows = [dict(type="session_meta", payload=dict(id="t")),
                dict(payload=dict(type="user_message", message="old")),
                dict(payload=dict(type="agent_message", message="reply")),
                dict(payload=dict(type="turn_started", turn_id="next"))]
        req = dict(thread="t", role="user", old="old", text="", clear=True,
                   digest="a"*64, additional=[["assistant", "reply"]])
        def run():
            raw = b"".join(json.dumps(r).encode() + b"\n" for r in rows)
            self.api["rewrite"](io.BytesIO(raw), io.BytesIO(), req)
        with self.assertRaisesRegex(self.api["Refused"], "Active"):
            run()
        rows.append(dict(payload=dict(type="turn_complete", turn_id="other")))
        with self.assertRaisesRegex(self.api["Refused"], "Active"):
            run()
        rows[-1]["payload"]["turn_id"] = "next"
        run()

    def test_completed_mirror_is_scoped_to_one_turn_and_role(self):
        def run(boundary):
            rows = [dict(type="session_meta", payload=dict(id="t")),
                    dict(payload=dict(type="message", role="user", content="old")),
                    dict(payload=dict(type=boundary)),
                    dict(payload=dict(type="item_completed", item=dict(
                        type="UserMessage", content=[dict(type="text", text="old")]))),
                    dict(payload=dict(type="item_completed", item=dict(
                        type="AgentMessage", text="old")))]
            out = io.BytesIO()
            self.api["rewrite"](io.BytesIO(b"".join(json.dumps(r).encode()+b"\n" for r in rows)),
                                out, dict(thread="t", role="user", old="old", text="new"))
            return out.getvalue()
        self.assertEqual(run("other").count(b"new"), 2)
        self.assertEqual(run("other").count(b"old"), 1)
        with self.assertRaisesRegex(self.api["Refused"], "Ambiguous"):
            run("task_started")


class ProjectionTests(unittest.TestCase):
    """Real SQLite files, synthetic sessions. Never use the user's home."""
    def setUp(self):
        import sqlite3
        root = Path(__file__).resolve().parents[1] / "src-tauri/crates/ssh-transport/src/remote"
        code = (root / "projections.py").read_text(encoding="utf8") + "\n" + (root / "release.py").read_text(encoding="utf8") + "\n" + (root / "packed.py").read_text(encoding="utf8") + "\n" + (root / "recompact.py").read_text(encoding="utf8") + "\n" + (root / "turns.py").read_text(encoding="utf8") + "\n" + (root / "inspect.py").read_text(encoding="utf8")
        # Linux-only imports and descriptor flags are not available on Windows.
        tree = ast.parse(code)
        tree.body = [n for n in tree.body if isinstance(n, (ast.FunctionDef, ast.ClassDef))]
        import contextlib
        self.api = dict(contextlib=contextlib, json=json, ROW=16777216, MAX=1073741824)
        exec(compile(tree, "mf-helper", "exec"), self.api)
        tmp = tempfile.TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.files = {k: str(Path(tmp.name) / (k + ".sqlite")) for k in ("hist", "summary")}
        self.h, self.s = [sqlite3.connect(x, isolation_level=None) for x in self.files.values()]
        for db in (self.h, self.s):
            self.addCleanup(db.close)
            db.execute("PRAGMA journal_mode=WAL")
        self.old = "Project 1234"
        self.raw = b"".join(json.dumps(r).encode() + b"\r\n" for r in [
            dict(type="session_meta", payload=dict(id="t")),
            dict(type="response_item", payload=dict(type="message", role="user", content=self.old)),
            dict(type="event_msg", payload=dict(type="item_completed", thread_id="t", turn_id="u",
                 item=dict(type="UserMessage", id="i", content=[dict(type="text", text=self.old)]))),
            dict(type="response_item", payload=dict(type="message", role="assistant", content=self.old))])
        self.h.executescript("""
            CREATE TABLE thread_items(thread_id,turn_id,item_id,rollout_ordinal,item_type,item_json);
            CREATE TABLE thread_turns(thread_id,rollout_byte_offset,rollout_end_byte_offset);
            CREATE TABLE thread_history_projection_state(thread_id,next_rollout_byte_offset);
        """)
        self.item = json.dumps(dict(type="userMessage", content=[dict(type="text", text=self.old)]))
        for tid in ("t","other"):
            self.h.execute("INSERT INTO thread_items VALUES (?,'u','i',2,'userMessage',?)", (tid,self.item))
        self.h.execute("INSERT INTO thread_turns VALUES ('t',0,?)", (len(self.raw),))
        self.h.execute("INSERT INTO thread_history_projection_state VALUES ('t',?)", (len(self.raw),))
        self.s.execute("CREATE TABLE threads(id,rollout_path,first_user_message,preview,title)")
        self.s.execute("INSERT INTO threads VALUES ('t','file',?,?,'custom')", (self.old,self.old))
        self.saved = []

    def test_shift_only_top_level_ordinal(self):
        shift = self.api["shift_ordinal"]
        line = b' {"payload":{"ordinal":100,"text":"x"},"ordinal" : 100}\r\n'
        self.assertEqual(shift(line, 3), line[:-6]+b' 97}\r\n')
        self.assertEqual(shift(b'{"payload":{"ordinal":9}}', 3), b'{"payload":{"ordinal":9}}')
        self.assertEqual(shift(b'{"\\u006frdinal":10}', 2), b'{"\\u006frdinal": 8}')
        with self.assertRaisesRegex(self.api["Refused"], "TurnCoordinates"):
            shift(b'{"ordinal":1}', 2)

    def test_delete_then_edit_numbered_reply_and_restore(self):
        import hashlib
        self.api.update(hashlib=hashlib, TURN_TABLES=("thread_turns","thread_items","thread_history_projection_state"),
                        HISTORY_LIMIT=48*1024**2)
        self.h.executescript("""
            DELETE FROM thread_items WHERE thread_id='t';
            DELETE FROM thread_turns;
            ALTER TABLE thread_turns ADD COLUMN turn_id;
            ALTER TABLE thread_turns ADD COLUMN rollout_ordinal;
            ALTER TABLE thread_turns ADD COLUMN rollout_end_ordinal;
            ALTER TABLE thread_items ADD COLUMN updated_at_ordinal;
            ALTER TABLE thread_history_projection_state ADD COLUMN next_rollout_ordinal;
            ALTER TABLE thread_history_projection_state ADD COLUMN items_revision;
            ALTER TABLE thread_history_projection_state ADD COLUMN items_revision_byte_offset;
        """)
        def row(n, kind="event_msg", **p):
            return json.dumps(dict(ordinal=n,type=kind,payload=p)).encode()+b"\n"
        raw = row(0,"session_meta",id="t")
        for tid,n in [("a",1),("b",3),("c",8)]:
            start = len(raw)
            raw += row(n,type="task_started",turn_id=tid)
            if tid=="c":
                raw += row(9,type="item_completed",turn_id=tid,
                           item=dict(type="AgentMessage",id="i",content=[dict(type="Text",text="reply")]))
                raw += row(10,"response_item",type="message",role="assistant",content="reply")
                raw += row(11,type="task_complete",turn_id=tid,last_agent_message="reply")
                self.h.execute("""INSERT INTO thread_items VALUES ('t','c','i',9,'agentMessage','{"text":"reply"}',9)""")
            else:
                raw += row(n+1,type="task_complete",turn_id=tid)
            self.h.execute("INSERT INTO thread_turns VALUES ('t',?,?,?,?,?)",(start,len(raw),tid,n,11 if tid=="c" else n+1))
        self.h.execute("UPDATE thread_history_projection_state SET next_rollout_byte_offset=?,next_rollout_ordinal=12,"
                       "items_revision='old',items_revision_byte_offset=?", (len(raw),len(raw)))
        def project(src, dst, prior=None, selected=None):
            with self.api["projections"]({"hist":self.files["hist"]},"test","t",io.BytesIO(src),
                    io.BytesIO(dst),prior,self.saved.append,restoring=bool(prior),turns=selected):
                pass
            return self.saved[-1]
        cut = self.api["cut_turns"](io.BytesIO(raw),"t",[1])
        out = io.BytesIO()
        self.api["filtered_digest"](io.BytesIO(raw),cut,out.write)
        short = out.getvalue()
        before = project(raw,short,selected=[1])
        self.assertEqual(self.h.execute("SELECT rollout_ordinal,updated_at_ordinal FROM thread_items WHERE thread_id='t'").fetchone(),(7,7))
        out = io.BytesIO()
        self.api["rewrite"](io.BytesIO(short),out,dict(role="assistant",thread="t",old="reply",text="changed"))
        edited = out.getvalue()
        self.assertEqual([json.loads(x) for x in edited.splitlines()],
                         [json.loads(x) for x in short.replace(b"reply",b"changed").splitlines()])
        receipt = project(short,edited)
        self.assertEqual(self.h.execute("SELECT items_revision_byte_offset FROM thread_history_projection_state").fetchone(),(len(edited),))
        self.h.execute("UPDATE thread_history_projection_state SET items_revision='concurrent'")
        with self.assertRaisesRegex(self.api["Refused"],"ProjectionConflict"):
            project(edited,short,receipt)
        self.h.execute("UPDATE thread_history_projection_state SET items_revision=?",(receipt["revision"][1],))
        project(edited,short,receipt)
        project(short,raw,before)
        self.assertEqual(self.h.execute("SELECT * FROM thread_history_projection_state").fetchone(),("t",len(raw),12,"old",len(raw)))

    def test_shared_editor_contract(self):
        import hashlib
        self.api["hashlib"] = hashlib
        raw = (Path(__file__).resolve().parents[1] / "src-tauri/src/platforms/codex/parity.jsonl").read_text(encoding="utf8").encode()
        plan = self.api["turn_preview"](io.BytesIO(raw), "t")
        self.assertEqual([t["prompt"] for t in plan], ["alpha", "下一轮", "first"])
        self.h.executescript("""
          DELETE FROM thread_items WHERE thread_id='t';
          INSERT INTO thread_items VALUES ('t','a','q',41,'userMessage','{"text": "alpha"}'),
                                          ('t','a','r',44,'agentMessage','{"text": "beta"}');
          ALTER TABLE thread_turns ADD COLUMN turn_id;
          ALTER TABLE thread_turns ADD COLUMN rollout_ordinal;
        """)
        self.h.execute("UPDATE thread_turns SET turn_id='a',rollout_ordinal=38,rollout_byte_offset=?,rollout_end_byte_offset=?",
                       (raw.index(b"\n")+1, len(raw)))
        self.h.execute("UPDATE thread_history_projection_state SET next_rollout_byte_offset=?", (len(raw),))
        self.s.execute("UPDATE threads SET rollout_path='/fixture/sessions/test.jsonl',first_user_message='alpha',preview='alpha',title='alpha'")
        def project(src, dst, previous=None):
            return self.api["projections"](self.files, "/fixture/sessions/test.jsonl", "t",
                io.BytesIO(src), io.BytesIO(dst), previous, self.saved.append)
        self.api["turn_title_auto"] = Mock(return_value=False)
        def state():
            return self.s.execute("SELECT first_user_message,preview,title FROM threads").fetchone()
        def items():
            return self.h.execute("SELECT item_json FROM thread_items WHERE thread_id='t' ORDER BY rollout_ordinal").fetchall()
        for role, old in [("user","alpha"), ("assistant","beta")]:
            original = items()
            out = io.BytesIO()
            self.api["rewrite"](io.BytesIO(raw), out, dict(role=role, thread="t", old=old, text="新内容"))
            edited = out.getvalue()
            self.assertEqual(edited, raw.replace(old.encode(), "新内容".encode()))
            with project(raw, edited):
                pass
            q = "新内容" if role == "user" else "alpha"
            self.assertEqual(state(), (q,q,"alpha"))
            self.assertEqual([json.loads(i[0])["text"] for i in items()], [q, "新内容" if role == "assistant" else "beta"])
            self.assertEqual(self.h.execute("SELECT next_rollout_byte_offset FROM thread_history_projection_state").fetchone(), (len(edited),))
            with project(edited, raw, self.saved[-1]):
                pass
            self.assertEqual(items(), original)
            self.assertEqual(state(), ("alpha","alpha","alpha"))
        self.h.execute("UPDATE thread_turns SET rollout_byte_offset=1")
        with self.assertRaisesRegex(self.api["Refused"], "ProjectionConflict"):
            with project(raw, edited):
                self.fail()
        self.assertEqual(items(), original)

    def test_latest_explicit_title_and_reset(self):
        def auto(data):
            return self.api["title_from_index"](io.BytesIO(data), len(data), "t")
        name = b'\xef\xbb\xbf{"id":"t","thread_name":"same"}\r\n'
        self.assertFalse(auto(name))
        self.assertTrue(auto(name+b'{"id":"t","thread_name":"  "}\n\n'))
        self.assertFalse(auto(name+b'{"id":"t"}\n'))

    def test_legacy_event_without_agent_index_still_updates_offsets(self):
        self.raw = self.raw.replace(b'"type": "message", "role": "assistant", "content":', b'"type": "agent_message", "message":')
        self.h.execute("UPDATE thread_history_projection_state SET next_rollout_byte_offset=?", (len(self.raw),))
        self.h.execute("UPDATE thread_turns SET rollout_end_byte_offset=?", (len(self.raw),))
        dst = io.BytesIO()
        self.api["rewrite"](io.BytesIO(self.raw), dst, dict(role="assistant",old=self.old,text="",thread="t"))
        edited = dst.getvalue()
        with self.apply(self.raw, edited):
            pass
        self.verify(self.old,len(edited))
        with self.apply(edited,self.raw,self.saved[-1]):
            pass
        self.verify(self.old,len(self.raw))

    def test_legacy_state_and_summary_conflict(self):
        self.s.execute("ALTER TABLE threads RENAME TO original")
        self.s.execute("CREATE TABLE threads AS SELECT id,rollout_path,first_user_message,title FROM original")
        edited = self.edit("updated")
        with self.apply(self.raw, edited):
            pass
        self.assertEqual(self.s.execute("SELECT first_user_message FROM threads").fetchone(), ("updated",))
        with self.apply(edited, self.raw, self.saved[-1]):
            pass
        self.s.execute("UPDATE threads SET first_user_message='unexpected'")
        with self.assertRaisesRegex(self.api["Refused"], "ProjectionConflict"):
            with self.apply(self.raw, edited):
                self.fail()
        self.assertEqual(self.h.execute("SELECT item_json FROM thread_items WHERE thread_id='t'").fetchone(), (self.item,))

    def test_mirror_owner_conflict_and_final_answer_boundary(self):
        raw = b'{"type":"session_meta","payload":{"id":"t"}}\n{"payload":{"type":"agent_message","turn_id":"a","message":"ok"}}\n'
        def rewrite(body):
            out = io.BytesIO()
            self.api["rewrite"](io.BytesIO(body), out, dict(role="assistant", thread="t", old="ok", text="edited"))
            return out.getvalue()
        with self.assertRaisesRegex(self.api["Refused"], "Ambiguous"):
            rewrite(raw+b'{"payload":{"type":"message","role":"assistant","turn_id":"b","content":"ok"}}\n')
        other = b'{"payload":{"type":"turn_complete","turn_id":"b","last_agent_message":"ok"}}\n'
        self.assertTrue(rewrite(raw+other).endswith(other))
        self.assertEqual(rewrite(raw+other.replace(b'"b"', b'"a"')).count(b"edited"), 2)

    def test_piecewise_turn_ordinals_and_rejection(self):
        self.api["TURN_TABLES"] = ("thread_turns","thread_items","thread_history_projection_state")
        def line(kind, **fields):
            return json.dumps(dict(type=kind, payload=fields)).encode()+b"\n"
        raw = line("session_meta", id="t")
        starts, items = [], []
        seq = 1
        for i in range(1, 72):
            if i == 64:
                seq += 38
            start = len(raw)
            raw += line("event_msg", type="task_started", turn_id=str(i))
            if i == 8:
                raw += b'{"type":"response_item","payload":{"type":"reasoning","encrypted_content":"cut\n'
            raw += line("event_msg", type="user_message", message="a")
            items.append((str(i), seq+1, "userMessage"))
            if i in (56, 62, 67, 70):
                raw += line("compacted", message="test")
                items.append((str(i), seq+2, "contextCompaction"))
            raw += line("event_msg", type="task_complete", turn_id=str(i))
            starts.append((str(i), seq, start, len(raw)))
            seq += 3 + int(i in (56, 62, 67, 70))
        snapshot = [
            (["turn_id","rollout_ordinal","rollout_byte_offset","rollout_end_byte_offset"], starts),
            (["turn_id","rollout_ordinal","item_type"], items),
            (["next_rollout_byte_offset","next_rollout_ordinal"], [(len(raw),seq)])]
        def project(ids, data=snapshot):
            cut = self.api["cut_turns"](io.BytesIO(raw),"t",ids)
            return self.api["shifted_history"](data,cut[1],cut[0],cut[4])
        self.assertEqual(project([70])[2][1], [[starts[70][2],seq-3]])
        self.assertEqual(project(list(range(63,71)))[2][1], [[starts[63][2],starts[63][1]-38]])
        result = project([57,58,59,60])
        self.assertEqual(len(result[0][1]), 67)
        self.assertEqual(len(result[1][1]), 68)
        self.assertEqual(result[2][1][0][1],seq-15)
        for n, delta in [(57,0),(62,-12),(63,-13),(64,-13),(68,-14),(71,-15)]:
            self.assertEqual(dict((row[0], row[1]) for row in result[0][1])[str(n)], starts[n-1][1]+delta)
        from copy import deepcopy
        for table,i,j,delta in [(0,63,2,1),(0,69,1,1),(1,0,1,100),(2,0,0,-1),(2,0,1,-1)]:
            bad = deepcopy(snapshot)
            record = list(bad[table][1][i])
            record[j] += delta
            bad[table][1][i] = tuple(record)
            with self.assertRaisesRegex(self.api["Refused"],"TurnCoordinates"):
                project([70],bad)
        for bad in (starts[:-1], starts+[starts[0]]):
            with self.assertRaisesRegex(self.api["Refused"],"TurnCoordinates"):
                project([70],[(snapshot[0][0],bad)]+snapshot[1:])

    def test_replay_faults_stop_at_a_later_checkpoint(self):
        def line(kind, **p):
            return json.dumps(dict(type=kind, payload=p)).encode()+b"\n"
        def turn(i, payload=b""):
            return (line("event_msg", type="task_started", turn_id=i) + payload +
                    line("event_msg", type="task_complete", turn_id=i))
        checkpoint = line("compacted", message="safe")
        meta = line("session_meta", id="t")
        result = line("response_item", type="function_call_output", name="test", id="x", output="ok")
        pending = line("response_item", type="function_call", call_id="x")
        for payload, reason in [(result, None), (pending+result, "tool"),
                                (result.replace(b'"name"',b'"other"'), "tool"),
                                (line("world_state", retained_context={}), "summary"),
                                (line("unknown"), "summary")]:
            raw = meta+turn("a",payload)+checkpoint+turn("b")+checkpoint+turn("c")
            preview = self.api["turn_preview"](io.BytesIO(raw), "t")
            self.assertEqual([t["reason"] for t in preview], [reason, None, None])
        cross = meta+turn("a",pending)+checkpoint+turn("b",line("response_item",
            type="function_call_output",call_id="x",output="ok"))+checkpoint+turn("c")
        self.assertEqual([t["blocked"] for t in self.api["turn_preview"](io.BytesIO(cross), "t")],
                         [True, True, False])

    def test_tail_requires_a_valid_checkpoint_and_the_entire_suffix(self):
        def marker(payload):
            return json.dumps(dict(type="compacted",payload=payload)).encode()+b"\n"
        def event(kind,**p):
            return json.dumps(dict(type="event_msg",payload=dict(type=kind,**p))).encode()+b"\n"
        def turn(key,size=1):
            return (event("task_started",turn_id=key)+event("user_message",message="a"*size)
                    +event("task_complete",turn_id=key))
        meta=b'{"type":"session_meta","payload":{"id":"t"}}\n'
        cut=self.api["cut_turns"]
        for payload in [dict(message=""),dict(replacement_history=[]),
                        dict(replacement_history=[dict(type="compaction",encrypted_content="")])]:
            raw=meta+turn("a")+marker(payload)+turn("b",100000)+turn("c")+marker(dict(message="later"))
            with self.assertRaisesRegex(self.api["Refused"],"TurnBoundary"):
                cut(io.BytesIO(raw),"t",[2])
        raw=meta+turn("a")+marker(dict(message="safe"))+turn("b",100000)+turn("c")+marker(dict(message="later"))+turn("d")
        self.assertEqual(cut(io.BytesIO(raw),"t",[2,3])[1][0]["remaining"],["a","b"])
        with self.assertRaisesRegex(self.api["Refused"],"ReplayLimit"):
            cut(io.BytesIO(raw),"t",[2])
        self.assertEqual(cut(io.BytesIO(raw),"t",[2],True)[1][0]["remaining"],["a","b","d"])
        opaque=marker(dict(message="",replacement_history=[dict(type="compaction",encrypted_content="fixture")]))
        with patch.dict(self.api,compact_batch=Mock()) as api:
            with self.assertRaisesRegex(ValueError,"ReplayOpaque"):
                api["codex_checkpoint"]([opaque],None,None)
            with self.assertRaisesRegex(ValueError,"ReplaySegment"):
                api["codex_checkpoint"]([b"invalid\n"],None,None)
            api["compact_batch"].assert_not_called()

    def test_replay_diagnostics_never_forward_model_output(self):
        import subprocess
        # Stub the app-server transport completely. Even the timeout path uses
        # a synthetic child, no installed Codex or provider is available here.
        root = Path(self.files["hist"]).parent
        for code in ("ReplayEnvironment","ReplayRequest","ReplaySummary","ReplayNativeResult","ReplayTimeout"):
            def fake_child(*args, **kwargs):
                path, = Path(kwargs["cwd"]).glob("rollout-*.jsonl")
                tid = json.loads(path.read_bytes().splitlines()[0])["payload"]["id"]
                view = dict(id=tid,path=str(path),status=dict(type="idle"))
                with path.open("ab") as f:
                    entries = [dict(type="compaction",encrypted_content="sensitive")] if code=="ReplayNativeResult" else []
                    f.write(json.dumps(dict(type="compacted",payload=dict(message="",replacement_history=entries))).encode()+b"\n")
                replies = [dict(id=1,result={}),dict(id=2,result=dict(thread=view)),dict(id=3,result={}),
                           dict(method="turn/completed",params=dict(threadId=tid,turn=dict(status="completed"))),
                           dict(id=4,result={})]
                if code in ("ReplayEnvironment","ReplayRequest","ReplayTimeout"):
                    replies[2 if code=="ReplayRequest" else 0] = dict(error=dict(message="sensitive"))
                child = Mock(stdin=io.BytesIO(),stdout=io.BytesIO(b"".join(json.dumps(o).encode()+b"\n" for o in replies)))
                return unittest.mock.MagicMock(__enter__=Mock(return_value=child))
            def timer(timeout,stop):
                return Mock(start=stop if code=="ReplayTimeout" else Mock())
            with self.subTest(code=code), patch.object(subprocess,"Popen",fake_child), patch("threading.Timer",timer):
                with self.assertRaisesRegex(self.api["ReplayFailure"],"^"+code+"$"):
                    self.api["compact_batch"]([],root,root/"missing-codex",10)

    def test_segmented_replay_preserves_pairs_and_preflights_all_passes(self):
        def item(kind, **p):
            return json.dumps(dict(type="response_item", payload=dict(type=kind, **p))).encode()+b"\n"
        first = item("message", role="user", content="a"*10000)
        call = item("function_call", call_id="x")
        output = item("function_call_output", call_id="x", output="b"*3000)
        batches = self.api["replay_batches"]
        self.assertEqual(batches([first,call,output],4096), [[first],[call,output]])
        with patch.dict(self.api, compact_batch=Mock()) as api:
            for lines in ([first,call], [first,output], [first,call,output,first],
                          [first,call,item("custom_tool_call_output",call_id="x")]):
                with self.assertRaises(ValueError):
                    api["codex_checkpoint"](lines, None, None, 4096)
            api["compact_batch"].assert_not_called()
            api["compact_batch"].return_value = b"x"*12000
            with self.assertRaises(ValueError):
                api["codex_checkpoint"]([first,call,output], None, None, 4096)
            api["compact_batch"].assert_called_once()

    def edit(self, text):
        out = io.BytesIO()
        self.api["rewrite"](io.BytesIO(self.raw), out, dict(thread="t",old=self.old,role="user",text=text))
        return out.getvalue()

    def apply(self, before, after, previous=None):
        return self.api["projections"](self.files, "file", "t", io.BytesIO(before),
                                       io.BytesIO(after), previous, self.saved.append)

    def verify(self, text, size):
        item = self.h.execute("SELECT item_json FROM thread_items WHERE thread_id='t' AND item_id='i'").fetchone()[0]
        self.assertEqual(json.loads(item)["content"][0]["text"], text)
        self.assertEqual(self.h.execute("SELECT item_json FROM thread_items WHERE thread_id='other'").fetchone()[0], self.item)
        self.assertEqual(self.h.execute("SELECT * FROM thread_turns").fetchone(), ("t",0,size))
        self.assertEqual(self.h.execute("SELECT * FROM thread_history_projection_state").fetchone(), ("t",size))
        self.assertEqual(self.s.execute("SELECT * FROM threads").fetchone(), ("t","file",text,text,"custom"))

    def test_remote_packed_refuses_missing_codec_and_unsafe_requests(self):
        failure = self.api["Refused"]
        with patch("ctypes.CDLL", side_effect=OSError("absent")):
            with self.assertRaisesRegex(failure, "ZstdUnavailable"):
                self.api["PackedSession"]()
        self.api["os"] = Mock()
        guard = self.api["packed_guard"]
        name = "example.jsonl.zst"
        req = dict(op="edit", clear=True, digest="checked", text="")
        with self.assertRaisesRegex(failure, "Changed"):
            guard(name, 9, req)
        self.api["os"].stat.side_effect = FileNotFoundError
        guard(name, 9, req)
        edit = dict(req, clear=False, text="new", old="old")
        guard(name, 9, edit)
        for bad in [dict(req, release=True), dict(req, text="new"), dict(req, digest=None),
                    dict(edit, release=True), dict(edit, text=" "), dict(edit, text="old"),
                    dict(edit, digest=None), dict(edit, additional=[["assistant","more"]]),
                    dict(edit, text="x"*16385), dict(edit, turns=[1])]:
            with self.assertRaisesRegex(failure, "Denied"):
                guard(name, 9, bad)

    def test_batch_clear_rechecks_all_rows_then_restores_both_databases(self):
        agent = json.dumps(dict(type="agentMessage", text=self.old))
        self.h.execute("INSERT INTO thread_items VALUES ('t','u','a',3,'agentMessage',?)", (agent,))
        req = dict(thread="t", role="user", old=self.old, clear=True, text="", digest="verified",
                   additional=[["assistant", self.old]])
        out = io.BytesIO()
        self.api["rewrite"](io.BytesIO(self.raw), out, req)
        erased = out.getvalue()
        self.assertNotIn(self.old.encode(), erased)
        with self.apply(self.raw, erased):
            pass
        self.verify("", len(erased))
        sql = "SELECT item_json FROM thread_items WHERE item_id='a'"
        self.assertEqual(json.loads(self.h.execute(sql).fetchone()[0])["text"], "")
        with self.apply(erased, self.raw, self.saved[-1]):
            pass
        self.verify(self.old, len(self.raw))
        self.assertEqual(json.loads(self.h.execute(sql).fetchone()[0])["text"], self.old)
        self.h.execute("UPDATE thread_items SET item_json='{}' WHERE item_id='a'")
        with self.assertRaises(self.api["Refused"]):
            with self.apply(self.raw, erased):
                self.fail("published a partial batch")
        self.verify(self.old, len(self.raw))
        for extra in [[["user", self.old]], [["assistant", "missing"]]]:
            with self.assertRaises(self.api["Refused"]):
                self.api["rewrite"](io.BytesIO(self.raw), io.BytesIO(), dict(req, additional=extra))

    def test_edit_clear_restore(self):
        for text in ("Project 5678", "中文变长文本\nwith newline", ""):
            edited = self.edit(text)
            with self.apply(self.raw, edited):
                pass
            self.verify(text,len(edited))
            self.assertEqual(edited.count(self.old.encode()), 1)
            with self.apply(edited,self.raw,self.saved[-1]):
                pass
            self.verify(self.old,len(self.raw))

    def test_truncated_reasoning_preserves_bytes_ordinals_and_restore(self):
        broken = b'{"type":"response_item","payload":{"type":"reasoning","encrypted_content":"abc\r\n'
        # Insert before the original pair, with intervening unrelated events.
        head, rest = self.raw.split(b"\r\n", 1)
        raw = head + b"\r\n" + broken + b'{"type":"event_msg","payload":{}}\n' * 3 + rest
        self.h.execute("UPDATE thread_items SET rollout_ordinal=6 WHERE thread_id='t'")
        self.h.execute("UPDATE thread_turns SET rollout_end_byte_offset=?", (len(raw),))
        self.h.execute("UPDATE thread_history_projection_state SET next_rollout_byte_offset=?", (len(raw),))
        self.raw = raw
        for text in ("", "changed"):
            edited = self.edit(text)
            self.assertEqual(edited.splitlines(True)[1], broken)
            with self.apply(raw, edited):
                pass
            self.verify(text, len(edited))
            with self.apply(edited, raw, self.saved[-1]):
                pass
            self.verify(self.old, len(raw))

    def test_unsafe_damage_reports_physical_line(self):
        broken = b'{"type":"response_item","payload":{"type":"reasoning","content":"abc\n'
        head, rest = self.raw.split(b"\r\n", 1)
        for data in (broken, broken * 2, b'{"type":"response_item","payload":{"type":"message","text":"oops\n',
                     b'\xff\n', b'{"a":1,"a":2}\n', b'{"payload":\n', b'null\n'):
            self.raw = head + b"\r\n" + data + rest
            with self.assertRaises(self.api["InvalidRow"]) as err:
                self.edit("")
            self.assertIn(err.exception.number, (2, 3))
        self.raw = head + b"\r\n" + rest + broken
        with self.assertRaises(self.api["InvalidRow"]):
            self.edit("")

    def test_failure_between_update_and_publish_rolls_back(self):
        with self.assertRaises(OSError):
            with self.apply(self.raw,self.edit("next")):
                raise OSError("rename failed")
        self.verify(self.old,len(self.raw))

    def test_wrong_path_rolls_back_history(self):
        self.s.execute("UPDATE threads SET rollout_path='other'")
        with self.assertRaisesRegex(self.api["Refused"], "ProjectionConflict"):
            with self.apply(self.raw,self.edit("next")):
                self.fail()
        self.s.execute("UPDATE threads SET rollout_path='file'")
        self.verify(self.old,len(self.raw))

    def test_busy_or_missing_schema(self):
        self.s.execute("BEGIN IMMEDIATE")
        with self.assertRaisesRegex(self.api["Refused"], "ProjectionConflict"):
            with self.apply(self.raw,self.edit("next")):
                self.fail()
        self.s.rollback()
        self.verify(self.old,len(self.raw))
        self.h.execute("DROP TABLE thread_items")
        with self.assertRaisesRegex(self.api["Refused"], "ProjectionConflict"):
            with self.apply(self.raw,self.edit("next")):
                self.fail()

    def test_wrong_item_and_partial_legacy_edit(self):
        for sql in ("UPDATE thread_items SET item_id='different'",
                    "UPDATE thread_items SET item_id='i', rollout_ordinal=4"):
            self.h.execute(sql)
            with self.assertRaisesRegex(self.api["Refused"], "ProjectionConflict"):
                with self.apply(self.raw,self.edit("next")):
                    self.fail()
        self.assertEqual(self.saved, [])

    def test_legacy_single_copy_can_only_be_undone_with_matching_projection(self):
        stale = self.raw.replace(b"1234", b"5678", 1)
        with self.assertRaisesRegex(self.api["Refused"], "ProjectionConflict"):
            with self.apply(stale, self.raw):
                self.fail()
        with self.api["projections"](self.files, "file", "t", io.BytesIO(stale),
                                     io.BytesIO(self.raw), None, self.saved.append, True):
            pass
        self.verify(self.old, len(self.raw))

    def test_unchanged_byte_length_still_updates_history(self):
        self.raw = b"".join(json.dumps(json.loads(line), separators=(",", ":")).encode() + b"\n"
                            for line in self.raw.splitlines())
        self.h.execute("UPDATE thread_turns SET rollout_end_byte_offset=?", (len(self.raw),))
        self.h.execute("UPDATE thread_history_projection_state SET next_rollout_byte_offset=?",
                       (len(self.raw),))
        edited = self.edit("Project 5678")
        self.assertEqual(len(edited), len(self.raw))
        with self.apply(self.raw, edited):
            pass
        self.verify("Project 5678", len(edited))

    def test_marker_survives_after_publication_but_not_failed_rename(self):
        os = Mock()
        os.stat.side_effect = FileNotFoundError()
        self.api.update(os=os, database_files=lambda _: self.files, create=lambda *a: io.BytesIO(),
                        secrets=Mock(), sync=Mock(), ROW=16777216)
        self.api["secrets"].token_hex.return_value = "tmp"
        def write():
            return self.api["coordinated_write"]("home", dict(path="x",thread="t",op="edit"),
                io.BytesIO(self.raw),io.BytesIO(self.edit("next")),9,"token","before","after")
        self.s.execute("UPDATE threads SET rollout_path='home/sessions/x'")
        with self.assertRaises(OSError):
            with write():
                raise OSError()
        os.unlink.assert_called_once_with("token.pending", dir_fd=9)
        os.unlink.reset_mock()
        with self.assertRaisesRegex(self.api["Refused"], "ProjectionPending"):
            with write() as published:
                published[0] = True
                raise OSError()
        os.unlink.assert_not_called()
        os.stat.side_effect = None
        with self.assertRaisesRegex(self.api["Refused"], "ProjectionPending"):
            with write():
                self.fail()

    def test_restore_refuses_concurrent_derived_field_change(self):
        edited = self.edit("updated")
        with self.apply(self.raw, edited):
            pass
        self.s.execute("UPDATE threads SET preview='concurrent'")
        with self.assertRaisesRegex(self.api["Refused"], "ProjectionConflict"):
            with self.apply(edited, self.raw, self.saved[-1]):
                self.fail()
        self.s.execute("UPDATE threads SET preview='updated'")
        self.verify("updated",len(edited))

    def test_probe_reports_live_contention_before_age_and_never_reads_content(self):
        lock = Mock(LOCK_EX=2, LOCK_NB=4)
        clock = Mock()
        clock.time.return_value = 120.0
        self.api.update(fcntl=lock, signal=Mock(), time=clock)
        probe = self.api["lock_status"]
        src = Mock()
        st = SimpleNamespace(st_mtime=60.1)
        lock.fcntl.side_effect = BlockingIOError()
        self.assertEqual(probe(src, st), {"status":"occupied"})
        lock.fcntl.side_effect = None
        self.assertEqual(probe(src, st), {"status":"recent", "seconds":1})
        st.st_mtime = 60
        self.assertEqual(probe(src, st), {"status":"free"})
        lock.flock.side_effect = BlockingIOError()
        self.assertEqual(probe(src, st), {"status":"occupied"})
        src.read.assert_not_called()

    def recent_file(self):
        st = SimpleNamespace(st_dev=1, st_ino=2, st_size=len(self.raw), st_mtime=100.0,
                             st_mtime_ns=100_000_000_000, st_ctime_ns=100_000_000_000)
        lock = Mock(LOCK_EX=2, LOCK_NB=4, F_RDLCK=0)
        lock.fcntl.return_value = lock.F_RDLCK
        clock = Mock()
        clock.time.return_value = 102.0
        os = Mock()
        os.fstat.return_value = st
        self.api.update(os=os, fcntl=lock, time=clock, signal=Mock(), hashlib=hashlib)
        req = dict(path="test.jsonl", thread="t", op="probe")
        req["lastEdit"] = self.api["edit_proof"](req, st, hashlib.sha256(self.raw).hexdigest())
        return st, req

    def check_write(self, st, req, raw):
        src = io.BytesIO(raw)
        src.fileno = Mock(return_value=7)
        return self.api["write_status"](src, st, req)

    def test_consecutive_edit_clear_and_edit_recheck_each_version(self):
        st, req = self.recent_file()
        assistant = json.dumps(dict(type="agentMessage", text=self.old))
        self.h.execute("INSERT INTO thread_items VALUES ('t','u','a',3,'agentMessage',?)", (assistant,))
        versions = [self.raw]
        texts = dict(user=self.old, assistant=self.old)
        for role, text in (("user", "edited"), ("assistant", "updated reply"),
                           ("user", ""), ("assistant", "")):
            raw = versions[-1]
            digest = hashlib.sha256(raw).hexdigest()
            free = ({"status": "free"}, digest)
            self.assertEqual(self.check_write(st, req, raw), free)
            change = dict(req, op="edit", role=role, old=texts[role], text=text, clear=not text)
            self.assertEqual(self.check_write(st, change, raw), free)
            if not text:
                with self.assertRaisesRegex(self.api["Refused"], "Changed"):
                    self.api["verify_before"](change, digest)
                change["digest"] = digest
            self.api["verify_before"](change, digest)
            out = io.BytesIO()
            self.api["rewrite"](io.BytesIO(raw), out, change)
            edited = out.getvalue()
            with self.apply(raw, edited):
                pass
            texts[role] = text
            self.verify(texts["user"], len(edited))
            reply = self.h.execute("SELECT item_json FROM thread_items WHERE item_id='a'").fetchone()[0]
            self.assertEqual(json.loads(reply)["text"], texts["assistant"])
            self.assertEqual(len(self.saved), len(versions))
            versions.append(edited)
            st.st_ino += 1
            st.st_size = len(edited)
            self.assertEqual(self.check_write(st, req, edited)[0]["status"], "recent")
            req["lastEdit"] = self.api["edit_proof"](req, st, hashlib.sha256(edited).hexdigest())
            self.assertEqual(self.check_write(st, req, edited)[0]["status"], "free")
        for i in range(len(versions) - 1, 0, -1):
            with self.apply(versions[i], versions[i - 1], self.saved[i - 1]):
                pass
        self.verify(self.old, len(self.raw))
        reply = self.h.execute("SELECT item_json FROM thread_items WHERE item_id='a'").fetchone()[0]
        self.assertEqual(json.loads(reply)["text"], self.old)

    def test_recent_edit_rejects_foreign_or_changed_file_even_after_free_probe(self):
        st, req = self.recent_file()
        recent = ({"status": "recent", "seconds": 58}, None)
        for extra in (dict(thread="other"), dict(path="other.jsonl"), dict(op="restore"),
                      dict(resumed=True), dict(lastEdit=None)):
            self.assertEqual(self.check_write(st, dict(req, **extra), self.raw), recent)
        for field in ("st_ino", "st_dev", "st_ctime_ns", "st_mtime_ns", "st_size"):
            other = SimpleNamespace(**vars(st))
            setattr(other, field, getattr(other, field) + 1)
            self.api["os"].fstat.return_value = other
            self.assertEqual(self.check_write(other, req, self.raw), recent)
        self.api["os"].fstat.return_value = st
        self.assertEqual(self.check_write(st, req, self.raw)[0]["status"], "free")
        same_size = self.raw[:-2] + b"  "
        for op in ("probe", "edit"):
            self.assertEqual(self.check_write(st, dict(req, op=op), same_size), recent)
        self.api["os"].fstat.return_value = other
        with self.assertRaisesRegex(self.api["Refused"], "Changed"):
            self.check_write(st, req, self.raw)

    def test_recent_edit_never_bypasses_locks_or_future_timestamp(self):
        st, req = self.recent_file()
        lock, clock = self.api["fcntl"], self.api["time"]
        clock.time.return_value = 99
        src = Mock()
        status = self.api["write_status"]
        self.assertEqual(status(src, st, req), ({"status": "recent", "seconds": 60}, None))
        clock.time.return_value = 160
        self.assertEqual(status(src, st, req), ({"status": "free"}, None))
        clock.time.return_value = 102
        self.assertEqual(status(src, st, dict(req, lastEdit=None))[0]["status"], "recent")
        lock.flock.side_effect = BlockingIOError()
        occupied = ({"status": "occupied"}, None)
        self.assertEqual(status(src, st, req), occupied)
        lock.flock.side_effect = None
        lock.fcntl.side_effect = BlockingIOError()
        self.assertEqual(status(src, st, req), occupied)
        src.read.assert_not_called()
        lock.fcntl.side_effect = [0, 2]  # Acquired, then broken during hashing.
        self.assertEqual(self.check_write(st, req, self.raw), occupied)

    def test_private_group_excludes_shared_members_and_unknown_owners(self):
        check = self.api["sole_group"]
        owner = SimpleNamespace(pw_name="owner", pw_uid=1001, pw_gid=1001)
        peer = SimpleNamespace(pw_name="peer", pw_uid=1002, pw_gid=1001)
        self.assertTrue(check(1001,1001,"owner","owner",[],[owner]))
        for group, members, accounts in [("team",[],[owner]), ("owner",["peer"],[owner]),
                                        ("owner",[],[owner,peer]), ("owner",[],[])]:
            self.assertFalse(check(1001,1001,"owner",group,members,accounts))

    def test_summary_line_terminator_roundtrip(self):
        for ending in ("\n", "\r\n"):
            for new in ("new", "new" + ending, ""):
                self.old = "Project 1234"
                original = self.raw
                before = self.edit(self.old + ending)
                self.old += ending
                self.raw = before
                self.h.execute("UPDATE thread_history_projection_state SET next_rollout_byte_offset=?", (len(before),))
                self.h.execute("UPDATE thread_turns SET rollout_end_byte_offset=?", (len(before),))
                self.h.execute("UPDATE thread_items SET item_json=? WHERE thread_id='t'",
                               (json.dumps(dict(content=[dict(type="text",text=self.old)])),))
                edited = self.edit(new)
                with self.apply(before, edited):
                    pass
                def summary():
                    return self.s.execute("SELECT first_user_message,preview,title FROM threads").fetchone()
                self.assertEqual(summary(), (new.rstrip("\r\n"),new.rstrip("\r\n"),"custom"))
                with self.apply(edited,before,self.saved[-1]):
                    pass
                self.assertEqual(summary(), ("Project 1234","Project 1234","custom"))
                self.raw = original

    def test_archive_requires_exact_idle_leaf_and_rejects_pinned(self):
        confirm = self.api["confirm_idle"]
        confirm(dict(id="t",path="file",status=dict(type="idle")), "t", "file")
        for status in ("active","notLoaded","systemError"):
            with self.assertRaisesRegex(self.api["Refused"], "ReleaseBusy"):
                confirm(dict(id="t",path="file",status=dict(type=status)), "t", "file")
        with self.assertRaisesRegex(self.api["Refused"], "ReleaseUnavailable"):
            confirm(dict(id="other",path="file",status=dict(type="idle")), "t", "file")
        self.s.executescript("""
            CREATE TABLE thread_spawn_edges(parent_thread_id);
            ALTER TABLE threads ADD COLUMN attached_thread_parent_id;
            ALTER TABLE threads ADD COLUMN archived DEFAULT 0;
            ALTER TABLE threads ADD COLUMN is_pinned DEFAULT 0;
            ALTER TABLE threads ADD COLUMN project_id;
            ALTER TABLE threads ADD COLUMN cwd;
            ALTER TABLE threads ADD COLUMN name;
            ALTER TABLE threads ADD COLUMN thread_section_id;
            ALTER TABLE threads ADD COLUMN section_position;
        """)
        self.h.executescript("""
            ALTER TABLE thread_turns ADD COLUMN status DEFAULT 'completed';
            ALTER TABLE thread_turns ADD COLUMN completed_at DEFAULT 1;
            ALTER TABLE thread_turns ADD COLUMN rollout_ordinal DEFAULT 1;
        """)
        state = self.api["release_state"]
        self.assertEqual(state(self.files,"t","file")[0],"file")
        self.h.execute("UPDATE thread_turns SET status='active'")
        with self.assertRaisesRegex(self.api["Refused"],"ReleaseBusy"):
            state(self.files,"t","file")
        self.h.execute("UPDATE thread_turns SET status='completed'")
        for sql in ("INSERT INTO thread_spawn_edges VALUES ('t')",
                    "UPDATE threads SET is_pinned=1",
                    "UPDATE threads SET attached_thread_parent_id='parent'"):
            self.s.execute(sql)
            with self.assertRaisesRegex(self.api["Refused"],"ReleaseRelated"):
                state(self.files,"t","file")
            self.s.execute("DELETE FROM thread_spawn_edges")
            self.s.execute("UPDATE threads SET is_pinned=0,attached_thread_parent_id=NULL")

    def test_release_refuses_missing_client_or_legacy_schema_before_moving(self):
        import sys
        import sqlite3
        with patch.dict(sys.modules, websocket=None), self.assertRaises(ImportError):
            with self.api["release_client"](("unused", 0), "t"):
                self.fail("no websocket client")
        with self.assertRaises(sqlite3.OperationalError):
            self.api["release_state"](self.files, "t", "file")

    def test_archive_recovers_ack_loss_and_never_replays_move(self):
        import os
        import contextlib
        with tempfile.TemporaryDirectory() as tmp:
            live = Path(tmp) / "live"
            archived = Path(tmp) / "archived"
            live.write_bytes(self.raw)
            self.api.update(os=os, READ=os.O_RDONLY, regular=Mock(), hashlib=hashlib, time=Mock())
            expected = hashlib.sha256(self.raw).hexdigest()
            def exercise(failure):
                calls = []
                def invoke(method):
                    calls.append(method)
                    if method == "thread/archive":
                        live.rename(archived)
                        if failure == "ack":
                            raise TimeoutError()
                    elif failure == "both" or (failure == "first" and len(calls)==2):
                        raise ConnectionError()
                    else:
                        archived.rename(live)
                self.api["release_client"] = lambda *_: contextlib.nullcontext(invoke)
                try:
                    self.api["move_once"](invoke, None, "t", live, archived, expected)
                finally:
                    self.assertEqual(calls.count("thread/archive"),1)
                return calls
            self.assertEqual(len(exercise(None)),2)
            self.assertEqual(len(exercise("first")),3)
            with self.assertRaises(TimeoutError):
                exercise("ack")
            self.assertEqual(live.read_bytes(),self.raw)
            with self.assertRaisesRegex(self.api["Refused"],"ReleasePending"):
                exercise("both")
            self.assertEqual(archived.read_bytes(),self.raw)

    def test_reconcile_requires_verified_original_before_retiring_marker(self):
        os = Mock()
        self.api.update(os=os, READ=0, regular=Mock(return_value=SimpleNamespace(st_size=100)),
                        digest=Mock(return_value="ok"), release_state=Mock(), database_files=Mock())
        os.path.lexists.return_value = False
        os.path.basename.return_value = "path"
        for matching in (False, True):
            class MockFile(io.BytesIO):
                def fileno(self):
                    return 1
            os.fdopen.side_effect = [MockFile(json.dumps(dict(thread="t",digest="ok")).encode()),
                                     MockFile(b"backup")]
            with self.assertRaisesRegex(self.api["Refused"], "ReleaseStopped" if matching else "ReleasePending"):
                self.api["reconcile_release"](9,"token","t","path","home","ok" if matching else "changed")
            if not matching:
                os.unlink.assert_not_called()
        os.unlink.assert_called_once_with("token.release", dir_fd=9)

    def test_reopened_session_stops_after_one_attempt(self):
        resumed = dict(resumed=True, release=False, digest="old")
        self.api["run"] = Mock(side_effect=self.api["Refused"]("Active"))
        with self.assertRaisesRegex(self.api["Refused"], "ReleaseStopped"):
            self.api["resume_once"](resumed)
        with self.assertRaisesRegex(self.api["Refused"], "ReleaseStopped"):
            self.api["resume_once"](dict(resumed, release=True))
        self.api["run"].assert_called_once_with(resumed, after_release=True)

    def test_recovery_refuses_changed_listing(self):
        os = Mock()
        self.api.update(os=os, READ=0, regular=Mock(return_value=SimpleNamespace(st_size=100)),
                        digest=Mock(return_value="ok"), release_state=Mock(return_value=["changed"]), database_files=Mock())
        os.path.lexists.return_value = False
        os.path.basename.return_value = "path"
        marker = dict(thread="t", digest="ok", state=self.api["release_fingerprint"](["original"]))
        class Stream(io.BytesIO):
            def fileno(self):
                return 1
        os.fdopen.side_effect = [Stream(json.dumps(marker).encode()), Stream(b"backup")]
        with self.assertRaisesRegex(self.api["Refused"], "ReleasePending"):
            self.api["reconcile_release"](9, "token", "t", "path", "home", "ok")
        os.unlink.assert_not_called()

    def test_release_immediately_rechecks_and_binds_exact_digest_without_repeat(self):
        import contextlib
        import os
        import sys
        import uuid
        tid = str(uuid.uuid4())
        with tempfile.TemporaryDirectory() as tmp:
            home = Path(tmp).resolve(strict=True)
            (home / "sessions").mkdir()
            path = home / "sessions" / ("rollout-" + tid + ".jsonl")
            raw = self.raw.replace(b'"id": "t"', json.dumps({"id":tid}).encode()[1:-1])
            raw = raw.replace(b'"thread_id": "t"', b'"thread_id": "' + tid.encode() + b'"')
            path.write_bytes(raw)
            req = dict(thread=tid, path=path.name, op="edit", release=True,
                       role="user", old=self.old, text="updated")
            fs = Mock(path=os.path, devnull=os.devnull)
            fs.getgid.return_value = path.stat().st_gid
            fs.listxattr.return_value = []
            fs.getuid.return_value = 123
            fs.fstat.return_value = SimpleNamespace(st_uid=123,st_mode=0o700)
            def stat_file(name, **kw):
                if "dir_fd" in kw:
                    raise FileNotFoundError()
                return os.stat(name)
            fs.stat.side_effect = stat_file
            client = Mock(return_value={"thread":dict(id=tid, path=str(home)+"/sessions/"+path.name,
                                                       status=dict(type="idle"))})
            clock = Mock()
            clock.time.return_value = path.stat().st_mtime
            polling = Mock(POLLERR=8, POLLHUP=16)
            polling.poll.return_value.poll.return_value = []
            self.api.update(os=fs, sys=Mock(), time=clock, signal=Mock(), DIR=0,
                            fcntl=Mock(LOCK_EX=2,LOCK_NB=4), hashlib=hashlib,
                            release_endpoint=Mock(), database_files=Mock(return_value={}), release_state=Mock(return_value=("original",)),
                            release_client=lambda *_: contextlib.nullcontext(client),
                            backup=Mock(), reconcile_release=Mock(), sync=Mock(),
                            create=lambda *_: io.BytesIO(), move_once=Mock())
            def exercise():
                with patch.dict(sys.modules, select=polling), path.open("rb") as src:
                    return self.api["release_for_save"](req,str(home),1,src,path.stat(),"token")
            result = exercise()
            self.assertFalse(result["release"])
            self.assertEqual(result["digest"],hashlib.sha256(raw).hexdigest())
            self.assertTrue(result["resumed"])
            self.assertEqual([c.args[0] for c in polling.poll.return_value.poll.call_args_list], [0, 0])
            self.api["move_once"].assert_called_once()
            polling.poll.return_value.poll.return_value = [(1,16)]
            with self.assertRaisesRegex(self.api["Refused"],"ReleaseStopped"):
                exercise()
            polling.poll.return_value.poll.return_value = []
            self.api["move_once"].assert_called_once()  # disconnected before archive
            check = polling.poll.return_value.poll
            check.side_effect = [[], [(1, 16)]]
            with self.assertRaisesRegex(self.api["Refused"], "ReleaseStopped"):
                exercise()
            self.assertEqual(self.api["move_once"].call_count, 2)
            check.side_effect = None
            self.api["release_state"].side_effect = [1, 1, RuntimeError("database changed")]
            fs.unlink.reset_mock()
            with self.assertRaisesRegex(self.api["Refused"], "ReleasePending"):
                exercise()
            fs.unlink.assert_not_called()
            self.api["release_state"].side_effect = None
            self.api["move_once"].reset_mock()
            req.update(clear=True, text="")
            with self.assertRaisesRegex(self.api["Refused"], "Denied"):
                exercise()
            req["digest"] = "a" * 64
            with self.assertRaisesRegex(self.api["Refused"], "Changed"):
                exercise()
            self.api["move_once"].assert_not_called()
            req["digest"] = hashlib.sha256(raw).hexdigest()
            req["additional"] = [["assistant", "missing"]]
            with self.assertRaisesRegex(self.api["Refused"], "Changed"):
                exercise()
            self.api["move_once"].assert_not_called()
            req["additional"] = [["assistant", self.old]]
            resumed = exercise()
            self.assertEqual(resumed["additional"], req["additional"])
            self.assertTrue(resumed["clear"] and resumed["resumed"])
            self.assertFalse(resumed["release"])
            self.assertEqual(resumed["digest"], req["digest"])
            self.api["move_once"].assert_called_once()
            def replace_on_recheck(_):
                if check.call_count == 2:
                    os.utime(path, (10, 10))
                return []
            check.reset_mock()
            check.side_effect = replace_on_recheck
            with self.assertRaisesRegex(self.api["Refused"],"Changed"):
                exercise()
            self.assertEqual(path.read_bytes(),raw)

            # A whole-turn request has no message text. Validate its own
            # coordinates and version before the first host operation.
            check.side_effect = None
            self.api["move_once"].reset_mock()
            rows = [dict(type="session_meta", payload=dict(id=tid))]
            for turn in ("one", "two"):
                for kind in ("task_started", "task_complete"):
                    rows.append(dict(type="event_msg", payload=dict(type=kind, turn_id=turn)))
            raw = b"".join(json.dumps(row).encode() + b"\n" for row in rows)
            path.write_bytes(raw)
            clock.time.return_value = path.stat().st_mtime
            req = dict(thread=tid, path=path.name, op="edit", release=True,
                       clear=True, text="", turns=[0], digest=hashlib.sha256(raw).hexdigest())
            for invalid, code in [({"digest":"0"*64}, "Changed"), ({"turns":[0,1]}, "TurnBoundary"),
                                  ({"turns":[3]}, "TurnBoundary"), ({"old":"x"}, "Denied"),
                                  ({"resumed":True}, "Denied")]:
                with patch.dict(req, invalid), self.assertRaisesRegex(self.api["Refused"], code):
                    exercise()
            twin = Path(str(path) + ".zst")
            twin.write_bytes(b"unrelated")
            with self.assertRaisesRegex(self.api["Refused"], "Changed"):
                exercise()
            twin.unlink()
            self.api["move_once"].assert_not_called()
            self.api["backup"].reset_mock()
            conflict = self.api["Refused"]("TurnCoordinates")
            with patch.dict(self.api, preflight_history=Mock(side_effect=conflict)):
                with self.assertRaisesRegex(self.api["Refused"], "TurnCoordinates"):
                    exercise()
            self.api["move_once"].assert_not_called()
            self.api["backup"].assert_not_called()
            resumed = exercise()
            self.assertEqual(resumed["turns"], [0])
            self.assertTrue(resumed["resumed"] and not resumed["release"])
            self.assertEqual(resumed["digest"], req["digest"])
            self.api["move_once"].assert_called_once()

    def test_without_databases(self):
        self.files = {}
        with self.apply(self.raw,self.edit("next")):
            pass
        self.assertEqual(self.saved, [])


class HelperLabTests(unittest.TestCase):
    def test_b_cannot_select_a_or_personal_distro(self):
        lab.check_registration(str(helper_lab.DISTRO), 2, helper_lab.NAME)
        for other in (lab.DISTRO, lab.BASE / "Ubuntu"):
            with self.assertRaises(RuntimeError):
                lab.check_registration(str(other), 2, helper_lab.NAME)
        with self.assertRaises(RuntimeError):
            lab.registered("Ubuntu")

    def test_b_has_separate_identity_and_port(self):
        config = helper_lab.client_config()
        for line in ["Host MF-Lab-B", "HostName 127.0.0.1", "Port 22223", "User mf-helper",
                     "StrictHostKeyChecking yes", "IdentityAgent none", "IdentitiesOnly yes",
                     "GlobalKnownHostsFile none", "ClearAllForwardings yes", "ProxyCommand none"]:
            self.assertIn(line, [s.strip() for s in config.splitlines()])
        self.assertNotEqual(helper_lab.SSH, lab.SSH)
        self.assertNotIn(lab.KEY.as_posix(), config)
        self.assertNotIn("~/.ssh", config)

    def test_b_status_never_starts_guest(self):
        with patch.object(helper_lab, "local_paths"), patch.object(helper_lab, "registered", return_value=True), \
                patch.object(helper_lab, "running", return_value=False), patch.object(helper_lab, "guest") as guest:
            self.assertEqual(helper_lab.main("status"), "stopped")
            guest.assert_not_called()

    def test_b_marker_failure_never_terminates_or_revokes(self):
        with patch.object(helper_lab, "registered", return_value=True), \
                patch.object(helper_lab, "running", return_value=True), \
                patch.object(helper_lab, "guest", side_effect=RuntimeError), \
                patch.object(helper_lab, "run") as run, patch("ssh_lab_relay.stop") as relay_stop:
            with self.assertRaises(RuntimeError):
                helper_lab.stop()
            run.assert_not_called()
            relay_stop.assert_not_called()

    def test_b_guest_targets_only_its_own_registration(self):
        with patch.object(helper_lab, "registered", return_value=True), \
                patch.object(helper_lab, "run") as run:
            helper_lab.guest("check")
            self.assertEqual(run.call_args.args[1:5], ("--distribution", "MemoryForge-Lab-B",
                                                       "--user", "root"))
            script = run.call_args.kwargs["data"]
            self.assertIn(b"MemoryForge-Lab-B", script)
            self.assertNotIn(b"MemoryForge-Lab-A", script)

    def test_b_does_not_replace_existing_import_or_keys(self):
        with tempfile.TemporaryDirectory() as root, patch.object(helper_lab, "SSH", Path(root)), \
                patch.object(helper_lab, "DISTRO", Path(root) / "unused"), \
                patch.object(helper_lab, "run") as run:
            with self.assertRaises(RuntimeError):
                helper_lab.install()
            run.assert_not_called()

    def test_integration_refuses_to_take_over_running_b(self):
        with patch.object(helper_lab, "registered", return_value=True), \
                patch.object(helper_lab, "running", return_value=True), \
                patch.object(helper_lab, "guest") as guest, patch.object(helper_lab, "stop") as stop:
            with self.assertRaisesRegex(RuntimeError, "stopped"):
                helper_lab.integration()
            guest.assert_not_called()
            stop.assert_not_called()

    def test_b_integration_stops_after_changed_credentials(self):
        with patch.object(helper_lab, "registered", return_value=True), \
                patch.object(helper_lab, "running", return_value=False), \
                patch.object(helper_lab, "ACTIVE") as active, patch.object(helper_lab, "SSH") as ssh, \
                patch.object(helper_lab, "guest") as guest, patch.object(helper_lab, "stop") as stop, \
                patch.object(helper_lab, "credentials", side_effect=["a", "b"]), \
                patch.object(helper_lab, "start") as start:
            active.exists.return_value = False
            ssh.__truediv__.return_value.exists.return_value = False
            with self.assertRaisesRegex(RuntimeError, "changed"):
                helper_lab.integration()
            guest.assert_called_once_with("enable")
            start.assert_not_called()
            stop.assert_called_once()

    def test_b_isolation_in_archive(self):
        with tempfile.TemporaryDirectory() as temp:
            image, archive = Path(temp) / "image", Path(temp) / "out"
            with tarfile.open(image, "w:xz") as source:
                source.addfile(tarfile.TarInfo("etc/example"))
            with patch.object(lab, "SHA256", hashlib.sha256(image.read_bytes()).hexdigest()):
                lab.prepare_tar(image, archive, helper_lab.NAME)
            with tarfile.open(archive) as result:
                self.assertEqual(result.extractfile("etc/mf-lab-id").read(), b"MemoryForge-Lab-B")
                self.assertEqual(result.extractfile("etc/wsl.conf").read(), lab.WSL_CONF)


class NetworkTests(unittest.TestCase):
    def test_b_benchmark_refuses_running_distro(self):
        with patch.object(helper_lab, "local_paths"), patch.object(helper_lab, "registered", return_value=True), \
                patch.object(helper_lab, "running", return_value=True), patch.object(helper_lab, "stop") as stop:
            with self.assertRaisesRegex(RuntimeError, "stopped"):
                with benchmark.isolated():
                    self.fail("Took over running B")
            stop.assert_not_called()

    def test_b_compares_only_bounded_workers(self):
        for mode, count in (("helper", 3), ("sftp", 4), ("auto", 1)):
            with self.assertRaisesRegex(RuntimeError, "Invalid comparison"):
                benchmark.compare(None, mode, count, 0, None)

    def test_b_does_not_accept_fallback_or_editable_rows(self):
        with patch.object(benchmark, "call", return_value=({"transport": "sftp"}, 1)):
            with self.assertRaisesRegex(RuntimeError, "fallback"):
                benchmark.connect(None, "helper")
        with self.assertRaisesRegex(RuntimeError, "Unexpected page"):
            benchmark.projection({"unavailable": [], "items": [{"editable": True}]})

    def test_never_takes_over_running_lab(self):
        with patch.object(lab, "local_paths"), patch.object(lab, "registered", return_value=True), \
                patch.object(lab, "running", return_value=True), patch.object(lab, "main") as main:
            with self.assertRaisesRegex(RuntimeError, "stopped"):
                with network.isolated_lab():
                    self.fail("Entered an active lab")
            main.assert_not_called()

    def test_networkless_requirement_and_cleanup(self):
        with patch.object(lab, "local_paths"), patch.object(lab, "registered", return_value=True), \
                patch.object(lab, "running", return_value=False), patch.object(lab, "main") as main, \
                patch.object(network.relay, "LEASE") as lease, patch.object(lab, "ACTIVE") as active:
            lease.exists.return_value = active.exists.return_value = False
            with self.assertRaisesRegex(RuntimeError, "networkless"):
                with network.isolated_lab():
                    self.fail("Missing relay")
            self.assertEqual([c.args for c in main.call_args_list], [("start",), ("stop",)])

    def test_delay_rate_and_reset(self):
        conn = Mock()
        link = network.Downstream()
        with patch.object(network.time, "sleep") as sleep:
            with network.shape(link, network.Downstream((5, 30), 1024)):
                for _ in range(3):
                    link.send(conn, bytes(1024))
            link.send(conn, b"plain")
            self.assertEqual([c.args[0] for c in sleep.call_args_list], [1.005, 1.03, 1.005])
            self.assertEqual(conn.sendall.call_count, 4)

    def test_cut_drops_chunk_and_releases_fault(self):
        link = network.Downstream()
        conn = Mock()
        with self.assertRaises(ConnectionAbortedError):
            with network.shape(link, network.Downstream(fault="cut")):
                link.send(conn, b"cut")
        conn.sendall.assert_not_called()
        link.send(conn, b"ok")
        conn.sendall.assert_called_once_with(b"ok")


class LabTests(unittest.TestCase):
    def test_duplicate_distro_name_is_insufficient(self):
        lab.check_registration("\\\\?\\" + str(lab.DISTRO), 2)
        with self.assertRaises(RuntimeError):
            lab.check_registration(str(lab.BASE / "Ubuntu"), 2)
        with self.assertRaises(RuntimeError):
            lab.check_registration(str(lab.DISTRO), 1)

    def test_status_does_not_boot(self):
        with patch.object(lab, "local_paths"), patch.object(lab, "registered", return_value=True), \
                patch.object(lab, "running", return_value=False), patch.object(lab, "guest") as guest:
            self.assertEqual(lab.main("status"), "stopped")
            guest.assert_not_called()

    def test_stop_fails_closed_on_marker_mismatch(self):
        with patch.object(lab, "registered", return_value=True), \
                patch.object(lab, "running", return_value=True), patch("ssh_lab_relay.stop"), \
                patch.object(lab, "guest", side_effect=RuntimeError), patch.object(lab, "run") as run:
            with self.assertRaises(RuntimeError):
                lab.stop()
            run.assert_not_called()

    def test_trust_record_is_never_replaced(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp) / "known_hosts"
            lab.verify_file(path, "first", True)
            with self.assertRaises(RuntimeError):
                lab.verify_file(path, "second", True)
            self.assertEqual(path.read_bytes(), b"first")

    def test_public_key_uses_single_line(self):
        key = "ssh-ed25519 " + "A" * 68
        self.assertEqual(lab.public_key(key + " fixture"), key)
        with self.assertRaises(RuntimeError):
            lab.public_key(key + "\n" + key)

    def test_stop_only_removes_a_well_formed_binding(self):
        with tempfile.TemporaryDirectory() as temp:
            marker = Path(temp) / "active.sha256"
            with patch.object(lab, "ACTIVE", marker):
                marker.write_bytes(b"unrelated")
                with self.assertRaises(RuntimeError):
                    lab.revoke()
                self.assertEqual(marker.read_bytes(), b"unrelated")
                marker.write_bytes((b"a" * 64 + b"\n") * 3)
                lab.revoke()
                self.assertFalse(marker.exists())

    def test_config_is_fixed(self):
        config = lab.client_config()
        for directive in ["Host MF-Lab-A", "HostName 127.0.0.1", "Port 22222", "User mf-test",
                          "StrictHostKeyChecking yes", "IdentityAgent none", "IdentitiesOnly yes",
                          "GlobalKnownHostsFile none", "BatchMode yes", "ClearAllForwardings yes"]:
            self.assertIn(directive, [line.strip() for line in config.splitlines()])
        self.assertNotIn("~/.ssh", config)

    def test_image_is_verified_before_decompression(self):
        with tempfile.TemporaryDirectory() as temp:
            image, archive = Path(temp) / "bad", Path(temp) / "out"
            image.write_bytes(b"not an image")
            with self.assertRaisesRegex(RuntimeError, "digest"):
                lab.prepare_tar(image, archive)
            self.assertFalse(archive.exists())

    def test_isolation_injected_before_import(self):
        with tempfile.TemporaryDirectory() as temp:
            image, archive = Path(temp) / "image", Path(temp) / "out"
            with tarfile.open(image, "w:xz") as source:
                source.addfile(tarfile.TarInfo("etc/example"))
            with patch.object(lab, "SHA256", hashlib.sha256(image.read_bytes()).hexdigest()):
                lab.prepare_tar(image, archive)
            with tarfile.open(archive) as result:
                self.assertEqual(result.extractfile("etc/mf-lab-id").read(), lab.NAME.encode())
                conf = result.extractfile("etc/wsl.conf").read()
                self.assertIn(b"[automount]\nenabled=false", conf)
                self.assertIn(b"[interop]\nenabled=false", conf)
                self.assertIn(b"systemd=false", conf)


if __name__ == "__main__":
    unittest.main()
