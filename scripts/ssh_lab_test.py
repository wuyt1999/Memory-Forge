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
        tree = ast.parse(source.read_text(encoding="utf-8"))
        names = {"private_tree", "regular", "Refused", "require", "parts", "rewrite", "unique", "verify_before"}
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
        code = (root / "projections.py").read_text(encoding="utf8") + "\n" + (root / "release.py").read_text(encoding="utf8") + "\n" + (root / "inspect.py").read_text(encoding="utf8")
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

    def edit(self, text):
        out = io.BytesIO()
        self.api["rewrite"](io.BytesIO(self.raw), out, dict(thread="t",old=self.old,role="user",text=text))
        return out.getvalue()

    def apply(self, before, after, previous=None):
        return self.api["projections"](self.files, "file", "t", io.BytesIO(before),
                                       io.BytesIO(after), previous, self.saved.append)

    def verify(self, text, size):
        item = self.h.execute("SELECT item_json FROM thread_items WHERE thread_id='t'").fetchone()[0]
        self.assertEqual(json.loads(item)["content"][0]["text"], text)
        self.assertEqual(self.h.execute("SELECT item_json FROM thread_items WHERE thread_id='other'").fetchone()[0], self.item)
        self.assertEqual(self.h.execute("SELECT * FROM thread_turns").fetchone(), ("t",0,size))
        self.assertEqual(self.h.execute("SELECT * FROM thread_history_projection_state").fetchone(), ("t",size))
        self.assertEqual(self.s.execute("SELECT * FROM threads").fetchone(), ("t","file",text,text,"custom"))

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
        self.api["run"].assert_called_once_with(resumed)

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

    def test_release_waits_and_binds_exact_digest_without_repeat(self):
        import contextlib
        import os
        import sys
        import uuid
        tid = str(uuid.uuid4())
        with tempfile.TemporaryDirectory() as tmp:
            # Windows runners may supply TEMP through an 8.3 alias. Model a canonical remote home.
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
                            release_endpoint=Mock(), database_files=Mock(), release_state=Mock(return_value=("original",)),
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
            self.assertEqual([c.args[0] for c in polling.poll.return_value.poll.call_args_list], [0, 60100])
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
            check.side_effect = lambda ms: os.utime(path, (10, 10)) if ms else []
            with self.assertRaisesRegex(self.api["Refused"],"Changed"):
                exercise()
            self.assertEqual(path.read_bytes(),raw)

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
