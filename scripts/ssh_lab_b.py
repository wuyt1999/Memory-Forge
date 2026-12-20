"""Manage the dedicated Helper fixture. No caller-selected target, image or key."""

import argparse
import hashlib
import json
import os
from pathlib import Path
import re
import socket
import subprocess
import sys
import tempfile

import ssh_lab as base
from ssh_lab import require, run, WSL
import ssh_lab_relay as relay

NAME = "MemoryForge-Lab-B"
USER = "mf-helper"
ALIAS = "MF-Lab-B"
ADDRESS = ("127.0.0.1", 22223)
DISTRO = base.BASE / NAME
SSH = base.ROOT / "ssh-b"
KEY = SSH / "keys/mf-lab-b"
ACTIVE = SSH / "active.sha256"
IMAGE = base.BASE / "images" / base.IMAGE
REPO = Path(__file__).resolve().parent.parent


def local_paths():
    require(base.ROOT.is_absolute() and not str(base.ROOT).startswith("\\\\"),
            "Expected local app data")
    require(not any(c in str(base.ROOT) for c in '"%$\r\n'), "Unsafe local path")
    for p in (base.ROOT, base.BASE, IMAGE.parent, IMAGE, DISTRO, SSH, KEY.parent, KEY,
              KEY.with_suffix(".pub"), SSH / "config", SSH / "known_hosts", SSH / "relay.pid",
              ACTIVE):
        require(not p.is_symlink() and not p.is_junction(), f"Refusing link: {p}")


def registered():
    return base.registered(NAME)


def running():
    return base.running(NAME)


def install():
    require(not DISTRO.exists() and not SSH.exists(), "Existing Lab-B files, refusing import")
    require(IMAGE.is_file(), "Missing verified Ubuntu Minimal archive")
    with tempfile.TemporaryDirectory(dir=IMAGE.parent) as temp:
        archive = Path(temp) / "lab-b.tar"
        base.prepare_tar(IMAGE, archive, NAME)
        run(WSL, "--import", NAME, DISTRO, archive, "--version", "2",
            encoding="utf-16le", timeout=300)
    require(registered(), "Cannot verify Lab-B registration")


def guest(action, public=""):
    require(registered(), "Missing Lab-B registration")
    script = Path(__file__).with_suffix(".sh").read_text(encoding="utf8")
    gate = Path(__file__).with_name("ssh_lab_b_gate.py").read_text(encoding="utf8")
    script = script.replace("# HELPER_GATE_SOURCE", gate.rstrip())
    return run(WSL, "--distribution", NAME, "--user", "root", "--cd", "/", "--exec",
               "/bin/bash", "-s", "--", action, public or "-", data=script.encode(), timeout=90)


def client_config():
    return f"""Host {ALIAS}
    HostName 127.0.0.1
    Port {ADDRESS[1]}
    User {USER}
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
    ControlPath none
    PermitLocalCommand no
    ConnectTimeout 5
"""


def credentials(create):
    base.ensure_key(create, SSH, KEY, "memory-forge-lab-b")
    public = base.public_key(KEY.with_suffix(".pub").read_text(encoding="ascii"))
    base.verify_file(SSH / "config", client_config(), create)
    host = base.public_key(guest("init" if create else "verify", public))
    base.verify_file(SSH / "known_hosts", f"[127.0.0.1]:22223 {host}\n", create)
    base.check_permissions(helper=True)
    derived = run(base.OPENSSH / "ssh-keygen.exe", "-y", "-P", "", "-f", KEY)
    require(base.public_key(derived) == public, "Lab-B key pair mismatch")
    return "".join(hashlib.sha256(p.read_bytes()).hexdigest() + "\n" for p in (
        SSH / "config", SSH / "known_hosts", KEY.with_suffix(".pub")))


def stop():
    require(registered(), "Missing Lab-B")
    active = running()
    if active:
        guest("check")
    if ACTIVE.exists():
        require(ACTIVE.is_file() and ACTIVE.stat().st_size == 195 and
                re.fullmatch(rb"([a-f0-9]{64}\n){3}", ACTIVE.read_bytes()), "Unexpected marker")
        ACTIVE.unlink()
    relay.stop(sys.modules[__name__])
    if active:
        run(WSL, "--terminate", NAME, encoding="utf-16le")
    require(not running(), "Lab-B is still running")


def banner():
    with socket.create_connection(ADDRESS, timeout=5) as conn:
        require(conn.recv(128).startswith(b"SSH-2.0-OpenSSH_"), "Unexpected Lab-B banner")


def start(binding):
    if guest("status") == "idle":
        with socket.socket() as probe:
            probe.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
            probe.bind(ADDRESS)
        guest("start")
    if guest("network") == "none":
        relay.start(sys.modules[__name__])
    banner()
    base.verify_file(ACTIVE, binding, True)
    return "listening on 127.0.0.1:22223"


def smoke():
    """Authenticate only the dedicated endpoint. No Helper install or launch."""
    require(main("status") == "listening", "Run npm run ssh-lab-b:start first")
    config = SSH / "config"
    ssh = [base.OPENSSH / "ssh.exe", "-F", config, "-T", ALIAS]
    require(run(*ssh, "mf-lab-check") == NAME, "Unexpected fixture response")
    for denied in ("mf-unsupported", "mf-run extra"):
        rejected = subprocess.run([*ssh, denied], capture_output=True, timeout=15)
        require(rejected.returncode == 126, "Unexpected command policy")
    sftp = [base.OPENSSH / "sftp.exe", "-S", base.OPENSSH / "ssh.exe", "-F", config,
            "-b", "-", ALIAS]
    files = run(*sftp, data=b"ls -1 .codex/sessions/2026/02/01\n")
    names = [line for line in files.splitlines() if line.endswith(".jsonl")]
    require(len(set(names)) == 10 and all("bbbbbbbb-" in name for name in names),
            "Unexpected SFTP listing")
    return "dedicated SSH identity, command restriction and 10 SFTP entries verified"


def toolchain():
    tools = base.ROOT / "tools"
    cargo = tools / "cargo/bin/cargo.exe"
    env = dict(os.environ, CARGO_HOME=str(tools / "cargo"), RUSTUP_HOME=str(tools / "rustup"),
               CARGO_TARGET_X86_64_UNKNOWN_LINUX_MUSL_RUSTFLAGS="-Clinker=rust-lld -Clink-self-contained=yes")
    env["PATH"] = str(cargo.parent) + os.pathsep + env["PATH"]
    return cargo, env


def integration():
    require(registered() and not running(), "Requires stopped Lab-B")
    require(not ACTIVE.exists() and not (SSH / "relay.pid").exists(), "Existing Lab-B markers")
    cargo, env = toolchain()
    env["MF_LAB_B_LIVE"] = NAME
    try:
        binding = credentials(False)
        guest("enable")
        require(credentials(False) == binding, "Lab-B changed during setup")
        start(binding)
        print(smoke(), flush=True)
        args = [cargo, "test", "--manifest-path", REPO / "src-tauri/crates/ssh-transport/Cargo.toml",
                "--locked", "--offline", "--features", "lab-b", "--test", "lab_b",
                "--", "--ignored", "--exact", "live", "--nocapture"]
        result = subprocess.run(args, env=env, cwd=REPO, timeout=240, stdout=subprocess.PIPE)
        print(result.stdout.decode("utf8", "replace"), flush=True)
        require(result.returncode == 0 and b"test result: ok. 1 passed;" in result.stdout,
                "Live test failed or did not run")
        verified = guest("deployed")
        require(verified.split(" ")[0] == "68814aa07e86e138e8d93fca4e24c012602d1af718e105fea86e49da1c3f9553",
                "Unexpected installed image")
        print("Lab-B verified image, ownership, permissions and active selection:", verified)
        require(guest("drained") == "drained", "Helper process remained")
        require(credentials(False) == binding, "Fixture binding changed")
        return guest("probe")
    finally:
        stop()


def linux_test():
    """Build the Rust test harness only; no installation or SSH execution."""
    cargo, env = toolchain()
    manifest = REPO / "src-tauri/crates/remote-helper/Cargo.toml"
    target = manifest.parent / "target"
    triple = "x86_64-unknown-linux-musl"
    result = subprocess.run([cargo, "test", "--no-run", "--offline", "--locked", "--release",
                             "--target", triple, "--manifest-path", manifest, "--target-dir", target,
                             "--message-format=json"], env=env, stdout=subprocess.PIPE,
                            check=True, timeout=300)
    paths = [Path(m["executable"]).resolve() for m in map(json.loads, result.stdout.splitlines())
             if m.get("executable") and m["target"]["name"] == "mf-helper" and m["profile"]["test"]]
    require(len(paths) == 1 and paths[0].is_relative_to((target / triple / "release").resolve()),
            "Unexpected test executable")
    data = paths[0].read_bytes()
    require(data.startswith(b"\x7fELF") and len(data) <= 32 * 1024 * 1024, "Invalid test executable")
    require(registered() and guest("check") == "", "Wrong fixture")
    script = """
import hashlib, os, pathlib, subprocess, sys, tempfile
data = sys.stdin.buffer.read()
if os.geteuid() == 0 or hashlib.sha256(data).hexdigest() != sys.argv[1]:
    raise RuntimeError("Test transfer failed")
with tempfile.TemporaryDirectory(dir="/home/mf-helper/.local/share/memory-forge/helper") as root:
    exe = pathlib.Path(root) / "offline-tests"
    exe.write_bytes(data)
    exe.chmod(0o700)
    subprocess.run([exe, "--test-threads=1"], cwd=root, check=True, timeout=90)
"""
    return run(WSL, "--distribution", NAME, "--user", USER, "--cd", "/", "--exec",
               "/usr/bin/python3", "-I", "-c", script, hashlib.sha256(data).hexdigest(),
               data=data, timeout=120)


def main(action):
    local_paths()
    if not registered():
        if action == "status":
            return "not installed"
        require(action == "init", "Run npm run ssh-lab-b:init first")
        install()
    if action == "integration":
        return integration()
    if action == "smoke":
        return smoke()
    if action == "stop":
        stop()
        return "stopped"
    active = running()
    if action == "status":
        if not active:
            return "stopped"
        state = guest("status")
        if state == "listening":
            base.verify_file(ACTIVE, credentials(False), False)
            banner()
        return state
    leave_running = False
    try:
        binding = credentials(action == "init")
        if action == "start":
            result = start(binding)
            leave_running = True
            return result
        if action == "linux-test":
            return linux_test()
        return guest("probe")
    finally:
        if not active and not leave_running:
            stop()


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("action", choices=["init", "status", "start", "stop", "check", "linux-test", "smoke", "integration"])
    try:
        print(NAME, main(parser.parse_args().action))
    except (OSError, RuntimeError, subprocess.SubprocessError) as error:
        parser.exit(1, f"{NAME}: {error}\n")
