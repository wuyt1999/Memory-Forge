"""Opt-in real generic worker, dedicated Lab-A loopback and synthetic data only."""
import contextlib
import json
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
import ssh_lab_scale as scale
from ssh_lab import require
from ssh_lab_direct import WORKER, restrict_sample
from ssh_lab_smoke import exchange, request


class Generic:
    def __init__(self, directory):
        self.image = directory / "worker.exe"
        shutil.copyfile(WORKER, self.image)
        require(subprocess.run([self.image, "--identity"], timeout=10).returncode == 44,
                "Build the real worker first")
        self.source = "ssh-live-" + str(uuid.uuid4())
        self.host = (lab.SSH / "known_hosts").read_text("ascii").strip().split(" ", 1)[1]
        self.public = lab.KEY.with_suffix(".pub").read_text("ascii").strip()

    @contextlib.contextmanager
    def session(self, control=None):
        plan = dict(source=self.source, revision=1, port=22222, endpoint=[0]*32,
                    key_file=True, memory_only=True, live=dict(
                        host="127.0.0.1", login="mf-test", home=None, interval=10, count=2,
                        identity="MemoryForge-Lab-A (dedicated key)", control=control))
        frame = json.dumps(plan).encode()
        with subprocess.Popen([self.image, "--stdio", "--profile-live"],
                              stdin=subprocess.PIPE, stdout=subprocess.PIPE) as child:
            timer = threading.Timer(600, child.kill)
            timer.start()
            try:
                child.stdin.write(struct.pack(">I", len(frame)) + frame)
                yield child
            finally:
                child.stdin.close()
                try:
                    child.wait(timeout=10)
                except subprocess.TimeoutExpired:
                    child.kill()
                    raise
                finally:
                    timer.cancel()
            require(child.returncode == 0, "Unclean worker exit")

    def manage(self, op, **args):
        with self.session(dict(op=op, **args)) as child:
            return request(child, "test", "disconnected", mode="sftp")["epoch"]

    def faults(self):
        with self.session() as child:
            data = request(child, "connect", mode="sftp")
            require(data["cacheMode"] == "memory" and not data["synthetic"], "Wrong route")
            with restrict_sample():
                denied = request(child, "refresh")
                require(denied["total"] == 0 and denied["skippedDirectories"], "Permission loss")
            require(request(child, "refresh")["total"] == 10, "Directory recovery")
            if lab.guest("network") == "none":
                relay.stop()
                time.sleep(1)
                failure = exchange(child, "refresh")
                require(failure["error"] and not failure["data"], "Data after disconnect")
            else:
                lab.revoke()
                require(exchange(child, "status")["phase"] == "failed", "Inactive lease")
        lab.main("start")
        print("Permission changes and interruption passed")

    def verify(self):
        with self.session(dict(op="confirm", host=lab.public_key(self.public),
                               public=self.public)) as child:
            require(exchange(child, "test", mode="sftp")["error"] == "HostVerification",
                    "Unexpected host accepted")
        epoch = self.manage("confirm", host=self.host, public=self.public)
        require(epoch and self.manage("inspect") == epoch, "Trust not restored")
        with self.session() as child:
            result = request(child, "test", "disconnected", mode="sftp")
            require(not result["synthetic"] and result["cacheMode"] == "probe", "Probe route")
        self.faults()
        scale.cycles(10, self.session)
        for count in (100, 1000, 10000):
            scale.scale(count, self.session)
        for case in ("errors", "denied", "large"):
            scale.exercise(case, self.session)
        with self.session() as child:
            request(child, "connect", mode="sftp")
            require(self.manage("revoke", epoch=epoch) is None, "Revoke failed")
            reply = exchange(child, "refresh")
            require(reply["phase"] == "failed" and not reply["data"], "Stale access")
        require(not (self.image.parent / "live-v1").exists(), "Unexpected disk cache")
        print("Trust revocation and memory-only isolation passed")


def main():
    require(lab.main("status") == "stopped", "Lab-A must initially be stopped")
    before = None
    try:
        print(lab.main("start"))
        before = lab.guest("digest")
        require(lab.guest("count") == "10 synthetic sessions", "Unexpected baseline")
        with tempfile.TemporaryDirectory(prefix="mf-generic-") as directory:
            Generic(Path(directory)).verify()
    finally:
        try:
            if before:
                require(before == lab.guest("digest"), "Baseline changed")
                print("Lab-A SHA256 unchanged", before)
        finally:
            print(lab.main("stop"))


if __name__ == "__main__":
    main()
