"""Temporary loopback sshd for the Lab-B transaction test. Executed via WSL stdin control."""

import os
import tempfile
import subprocess as sp
import sys
import time
import pwd
import socket
import json
import hashlib
from pathlib import Path

if not __debug__ or __name__ != "__main__":
    raise SystemExit("Lab-B only")
assert (
    __debug__
    and os.getuid() == 0
    and Path("/etc/mf-lab-id").read_text().strip() == "MemoryForge-Lab-B"
)
user = "mf-helper"
uid = pwd.getpwnam(user).pw_uid
gid = pwd.getpwnam(user).pw_gid
public = sys.stdin.readline().strip()
assert public.startswith("ssh-ed25519 ") and len(public.split()) == 2
with tempfile.TemporaryDirectory(prefix="mf-contract-", dir="/run") as tmp:
    base = Path(tmp)
    base.chmod(0o755)
    key = base / "host"
    sp.run(["ssh-keygen", "-q", "-t", "ed25519", "-N", "", "-f", str(key)], check=True)
    (base / "authorized").write_text("restrict " + public + "\n")
    (base / "authorized").chmod(0o644)
    home = base / "data"
    home.mkdir()
    sessions = home / "sessions"
    sessions.mkdir()
    tid = "11111111-2222-4333-8444-555555555555"
    f = sessions / f"rollout-2026-01-01T00-00-00-{tid}.jsonl"
    f.write_bytes(
        json.dumps(dict(type="session_meta", payload=dict(id=tid, cwd="/workspace/example"))).encode()
        + b'\n{"payload":{"type":"user_message","message":"before"}}\n'
        + b'{"payload":{"type":"test","padding":"'
        + b"x" * 600000
        + b'"}}\n{"payload":{"type":"agent_message","message":"last"}}\n'
    )
    (home / "session_index.jsonl").write_text(
        json.dumps(dict(id=tid, thread_name="Example title")) + "\n"
    )
    # Synthetic Zstandard frame with a single user message "compressed".
    packed = sessions / "packed.jsonl.zst"
    packed.write_bytes(
        bytes.fromhex(
            "28b52ffd2080ed020012461317a0b539d41bfc2624f76fb3df5329fc0f7b670c6ac81801c25a35fe9df220acb5d480fb7d88e40f94b0568d9737124206045b6a6ce065ada6a8b29a4381e4b2a577f8100254fc7eadcee4a80a04002d5253c856a9b88e58730f"
        )
    )
    for path in [home, sessions, f, packed, home / "session_index.jsonl"]:
        os.chown(path, uid, gid)
        path.chmod(0o700 if path.is_dir() else 0o600)
    # Keep the database checks in the unprivileged fixture account. Root must
    # not open a database or WAL sidecar writable by the SSH test account.
    def check_history(action):
        sp.run([sys.executable, "-I", "-B", "-c", """
import sqlite3, sys, json
from pathlib import Path
home = Path(sys.argv[1])
action = sys.argv[2]
tid = sys.argv[3]
size = Path(sys.argv[4]).stat().st_size
db = sqlite3.connect(home / "thread_history_1.sqlite")
if action == "init":
    db.executescript('''
        PRAGMA journal_mode=WAL;
        CREATE TABLE thread_items(thread_id,turn_id,item_id,rollout_ordinal,item_type,item_json);
        CREATE TABLE thread_turns(thread_id,rollout_byte_offset,rollout_end_byte_offset);
        CREATE TABLE thread_history_projection_state(thread_id,next_rollout_byte_offset);
    ''')
    db.execute("INSERT INTO thread_items VALUES (?,'turn','answer',3,'agentMessage',?)",
               (tid, json.dumps(dict(type="agentMessage", text="last"))))
    db.execute("INSERT INTO thread_turns VALUES (?,0,?)", (tid, size))
    db.execute("INSERT INTO thread_history_projection_state VALUES (?,?)", (tid, size))
    db.commit()
expected = "after 修改" if action == "age" else "last"
assert json.loads(db.execute("SELECT item_json FROM thread_items").fetchone()[0])["text"] == expected
assert db.execute("SELECT rollout_end_byte_offset FROM thread_turns").fetchone()[0] == size
assert db.execute("SELECT next_rollout_byte_offset FROM thread_history_projection_state").fetchone()[0] == size
assert db.execute("PRAGMA integrity_check").fetchone() == ("ok",)
db.close()
""", str(home), action, tid, str(f)], user=uid, group=gid, extra_groups=[], check=True, timeout=8)

    check_history("init")
    stamp = time.time() - 100
    os.utime(f, (stamp, stamp))
    os.utime(packed, (stamp - 10, stamp - 10))
    initial = hashlib.sha256(f.read_bytes()).hexdigest()
    with socket.socket() as s:
        s.bind(("127.0.0.1", 0))
        port = s.getsockname()[1]
    conf = base / "sshd"
    conf.write_text(f"""ListenAddress 127.0.0.1
Port {port}
HostKey {key}
PidFile {base}/pid
AllowUsers mf-helper
AuthorizedKeysFile {base}/authorized
AuthenticationMethods publickey
PasswordAuthentication no
KbdInteractiveAuthentication no
PermitRootLogin no
PermitUserRC no
PermitTTY no
DisableForwarding yes
Subsystem sftp internal-sftp -R
""")
    runtime = Path("/run/sshd")
    made = not runtime.exists()
    if made:
        runtime.mkdir(mode=0o755)
    try:
        with sp.Popen(
            ["/usr/sbin/sshd", "-D", "-e", "-f", str(conf)],
            stdin=sp.DEVNULL,
            stdout=sp.DEVNULL,
        ) as sshd:
            try:
                time.sleep(0.2)
                assert sshd.poll() is None
                print(
                    json.dumps(
                        [
                            port,
                            str(home),
                            " ".join((base / "host.pub").read_text().split()[:2]),
                            initial,
                        ]
                    ),
                    flush=True,
                )
                for cmd in sys.stdin:
                    check_history(cmd.strip())
                    if cmd.strip() == "age":
                        os.utime(f, (stamp, stamp))
                    print(hashlib.sha256(f.read_bytes()).hexdigest(), flush=True)
            finally:
                sshd.terminate()
                sshd.wait(timeout=5)
    finally:
        if made:
            runtime.rmdir()
