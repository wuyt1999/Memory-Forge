"""Only exact, successful main builds can supply a Windows release."""
from subprocess import TimeoutExpired
import unittest
from unittest.mock import Mock, patch

from tools import reuse


class SelectionTests(unittest.TestCase):
    def setUp(self):
        self.repo = "sample/project"
        self.sha = "a" * 40
        self.run = dict(id=42, status="completed", conclusion="success", event="push",
                        head_branch="main", head_sha=self.sha, path=".github/workflows/windows.yml",
                        repository={"full_name": self.repo}, head_repository={"full_name": self.repo})
        self.required = {"build", "verify", "regression"}
        self.jobs = [dict(name=name, conclusion="success") for name in self.required]
        self.asset = dict(id=123, name="windows-x64", expired=False, size_in_bytes=100,
                          digest="sha256:" + "f" * 64)

    def select(self, extra=None):
        api = Mock(side_effect=[{"workflow_runs": [self.run]}, {"jobs": self.jobs},
                                {"artifacts": [self.asset] + (extra or [])}])
        return reuse.select(self.repo, self.sha, self.required, api)

    def test_returns_exact_artifact_id(self):
        self.assertEqual(self.select(), (42, 123, self.asset["digest"]))

    def test_reject_other_builds(self):
        for key, value in (("head_sha", "b"*40), ("event", "pull_request"),
                           ("event", "workflow_dispatch"), ("head_branch", "dev"),
                           ("path", ".github/workflows/other.yml"), ("conclusion", "failure"),
                           ("status", "in_progress"), ("head_repository", {"full_name": "fork/project"}),
                           ("repository", {"full_name": "other/project"})):
            with self.subTest(key=key), patch.dict(self.run, {key: value}):
                self.assertIsNone(self.select())

    def test_required_checks_must_succeed(self):
        for job in self.jobs:
            with patch.dict(job, conclusion="skipped"):
                self.assertIsNone(self.select())
        self.jobs.pop()
        self.assertIsNone(self.select())

    def test_unavailable_or_ambiguous_artifact(self):
        self.assertIsNone(self.select([self.asset]))
        for key, value in (("expired", True), ("size_in_bytes", 0),
                           ("digest", None), ("name", "other")):
            with patch.dict(self.asset, {key: value}):
                self.assertIsNone(self.select())

    @patch.dict(reuse.os.environ, GITHUB_REPOSITORY="sample/project", GITHUB_REF_TYPE="branch",
                REQUIRED_JOBS="build verify", GITHUB_OUTPUT="unused")
    @patch.object(reuse.subprocess, "check_output", return_value="abc")
    @patch.object(reuse, "select", side_effect=TimeoutExpired("gh", 45))
    def test_lookup_timeout_falls_back_without_outputs(self, select, head):
        with patch.object(reuse.Path, "open") as output, patch.object(reuse, "version", return_value="v1.2.3"):
            reuse.main()
            output.assert_not_called()
