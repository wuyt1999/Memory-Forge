#!/bin/bash
# Invoked over WSL stdin only, never through a Windows drive mount.
set -euo pipefail
export PATH=/usr/sbin:/usr/bin:/sbin:/bin
umask 022
[[ $(id -u) == 0 && $(cat /etc/mf-lab-id) == MemoryForge-Lab-B ]]
if grep -Eq ' /mnt/[a-z] | drvfs |aname=drvfs' /proc/mounts; then
    echo 'Unexpected Windows drive mount' >&2
    exit 1
fi
dir=/etc/memory-forge-lab-b
home=/home/mf-helper
deploy=$home/.local/share/memory-forge/helper
sessions=$home/.codex/sessions
day=$sessions/2026/02/01
pidfile=/run/memory-forge-lab-b.pid
config=$dir/sshd_config

configuration() {
    cat <<CONF
AddressFamily inet
ListenAddress 127.0.0.1
Port 22223
HostKey $dir/host
PidFile $pidfile
AllowUsers mf-helper
AuthorizedKeysFile $dir/authorized_keys
AuthenticationMethods publickey
PubkeyAuthentication yes
PasswordAuthentication no
KbdInteractiveAuthentication no
PermitRootLogin no
UsePAM no
PermitTTY no
PermitUserRC no
PermitUserEnvironment no
DisableForwarding yes
PermitTunnel no
Subsystem sftp /usr/lib/openssh/sftp-server -R
ForceCommand $dir/gate
CONF
}

gate() {
    cat <<'GATE'
#!/bin/sh
set -eu
case "${SSH_ORIGINAL_COMMAND:-}" in
    '/usr/lib/openssh/sftp-server -R') exec /usr/lib/openssh/sftp-server -R ;;
    mf-lab-check) printf '%s\n' 'MemoryForge-Lab-B' ;;
    *) exit 126 ;;
esac
GATE
}

helper_gate() {
    cat <<'HELPER_GATE_END'
# HELPER_GATE_SOURCE
HELPER_GATE_END
}

fixtures() {
    for i in {01..10}; do
        id="bbbbbbbb-0000-4000-8000-0000000000$i"
        ts="2026-02-01T12:$i:00Z"
        file="$day/rollout-2026-02-01T12-$i-00-$id.jsonl"
        cat > "$file" <<JSON
{"type":"session_meta","timestamp":"$ts","payload":{"id":"$id","cwd":"/lab/合成项目 B","timestamp":"$ts"}}
{"type":"response_item","timestamp":"$ts","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"WSL-B 合成会话 $i 🌿"}]}}
{"type":"response_item","timestamp":"$ts","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"Lab-B 只读测试回复 $i"}]}}
JSON
    done
    sha256sum "$day"/*.jsonl > "$dir/fixtures.sha256"
}

status() {
    if [[ -s $pidfile ]]; then
        pid=$(cat "$pidfile")
        if [[ $pid =~ ^[1-9][0-9]*$ && -e /proc/$pid/exe ]]; then
            [[ $(readlink "/proc/$pid/exe") == /usr/sbin/sshd ]]
            grep -aqF "$config" "/proc/$pid/cmdline"
            grep -Eq ' 0100007F:56CF [0-9A-F:]+ 0A ' /proc/net/tcp
            echo listening
            return
        fi
    fi
    echo idle
}

case "$1" in
    check) exit 0 ;;
    network) wslinfo --networking-mode ;;
    status) status ;;
    enable)
        [[ $(status) == idle && -f $dir/gate && ! -L $dir/gate ]]
        if ! helper_gate | cmp -s - "$dir/gate"; then
            gate | cmp -s - "$dir/gate"
            tmp=$(mktemp "$dir/gate.XXXXXXXX")
            helper_gate > "$tmp"
            chmod 0755 "$tmp"
            mv -T "$tmp" "$dir/gate"
        fi
        ;;
    deployed)
        runuser -u mf-helper -- /usr/bin/python3 -I - "$deploy" <<'PY'
import hashlib, os, pathlib, stat, sys
root = pathlib.Path(sys.argv[1])
folder = root / "versions/0.1.0"
for path in (root, folder.parent, folder):
    m = path.lstat()
    if not stat.S_ISDIR(m.st_mode) or m.st_uid != os.getuid() or stat.S_IMODE(m.st_mode) != 0o700:
        raise RuntimeError("Unexpected deployment directory")
if {p.name for p in folder.iterdir()} != {"active", "mf-helper"}:
    raise RuntimeError("Unexpected deployment artifacts")
for name, mode in (("active", 0o600), ("mf-helper", 0o700)):
    m = (folder / name).lstat()
    if (not stat.S_ISREG(m.st_mode) or m.st_nlink != 1 or m.st_uid != os.getuid()
            or stat.S_IMODE(m.st_mode) != mode):
        raise RuntimeError("Unexpected deployment permissions")
digest = hashlib.sha256((folder / "mf-helper").read_bytes()).hexdigest()
if digest != (folder / "active").read_text(encoding="ascii"):
    raise RuntimeError("Unexpected active digest")
print(digest, m.st_ino, m.st_mtime_ns)
PY
        ;;
    rss)
        pid=$(pgrep -u mf-helper -f '^mf-helper --stdio ')
        [[ $pid =~ ^[0-9]+$ ]]
        awk '/^VmRSS:/{print $2}' "/proc/$pid/status"
        ;;
    drained)
        for i in {1..50}; do
            if pgrep -u mf-helper -f '^mf-helper --stdio ' >/dev/null; then
                :
            elif [[ $? == 1 ]]; then
                echo drained
                exit 0
            else
                exit 1
            fi
            sleep 0.1
        done
        exit 1
        ;;
    init|verify)
        [[ $2 =~ ^ssh-ed25519\ [A-Za-z0-9+/]{68}$ ]]
        if [[ $1 == init && ! -e $dir ]]; then
            [[ ! -e $home && ! -L $home && ! -L $dir ]]
            if id mf-helper &>/dev/null; then exit 1; fi
            install -d -m 0755 "$dir" "$day" "$deploy"
            useradd -M -d "$home" -s /bin/sh -p '*' mf-helper
            chown mf-helper:mf-helper "$deploy"
            chmod 0700 "$deploy"
            ssh-keygen -q -t ed25519 -N '' -f "$dir/host"
            printf 'restrict %s\n' "$2" > "$dir/authorized_keys"
            configuration > "$config"
            gate > "$dir/gate"
            chmod 0755 "$dir/gate"
            fixtures
        fi
        [[ $(cat "$dir/authorized_keys") == "restrict $2" ]]
        [[ $(stat -c '%U:%a' "$deploy") == mf-helper:700 && ! -L $deploy ]]
        [[ $(stat -c '%U:%a' "$home") == root:755 ]]
        configuration | cmp -s - "$config"
        gate | cmp -s - "$dir/gate" || helper_gate | cmp -s - "$dir/gate"
        install -d -m 0755 /run/sshd
        /usr/sbin/sshd -t -f "$config"
        sha256sum --check --status "$dir/fixtures.sha256"
        ssh-keygen -y -f "$dir/host"
        ;;
    probe)
        sha256sum --check --status "$dir/fixtures.sha256"
        runuser -u mf-helper -- /usr/bin/python3 -I - "$home" "$deploy" <<'PY'
import json, os, pathlib, subprocess, sys, tempfile
home, deploy = map(pathlib.Path, sys.argv[1:])
sessions = home / ".codex/sessions"
files = list(sessions.rglob("*.jsonl"))
if os.geteuid() == 0 or len(files) != 10:
    raise RuntimeError("Unexpected fixture identity or count")
for p in (home, home / ".codex", sessions, *sessions.rglob("*")):
    if p.is_symlink() or p.stat().st_uid != 0 or os.access(p, os.W_OK):
        raise RuntimeError("Writable fixture")
for p in files:
    rows = [json.loads(line) for line in p.read_text(encoding="utf8").splitlines()]
    if len(rows) != 3 or rows[0]["payload"]["cwd"] != "/lab/合成项目 B":
        raise RuntimeError("Unexpected projection")
with tempfile.TemporaryDirectory(dir=deploy) as tmp:
    probe = pathlib.Path(tmp) / "check"
    probe.write_bytes(b"#!/bin/sh\nexit 0\n")
    probe.chmod(0o700)
    subprocess.run([probe], check=True, timeout=5)
print("10 synthetic sessions readable and protected; deployment write + execution passed")
PY
        ;;
    start)
        [[ $(status) == idle ]]
        /usr/sbin/sshd -f "$config" -E /var/log/memory-forge-lab-b.log
        ;;
    *) exit 2 ;;
esac
