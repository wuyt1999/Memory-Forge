"""Build and test the personal Windows archive without touching installed profiles."""
import contextlib
import hashlib
import time
import json
import os
from pathlib import Path
import shutil
import sqlite3
import struct
import subprocess
import sys
import tempfile
from zipfile import ZipFile, ZIP_DEFLATED

REPO = Path(__file__).resolve().parents[1]
CONFIG = json.loads((REPO / "src-tauri/tauri.personal.conf.json").read_text("utf8"))
APP = "io.yutian.memoryforge"
EXE = "Memory Forge.exe"
VERSION = CONFIG["version"]
ARCHIVE_NAME = f"Memory-Forge-v{VERSION}-windows-x64.zip"
FILES = {EXE, "LICENSE", "THIRD_PARTY_NOTICES.txt", "README.md", "SHA256SUMS"}


def require(condition, error):
    if not condition:
        raise RuntimeError(error)


def sha(data):
    return hashlib.sha256(data).hexdigest()


def validate_image(data, subsystem=2):
    require(data[:2] == b"MZ", "Missing Windows executable")
    offset = struct.unpack_from("<I", data, 60)[0]
    require(data[offset:offset + 6] == b"PE\0\0\x64\x86", "Expected AMD64 PE")
    require(struct.unpack_from("<H", data, offset + 24 + 68)[0] == subsystem, "Unexpected Windows subsystem")


def check_paths(data, label, roots=()):
    # Check both Windows encodings, including odd-aligned UTF-16 resources.
    lower = data.lower()
    for path in (*roots, "C:/Users/"):
        if not path:
            continue
        value = str(path).replace("\\", "/").rstrip("/")
        require(len(value) > 3, "Invalid privacy root")
        for variant in {value, value.replace("/", "\\"), value.replace("/", "\\\\")}:
            for encoding in ("utf-8", "utf-16le"):
                require(variant.encode(encoding).lower() not in lower,
                        f"{label}: local path found ({encoding})")


def check_notices(data):
    text = data.decode("utf-8")
    require(f" · {VERSION} · " in text.splitlines()[1], "Notices for different version")
    require(all(f"===== Microsoft.Web.WebView2 {name} =====" in text
                for name in ("LICENSE.txt", "NOTICE.txt")), "Missing WebView2 notices")
    index, sep, rest = text.partition("===== L001 =====")
    require(sep and "cargo  " in index and "npm  " in index, "Missing notice index")
    for line in index.splitlines():
        if line.startswith(("cargo  ", "npm  ")):
            for ref in line.rsplit("|", 1)[-1].strip().split(", "):
                require(ref.startswith("L") and ref[1:].isdigit() and
                        f"===== {ref} =====" in sep + rest, "Missing license reference")


def inspect_archive(path, expected):
    with ZipFile(path) as archive:
        require(len(archive.namelist()) == len(FILES) and set(archive.namelist()) == FILES,
                "Unexpected archive contents")
        for name in FILES:
            require(archive.read(name) == expected[name], f"Mismatch in {name}")


def launch(exe, flag, expected, root, env):
    result = subprocess.run([exe, flag], cwd=root, env=env, capture_output=True,
                            timeout=45, creationflags=subprocess.CREATE_NO_WINDOW)
    if result.returncode != expected:
        raise RuntimeError(f"{flag} exited {result.returncode}: {result.stderr[-700:]!r}")


@contextlib.contextmanager
def sandbox():
    root = Path(tempfile.mkdtemp(prefix="mf-win64-"))
    try:
        yield root
    finally:
        # WebView2 releases its browser files asynchronously after app exit.
        for attempt in range(40):
            try:
                shutil.rmtree(root)
                break
            except PermissionError:
                if attempt == 39:
                    raise
                time.sleep(0.25)


def smoke(root, archive):
    user = root / "profile"
    roaming = user / "AppData/Roaming"
    local = user / "AppData/Local"
    for base in [roaming, local]:
        base.mkdir(parents=True)
    system = Path(os.environ["SystemRoot"])
    env = {key: os.environ[key] for key in ("SystemRoot", "WINDIR", "TEMP", "TMP", "COMSPEC")
           if key in os.environ}
    env.update(USERPROFILE=str(user), HOME=str(user), APPDATA=str(roaming),
               LOCALAPPDATA=str(local), PATH=str(system / "System32"))
    sentinels = []
    for profile in ["com.voidcraft.memoryforge", "dev.memoryforge.sshlab"]:
        for base in (roaming, local):
            folder = base / profile
            folder.mkdir()
            (folder / "settings.json").write_bytes(b"untouched")
            sentinels.append(folder)
    install = root / "Memory Forge - 测试"
    with ZipFile(archive) as z:
        z.extractall(install)
    exe = install / EXE
    launch(exe, "--verify-personal", 42, root, env)
    launch(exe, "--verify-ssh-lab", 43, root, env)
    launch(exe, "--verify-personal-startup", 0, root, env)
    data = roaming / APP
    settings = data / "settings.json"
    config = json.loads(settings.read_text("utf8"))
    require(not config.get("localAccess") and not config.get("codexHome"), "Unexpected local access")
    config["locale"] = "en"
    config["localAccess"] = {"home": None, "writable": False}
    config["probeNonce"] = "must disappear after native bootstrap"
    backup = data / "session-backups" / "example.bak"
    backup.parent.mkdir(exist_ok=True)
    backup.write_bytes(b"synthetic")
    # This is the first package. Exercise side-by-side replacement and return
    # using two copies, without claiming compatibility with a future schema.
    newer = root / "upgrade"
    with ZipFile(archive) as z:
        z.extractall(newer)
    for candidate in (newer / EXE, exe):
        settings.write_text(json.dumps(config), encoding="utf8")
        launch(candidate, "--verify-personal-startup", 0, root, env)
        saved = json.loads(settings.read_text("utf8"))
        require("probeNonce" not in saved, "Bootstrap did not reserialize settings")
        require(saved["locale"] == "en" and saved["localAccess"] == config["localAccess"],
                "Settings were lost")
    for folder in (newer, install):
        shutil.rmtree(folder)
    require(backup.read_bytes() == b"synthetic" and settings.is_file(), "Data lost after removal")
    db = sqlite3.connect((data / "memory-forge.db").as_uri() + "?mode=ro", uri=True)
    try:
        require(db.execute("PRAGMA integrity_check").fetchone() == ("ok",), "Database invalid")
    finally:
        db.close()
    for folder in sentinels:
        require(list(folder.iterdir()) == [folder / "settings.json"]
                and (folder / "settings.json").read_bytes() == b"untouched", "Profile collision")
    print("PASS: startup, SSH-only restart, same-build replacement/return, removal, profile isolation")


def package(exe, worker):
    require(CONFIG["identifier"] == APP and CONFIG["productName"] == "Memory Forge"
            and VERSION == "1.0.0", "Unexpected product identity")
    data = exe.read_bytes()
    peer = worker.read_bytes()
    validate_image(data)
    validate_image(peer, subsystem=3)
    require(peer in data, "Missing live worker")
    require(subprocess.run([worker, "--identity"], timeout=10,
                           creationflags=subprocess.CREATE_NO_WINDOW).returncode == 46,
            "Wrong worker identity")
    powershell = Path(os.environ["SystemRoot"]) / "System32/WindowsPowerShell/v1.0/powershell.exe"
    properties = subprocess.check_output([
        powershell, "-NoProfile", "-NonInteractive", "-Command",
        "(Get-Item -LiteralPath $env:MF_IMAGE).VersionInfo | "
        "Select-Object CompanyName,ProductName,FileVersion,ProductVersion | ConvertTo-Json -Compress",
    ], env=dict(os.environ, MF_IMAGE=str(exe)), timeout=20)
    require(json.loads(properties) == dict(CompanyName=CONFIG["bundle"]["publisher"], ProductName="Memory Forge",
            FileVersion=VERSION, ProductVersion=VERSION), f"Unexpected Windows identity: {properties!r}")
    icon = (REPO / "src-tauri/icons/icon.ico").read_bytes()
    size, offset = struct.unpack_from("<II", icon, 14)
    require(size > 0 and icon[offset:offset + size] in data, "Missing upstream Windows icon")
    content = {
        EXE: data,
        "THIRD_PARTY_NOTICES.txt": (REPO / "THIRD_PARTY_NOTICES.txt").read_bytes(),
        "LICENSE": (REPO / "LICENSE").read_bytes(),
        "README.md": (REPO / "docs/development/PERSONAL-WINDOWS.md").read_bytes(),
    }
    require(VERSION.encode() in content["README.md"] and b"VoidCraft" in content["LICENSE"],
            "Check version and attribution")
    check_notices(content["THIRD_PARTY_NOTICES.txt"])
    roots = [REPO, Path.home(), tempfile.gettempdir(), os.getenv("CARGO_HOME"), os.getenv("RUSTUP_HOME")]
    check_paths(peer, "worker", roots)
    for name, value in content.items():
        check_paths(value, name, roots)
    content["SHA256SUMS"] = "".join(f"{sha(value)}  {key}\n" for key, value in content.items()).encode()
    name = ARCHIVE_NAME
    with sandbox() as root:
        archive = root / name
        with ZipFile(archive, "w", ZIP_DEFLATED, compresslevel=9) as z:
            for key, value in content.items():
                z.writestr(key, value)
        inspect_archive(archive, content)
        smoke(root, archive)
        digest = sha(archive.read_bytes())
        out = Path(os.environ["LOCALAPPDATA"]) / "MemoryForge-Packages" / VERSION
        out.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(dir=out) as staging:
            stage = Path(staging)
            shutil.copyfile(archive, stage / name)
            require(sha((stage / name).read_bytes()) == digest, "Archive copy failed")
            (stage / (name + ".sha256")).write_text(f"{digest}  {name}\n", encoding="ascii")
            destination = out / digest[:12]
            if not destination.exists():
                stage.rename(destination)
            require(sha((destination / name).read_bytes()) == digest, "Package collision")
        print(destination / name, digest)


if __name__ == "__main__":
    package(Path(sys.argv[1]), Path(sys.argv[2]))
