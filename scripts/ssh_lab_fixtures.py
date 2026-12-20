"""Run inside dedicated MemoryForge labs only. Closing the controller pipe removes this run's files."""

from datetime import date, timedelta
import hashlib
import json
import os
from pathlib import Path
import sys
import tempfile

NAME = sys.argv[2] if len(sys.argv) == 3 else "MemoryForge-Lab-A"
ROOT, DAY = {
    "MemoryForge-Lab-A": (Path("/srv/memory-forge-lab/home/mf-test/.codex/sessions"), "2026/01/01"),
    "MemoryForge-Lab-B": (Path("/home/mf-helper/.codex/sessions"), "2026/02/01"),
}[NAME]
MIB = 1024 * 1024


def baseline():
    if (os.getuid() != 0 or Path("/etc/mf-lab-id").read_text() != NAME
            or ROOT.resolve(strict=True) != ROOT):
        raise RuntimeError("Not the dedicated test directory")
    hashes = {}
    for path in ROOT.rglob("*"):
        if path.is_symlink() or (path.is_dir() and path.name.startswith("mf-scale-")):
            raise RuntimeError("Unexpected link or previous run")
        if path.is_file():
            if path.parent != ROOT / DAY or not path.match("rollout-*.jsonl"):
                raise RuntimeError("Unexpected file in dedicated fixture")
            hashes[path.name] = hashlib.sha256(path.read_bytes()).hexdigest()
    if len(hashes) != 10:
        raise RuntimeError("Expected ten baseline fixtures")
    return hashes


def record(index, size=0):
    prefix = "cccccccc" if NAME == "MemoryForge-Lab-B" else "bbbbbbbb"
    uid = f"{prefix}-0000-4000-8000-{index:012d}"
    rows = [
        {"type": "session_meta", "payload": {"id": uid, "cwd": f"/scale/项目 {index % 12}"}},
        {"type": "response_item", "payload": {"type": "message", "role": "user",
            "content": [{"type": "input_text", "text": f"Scale {index} 🌱"}]}},
        {"type": "response_item", "payload": {"type": "message", "role": "assistant",
            "content": [{"type": "output_text", "text": "synthetic-end"}]}},
    ]
    body = "".join(json.dumps(row, ensure_ascii=False) + "\n" for row in rows).encode()
    if size:
        body = body.replace(b"synthetic-end", b"x" * (size - len(body)) + b"synthetic-end")
    return body


def populate(root, case):
    if case in ("100", "1000", "10000"):
        for i in range(int(case) - 10):
            day = date(2027, 1, 1) + timedelta(days=i // 100)
            folder = root / day.strftime("%Y/%m/%d")
            folder.mkdir(parents=True, exist_ok=True)
            path = folder / f"rollout-{i:05}.jsonl"
            path.write_bytes(record(i, 2048))
            # Same-second ties exercise deterministic secondary sorting.
            stamp = 1800000000 + i // 10
            os.utime(path, (stamp, stamp))
    elif case == "large":
        for i, size in enumerate((MIB, 8 * MIB, 32 * MIB, 32 * MIB + 1)):
            (root / f"scale-{i}.jsonl").write_bytes(record(i, size))
    elif case == "errors":
        (root / "broken.jsonl").write_bytes(record(1) + b'{"payload":')
        (root / "utf8.jsonl").write_bytes(record(2) + b"\xff\n")
        locked = root / "locked.jsonl"
        locked.write_bytes(record(3))
        locked.chmod(0o600)
        (root / "good.jsonl").write_bytes(record(4))
        (root / "link.jsonl").symlink_to("good.jsonl")
        (root / "loop").symlink_to(".", target_is_directory=True)
        (root / "ignored.json").write_bytes(record(5))
        (root / "empty").mkdir()
    elif case == "denied":
        hidden = root / "private"
        hidden.mkdir(mode=0o700)
        (hidden / "hidden.jsonl").write_bytes(record(1))
        (root / "visible.jsonl").write_bytes(record(2))
    elif case == "wide":
        for i in range(4097):
            (root / f"{i}.jsonl").touch()
    elif case == "deep":
        (root / Path(*["nested"] * 17)).mkdir(parents=True)
    else:
        raise ValueError("Unsupported lab fixture")


def main(case):
    os.umask(0o022)
    original = baseline()
    with tempfile.TemporaryDirectory(prefix="mf-scale-", dir=ROOT) as temp:
        folder = Path(temp)
        populate(folder, case)
        folder.chmod(0o755)
        print("ready", flush=True)
        command = sys.stdin.readline().strip()
        if command == "deny" and case == "100" and NAME == "MemoryForge-Lab-B":
            (folder / "2027/01/01/rollout-00089.jsonl").chmod(0o600)
            print("denied", flush=True)
            if sys.stdin.readline().strip() == "restore":
                (folder / "2027/01/01/rollout-00089.jsonl").chmod(0o644)
                print("restored", flush=True)
                sys.stdin.readline()
        if command == "change" and case == "100":
            # Only this run's temporary files. Preserve the baseline sessions.
            item = folder / "2027/01/01/rollout-00089.jsonl"
            item.write_bytes(record(89, 3072).replace(b"Scale 89", b"Edited 89"))
            os.utime(item, (1800001000, 1800001000))
            print("changed", flush=True)
            sys.stdin.readline()
    if baseline() != original:
        raise RuntimeError("Baseline changed")
    print("clean", flush=True)


if __name__ == "__main__":
    main(sys.argv[1])
