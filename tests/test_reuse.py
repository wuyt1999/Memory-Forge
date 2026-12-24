"""Only compatible, successful main builds can supply a Windows release."""
from pathlib import Path
import subprocess
from subprocess import TimeoutExpired
from tempfile import TemporaryDirectory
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
        return reuse.select(self.repo, [self.sha], self.required, api)

    def test_returns_exact_artifact_id(self):
        self.assertEqual(self.select(), (42, 123, self.asset["digest"], self.sha))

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

    @patch.object(reuse.os, "environ", dict(GITHUB_REPOSITORY="sample/project", GITHUB_REF_TYPE="branch",
                                            REQUIRED_JOBS="build verify", GITHUB_OUTPUT="unused"))
    @patch.object(reuse.subprocess, "check_output", return_value="abc")
    @patch.object(reuse, "select", side_effect=TimeoutExpired("gh", 45))
    def test_lookup_timeout_falls_back_without_outputs(self, select, head):
        with patch.object(reuse.Path, "open") as output, patch.object(reuse, "version", return_value="v1.2.3"):
            reuse.main()
            output.assert_not_called()

    def test_nearest_successful_build_with_live_artifact(self):
        previous, oldest = "b" * 40, "c" * 40
        runs = [dict(self.run, id=1, head_sha=oldest), dict(self.run, id=2, head_sha=previous)]
        results = [{"workflow_runs": runs}, {"jobs": self.jobs}, {"artifacts": [self.asset]}]
        source = reuse.select(self.repo, [self.sha, previous, oldest], self.required,
                              Mock(side_effect=results))
        self.assertEqual(source, (2, 123, self.asset["digest"], previous))
        runs.append(self.run)
        api = Mock(side_effect=[{"workflow_runs": runs}, {"jobs": self.jobs},
                                {"artifacts": [dict(self.asset, expired=True)]},
                                {"jobs": self.jobs}, {"artifacts": [self.asset]}])
        self.assertEqual(reuse.select(self.repo, [self.sha, previous, oldest], self.required, api), source)

    def test_reuse_matches_both_windows_filters(self):
        workflow = Path(__file__).resolve().parents[1] / ".github/workflows/windows.yml"
        lines = workflow.read_text("utf8").splitlines()
        filters = []
        for i, line in enumerate(lines):
            if line.strip() == "paths-ignore:":
                rules = []
                for entry in lines[i + 1:]:
                    if not entry.startswith("      - "):
                        break
                    rules.append(entry[8:].strip("'"))
                filters.append(tuple(rules))
        self.assertEqual(filters, [reuse.DOCS, reuse.DOCS])


class HistoryTests(unittest.TestCase):
    def setUp(self):
        tmp = TemporaryDirectory()
        self.addCleanup(tmp.cleanup)
        self.root = Path(tmp.name)
        self.git("init", "-q", "-b", "main")
        self.base = self.commit("src/main.rs", "original")

    def git(self, *args):
        return subprocess.check_output(
            ["git", "-c", "user.name=Fixture", "-c", "user.email=test@example.invalid",
             "-c", "commit.gpgsign=false", "-c", "core.autocrlf=false", *args],
            cwd=self.root, text=True).strip()

    def commit(self, path, content):
        file = self.root / path
        file.parent.mkdir(parents=True, exist_ok=True)
        file.write_text(content, encoding="utf8")
        self.git("add", "-A")
        self.git("commit", "-qm", "fixture")
        return self.git("rev-parse", "HEAD")

    def history(self):
        return reuse.eligible_commits(self.git("rev-parse", "HEAD"), self.root)

    def test_multiple_docs_commits_and_mixed_change(self):
        a = self.commit("README_EN.md", "intro")
        b = self.commit(".gitignore", "tmp/")
        c = self.commit("docs/images/a/b.png", "preview")
        self.assertEqual(self.history(), [c, b, a, self.base])
        (self.root / "README_EN.md").write_text("new text")
        code = self.commit("src/main.rs", "changed")
        self.assertEqual(self.history(), [code])
        reverted = self.commit("src/main.rs", "original")
        self.assertEqual(self.history(), [reverted])

    def test_bundled_files_and_ci_are_not_docs(self):
        for name in ("docs/development/PERSONAL-WINDOWS.md", "THIRD_PARTY_NOTICES.md",
                     "LICENSE", "Cargo.lock", ".github/workflows/windows.yml", "src/README.md"):
            self.assertEqual([self.commit(name, "new")], self.history())

    def test_rename_into_docs_still_changes_build_inputs(self):
        (self.root / "src/main.rs").unlink()
        moved = self.commit("README.md", "original")
        self.assertEqual(self.history(), [moved])

    def test_first_parent_merge_requires_unchanged_build_inputs(self):
        self.git("checkout", "-qb", "feature")
        self.commit("Cargo.toml", "new")
        self.git("checkout", "-q", "main")
        self.git("merge", "--no-ff", "-qm", "merge", "feature")
        self.assertEqual(self.history(), [self.git("rev-parse", "HEAD")])
