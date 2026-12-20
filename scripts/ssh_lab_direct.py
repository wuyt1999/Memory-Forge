"""Opt-in live checks. Managed Lab-A only, never invoked by the offline stage."""
import contextlib
import hashlib
import json
import os
from pathlib import Path
import shutil
import struct
import subprocess
import tempfile
import threading
import time
import uuid

import ssh_lab as lab
import ssh_lab_relay as relay
from ssh_lab import require
from ssh_lab_smoke import exchange, request

ROOT = Path(__file__).resolve().parents[1]
WORKER = ROOT / "src-tauri/target/ssh-worker/debug/mf-ssh-lab.exe"


@contextlib.contextmanager
def worker(image, local=None):
    env = os.environ.copy()
    if local:
        env["LOCALAPPDATA"] = str(local)
    with subprocess.Popen([image, "--stdio", "--direct-lab-a"], env=env,
                          stdin=subprocess.PIPE, stdout=subprocess.PIPE) as child:
        timer = threading.Timer(45, child.kill)
        timer.start()
        try:
            digest = hashlib.sha256(b"127.0.0.1\0mf-test\0/home/mf-test/.codex\0").digest()
            data = json.dumps(dict(source="ssh-direct-" + str(uuid.uuid4()), revision=1,
                                   endpoint=list(digest), port=22222, key_file=True,
                                   memory_only=True)).encode()
            child.stdin.write(struct.pack(">I", len(data)) + data)
            yield child
        finally:
            child.stdin.close()
            try:
                child.wait(timeout=8)
            except subprocess.TimeoutExpired:
                child.kill()
                raise
            finally:
                timer.cancel()
        require(child.returncode == 0, "Worker cleanup failed")


def rejected_keys(image, local):
    # A new disposable identity, never a copy of the lab or user's private key.
    home = local / "MemoryForge-Lab"
    home.mkdir(parents=True)
    ssh = home / "ssh"
    key = ssh / "keys/mf-lab-a"
    lab.ensure_key(True, ssh, key, "memory-forge-lab-a")
    public = key.with_suffix(".pub")
    config = ssh / "config"
    config.write_bytes(b"# unused\n")
    pin = ssh / "known_hosts"
    marker = ssh / "active.sha256"
    def bind():
        marker.write_bytes("".join(hashlib.sha256(p.read_bytes()).hexdigest() + "\n"
                                   for p in (config, pin, public)).encode())
    fake = local / "fake-host"
    lab.ensure_key(True, fake, fake / "keys/host", "synthetic-wrong-host")
    wrong = lab.public_key((fake / "keys/host.pub").read_text(encoding="ascii"))
    pin.write_bytes(f"[127.0.0.1]:22222 {wrong}\n".encode())
    bind()
    with worker(image, local) as child:
        result = exchange(child, "test", mode="sftp")
        require(result["error"] in ("HostKeyChanged", "HostVerification", "HostUnknown")
                and not result["data"], f"Wrong host key result: {result['error']}")
    pin.write_bytes((lab.SSH / "known_hosts").read_bytes())
    with worker(image, local) as child:
        require(exchange(child, "test", mode="sftp")["error"] == "HostVerification",
                "Changed trust file accepted")
    bind()
    with worker(image, local) as child:
        require(exchange(child, "test", mode="sftp")["error"] == "Authentication",
                "Wrong client key not rejected")
    print("Wrong host, changed pin and wrong client identity rejected")


@contextlib.contextmanager
def restrict_sample():
    script = Path(lab.__file__).with_suffix(".sh").read_text(encoding="utf-8")
    args = [lab.WSL, "--distribution", lab.NAME, "--user", "root", "--cd", "/",
            "--exec", "/bin/bash", "-c", script, "lab", "lock-sample"]
    with subprocess.Popen(args, stdin=subprocess.PIPE, stdout=subprocess.PIPE,
                          stderr=subprocess.PIPE) as guard:
        try:
            require(guard.stdout.readline().strip() == b"locked", "Sample lock unavailable")
            yield
        finally:
            guard.stdin.close()
            require(guard.wait(timeout=10) == 0, "Sample permissions not restored")


def faults(image):
    with worker(image) as child:
        route = request(child, "connect", mode="sftp")
        require(route["cacheMode"] == "memory" and not route["synthetic"], "Wrong route")
        require(request(child, "refresh")["total"] == 10, "Unexpected baseline")
        with restrict_sample():
            limited = request(child, "refresh")
            require(limited["total"] == 0 and limited["skippedDirectories"], "Permission loss ignored")
        require(request(child, "refresh")["total"] == 10, "Permission recovery failed")
        if lab.guest("network") == "none":
            relay.stop()
            time.sleep(1)
            reply = exchange(child, "refresh")
            require(reply["error"] and not reply["data"], "Broken transport returned data")
        else:
            lab.revoke()
            reply = exchange(child, "status")
            require(reply["phase"] == "failed", "Revocation ignored")
    lab.main("start")
    with worker(image) as child:
        request(child, "connect", mode="sftp")
        require(request(child, "refresh")["total"] == 10, "Reconnect failed")
        request(child, "disconnect", "disconnected")
    require(not (image.parent / "lab-direct-v1").exists(), "Memory mode touched cache")
    print("Permission change, recovery, transport interruption and reconnect passed")


def main():
    require(lab.main("status") == "stopped", "Lab-A must initially be stopped")
    before = None
    try:
        print(lab.main("start"))
        before = lab.guest("digest")
        require(lab.guest("count") == "10 synthetic sessions", "Unexpected fixture")
        result = subprocess.run(["node", "scripts/lab.mjs", "test:ssh-direct-live"], cwd=ROOT,
                                stdout=subprocess.PIPE, timeout=900)
        print(result.stdout.decode("utf-8", "replace"))
        require(result.returncode == 0 and b"managed_dynamic_live ... ok" in result.stdout,
                "Live desktop test failed or skipped")
        with tempfile.TemporaryDirectory(prefix="mf-direct-") as temp:
            image = Path(temp) / "worker.exe"
            shutil.copyfile(WORKER, image)
            rejected_keys(image, Path(temp) / "fixture")
            faults(image)
    finally:
        try:
            if before:
                require(before == lab.guest("digest"), "Fixture hash changed")
                print("Lab-A sample SHA256 unchanged", before)
        finally:
            print(lab.main("stop"))


if __name__ == "__main__":
    main()
