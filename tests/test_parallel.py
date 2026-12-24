from pathlib import Path
from tempfile import TemporaryDirectory
from threading import Barrier, Lock
import unittest
from unittest.mock import patch

from tools import gitee_release as g
from tools.timings import Timeline, summary


class ParallelTests(unittest.TestCase):
    def test_overlap_and_limit(self):
        gate = Barrier(2, timeout=5)
        counts = []
        lock = Lock()

        def transfer(name):
            with lock:
                counts.append(name)
            if name < 2:
                gate.wait()
                self.assertEqual(len(counts), 2)
                gate.wait()

        g.parallel(range(4), transfer, 2)
        self.assertEqual(sorted(counts), list(range(4)))

    def test_permanent_error_beats_retryable_failure(self):
        gate = Barrier(2, timeout=5)

        def transfer(name):
            gate.wait()
            if name == 0:
                raise g.TemporaryFailure("network", 5)
            raise ValueError("checksum")

        with self.assertRaisesRegex(ValueError, "checksum"):
            g.parallel([0, 1], transfer, 2)

    def test_parallel_recovery_reuses_accepted_uploads(self):
        tag = "v1.2.3"
        names = g.filenames(tag)
        stored, attempts = {}, []
        gate = Barrier(2, timeout=5)
        lock = Lock()

        class Server:
            def request(self, path, fields=None, file=None):
                if path.startswith("/tags/"):
                    return {"id": 1, "tag_name": tag}
                if not file:
                    with lock:
                        return [{"name": n, "id": names.index(n)} for n in stored]
                name = file.name
                with lock:
                    attempts.append(name)
                    count = attempts.count(name)
                if name in names[:2] and count == 1:
                    gate.wait()
                if name == names[1] and count <= 3:
                    raise TimeoutError()
                with lock:
                    stored[name] = file.read_bytes()
                if name == names[0]:
                    raise ConnectionResetError()
                return {"name": name, "id": names.index(name)}

            def download(self, path, size):
                return stored[names[int(path.split("/")[-2])]]

        with TemporaryDirectory() as tmp:
            root = Path(tmp)
            for name in names:
                (root / name).write_bytes(name.encode())
            timeline = Timeline()
            with (patch.object(g, "Gitee", return_value=Server()),
                  patch.object(g, "verify"), patch.object(g.time, "sleep"),
                  patch.object(g, "checked_commit", return_value=("sample/repo", "abc")),
                  patch.object(g.os, "environ", dict(GITEE_TOKEN="fixture-token"))):
                g.main(tag, root, root / names[0], timeline=timeline)
        self.assertEqual(set(stored), set(names))
        self.assertEqual(attempts.count(names[0]), 1)
        self.assertEqual(attempts.count(names[1]), 4)
        report = timeline.report(3)
        for text in ("Read back", "SHA-256", "failed", "Wait for recovery", "Upload"):
            self.assertIn(text, report)
        self.assertNotIn("fixture-token", report)

    def test_summary_counts_overlapping_jobs_once(self):
        def job(name, start, end, result):
            return dict(name=name, started_at=f"2026-01-01T00:00:{start}Z",
                        completed_at=f"2026-01-01T00:00:{end}Z", conclusion=result)

        build = job("build", "01", "20", "success")
        build["steps"] = [job("compile", "03", "14", "success")]
        text = summary([build, job("regression", "04", "21", "failure"),
                        job("publish", "25", "26", "skipped"), job("timing", "30", "50", "success")])
        self.assertIn("Pipeline · 20 s", text)
        self.assertIn("compile | 11 | success", text)
        self.assertIn("regression** | 17 | failure", text)
        self.assertNotIn("publish", text)
