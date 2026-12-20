"""On-demand Windows loopback relay for WSL installations without networking."""

import os
from pathlib import Path
import socket
import subprocess
import sys
import threading
import time

import ssh_lab as lab

LEASE = lab.SSH / "relay.pid"

# Binary stream, fixed destination. The guest side runs without root privileges.
PIPE = """
import os, select, socket, sys
with socket.create_connection(("127.0.0.1", int(sys.argv[1])), timeout=5) as sock:
    sock.settimeout(None)
    while True:
        ready, _, _ = select.select([0, sock], [], [])
        if sock in ready:
            block = sock.recv(65536)
            if not block:
                break
            sys.stdout.buffer.write(block)
            sys.stdout.buffer.flush()
        if 0 in ready:
            block = os.read(0, 65536)
            if not block:
                break
            sock.sendall(block)
"""


def upload(conn, stdin):
    try:
        with stdin:
            while data := conn.recv(65536):
                stdin.write(data)
                stdin.flush()
    except OSError:
        pass


def forward(conn, slots, deliver=socket.socket.sendall, *, fixture=lab):
    try:
        with conn:
            if not fixture.registered() or not fixture.running():
                return
            with subprocess.Popen(
                [lab.WSL, "--distribution", fixture.NAME, "--user", fixture.USER, "--cd", "/",
                 "--exec", "/usr/bin/python3", "-I", "-c", PIPE, str(fixture.ADDRESS[1])],
                stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                creationflags=subprocess.CREATE_NO_WINDOW,
            ) as child:
                writer = threading.Thread(target=upload, args=(conn, child.stdin), daemon=True)
                writer.start()
                try:
                    while data := child.stdout.read1(65536):
                        deliver(conn, data)
                finally:
                    conn.shutdown(socket.SHUT_RDWR)
                    writer.join(2)
    except OSError:
        pass
    finally:
        slots.release()


def serve(fixture=lab):
    lease = fixture.SSH / "relay.pid"
    fixture.local_paths()
    lab.require(fixture.registered() and fixture.running() and fixture.guest("status") == "listening",
                "Missing local fixture")
    slots = threading.BoundedSemaphore(8)
    with socket.socket() as listener:
        listener.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
        listener.bind(fixture.ADDRESS)
        listener.listen(8)
        listener.settimeout(0.3)
        owner = str(os.getpid())
        with lease.open("x", encoding="ascii") as handle:
            handle.write(owner)
        next_check = time.monotonic() + 5
        while lease.exists() and lease.read_text(encoding="ascii") == owner:
            if time.monotonic() > next_check:
                if not fixture.registered() or not fixture.running():
                    lease.unlink(missing_ok=True)
                    return
                next_check = time.monotonic() + 5
            try:
                conn, _ = listener.accept()
            except TimeoutError:
                continue
            if slots.acquire(False):
                threading.Thread(target=forward, args=(conn, slots),
                                 kwargs={"fixture": fixture}, daemon=True).start()
            else:
                conn.close()


def start(fixture=lab):
    lease = fixture.SSH / "relay.pid"
    if lease.exists():
        return
    child = subprocess.Popen(
        [sys.executable, "-B", str(Path(__file__).resolve()), fixture.NAME],
        stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL,
        creationflags=subprocess.CREATE_NO_WINDOW | subprocess.CREATE_NEW_PROCESS_GROUP,
    )
    for _ in range(50):
        if child.poll() is not None:
            break
        if lease.exists() and lease.read_text(encoding="ascii") == str(child.pid):
            return
        time.sleep(0.1)
    raise RuntimeError("Cannot start dedicated loopback relay")


def stop(fixture=lab):
    lease = fixture.SSH / "relay.pid"
    if lease.exists():
        lab.require(lease.is_file() and lease.read_text(encoding="ascii").isdigit(),
                    "Unexpected relay marker")
        lease.unlink()
        time.sleep(0.5)


if __name__ == "__main__":
    if sys.argv[1:] == ["MemoryForge-Lab-B"]:
        import ssh_lab_b
        serve(ssh_lab_b)
    elif sys.argv[1:] in ([], [lab.NAME]):
        serve()
    else:
        raise SystemExit(2)
