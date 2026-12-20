"""Windows-only live scale checks. Run explicitly against an already started lab."""

import contextlib
import ctypes
from ctypes import wintypes
import json
import math
from pathlib import Path
import statistics
import subprocess
import threading
import time

import ssh_lab as lab
from ssh_lab import require
from ssh_lab_smoke import disposable_profile, exchange

HERE = Path(__file__).resolve().parent
WORKER = HERE.parent / "src-tauri/target/ssh-worker/debug/mf-ssh-lab.exe"
MIB = 1024 * 1024
PAGE = 30


@contextlib.contextmanager
def fixtures(case, lab=lab):
    require(lab.registered() and lab.running(), "Missing WSL lab")
    lab.guest("check")
    script = (HERE / "ssh_lab_fixtures.py").read_text(encoding="utf-8")
    with subprocess.Popen([lab.WSL, "--distribution", lab.NAME, "--user", "root",
                           "--cd", "/", "--exec", "/usr/bin/python3", "-I", "-u",
                           "-c", script, str(case), lab.NAME], stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE) as guest:
        try:
            require(guest.stdout.readline().strip() == b"ready", "Cannot prepare scale data")
            yield guest
        finally:
            guest.stdin.close()
            require(guest.stdout.readline().strip() == b"clean" and guest.wait() == 0,
                    "Check temporary fixture cleanup and original hashes")


class MemoryCounters(ctypes.Structure):
    # Windows PROCESS_MEMORY_COUNTERS
    _fields_ = [("cb", wintypes.DWORD), ("faults", wintypes.DWORD),
                ("peak", ctypes.c_size_t), ("current", ctypes.c_size_t),
                ("other", ctypes.c_size_t * 6)]


def memory(child):
    counters = MemoryCounters()
    handles = wintypes.DWORD()
    handle = wintypes.HANDLE(int(child._handle))
    require(ctypes.windll.psapi.GetProcessMemoryInfo(handle, ctypes.byref(counters),
                                                     ctypes.sizeof(counters)), "Worker memory")
    require(ctypes.windll.kernel32.GetProcessHandleCount(handle, ctypes.byref(handles)),
            "Worker handles")
    return {"workingMiB": round(counters.current / MIB, 2),
            "peakMiB": round(counters.peak / MIB, 2), "handles": handles.value}


@contextlib.contextmanager
def worker():
    with subprocess.Popen([WORKER, "--stdio"], stdin=subprocess.PIPE,
                          stdout=subprocess.PIPE) as child:
        try:
            yield child
        finally:
            child.stdin.close()
            try:
                child.wait(timeout=6)
            except subprocess.TimeoutExpired:
                child.kill()
                raise
    require(child.returncode == 0, "Unclean worker exit")


def call(child, op, error=None, **args):
    timer = threading.Timer(130, child.kill)
    timer.start()
    try:
        start = time.perf_counter()
        result = exchange(child, op, **args)
        ms = round(1000 * (time.perf_counter() - start), 2)
    finally:
        timer.cancel()
    require(result["error"] == error, f"{op}: expected {error}, got {result['error']}")
    if not error:
        expected = "disconnected" if op == "disconnect" else "ready"
        require(result["phase"] == expected, f"{op}: unexpected phase")
    return result["data"], ms


def report(case, **stats):
    print(json.dumps({"case": case, **stats}), flush=True)


def scale(count, session=worker):
    with fixtures(count), session() as child:
        _, connect = call(child, "connect", mode="sftp")
        inventory, scan = call(child, "refresh")
        require(inventory == {"total": count, "skippedDirectories": 0}, "Wrong inventory")
        initial = memory(child)
        keys = set()
        ids = set()
        pages = []
        offset = 0
        last_stamp = math.inf
        while offset < count:
            args = {"offset": offset, "limit": PAGE}
            page, elapsed = call(child, "page", **args)
            pages.append(elapsed)
            end = min(offset + PAGE, count)
            require(len(page["items"]) == end - offset and not page["unavailable"]
                    and page["nextOffset"] == (end if end < count else None), "Page gap")
            for item in page["items"]:
                stamp = int(item["updatedAt"])
                require(not item["editable"] and stamp <= last_stamp, "Order or permissions")
                last_stamp = stamp
                keys.add(item["sessionKey"])
                ids.add(item["sessionId"])
            if not offset:
                first = page
                repeated, warm = call(child, "page", **args)
                require(repeated == first, "Inconsistent warm page")
            offset = end
        require(len(keys) == len(ids) == count, "Missing or duplicate sessions")
        again, revisit = call(child, "page", offset=0, limit=PAGE)
        require(again == first, "Page changed after traversal")
        detail, read = call(child, "detail", key=first["items"][0]["sessionKey"])
        require(detail["blocks"][-1]["content"].endswith("synthetic-end"), "Partial detail")
        rescanned, rescan = call(child, "refresh")
        require(rescanned == inventory, "Changed inventory")
        require(call(child, "page", offset=0, limit=PAGE)[0] == first, "Unstable ordering")
        report(count, connectMs=connect, scanMs=scan, firstMs=pages[0], warmMs=warm,
               revisitMs=revisit, medianMs=round(statistics.median(pages), 2),
               p95Ms=sorted(pages)[math.ceil(len(pages) * 0.95) - 1],
               pages=len(pages), allPagesMs=round(sum(pages), 2), detailMs=read,
               rescanMs=rescan, afterScan=initial, final=memory(child))
        call(child, "disconnect")


def exercise(case, session=worker):
    with fixtures(case), session() as child:
        call(child, "connect", mode="sftp")
        if case in ("wide", "deep"):
            call(child, "refresh", error="Limit")
            report(case, result="Limit")
            return
        result, ms = call(child, "refresh")
        total = 11 if case == "denied" else 14
        require(result == {"total": total, "skippedDirectories": int(case == "denied")},
                f"Incomplete {case} inventory: {result}")
        page, first = call(child, "page", offset=0, limit=PAGE)
        entries = {row["displayTitle"]: row["sessionKey"] for row in page["items"]}
        require(len(entries) == total - int(case == "errors"), "Unexpected list")
        if case == "errors":
            require([entry["error"] for entry in page["unavailable"]] == ["Denied"],
                    "Unreadable file not reported")
            for i in (1, 2):
                call(child, "detail", error="InvalidRecording", key=entries[f"Scale {i} 🌱"])
            call(child, "detail", key=entries["Scale 4 🌱"])
        elif case == "large":
            for index, size in enumerate((1, 8, 32)):
                detail, elapsed = call(child, "detail", key=entries[f"Scale {index} 🌱"])
                answer = detail["blocks"][-1]
                require(answer["content"].endswith("synthetic-end") and not answer["editable"]
                        and len(answer["content"]) > size * MIB - 1024, "Truncated detail")
                report(f"{size}MiB", detailMs=elapsed, **memory(child))
                del detail, answer
            _, rejected = call(child, "detail", error="Limit", key=entries["Scale 3 🌱"])
            report("32MiB+1", rejectedMs=rejected)
        else:
            call(child, "detail", key=entries["Scale 2 🌱"])
        call(child, "status")
        report(case, scanMs=ms, firstMs=first, **result)
        call(child, "disconnect")


def cycles(rounds=20, session=worker):
    timings = []
    samples = []
    pids = []
    # The desktop creates one worker per connection. Disconnect ends the process.
    for _ in range(rounds):
        with session() as child:
            pids.append(child.pid)
            _, ms = call(child, "connect", mode="sftp")
            timings.append(ms)
            result, _ = call(child, "refresh")
            require(result == {"total": 10, "skippedDirectories": 0}, "Unexpected leftovers")
            page, _ = call(child, "page", offset=0, limit=PAGE)
            call(child, "detail", key=page["items"][0]["sessionKey"])
            samples.append(memory(child))
            call(child, "disconnect")
    report("cycles", rounds=rounds, medianConnectMs=round(statistics.median(timings), 2),
           maxConnectMs=max(timings), maxHandles=max(s["handles"] for s in samples),
           peakMiB=max(s["peakMiB"] for s in samples))

    # Also exercise the lifetime of a single workspace, including EOF cleanup.
    with session() as child:
        pids.append(child.pid)
        call(child, "connect", mode="sftp")
        steady = []
        for _ in range(rounds):
            call(child, "refresh")
            page, _ = call(child, "page", offset=0, limit=PAGE)
            call(child, "detail", key=page["items"][-1]["sessionKey"])
            steady.append(memory(child))
        require(steady[-1]["handles"] <= steady[1]["handles"] + 3, "Handle growth")
        report("steady", rounds=rounds, first=steady[0], last=steady[-1])
    # Restrict the check to worker PIDs created by this run.
    query = " OR ".join(f"ParentProcessId={pid}" for pid in pids)
    check = (f"$ErrorActionPreference='Stop'; "
             f"if (Get-CimInstance Win32_Process -Filter \"Name='ssh.exe' AND ({query})\") "
             "{ exit 1 }")
    lab.run(lab.SYSTEM / "WindowsPowerShell" / "v1.0" / "powershell.exe",
            "-NoProfile", "-NonInteractive", "-Command", check)
    report("cleanup", exitedWorkers=len(pids), remainingSshChildren=0)


if __name__ == "__main__":
    require(lab.main("status") == "listening", "Run npm run ssh-lab:start first")
    require(subprocess.run([WORKER, "--identity"], timeout=10).returncode == 44,
            "Build the real worker with npm run ssh-lab:build first")
    with disposable_profile():
        for count in (100, 1000, 10000):
            scale(count)
        for case in ("large", "errors", "denied", "wide", "deep"):
            exercise(case)
        cycles()
