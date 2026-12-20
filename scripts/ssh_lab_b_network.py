"""Opt-in comparison on the dedicated, stopped Lab-B. Never run by lab:stage."""

from concurrent.futures import ThreadPoolExecutor
from contextlib import contextmanager, ExitStack
from itertools import chain
import os
import subprocess
import time
from unittest.mock import patch

import ssh_lab_b as lab
from ssh_lab import require
from ssh_lab_network import Downstream, controlled_relay, shape
from ssh_lab_scale import WORKER, PAGE, call, fixtures, memory, report, worker
from ssh_lab_smoke import disposable_profile, exchange

PIN = "68814aa07e86e138e8d93fca4e24c012602d1af718e105fea86e49da1c3f9553"


@contextmanager
def isolated():
    lab.local_paths()
    require(lab.registered() and not lab.running(), "Requires stopped Lab-B")
    require(not lab.ACTIVE.exists() and not (lab.SSH / "relay.pid").exists(), "Existing markers")
    try:
        binding = lab.credentials(False)
        image = lab.guest("deployed")
        require(image.split()[0] == PIN and lab.guest("network") == "none", "Check Lab-B image/network")
        lab.guest("probe")
        with controlled_relay(lab, 8) as link:
            # The controlled listener already owns the port. Start only the WSL side.
            lab.guest("start")
            lab.banner()
            lab.base.verify_file(lab.ACTIVE, binding, True)
            try:
                yield link
            finally:
                require(lab.guest("drained") == "drained", "Helper remained")
                require(lab.credentials(False) == binding and lab.guest("deployed") == image,
                        "Lab-B identity or image changed")
                print(lab.guest("probe"), flush=True)
    finally:
        lab.stop()


def connect(child, mode):
    data, ms = call(child, "connect", b=True, mode=mode, execute=mode == "helper", standard=True)
    require(data["transport"] == mode, "Unexpected fallback")
    return ms


def projection(rows):
    require(not rows["unavailable"] and all(not row["editable"] for row in rows["items"]),
            "Unexpected page")
    return [(row["sessionId"], row["cwd"], row["preview"]) for row in rows["items"]]


def timed(fn):
    start = time.perf_counter()
    data = fn()
    return data, round((time.perf_counter() - start) * 1000, 2)


def compare(link, mode, count, delay, reference):
    require((mode, count) in (("helper", 1), ("sftp", 1), ("sftp", 3)), "Invalid comparison")
    width = PAGE // count
    with ExitStack() as profiles:
        roots = [profiles.enter_context(disposable_profile()) for _ in range(count)]
        for warm in (False, True):
            with ExitStack() as stack, ThreadPoolExecutor(max_workers=count) as pool:
                children = []
                for root in roots:
                    with patch.dict(os.environ, {"APPDATA": str(root.parent)}):
                        children.append(stack.enter_context(worker()))
                def parallel(fn):
                    return timed(lambda: list(pool.map(fn, range(count))))
                _, opening = parallel(lambda i: connect(children[i], mode))
                with shape(link, Downstream((delay,))):
                    scans, scan = parallel(lambda i: call(children[i], "refresh")[0])
                    require(all(s["total"] == 100 for s in scans), "Missing fixtures")
                    link.chunks = 0
                    pages, page = parallel(lambda i: call(children[i], "page", offset=i * width,
                                                         limit=width)[0])
                    chunks = link.chunks
                    rows = list(chain.from_iterable(map(projection, pages)))
                    require(len(rows) == PAGE and (reference is None or rows == reference),
                            "First page differs")
                    reference = rows
                    hits = sum(p["cache"]["reused"] for p in pages)
                    require(hits == (PAGE if warm else 0), "Cache drift")
                    key = pages[0]["items"][0]["sessionKey"]
                    detail, read = call(children[0], "detail", key=key)
                    require(detail["sessionKey"] == key and len(detail["blocks"]) == 2, "Detail drift")
                    report("page", mode=mode, connections=count, delay=delay, warm=warm,
                           connect=opening, scan=scan, page=page, detail=read, hits=hits, chunks=chunks)
    return reference


def fault(link):
    with disposable_profile():
        with worker() as child:
            connect(child, "helper")
            call(child, "refresh")
            call(child, "page", offset=0, limit=PAGE)
            stats, _ = call(child, "indexStep")
            require(stats["pending"] == 54, "Checkpoint mismatch")
            with shape(link, Downstream(fault="cut")):
                result, elapsed = timed(lambda: exchange(child, "indexStep"))
                require(link.chunks and result["error"] and result["data"] is None, "Cut missed")
        with worker() as child:
            connect(child, "helper")
            call(child, "refresh")
            page, _ = call(child, "page", offset=0, limit=PAGE)
            require(page["cache"]["pending"] == 54 and page["cache"]["reused"] == PAGE, "Resume lost")
            report("cut", error=result["error"], elapsed=elapsed, pending=54)


def permissions(guest):
    with disposable_profile(), worker() as child:
        connect(child, "helper")
        call(child, "refresh")
        first, _ = call(child, "page", offset=0, limit=PAGE)
        row = next(r for r in first["items"] if r["preview"].startswith("Scale 89 "))
        guest.stdin.write(b"deny\n")
        guest.stdin.flush()
        require(guest.stdout.readline().strip() == b"denied", "Permission fixture failed")
        detail = exchange(child, "detail", key=row["sessionKey"])
        require(detail["error"] and detail["data"] is None, "Permission bypass")
        page = exchange(child, "page", offset=0, limit=PAGE)
        exposed = any(r["sessionId"] == row["sessionId"] for r in (page["data"] or {}).get("items", []))
        fresh, _ = call(child, "refresh")
        require(fresh["total"] == 99 and fresh["unreadable"] == 1, "Denied entry visible")
        report("permission", detail=detail["error"], cachedPreviewExposed=exposed, visible=99)
        guest.stdin.write(b"restore\n")
        guest.stdin.flush()
        require(guest.stdout.readline().strip() == b"restored", "Permission restore failed")
        restored, _ = call(child, "refresh")
        require(restored["total"] == 100 and not exposed, "Permission recheck failed")


def cycles(link, rounds=30):
    # Use a single connection to catch growth hidden by process restarts.
    with disposable_profile(), worker() as child:
        connect(child, "helper")
        samples = []
        for i in range(rounds):
            data, _ = call(child, "refresh")
            require(data["total"] == 100, "Unexpected inventory")
            page, _ = call(child, "page", offset=0, limit=PAGE)
            require(len(projection(page)) == PAGE, "Short page")
            detail, _ = call(child, "detail", key=page["items"][0]["sessionKey"])
            require(len(detail["blocks"]) == 2, "Missing detail")
            if i in (2, rounds // 2, rounds - 1):
                samples.append(dict(memory(child), remoteKiB=int(lab.guest("rss"))))
        require(samples[-1]["handles"] <= samples[0]["handles"] + 8, "Handle growth")
        report("cycles", rounds=rounds, samples=samples)
        with shape(link, Downstream((5, 30, 90, 15), 128 * 1024)):
            _, scan = call(child, "refresh")
            page, elapsed = call(child, "page", offset=0, limit=PAGE)
            require(page["cache"]["reused"] == PAGE, "Warm jitter page missed")
            report("jitter", scan=scan, page=elapsed)


def large():
    with fixtures(10000, lab), disposable_profile():
        with worker() as child:
            connect(child, "helper")
            scan, ms = call(child, "refresh")
            require(scan["total"] == 10000, "Scale inventory mismatch")
            page, first = call(child, "page", offset=0, limit=PAGE)
            stats = page["cache"]
            start = time.perf_counter()
            steps = 0
            while stats["pending"]:
                previous = stats["pending"]
                stats, _ = call(child, "indexStep")
                require(stats["pending"] == max(0, previous - 16) and not stats["skipped"],
                        "Incomplete batch")
                steps += 1
            elapsed = round((time.perf_counter() - start) * 1000, 2)
            report("large", scan=ms, first=first, index=elapsed, steps=steps,
                   remoteKiB=int(lab.guest("rss")), **memory(child))
        with worker() as child:
            connect(child, "helper")
            _, ms = call(child, "refresh")
            last, read = call(child, "page", offset=9970, limit=PAGE)
            require(last["cache"]["pending"] == 0 and last["cache"]["reused"] == PAGE,
                    "Large cache did not survive")
            report("resume", scan=ms, last=read, **memory(child))


def run():
    require(subprocess.run([WORKER, "--identity"], timeout=10).returncode == 44, "Wrong worker")
    with isolated() as link:
        with fixtures(100, lab) as guest:
            reference = None
            permissions(guest)
            fault(link)
            cycles(link)
            for delay in (0, 20, 80):
                for mode, width in (("helper", 1), ("sftp", 3), ("sftp", 1)):
                    reference = compare(link, mode, width, delay, reference)
        large()


if __name__ == "__main__":
    run()
