#!/bin/bash
# Read by ssh_lab.py over stdin, never via a Windows drive mount.
set -euo pipefail
umask 022
export PATH=/usr/sbin:/usr/bin:/sbin:/bin
[[ $(id -u) == 0 && $(cat /etc/mf-lab-id) == MemoryForge-Lab-A ]]
if grep -Eq ' /mnt/[a-z] | drvfs |aname=drvfs' /proc/mounts; then
    echo 'Unexpected host mount' >&2
    exit 1
fi

dir=/etc/memory-forge-lab
jail=/srv/memory-forge-lab
day=$jail/home/mf-test/.codex/sessions/2026/01/01
pidfile=/run/memory-forge-lab.pid
config=$dir/sshd_config

write_config() {
    cat <<CONF
AddressFamily inet
ListenAddress 127.0.0.1
Port 22222
HostKey $dir/host
PidFile $pidfile
AllowUsers mf-test
AuthorizedKeysFile $dir/authorized_keys
AuthenticationMethods publickey
PubkeyAuthentication yes
PasswordAuthentication no
KbdInteractiveAuthentication no
PermitRootLogin no
UsePAM no
PermitTTY no
PermitUserRC no
DisableForwarding yes
PermitTunnel no
ChrootDirectory $jail
Subsystem sftp internal-sftp
ForceCommand internal-sftp -R
CONF
}

seed() {
    install -d -m 0755 "$day"
    for i in {01..10}; do
        local id="aaaaaaaa-0000-4000-8000-0000000000$i"
        local ts="2026-01-01T12:$i:00Z"
        local file="$day/rollout-2026-01-01T12-$i-00-$id.jsonl"
        local tmp
        tmp=$(mktemp "$day/.seed.XXXXXXXX")
        cat > "$tmp" <<JSON
{"type":"session_meta","timestamp":"$ts","payload":{"id":"$id","cwd":"/lab/合成项目 A","timestamp":"$ts"}}
{"type":"response_item","timestamp":"$ts","payload":{"type":"message","role":"user","content":[{"type":"input_text","text":"WSL-A 合成会话 $i 🌱"}]}}
{"type":"response_item","timestamp":"$ts","payload":{"type":"message","role":"assistant","content":[{"type":"output_text","text":"只读测试回复 $i"}]}}
JSON
        chmod 0644 "$tmp"
        mv -T "$tmp" "$file"
    done
}

status() {
    if [[ -s $pidfile ]]; then
        local pid
        pid=$(cat "$pidfile")
        if [[ $pid =~ ^[1-9][0-9]*$ && -e /proc/$pid/exe ]]; then
            [[ $(readlink "/proc/$pid/exe") == /usr/sbin/sshd ]]
            grep -aqF "$config" "/proc/$pid/cmdline"
            grep -Eq ' 0100007F:56CE [0-9A-F:]+ 0A ' /proc/net/tcp
            echo listening
            return
        fi
    fi
    echo idle
}

case "$1" in
    network) wslinfo --networking-mode ;;
    check) exit 0 ;;
    lock-sample)
        [[ -d $day && ! -L $day && $(stat -c %a "$day") == 755 ]]
        trap 'chmod 0755 "$day"' EXIT
        chmod 0700 "$day"
        echo locked
        read -rt 45 _ || true
        ;;
    digest)
        cd "$jail/home/mf-test/.codex/sessions"
        find . -type f -print0 | sort -z | xargs -0 -r sha256sum | sha256sum | cut -d' ' -f1
        ;;
    status) status ;;
    init|verify)
        [[ $2 =~ ^ssh-ed25519\ [A-Za-z0-9+/]{68}$ ]]
        if [[ $1 == init && ! -e $dir ]]; then
            if id mf-test &>/dev/null || [[ -e $jail ]]; then
                echo 'Refusing existing account or jail' >&2
                exit 1
            fi
            install -d -m 0755 "$dir"
            useradd -M -d /home/mf-test -s /usr/sbin/nologin -p '*' mf-test
            ssh-keygen -q -t ed25519 -N '' -f "$dir/host"
            printf 'restrict %s\n' "$2" > "$dir/authorized_keys"
            write_config > "$config"
            seed
        fi
        [[ $(cat "$dir/authorized_keys") == "restrict $2" ]]
        install -d -m 0755 /run/sshd
        write_config | cmp -s - "$config" || { echo 'Unexpected sshd config' >&2; exit 1; }
        /usr/sbin/sshd -t -f "$config"
        ssh-keygen -y -f "$dir/host"
        ;;
    seed) seed ;;
    count) find "$day" -type f -name 'rollout-*.jsonl' | wc -l | awk '{print $1 " synthetic sessions"}' ;;
    start)
        [[ $(status) == idle ]]
        /usr/sbin/sshd -f "$config" -E /var/log/memory-forge-lab.log
        ;;
    *) exit 2 ;;
esac
