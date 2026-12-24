"""Package and verify the public enhanced edition only."""
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import sys
import zipfile

ROOT = Path(__file__).resolve().parents[1]
PRODUCT = "Memory Forge"
OUT = ROOT / "release/packages"


def filenames(tag):
    if not re.fullmatch(r"v1\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)", tag):
        raise ValueError("Expected stable enhanced edition v1.x.y")
    if max(map(int, tag[1:].split("."))) > 65535:
        raise ValueError("Invalid Windows version")
    name = f"Memory-Forge-{tag}-windows-x64.zip"
    return (name, name + ".sha256")


def sha(data):
    return hashlib.sha256(data).hexdigest()


def version():
    config = json.loads((ROOT / "src-tauri/tauri.personal.conf.json").read_bytes())
    if config["identifier"] != "io.yutian.memoryforge" or config["productName"] != PRODUCT:
        raise ValueError("Wrong edition")
    tag = "v" + config["version"]
    filenames(tag)
    return tag


def verify(directory, tag):
    name, sidecar = filenames(tag)
    if set(directory.iterdir()) != {directory / name, directory / sidecar}:
        raise ValueError("Unexpected release files")
    archive = directory / name
    if archive.is_symlink() or (directory / sidecar).is_symlink():
        raise ValueError("Unexpected symlink")
    if (directory / sidecar).read_text("ascii").splitlines() != [sha(archive.read_bytes()) + "  " + name]:
        raise ValueError("Invalid sidecar")
    with zipfile.ZipFile(archive) as z:
        expected = {"Memory Forge.exe", "THIRD_PARTY_NOTICES.txt", "README.md", "LICENSE"}
        if (set(z.namelist()) != expected | {"SHA256SUMS"} or len(z.infolist()) != 5
                or sum(i.file_size for i in z.infolist()) >= 512 * 1024**2):
            raise ValueError("Unexpected ZIP layout")
        if not z.read("Memory Forge.exe").startswith(b"MZ") or tag.encode() not in z.read("README.md"):
            raise ValueError("Wrong executable or version")
        if sorted(z.read("SHA256SUMS").decode().splitlines()) != sorted(
                sha(z.read(n)) + "  " + n for n in expected):
            raise ValueError("Invalid inner checksums")
        if tag == version():
            for item in expected - {"Memory Forge.exe"}:
                source = "docs/development/PERSONAL-WINDOWS.md" if item == "README.md" else item
                if z.read(item).replace(b"\r\n", b"\n") != (ROOT/source).read_bytes().replace(b"\r\n", b"\n"):
                    raise ValueError("Wrong package document: " + item)


def package(tag):
    name, sidecar = filenames(tag)
    root = Path(os.environ["LOCALAPPDATA"]) / "MemoryForge-Packages" / tag[1:]
    matches = list(root.glob("*/" + name))
    if len(matches) != 1:
        raise ValueError("Expected exactly one freshly built package on the runner")
    source = matches[0].parent
    verify(source, tag)
    dest = OUT / tag
    dest.mkdir(parents=True, exist_ok=True)
    for item in (name, sidecar):
        shutil.copyfile(source / item, dest / item)
    verify(dest, tag)


def notes(tag):
    sections = re.split(r"(?m)^## ", (ROOT / "CHANGELOG.md").read_text("utf8"))[1:]
    entries = [s.partition("\n")[2].strip() for s in sections if s.startswith(tag + " ")]
    if tag != version() or len(entries) != 1 or not entries[0]:
        raise ValueError("Missing or ambiguous changelog entry")
    print(entries[0])
    print("\n### Windows x64\n\n非官方增强版，保留 VoidCraft 原始署名与 MIT 许可。"
          "退出旧版后解压到空目录，运行 Memory Forge.exe。需 WebView2。"
          "程序未签名，请核对 .sha256 文件，修改会话前请备份。"
          "\n\n[原项目](https://github.com/voidcraft-dev/memory-forge-rs)")


if __name__ == "__main__":
    command, *args = sys.argv[1:]
    if command == "package":
        package(version())
    elif command == "check-tag":
        if args != [version()]:
            sys.exit("Tag differs from enhanced version")
    elif command == "verify":
        verify(Path(args[0]), args[1])
    elif command == "notes":
        notes(args[0])
    else:
        sys.exit("Unknown command")
