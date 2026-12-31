import tempfile
import unittest
from pathlib import Path
from zipfile import ZipFile
from tools.release import filenames, sha, verify
from tools.gitee_release import mirror
from unittest.mock import Mock


class EditionTests(unittest.TestCase):
    def test_reject_upstream_version(self):
        for tag in ("v4.0.0-beta.1", "v4.0.0", "v1.0.01", "v1.0.65536"):
            with self.assertRaises(ValueError):
                filenames(tag)

    def test_workflow_isolates_downloads_from_repository_assets(self):
        workflow = Path(__file__).resolve().parents[1] / ".github/workflows/windows.yml"
        job = workflow.read_text("utf8").split("\n  mirror:\n")[1].split("\n  timing:")[0]
        commands = [line.strip().removeprefix("run: ") for line in job.splitlines()]
        steps = [
            'staging="$(mktemp -d "$RUNNER_TEMP/mf-mirror.XXXXXXXX")"',
            'gh release download "$TAG" --dir "$staging"',
            'python3 tools/release.py verify "$staging" "$TAG"',
            'echo "MIRROR_ASSETS=$staging" >> "$GITHUB_ENV"',
            'python3 -m tools.gitee_release "$TAG" "$MIRROR_ASSETS" notes.md',
        ]
        positions = [commands.index(step) for step in steps]
        self.assertEqual(positions, sorted(positions))

    def test_mirror_verifies_both_assets_and_refuses_corruption(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            tag = "v1.2.34"
            name, sidecar = filenames(tag)
            data = {"Memory Forge.exe": b"MZsynthetic", "README.md": tag.encode(),
                    "LICENSE": b"license", "THIRD_PARTY_NOTICES.txt": b"notices"}
            with ZipFile(root / name, "w") as z:
                for key, content in data.items():
                    z.writestr(key, content)
                z.writestr("SHA256SUMS", "".join(f"{sha(v)}  {k}\n" for k, v in data.items()))
            (root / sidecar).write_text(f"{sha((root/name).read_bytes())}  {name}\n", encoding="ascii")
            # A checkout's assets/ directory is not a valid release directory.
            demo = root / "demo.png"
            demo.write_bytes(b"illustration")
            with self.assertRaisesRegex(ValueError, "Unexpected release files"):
                verify(root, tag)
            demo.unlink()
            api = Mock()
            api.request.side_effect = [None, {"id": 1, "tag_name": tag}, [],
                                       {"id": 1, "name": name}, {"id": 2, "name": sidecar}]
            api.download.side_effect = [(root/name).read_bytes(), (root/sidecar).read_bytes()]
            mirror(api, tag, "commit", "notes", root, workers=1)
            self.assertEqual(api.request.call_args_list[1].kwargs["fields"]["name"], "Memory Forge " + tag)
            (root / name).write_bytes(b"corrupt")
            with self.assertRaises(ValueError):
                verify(root, tag)
