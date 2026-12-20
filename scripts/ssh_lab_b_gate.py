#!/usr/bin/python3 -I
"""Fixed Lab-B entrypoint. No paths, arguments or executable digests from SSH."""
import fcntl
import hashlib
import os
import platform
import signal
import stat
import struct
import sys
import tempfile
from pathlib import Path

HOME = Path("/home/mf-helper")
DEPLOY = HOME / ".local/share/memory-forge/helper"
IMAGE = "68814aa07e86e138e8d93fca4e24c012602d1af718e105fea86e49da1c3f9553"
SIZE = 1129368
MARK = IMAGE.encode("ascii")
BINARY = "mf-helper"


def require(ok):
    if not ok:
        raise ValueError("Lab-B policy")


def private_dir(path):
    fd = os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    info = os.fstat(fd)
    require(info.st_uid == os.getuid() and stat.S_IMODE(info.st_mode) == 0o700)
    os.fchdir(fd)
    return fd


def checked(name, active=False):
    try:
        fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    except FileNotFoundError:
        return None
    with os.fdopen(fd, "rb") as source:
        info = os.fstat(fd)
        require(stat.S_ISREG(info.st_mode) and info.st_nlink == 1 and info.st_uid == os.getuid())
        require(stat.S_IMODE(info.st_mode) == (0o600 if active else 0o700))
        data = source.read((len(MARK) if active else SIZE) + 1)
        require(data == MARK if active else len(data) == SIZE and hashlib.sha256(data).hexdigest() == IMAGE)
        return data


def publish(name, dest):
    # Same directory, no overwrite. A collision must not redirect the install.
    os.link(name, dest, follow_symlinks=False)
    os.unlink(name)


def communicate(root):
    fcntl.flock(root, fcntl.LOCK_EX | fcntl.LOCK_NB)
    for name in ("versions", "0.1.0"):
        try:
            os.mkdir(name, 0o700)
        except FileExistsError:
            pass
        release = private_dir(name)
    stdin, stdout = sys.stdin.buffer, sys.stdout.buffer
    staged = None
    try:
        while True:
            signal.alarm(90)
            op = stdin.read(1)
            if op in (b"", b"Q"):
                return
            if op == b"S":
                reply = b"1" if checked("active", True) else b"0"
            elif op == b"R":
                data = checked(BINARY) or b""
                reply = struct.pack(">I", len(data)) + data
            elif op == b"T":
                require(staged is None and checked(BINARY) is None)
                data = stdin.read(SIZE)
                require(len(data) == SIZE and hashlib.sha256(data).hexdigest() == IMAGE)
                with tempfile.NamedTemporaryFile(dir=".", delete=False) as tmp:
                    staged = Path(tmp.name).name
                    tmp.write(data)
                    tmp.flush()
                    os.fchmod(tmp.fileno(), 0o700)
                    os.fsync(tmp.fileno())
                reply = checked(staged)
            elif op == b"P":
                require(staged and checked(staged))
                publish(staged, BINARY)
                staged = None
                os.fsync(release)
                reply = b"+"
            elif op == b"C":
                require(checked(BINARY) and not checked("active", True))
                with tempfile.NamedTemporaryFile(dir=".", delete=False) as tmp:
                    staged = Path(tmp.name).name
                    tmp.write(MARK)
                    tmp.flush()
                    os.fsync(tmp.fileno())
                publish(staged, "active")
                staged = None
                os.fsync(release)
                reply = b"+"
            else:
                raise ValueError("Unknown operation")
            stdout.write(reply)
            stdout.flush()
    finally:
        if staged:
            Path(staged).unlink(missing_ok=True)


def run(trial):
    private_dir("versions")
    private_dir("0.1.0")
    if not trial:
        require(checked("active", True))
    # Validate and execute the same open file, even if the pathname changes.
    fd = os.open(BINARY, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    info = os.fstat(fd)
    require(stat.S_ISREG(info.st_mode) and info.st_uid == os.getuid() and info.st_nlink == 1)
    require(stat.S_IMODE(info.st_mode) == 0o700 and info.st_size == SIZE)
    with os.fdopen(fd, "rb", closefd=False) as source:
        require(hashlib.sha256(source.read(SIZE + 1)).hexdigest() == IMAGE)
    os.execve(fd, [BINARY, "--stdio", str(HOME / ".codex/sessions")], {"LANG": "C.UTF-8"})


def main():
    command = os.environ.get("SSH_ORIGINAL_COMMAND")
    if command == "/usr/lib/openssh/sftp-server -R":
        os.execv("/usr/lib/openssh/sftp-server", ["sftp-server", "-R"])
    if command == "mf-lab-check":
        print("MemoryForge-Lab-B")
        return
    require(command in ("mf-control", "mf-trial", "mf-run"))
    require(platform.machine() == "x86_64" and os.getuid() != 0)
    os.umask(0o077)
    root = private_dir(DEPLOY)
    if command == "mf-control":
        communicate(root)
    else:
        run(command == "mf-trial")


if __name__ == "__main__":
    try:
        main()
    except (ValueError, OSError):
        sys.exit(126)
