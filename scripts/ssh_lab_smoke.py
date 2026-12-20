"""Explicit live check of the managed WSL fixture. Never run as part of lab:stage."""

import contextlib
import json
import os
import tempfile
from unittest.mock import patch
from pathlib import Path
import struct
import subprocess
import threading
import uuid

import ssh_lab as lab
from ssh_lab import require


@contextlib.contextmanager
def disposable_profile():
    with tempfile.TemporaryDirectory(prefix="mf-cache-live-") as temp, patch.dict(
            os.environ, {"APPDATA": temp}):
        root = Path(temp) / "dev.memoryforge.sshlab"
        root.mkdir()
        yield root


def check_sftp():
    # Never pass the user or even the lab config file to OpenSSH.
    known = (lab.SSH / "known_hosts").as_posix()
    args = [lab.OPENSSH / "sftp.exe", "-S", lab.OPENSSH / "ssh.exe",
            "-F", "none", "-i", lab.KEY, "-P", "22222", "-b", "-",
            "-oIdentitiesOnly=yes", "-oIdentityAgent=none", "-oBatchMode=yes",
            "-oStrictHostKeyChecking=yes", "-oGlobalKnownHostsFile=none",
            "-oUpdateHostKeys=no", "-oPreferredAuthentications=publickey"]
    target = "mf-test@127.0.0.1"
    untrusted = subprocess.run([*args, "-oUserKnownHostsFile=none", target],
                               input=b"pwd\n", capture_output=True, timeout=20)
    require(untrusted.returncode and b"host key verification failed" in untrusted.stderr.lower(),
            "Missing host trust was not rejected")
    probe = f"/home/mf-test/.codex/sessions/.probe-{uuid.uuid4()}"
    denied = subprocess.run([*args, f'-oUserKnownHostsFile="{known}"', target],
                            input=f"mkdir {probe}\n".encode(), capture_output=True, timeout=20)
    require(denied.returncode and b"permission denied" in denied.stderr.lower()
            and probe.encode() in denied.stdout, "SFTP mkdir was not explicitly denied")
    print("Strict host verification and SFTP write denial passed")


def exchange(child, op, **kwargs):
    data = json.dumps({"op": op, **kwargs}).encode()
    child.stdin.write(struct.pack(">I", len(data)) + data)
    child.stdin.flush()
    header = child.stdout.read(4)
    require(len(header) == 4, f"Worker closed during {op}")
    size, = struct.unpack(">I", header)
    require(0 < size <= 64 * 1024 * 1024, "Invalid worker response size")
    return json.loads(child.stdout.read(size))


def request(child, op, phase="ready", **kwargs):
    result = exchange(child, op, **kwargs)
    require(result["phase"] == phase and not result["error"], f"Worker failed during {op}")
    return result["data"]


def check_worker():
    root = Path(__file__).resolve().parents[1]
    worker = root / "src-tauri/target/ssh-worker/debug/mf-ssh-lab.exe"
    require(subprocess.run([worker, "--identity"], timeout=10).returncode == 44,
            "Build the real worker with npm run ssh-lab:build first")
    with subprocess.Popen([worker, "--stdio"], stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE) as child:
        timer = threading.Timer(60, child.kill)
        timer.start()
        try:
            request(child, "connect")
            require(request(child, "refresh") == {"total": 10, "skippedDirectories": 0},
                    "Expected 10 fixtures without hidden directories")
            keys = set()
            for offset in (0, 4, 8):
                page = request(child, "page", offset=offset, limit=4)
                require(page["nextOffset"] == (offset + 4 if offset < 8 else None)
                        and not page["unavailable"], "Incomplete page")
                for item in page["items"]:
                    require(item["cwd"] == "/lab/合成项目 A" and item["editable"] is False,
                            "Unexpected fixture or writable summary")
                    keys.add(item["sessionKey"])
                    detail = request(child, "detail", key=item["sessionKey"])
                    question, answer = detail["blocks"]
                    require(question["content"] == item["displayTitle"]
                            and question["content"].startswith("WSL-A 合成会话")
                            and answer["content"].startswith("只读测试回复")
                            and all(not block["editable"] for block in detail["blocks"]),
                            "Unexpected detail or writable message")
            require(len(keys) == 10, "Duplicate or missing sessions")
            request(child, "disconnect", "disconnected")
        finally:
            child.stdin.close()
            timer.cancel()
            try:
                child.wait(timeout=5)
            except subprocess.TimeoutExpired:
                child.kill()
                raise
    require(child.returncode == 0, "Worker did not exit cleanly")
    print("Real worker passed: 3 pages, 10 distinct sessions, 20 read-only messages")


if __name__ == "__main__":
    require(lab.main("status") == "listening", "Run npm run ssh-lab:start first")
    check_sftp()
    with disposable_profile():
        check_worker()
