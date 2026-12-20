"""Linux-only contract for the one-shot helper. Only operates in a fresh private directory."""

import json
import hashlib
import os
import pathlib
import subprocess
import sys
import tempfile
import time
import unittest


@unittest.skipUnless(
    __name__ == "__main__" and sys.platform == "linux",
    "Explicit isolated Linux run only",
)
class Contract(unittest.TestCase):
    def setUp(self):
        self.tmp = tempfile.TemporaryDirectory()
        self.addCleanup(self.tmp.cleanup)
        self.root = pathlib.Path(self.tmp.name)
        sessions = self.root / "sessions"
        sessions.mkdir(mode=0o700)
        self.path = sessions / "example.jsonl"
        self.body = (
            b'{"type":"session_meta","payload":{"id":"synthetic"}}\r\n'
            b'{"payload":{"type":"user_message","message":"before"}}\n'
            b'{"payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"before"}]}}\n'
            b'{"payload":{"type":"other","message":"before"}}'
        )
        self.path.write_bytes(self.body)
        self.age()

    def age(self):
        stamp = time.time() - 120
        os.utime(self.path, (stamp, stamp))

    def call(self, op="inspect", **options):
        raw = self.path.read_bytes()
        sha = hashlib.sha256(raw).hexdigest()
        request = dict(
            home=str(self.root),
            path=self.path.name,
            op=op,
            size=len(raw),
            mtime=int(self.path.stat().st_mtime),
            prefix=sha,
            length=len(raw),
            digest=sha,
            thread="synthetic",
            role="user",
            old="before",
            text="修改\nnew",
        )
        request.update(options)
        result = subprocess.run(
            [sys.executable, "-I", "-B", "-c", CODE],
            input=json.dumps(request).encode(),
            capture_output=True,
            check=True,
            timeout=10,
        )
        return json.loads(result.stdout)

    def test_roundtrip(self):
        start = self.call()
        result = self.call("edit")
        self.assertEqual(result["backups"], [start["digest"]])
        self.assertEqual(self.path.read_bytes().count(b"before"), 1)
        inventory = self.call()
        stamps = inventory.pop("backupTimes")
        self.assertEqual(len(stamps), 1)
        self.assertGreater(stamps[0], 0)
        self.assertEqual(inventory, {k: result[k] for k in ("digest", "backups")})
        self.assertEqual(result["revision"]["before"], start["digest"])
        self.age()
        self.call("restore", backup=start["digest"])
        self.assertEqual(self.body, self.path.read_bytes())
        self.assertEqual(self.call()["backups"], [result["digest"]])

    def test_projection_roundtrip(self):
        import sqlite3
        old = "Project 1234"
        rows = [
            dict(type="session_meta", payload=dict(id="synthetic")),
            dict(type="response_item", payload=dict(type="message", role="user", content=old)),
            dict(type="event_msg", payload=dict(type="item_completed", thread_id="synthetic",
                 turn_id="turn", item=dict(type="UserMessage", id="question",
                 content=[dict(type="text", text=old)]))),
            dict(type="response_item", payload=dict(type="message", role="assistant", content=old)),
        ]
        original = b"".join(json.dumps(r, separators=(",", ":")).encode() + b"\n" for r in rows)
        self.path.write_bytes(original)
        self.age()
        digest = self.call()["digest"]
        hist = sqlite3.connect(self.root / "thread_history_1.sqlite", isolation_level=None)
        state = sqlite3.connect(self.root / "state_5.sqlite", isolation_level=None)
        for db in hist, state:
            self.addCleanup(db.close)
            self.assertEqual(db.execute("PRAGMA journal_mode=WAL").fetchone()[0], "wal")
        hist.executescript("""
            CREATE TABLE thread_items(thread_id,turn_id,item_id,rollout_ordinal,item_type,item_json);
            CREATE TABLE thread_turns(thread_id,rollout_byte_offset,rollout_end_byte_offset);
            CREATE TABLE thread_history_projection_state(thread_id,next_rollout_byte_offset);
        """)
        hist.execute("INSERT INTO thread_items VALUES ('synthetic','turn','question',2,'userMessage',?)",
                     (json.dumps(dict(content=[dict(type="text",text=old)])),))
        hist.execute("INSERT INTO thread_turns VALUES ('synthetic',0,?)", (len(original),))
        hist.execute("INSERT INTO thread_history_projection_state VALUES ('synthetic',?)", (len(original),))
        state.execute("CREATE TABLE threads(id,rollout_path,first_user_message,preview,title)")
        state.execute("INSERT INTO threads VALUES ('synthetic',?,?,?,'custom')", (str(self.path),old,old))

        def verify(text):
            data = self.path.read_bytes()
            messages = [json.loads(line)["payload"] for line in data.splitlines()]
            self.assertEqual(messages[1]["content"], text)
            self.assertEqual(messages[2]["item"]["content"][0]["text"], text)
            self.assertEqual(messages[3]["content"], old)
            item = hist.execute("SELECT item_json FROM thread_items").fetchone()[0]
            self.assertEqual(json.loads(item)["content"][0]["text"], text)
            self.assertEqual(hist.execute("SELECT rollout_end_byte_offset FROM thread_turns").fetchone()[0], len(data))
            self.assertEqual(hist.execute("SELECT next_rollout_byte_offset FROM thread_history_projection_state").fetchone()[0], len(data))
            self.assertEqual(state.execute("SELECT first_user_message,preview,title FROM threads").fetchone(), (text,text,"custom"))
            self.assertFalse(list(self.root.rglob("*.pending")))

        state.execute("BEGIN IMMEDIATE")
        self.assertEqual(self.call("edit", old=old)["error"], "ProjectionConflict")
        state.rollback()
        verify(old)
        for text in ("Project 5678", "变长消息\nmore", ""):
            with self.subTest(text=text):
                result = self.call("edit", old=old, text=text, clear=not text,
                                   digest=None if text else digest)
                self.assertNotIn("error", result)
                self.assertEqual(result["backups"], [digest])
                verify(text)
                if text == "Project 5678":
                    self.assertEqual(len(original), self.path.stat().st_size)
                self.assertTrue(list(self.root.rglob("*.sync")))
                self.age()
                self.assertEqual(self.call("restore", backup=digest)["digest"], digest)
                verify(old)
                self.assertEqual(self.path.read_bytes(), original)
                self.age()
        for db in hist, state:
            self.assertEqual(db.execute("PRAGMA integrity_check").fetchone(), ("ok",))

    def test_changed(self):
        for changes in [
            dict(prefix="0" * 64),
            dict(digest="1" * 64),
            dict(thread="other"),
            dict(old="absent"),
        ]:
            self.assertEqual(self.call("edit", **changes)["error"], "Changed")
        self.assertEqual(self.path.read_bytes(), self.body)

    def test_open_writer(self):
        with self.path.open("ab"):
            self.assertEqual(self.call("probe"), {"status": "occupied"})
            self.assertEqual(self.call("edit")["error"], "Active")
        self.assertEqual(self.call("probe"), {"status": "free"})
        self.assertFalse((self.path.parent / ".memory-forge-backups").exists())

    def test_active(self):
        os.utime(self.path, None)
        self.assertEqual(self.call("probe")["status"], "recent")
        self.assertEqual(self.call("edit")["error"], "Active")

    def test_links(self):
        self.path.with_name("alias.jsonl").symlink_to(self.path)
        for path in ["../example.jsonl", "alias.jsonl", "example.jsonl.zst"]:
            self.assertIn("error", self.call("edit", path=path))
        os.link(self.path, self.path.with_name("hard.jsonl"))
        self.assertIn("error", self.call("edit"))

    def test_ambiguous(self):
        self.path.write_bytes(
            self.body + b'\n{"payload":{"type":"user_message","message":"before"}}'
        )
        self.age()
        self.assertEqual(self.call("edit")["error"], "Ambiguous")

    def test_corruption(self):
        original = self.call()["digest"]
        self.call("edit")
        self.age()
        current = self.path.read_bytes()
        next(self.root.rglob("*.bak")).write_bytes(b"broken")
        self.assertIn("error", self.call("restore", backup=original))
        self.assertEqual(self.path.read_bytes(), current)


if __name__ == "__main__":
    CODE = sys.stdin.read()
    assert "def run(req):" in CODE and sys.platform == "linux" and os.getuid() != 0
    unittest.main()
