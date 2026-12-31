"""Explicit, synthetic SSH transaction test only. Temporary key, pinned host, isolated Linux session."""

import os
import sys
import tempfile
import threading
import socket
import subprocess as sp
import json
import struct
import shutil
import uuid
import hashlib
import time
import contextlib
from pathlib import Path
from ssh_lab_relay import forward
import ssh_lab_b as lab

HERE = Path(__file__).resolve().parent
binary = lab.REPO / "src-tauri/target/ssh-worker/debug/mf-ssh-lab.exe"
guest = (HERE / "ssh_lab_transaction_guest.py").read_text(encoding="utf-8")


class Fixture:
    NAME = lab.NAME
    USER = lab.USER
    registered = staticmethod(lab.registered)
    running = staticmethod(lab.running)


def frame(data):
    raw = json.dumps(data).encode()
    return struct.pack(">I", len(raw)) + raw


def serve(listener):
    slots = threading.BoundedSemaphore(4)
    while True:
        try:
            conn, _ = listener.accept()
        except OSError:
            return
        slots.acquire()
        threading.Thread(
            target=forward, args=(conn, slots), kwargs={"fixture": Fixture}, daemon=True
        ).start()


@contextlib.contextmanager
def client(context, control=None):
    source, port, home, key, image, tmp = context
    plan = dict(
        source=source,
        port=port,
        revision=1,
        endpoint=list(
            hashlib.sha256(("127.0.0.1\0mf-helper\0" + home + "\0").encode()).digest()
        ),
        key_file=True,
        memory_only=True,
        live=dict(
            host="127.0.0.1",
            login="mf-helper",
            identity=str(key),
            home=home,
            control=control,
            interval=None,
            count=None,
        ),
    )
    with sp.Popen(
        [image, "--stdio", "--profile-live"],
        env=dict(os.environ, USERPROFILE=str(tmp)),
        stdin=sp.PIPE,
        stdout=sp.PIPE,
        stderr=sp.DEVNULL,
    ) as worker:
        worker.stdin.write(frame(plan))

        def call(op, expect=None, **kw):
            tick = time.monotonic()
            worker.stdin.write(frame(dict(op=op, **kw)))
            worker.stdin.flush()
            size = int.from_bytes(worker.stdout.read(4), "big")
            assert 0 < size < 4000000, op
            reply = json.loads(worker.stdout.read(size))
            print(
                op, reply["error"], round((time.monotonic() - tick) * 1000), flush=True
            )
            assert reply["error"] == expect, op
            return reply["data"]

        timer = threading.Timer(90, worker.kill)
        timer.start()
        try:
            yield call
        finally:
            worker.stdin.close()
            worker.wait(timeout=8)
            timer.cancel()


def roundtrip():
    with (
        tempfile.TemporaryDirectory(prefix="mf-e2e-") as name,
        socket.socket() as listener,
    ):
        tmp = Path(name)
        image = tmp / "worker.exe"
        shutil.copyfile(binary, image)
        source = "ssh-live-" + str(uuid.uuid4())
        key = tmp / "id_ed25519"
        sp.run(
            [
                str(Path(os.environ["SystemRoot"]) / "System32/OpenSSH/ssh-keygen.exe"),
                "-q",
                "-t",
                "ed25519",
                "-N",
                "",
                "-f",
                str(key),
            ],
            check=True,
        )
        pub = " ".join(key.with_suffix(".pub").read_text().split()[:2])
        listener.bind(("127.0.0.1", 0))
        listener.listen(4)
        port = listener.getsockname()[1]
        with sp.Popen(
            [
                lab.WSL,
                "-d",
                Fixture.NAME,
                "-u",
                "root",
                "--cd",
                "/tmp",
                "--exec",
                "/usr/bin/python3",
                "-I",
                "-B",
                "-c",
                guest,
            ],
            stdin=sp.PIPE,
            stdout=sp.PIPE,
            stderr=sp.PIPE,
        ) as daemon:
            try:
                daemon.stdin.write((pub + "\n").encode())
                daemon.stdin.flush()
                line = daemon.stdout.readline()
                if not line:
                    raise RuntimeError(
                        "Lab-B failed to initialize the isolated endpoint"
                    )
                inner, home, host, initial = json.loads(line)
                Fixture.ADDRESS = ("127.0.0.1", inner)
                threading.Thread(target=serve, args=(listener,), daemon=True).start()
                context = (source, port, home, key, image, tmp)
                with client(
                    context,
                    dict(
                        op="confirm",
                        host=host,
                        public=key.with_suffix(".pub").read_text().strip(),
                    ),
                ) as call:
                    assert call("test", mode="sftp")["epoch"]
                with client(context) as call:
                    call("connect", mode="sftp")
                    assert call("refreshTitles")["titled"]
                    row, packed = call("page", offset=0, limit=2)["items"]
                    assert packed["sourceLabel"] == "Zstd"
                    page = call(
                        "window", key=packed["sessionKey"], page=0, search=False
                    )
                    assert page["detail"]["blocks"][0]["content"] == "compressed"
                    compressed = call("inspect", key=packed["sessionKey"])
                    assert len(compressed["digest"]) == 64 and compressed["backups"] == []
                    assert row["displayTitle"] == "Example title"
                    k = row["sessionKey"]
                    assert call("window", key=k, page=0, search=False)["more"]
                    assert (
                        call("window", key=k, page=1, search=False)["detail"]["blocks"][
                            -1
                        ]["content"]
                        == "last"
                    )
                    assert call("inspect", key=k)["digest"] == initial
                    change = dict(
                        key=k,
                        digest=initial,
                        role="assistant",
                        old="last",
                        text="after 修改",
                    )
                    call("edit", expect="Changed", **dict(change, digest="1" * 64))
                    call("inspect", key=k)
                    updated = call("edit", **dict(change, digest=None))
                    assert updated["revision"]["before"] == initial
                    assert updated["backups"] == [initial]
                    # P7.5 keeps the original browsing connection and cursor scope.
                    assert call("window", key=k, page=0, search=False)["more"]
                    detail = call("window", key=k, page=1, search=False)["detail"]
                    assert detail["blocks"][-1]["content"] == "after 修改"
                    print("Read edited conversation without refreshing the listing")
                    daemon.stdin.write(b"age\n")
                    daemon.stdin.flush()
                    assert (
                        daemon.stdout.readline().decode().strip() == updated["digest"]
                    )
                    call("refresh")
                    assert (
                        call("page", offset=0, limit=2)["items"][0]["sessionKey"] == k
                    )
                    call("window", key=k, page=0, search=False)
                    assert (
                        call("window", key=k, page=1, search=False)["detail"]["blocks"][
                            -1
                        ]["content"]
                        == "after 修改"
                    )
                    assert call("inspect", key=k) == {
                        field: updated[field] for field in ("digest", "backups")
                    }
                    restored = call(
                        "restore", key=k, digest=updated["digest"], backup=initial
                    )
                    assert restored["digest"] == initial
                    daemon.stdin.write(b"verify\n")
                    daemon.stdin.flush()
                    assert daemon.stdout.readline().decode().strip() == initial
                    print("Restored original SHA-256")
                    call("disconnect")
            finally:
                daemon.stdin.close()
                assert daemon.wait(timeout=10) == 0
    print("SSH fixture closed")


def main():
    if not __debug__ or sys.argv[1:] != ["--lab-b"]:
        raise SystemExit(
            "Run the explicit Lab-B test with --lab-b and assertions enabled"
        )
    lab.local_paths()
    assert binary.is_file() and lab.registered() and not lab.running()
    assert not lab.ACTIVE.exists() and not (lab.SSH / "relay.pid").exists()
    try:
        tests = (HERE / "test_remote_transaction.py").read_text(encoding="utf-8")
        remote = lab.REPO / "src-tauri/crates/ssh-transport/src/remote"
        program = b"\n".join((remote / name).read_bytes()
                              for name in ("projections.py", "release.py", "packed.py", "recompact.py", "turns.py", "inspect.py"))
        sp.run(
            [
                lab.WSL,
                "-d",
                lab.NAME,
                "-u",
                lab.USER,
                "--cd",
                "/tmp",
                "--exec",
                "/usr/bin/python3",
                "-I",
                "-B",
                "-c",
                "assert open('/etc/mf-lab-id').read().strip()=='MemoryForge-Lab-B'\n"
                + tests,
            ],
            input=program,
            check=True,
            timeout=60,
        )
        roundtrip()
    finally:
        if lab.running():
            lab.stop()


if __name__ == "__main__":
    main()
