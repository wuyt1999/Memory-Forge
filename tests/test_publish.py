"""Exercise the tag plan without creating tags or contacting a remote."""
import unittest
from unittest.mock import patch
from tools import publish
from tools.release import version


class PublishTests(unittest.TestCase):
    def setUp(self):
        self.ref = "refs/tags/" + version()
        self.calls = []
        self.remote = {}
        self.local = False
        self.project = publish.json.loads((publish.ROOT / "project.json").read_bytes())

    def git(self, *args):
        self.calls.append(args)
        if args[0] == "branch":
            return "main"
        if args[0] == "status":
            return ""
        if args[0] == "remote":
            if len(args) == 1:
                return "github\ngitee"
            host = args[-1]
            return "git@" + host + ".com:" + self.project[host] + ".git"
        if args[0] == "rev-parse":
            return "oid" if args[-1] == self.ref else "head"
        if args[0] == "tag":
            if args[1] == "--list":
                return version() if self.local else ""
            self.local = True
            return ""
        if args[0] == "cat-file":
            return "tag"
        if args[0] == "ls-remote":
            if args[2] == "refs/heads/main":
                return "head\trefs/heads/main"
            return self.remote.get(args[1], "")
        if args[0] == "push":
            if "--dry-run" not in args:
                self.remote[args[-2]] = f"oid\t{self.ref}\nhead\t{self.ref}^{{}}"
            return ""
        raise AssertionError(args)

    def run_plan(self, dry=False):
        with patch.object(publish, "git", self.git), patch.object(publish.subprocess, "run"):
            publish.publish(version(), dry)

    def test_dry_run_never_tags(self):
        self.run_plan(True)
        self.assertFalse(self.local)
        self.assertFalse(self.remote)
        self.assertEqual(sum("--dry-run" in c for c in self.calls), 2)

    def test_push_order_and_protect_existing(self):
        self.run_plan()
        self.assertEqual(list(self.remote), ["gitee", "github"])
        with self.assertRaises(SystemExit):
            self.run_plan()

    def test_resume_after_gitee(self):
        self.local = True
        self.remote["gitee"] = f"oid\t{self.ref}\nhead\t{self.ref}^{{}}"
        self.run_plan()
        self.assertEqual([c[-2] for c in self.calls if c[0] == "push"], ["github", "github"])

    def test_conflicting_tag(self):
        self.remote["gitee"] = f"other\t{self.ref}"
        with self.assertRaises(SystemExit):
            self.run_plan()
        self.assertFalse(self.local)
