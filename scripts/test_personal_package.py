"""Offline checks for the local Windows distribution gate."""
import tempfile
import unittest
from pathlib import Path
from zipfile import ZipFile

from personal_package import ARCHIVE_NAME, FILES, REPO, VERSION, check_notices, check_paths, inspect_archive, validate_image


class PackageTests(unittest.TestCase):
    def test_release_version(self):
        self.assertEqual(VERSION, "1.0.0")
        self.assertEqual(ARCHIVE_NAME, "Memory-Forge-v1.0.0-windows-x64.zip")
        self.assertIn(f"Memory Forge v{VERSION}", (REPO / "docs/development/PERSONAL-WINDOWS.md").read_text("utf8"))
        data = (REPO / "THIRD_PARTY_NOTICES.txt").read_bytes()
        with self.assertRaises(RuntimeError):
            check_notices(data.replace(VERSION.encode(), b"11.0.0", 1))

    def test_private_paths(self):
        roots = [r"D:\My Lab", "E:/checkout"]
        for sample in [r"C:\Users\demo", "c:/USERS/demo", r"d:\\my Lab\\file", "E:/CHECKOUT/src"]:
            for encoding in ["utf-8", "utf-16le"]:
                with self.assertRaises(RuntimeError):
                    check_paths(b"x" + sample.encode(encoding), "worker", roots)
        check_paths(b"/build/root1/src", "desktop", roots)

    def test_notice_version_and_references(self):
        data = (REPO / "THIRD_PARTY_NOTICES.txt").read_bytes()
        check_notices(data)
        for broken in [data.replace(VERSION.encode(), b"old", 1),
                       data.replace(b"NOTICE.txt =====", b"missing"),
                       data.replace(b"===== L002 =====", b"missing")]:
            with self.assertRaises(RuntimeError):
                check_notices(broken)

    def test_pe_machine_and_subsystem(self):
        for machine, subsystem, accepted in [(0x8664, 2, True), (0x14c, 2, False), (0x8664, 3, False)]:
            data = bytearray(256)
            data[0:2] = b"MZ"
            data[60] = 80
            data[80:86] = b"PE\0\0" + machine.to_bytes(2, "little")
            data[80 + 24 + 68] = subsystem
            if subsystem == 3:
                validate_image(data, subsystem=3)
            if accepted:
                validate_image(data)
            else:
                with self.assertRaises(RuntimeError):
                    validate_image(data)

    def test_exact_manifest_before_extraction(self):
        files = {name: b"fixture" for name in FILES}
        with tempfile.TemporaryDirectory() as tmp:
            archive = Path(tmp) / "test.zip"
            for extra in [{}, {"settings.json": b"private"}, {"../extra": b"bad"}, {"LICENSE": b"wrong"}]:
                with ZipFile(archive, "w") as z:
                    for name, value in (files | extra).items():
                        z.writestr(name, value)
                if extra:
                    with self.assertRaises(RuntimeError):
                        inspect_archive(archive, files)
                else:
                    inspect_archive(archive, files)


if __name__ == "__main__":
    unittest.main()
