"""Fault injection for both Windows release pipelines. No remote writes."""
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import call, patch
from urllib.error import HTTPError, URLError

from tools import gitee_release as g


class RecoveryTests(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.tag = "v1.2.3"
        self.names = g.filenames(self.tag)
        for name in self.names:
            (self.root / name).write_bytes(name.encode())
        self.notes = self.root / "notes.md"
        self.notes.write_text("Synthetic release")
        self.sleep = self.enterContext(patch.object(g.time, "sleep"))
        self.enterContext(patch.object(g, "verify"))
        self.tags = self.enterContext(patch.object(g, "checked_commit", return_value=("sample/repo", "abc")))
        self.api = self.enterContext(patch.object(g, "Gitee")).return_value
        self.api.request.side_effect = self.request
        self.api.download.side_effect = self.download
        self.release = None
        self.files = {}
        self.events = []
        self.faults = {}

    def event(self, name):
        self.events.append(name)
        if self.faults.get(name):
            raise self.faults[name].pop(0)

    def request(self, path, fields=None, file=None):
        if path.startswith("/tags/"):
            return self.release
        if fields:
            self.assertIsNone(self.release)
            self.release = {"id": 1, "tag_name": self.tag}
            self.event("created")
            return self.release
        if file:
            self.assertNotIn(file.name, self.files)
            self.event("posting " + file.name)
            self.files[file.name] = file.read_bytes()
            self.event("stored " + file.name)
            return {"name": file.name, "id": self.names.index(file.name)}
        self.event("inventory")
        return [{"name": name, "id": self.names.index(name)} for name in self.files]

    def download(self, path, size):
        self.event("download")
        return self.files[self.names[int(path.split("/")[-2])]]

    def sync(self):
        with patch.object(g.os, "environ", dict(GITEE_TOKEN="fixture")):
            g.main(self.tag, self.root, self.notes, workers=1)

    def test_lost_responses_do_not_duplicate_release_or_upload(self):
        self.faults["created"] = [TimeoutError()]
        self.faults["stored " + self.names[0]] = [URLError(TimeoutError())]
        self.sync()
        self.assertEqual(set(self.files), set(self.names))
        self.assertEqual(self.sleep.call_args_list, [call(5), call(5)])

    def test_resume_rechecks_tags_and_only_retries_missing_files(self):
        self.faults["posting " + self.names[1]] = [TimeoutError()] * 3
        self.sync()
        self.assertEqual(self.tags.call_count, 2)
        self.assertEqual(self.sleep.call_args_list, [call(5), call(15), call(60)])
        self.assertEqual(self.events.count("posting " + self.names[0]), 1)
        self.assertEqual(self.events.count("posting " + self.names[1]), 4)
        self.assertEqual(set(self.files), set(self.names))

    def test_recovery_refuses_moved_tag(self):
        self.faults["inventory"] = [ConnectionResetError()] * 3
        self.tags.side_effect = [("sample/repo", "abc"), ("sample/repo", "other")]
        with self.assertRaisesRegex(SystemExit, "moved"):
            self.sync()
        self.assertFalse(self.files)

    def test_persistent_failure_stops_after_one_recovery(self):
        self.faults["inventory"] = [TimeoutError()] * 7
        with self.assertRaisesRegex(SystemExit, "mirror_tag=v1.2.3"):
            self.sync()
        self.assertEqual(self.events.count("inventory"), 6)

    def test_throttled_download_does_not_repeat_upload(self):
        self.faults["download"] = [HTTPError("", 429, "", {"Retry-After": "31"}, None),
                                   HTTPError("", 503, "", {}, None)]
        self.sync()
        self.assertEqual(self.sleep.call_args_list, [call(31), call(15)])
        self.assertEqual(self.events.count("inventory"), 1)

    def test_auth_and_checksum_errors_stop_immediately(self):
        self.faults["inventory"] = [HTTPError("", 403, "", {}, None)]
        with self.assertRaises(HTTPError):
            self.sync()
        self.files[self.names[-1]] = b"wrong"
        with self.assertRaisesRegex(ValueError, "checksum"):
            self.sync()
        self.sleep.assert_not_called()
        self.assertEqual(self.files, {self.names[-1]: b"wrong"})


class TransportTests(unittest.TestCase):
    @patch.object(g, "build_opener")
    def test_upload_timeout_and_permanent_failure(self, opener):
        with TemporaryDirectory() as tmp:
            file = Path(tmp) / "file.zip"
            file.write_bytes(b"fixture")
            send = opener.return_value.open
            api = g.Gitee("sample/repo", "fixture")
            send.side_effect = HTTPError("", 502, "", {}, None)
            with self.assertRaises(HTTPError):
                api.request("/1/attach_files", file=file)
            self.assertEqual(send.call_args.kwargs["timeout"], 300)
            send.side_effect = HTTPError("", 401, "", {}, None)
            with self.assertRaisesRegex(RuntimeError, "401"):
                api.request("/1/attach_files", file=file)
