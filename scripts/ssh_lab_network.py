"""Opt-in transport benchmarks. Requires the stopped, networkless MemoryForge-Lab-A."""

import argparse
from contextlib import contextmanager, ExitStack
from itertools import cycle
import socket
import statistics
import subprocess
import threading
import time
from unittest.mock import patch

import ssh_lab as lab
import ssh_lab_relay as relay
from ssh_lab import require
from ssh_lab_scale import call, fixtures, memory, PAGE, report, worker, WORKER
from ssh_lab_smoke import disposable_profile, exchange


class Downstream:
    """Delay opaque server chunks after authentication. Never parse or log traffic."""

    def __init__(self, delays=(0,), rate=None, fault=None):
        self.delays = cycle(delays)
        self.rate = rate
        self.fault = fault
        self.chunks = 0
        self.resume = threading.Event()

    def send(self, conn, data):
        self.chunks += 1
        if self.fault == "cut":
            raise ConnectionAbortedError()
        if self.fault == "stall":
            self.resume.wait(25)
            raise ConnectionAbortedError()
        seconds = next(self.delays) / 1000
        if self.rate:
            seconds += len(data) / self.rate
        if seconds:
            time.sleep(seconds)
        conn.sendall(data)


@contextmanager
def controlled_relay(fixture=lab, capacity=2):
    slots = threading.BoundedSemaphore(capacity)
    done = threading.Event()
    link = Downstream()

    def accept():
        while not done.is_set():
            try:
                conn, _ = listener.accept()
            except TimeoutError:
                continue
            if slots.acquire(False):
                threading.Thread(target=relay.forward, args=(conn, slots, link.send), kwargs={"fixture": fixture},
                                 daemon=True).start()
            else:
                conn.close()

    with socket.socket() as listener:
        listener.setsockopt(socket.SOL_SOCKET, socket.SO_EXCLUSIVEADDRUSE, 1)
        listener.bind(fixture.ADDRESS)
        listener.listen(capacity)
        listener.settimeout(0.2)
        thread = threading.Thread(target=accept, daemon=True)
        thread.start()
        try:
            yield link
        finally:
            done.set()
            link.resume.set()
            thread.join(2)


@contextmanager
def isolated_lab():
    lab.local_paths()
    require(lab.registered() and not lab.running(), "Requires stopped dedicated lab")
    require(not relay.LEASE.exists() and not lab.ACTIVE.exists(), "Existing lab markers")
    with ExitStack() as stack:
        links = []

        def start():
            links.append(stack.enter_context(controlled_relay()))

        # Substitute only the local relay launcher, retaining all lab identity checks.
        with patch.object(relay, "start", start):
            lab.main("start")
        try:
            require(len(links) == 1, "Requires the networkless WSL lab")
            yield links[0]
        finally:
            stack.close()
            lab.main("stop")


@contextmanager
def shape(link, profile):
    # Only one live worker at a time. Reset before the next handshake.
    old = link.delays, link.rate, link.fault
    link.delays, link.rate, link.fault = profile.delays, profile.rate, profile.fault
    link.resume.clear()
    link.chunks = 0
    try:
        yield
    finally:
        link.delays, link.rate, link.fault = old
        link.resume.set()


def page(child, offset=0):
    rows, ms = call(child, "page", offset=offset, limit=PAGE)
    require(len(rows["items"]) == PAGE and not rows["unavailable"], "Missing page")
    require(not any(row["editable"] for row in rows["items"]), "Editable row")
    return rows, ms


def measure(link, name, profile):
    with disposable_profile():
        for warm in (False, True):
            with worker() as child:
                call(child, "connect", standard=True)
                with shape(link, profile):
                    inventory, scan = call(child, "refresh")
                    require(inventory == {"total": 100, "skippedDirectories": 0}, "Wrong scan")
                    before = link.chunks
                    rows, elapsed = page(child)
                    chunks = link.chunks - before
                    stats = rows["cache"]
                    require(stats["mode"] == "standard" and
                            (stats["reads"], stats["reused"]) == ((0, PAGE) if warm else (PAGE, 0)),
                            "Unexpected reuse")
                    key = rows["items"][0]["sessionKey"]
                    if not warm:
                        first = rows["items"]
                    else:
                        require(first == rows["items"], "Warm projection changed")
                    timings = []
                    for i in range(3):
                        progress, step = call(child, "indexStep")
                        require(progress["pending"] == stats["pending"] - i - 1, "Skipped work")
                        detail, read = call(child, "detail", key=key)
                        require(detail["sessionKey"] == key and detail["blocks"], "Wrong detail")
                        timings.append((step, read))
                    report(name, warm=warm, scanMs=scan, pageMs=elapsed, pageChunks=chunks,
                           stepAndDetailMs=timings, maxCombinedMs=round(max(map(sum, timings)), 2))
                call(child, "disconnect")


def interruption(link, fault):
    with disposable_profile():
        with worker() as child:
            call(child, "connect", standard=True)
            call(child, "refresh")
            rows, _ = page(child)
            progress, _ = call(child, "indexStep")
            require(progress["pending"] == 69, "Wrong checkpoint")
            with shape(link, Downstream(fault=fault)):
                watchdog = threading.Timer(35, child.kill)
                watchdog.start()
                try:
                    start = time.monotonic()
                    failed = exchange(child, "indexStep")
                    elapsed = time.monotonic() - start
                finally:
                    watchdog.cancel()
                require(link.chunks > 0 and failed["error"] and failed["data"] is None,
                        "Fault did not interrupt work")
                if fault == "stall":
                    # russh-sftp 4.0 has a 10 s request timeout inside the 15 s
                    # snapshot deadline. Allow for process teardown and scheduling.
                    require(failed["error"] == "Timeout" and 9.5 <= elapsed < 15,
                            f"Timeout drift: {failed['error']} after {elapsed:.2f}s")
                else:
                    require(elapsed < 10, "Slow disconnect")
            for _ in range(30):
                status = exchange(child, "status")
                if status["phase"] == "lost":
                    break
                time.sleep(0.1)
            require(status["phase"] == "lost", "Transport remained ready")
        with worker() as child:
            call(child, "connect", standard=True)
            call(child, "refresh")
            restored, _ = page(child)
            require(restored["items"] == rows["items"] and restored["cache"]["reused"] == PAGE
                    and restored["cache"]["pending"] == 69, "Lost or advanced checkpoint")
            progress, _ = call(child, "indexStep")
            require(progress["pending"] == 68, "Resume failed")
            call(child, "disconnect")
        report(fault, error=failed["error"], phase=failed["phase"],
               detectedMs=round(elapsed * 1000, 2), resumed=True)


def large(full=False):
    steps = 10000 - PAGE if full else 600
    with fixtures(10000), disposable_profile():
        with worker() as child:
            call(child, "connect", standard=True)
            inventory, scan = call(child, "refresh")
            require(inventory["total"] == 10000, "Wrong inventory")
            rows, cold = page(child)
            samples = [memory(child)]
            times = []
            for i in range(1, steps + 1):
                progress, ms = call(child, "indexStep")
                times.append(ms)
                require(progress["pending"] == 10000 - PAGE - i, "Lost progress")
                if i % 100 == 0:
                    detail, _ = call(child, "detail", key=rows["items"][0]["sessionKey"])
                    require(detail["blocks"], "Evicted detail inaccessible")
                    samples.append(memory(child))
                    if i % 1000 == 0:
                        report("checkpoint", steps=i, pending=progress["pending"], **samples[-1])
            if steps % 100:
                samples.append(memory(child))
            require(max(s["handles"] for s in samples[1:]) <= samples[1]["handles"] + 3,
                    "Growing handles")
            report("large", scanMs=scan, coldMs=cold, steps=len(times),
                   medianMs=statistics.median(times), totalMs=round(sum(times), 2),
                   first=samples[0], last=samples[-1],
                   maxHandles=max(s["handles"] for s in samples))
            call(child, "disconnect")
        with worker() as child:
            call(child, "connect", standard=True)
            _, rescan = call(child, "refresh")
            restored, warm = page(child)
            require(rows["items"] == restored["items"] and restored["cache"]["reused"] == PAGE
                    and restored["cache"]["pending"] == 10000 - PAGE - steps, "Large resume failed")
            if full:
                last, _ = page(child, 10000 - PAGE)
                require(last["cache"]["reads"] == 0 and last["cache"]["reused"] == 2 * PAGE,
                        "Last page was not persisted")
            report("largeResume", rescanMs=rescan, warmMs=warm, pending=restored["cache"]["pending"])
            call(child, "disconnect")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--soak", action="store_true", help="Only run the full 10,000-file index")
    args = parser.parse_args()
    require(subprocess.run([WORKER, "--identity"], timeout=10).returncode == 44, "Wrong worker")
    with isolated_lab() as channel:
        if args.soak:
            large(full=True)
            raise SystemExit(0)
        with fixtures(100):
            for label, setting in (("local", Downstream()), ("20ms", Downstream((20,))),
                                   ("80ms", Downstream((80,))),
                                   ("variable", Downstream((5, 30, 90, 15), 128 * 1024))):
                measure(channel, label, setting)
            for failure in ("cut", "stall"):
                interruption(channel, failure)
        large()
