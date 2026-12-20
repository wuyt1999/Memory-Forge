"""Provision the single local WSL fixture. Never accept a distro, path or host from CLI."""

import argparse
import hashlib
import io
import lzma
import os
from pathlib import Path
import re
import shutil
import socket
import subprocess
import tarfile
import tempfile
import time

USER = "mf-test"
NAME = "MemoryForge-Lab-A"
ALIAS = "MF-Lab-A"
ADDRESS = ("127.0.0.1", 22222)
IMAGE = "ubuntu-24.04-minimal-cloudimg-amd64-root.tar.xz"
URL = "https://cloud-images.ubuntu.com/minimal/releases/noble/release-20261211/" + IMAGE
SHA256 = "db2d46a2323a996fa38819f073d0a4c255a08aae06248ad7c94f66db64b63316"
WSL_CONF = b"""[automount]
enabled=false
mountFsTab=false
[interop]
enabled=false
appendWindowsPath=false
[boot]
systemd=false
"""
ROOT = Path(os.environ["LOCALAPPDATA"]) / "MemoryForge-Lab"
BASE = ROOT / "wsl"
DISTRO = BASE / NAME
SSH = ROOT / "ssh"
ACTIVE = SSH / "active.sha256"
KEY = SSH / "keys" / "mf-lab-a"
SYSTEM = Path(os.environ["SystemRoot"]) / "System32"
WSL = SYSTEM / "wsl.exe"
OPENSSH = SYSTEM / "OpenSSH"


def require(ok, reason):
    if not ok:
        raise RuntimeError(reason)


def run(*args, data=b"", encoding="utf-8", timeout=45):
    proc = subprocess.run(args, input=data, capture_output=True, timeout=timeout)
    if proc.returncode:
        error = (proc.stderr or proc.stdout).decode(encoding, "replace").strip()
        raise RuntimeError(f"{Path(args[0]).name} failed ({proc.returncode}): {error[:500]}")
    return proc.stdout.decode(encoding, "replace").strip()


def local_paths():
    require(ROOT.is_absolute() and not str(ROOT).startswith("\\\\"), "Expected local app data")
    require(not re.search(r'["%$\r\n]', str(ROOT)), "Unsupported OpenSSH path")
    for path in (ROOT, BASE, BASE / "images", DISTRO, SSH, KEY.parent, KEY,
                 KEY.with_suffix(".pub"), SSH / "config", SSH / "known_hosts", SSH / "relay.pid",
                 ACTIVE):
        require(not path.is_symlink() and not path.is_junction(), f"Refusing link: {path}")


def check_registration(path, version, name=NAME):
    location = Path(path.removeprefix("\\\\?\\"))
    require(location == BASE / name and version == 2, f"Foreign WSL registration for {name}")


def registered(expected=NAME):
    require(expected in (NAME, "MemoryForge-Lab-B"), "Unknown fixture")
    import winreg

    with winreg.OpenKey(winreg.HKEY_CURRENT_USER,
                        r"Software\Microsoft\Windows\CurrentVersion\Lxss") as root:
        for i in range(winreg.QueryInfoKey(root)[0]):
            with winreg.OpenKey(root, winreg.EnumKey(root, i)) as sub:
                name = winreg.QueryValueEx(sub, "DistributionName")[0]
                if name.casefold() == expected.casefold():
                    check_registration(winreg.QueryValueEx(sub, "BasePath")[0],
                                       winreg.QueryValueEx(sub, "Version")[0], expected)
                    return True
    return False


def running(expected=NAME):
    names = run(WSL, "--list", "--running", "--quiet", encoding="utf-16le")
    return expected in names.splitlines()


def prepare_tar(image, archive, name=NAME):
    with image.open("rb") as source:
        require(hashlib.file_digest(source, "sha256").hexdigest() == SHA256,
                "Unexpected Ubuntu image digest")
        source.seek(0)
        with lzma.open(source) as unpacked, archive.open("xb") as dest:
            shutil.copyfileobj(unpacked, dest)
    # Inject isolation before the very first boot. Never extract the rootfs on Windows.
    with tarfile.open(archive, "a") as tar:
        require(not any(m.name.lstrip("./") in ("etc/wsl.conf", "etc/wsl-distribution.conf",
                                                 "etc/mf-lab-id") for m in tar),
                "Unexpected WSL defaults in image")
        for path, content in (("etc/wsl.conf", WSL_CONF), ("etc/mf-lab-id", name.encode())):
            entry = tarfile.TarInfo(path)
            entry.size = len(content)
            tar.addfile(entry, io.BytesIO(content))


def install():
    require(not DISTRO.exists() and not SSH.exists(), "Existing lab files, refusing import")
    images = BASE / "images"
    images.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=images) as temp:
        image = images / IMAGE
        if not image.exists():
            image = Path(temp) / IMAGE
            run(SYSTEM / "curl.exe", "-fsS", "--proto", "=https", "-o", image, URL, timeout=360)
        archive = Path(temp) / "lab.tar"
        prepare_tar(image, archive)
        run(WSL, "--import", NAME, DISTRO, archive, "--version", "2",
            encoding="utf-16le", timeout=300)
    require(registered(), "Cannot verify imported WSL registration")


def guest(action, public=""):
    require(registered(), "Run npm run ssh-lab:init first")
    script = Path(__file__).with_suffix(".sh").read_text(encoding="utf-8")
    return run(WSL, "--distribution", NAME, "--user", "root", "--cd", "/", "--exec",
               "/bin/bash", "-s", "--", action, public or "-", data=script.encode(), timeout=90)


def client_config():
    return f"""Host {ALIAS}
    HostName 127.0.0.1
    Port 22222
    User mf-test
    IdentityFile "{KEY.as_posix()}"
    IdentitiesOnly yes
    IdentityAgent none
    UserKnownHostsFile "{(SSH / 'known_hosts').as_posix()}"
    GlobalKnownHostsFile none
    StrictHostKeyChecking yes
    UpdateHostKeys no
    BatchMode yes
    PasswordAuthentication no
    KbdInteractiveAuthentication no
    ForwardAgent no
    ClearAllForwardings yes
    ProxyCommand none
    ConnectTimeout 5
"""


def public_key(line):
    match = re.fullmatch(r"(ssh-ed25519 [A-Za-z0-9+/]{68})(?: [^\r\n]*)?", line.strip())
    require(match, "Expected a single Ed25519 public key")
    return match[1]


def verify_file(path, expected, create):
    if create and not path.exists():
        with path.open("x", encoding="utf-8", newline="\n") as target:
            target.write(expected)
    require(path.read_bytes() == expected.encode(), f"Unexpected {path.name}, refusing changes")


def check_permissions(*, helper=False):
    # Run without a profile or any user-supplied script or path argument.
    script = Path(__file__).with_name("ssh_lab_acl.ps1").read_text(encoding="utf-8")

    profile = ("$directory='ssh-b'; $key='mf-lab-b'" if helper
               else "$directory='ssh'; $key='mf-lab-a'")
    script = profile + "\n" + script
    run(SYSTEM / "WindowsPowerShell" / "v1.0" / "powershell.exe",
        "-NoProfile", "-NonInteractive", "-Command", script)


def binding():
    # Same ordered SHA-256 digests as the desktop transport. Never copy private key data.
    paths = (SSH / "config", SSH / "known_hosts", KEY.with_suffix(".pub"))
    return "".join(hashlib.sha256(path.read_bytes()).hexdigest() + "\n" for path in paths)


def revoke():
    if ACTIVE.exists():
        require(ACTIVE.is_file() and ACTIVE.stat().st_size == 195 and
                re.fullmatch(rb"([a-f0-9]{64}\n){3}", ACTIVE.read_bytes()), "Unexpected lab marker")
        ACTIVE.unlink()


def ensure_key(create, directory, key, label):
    if create and not directory.exists():
        directory.mkdir()
        sid = re.search(r"S-1-5-[0-9-]+", run(SYSTEM / "whoami.exe", "/user", "/fo", "csv", "/nh"))
        require(sid, "Missing Windows account SID")
        run(SYSTEM / "icacls.exe", directory, "/inheritance:r", "/grant:r", f"*{sid[0]}:(OI)(CI)F")
        key.parent.mkdir()
        run(OPENSSH / "ssh-keygen.exe", "-q", "-t", "ed25519", "-N", "",
            "-C", label, "-f", key)
        # Windows ssh-keygen grants Everyone read access to the public half.
        run(SYSTEM / "icacls.exe", key.with_suffix(".pub"), "/reset")
    require(key.is_file(), "Missing lab key")


def credentials(create):
    ensure_key(create, SSH, KEY, "memory-forge-lab-a")
    public = public_key(KEY.with_suffix(".pub").read_text(encoding="ascii"))
    verify_file(SSH / "config", client_config(), create)
    host = public_key(guest("init" if create else "verify", public))
    verify_file(SSH / "known_hosts", f"[127.0.0.1]:22222 {host}\n", create)
    check_permissions()
    derived = run(OPENSSH / "ssh-keygen.exe", "-y", "-P", "", "-f", KEY)
    require(public_key(derived) == public, "Lab key pair mismatch")
    return binding()


def banner():
    for _ in range(8):
        try:
            with socket.create_connection(ADDRESS, timeout=1) as conn:
                require(conn.recv(128).startswith(b"SSH-2.0-OpenSSH_"), "Unexpected loopback banner")
                return
        except OSError:
            time.sleep(0.25)
    raise RuntimeError("Cannot reach WSL on 127.0.0.1:22222")


def stop():
    import ssh_lab_relay

    require(registered(), "Missing lab")
    active = running()
    if active:
        guest("check")
    revoke()
    ssh_lab_relay.stop()
    if active:
        run(WSL, "--terminate", NAME, encoding="utf-16le")
    require(not running(), "WSL is still running")


def main(action):
    local_paths()
    if not registered():
        if action == "status":
            return "not installed"
        require(action == "init", "Run npm run ssh-lab:init first")
        install()
    if action == "stop":
        stop()
        return "stopped"
    active = running()
    if action == "status":
        if not active:
            return "stopped"
        state = guest("status")
        if state == "listening":
            verify_file(ACTIVE, credentials(False), False)
            banner()
        return state
    try:
        verified = credentials(action == "init")
        if action == "start":
            if guest("status") == "idle":
                with socket.socket() as probe:
                    probe.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
                    probe.bind(ADDRESS)
                guest("start")
            mode = guest("network")
            if mode == "none":
                import ssh_lab_relay

                ssh_lab_relay.start()
            banner()
            verify_file(ACTIVE, verified, True)
            route = "local relay" if mode == "none" else mode
            return f"read-only SFTP on 127.0.0.1:22222 ({route})"
        if action == "seed":
            guest("seed")
        return guest("count")
    except Exception:
        if action == "start" and not active:
            stop()
        raise
    finally:
        if action != "start" and not active:
            stop()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["init", "status", "start", "stop", "seed"])
    try:
        print(NAME, main(parser.parse_args().action))
    except (OSError, RuntimeError, subprocess.TimeoutExpired) as error:
        parser.exit(1, f"{NAME}: {error}\n")
