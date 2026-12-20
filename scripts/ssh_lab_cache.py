"""Explicit live WSL test. Isolate all SQLite writes in a disposable app data root."""

from contextlib import closing
import sqlite3
import subprocess

import ssh_lab as lab
from ssh_lab import require
from ssh_lab_smoke import disposable_profile, request
from ssh_lab_scale import WORKER, call, fixtures, worker


def browse(standard, total, mode, reads, reused):
    with worker() as child:
        call(child, "connect", standard=standard)
        inventory, _ = call(child, "refresh")
        require(inventory["total"] == total, "Unexpected inventory")
        page, elapsed = call(child, "page", offset=0, limit=30)
        stats = page["cache"]
        print(mode, elapsed, "ms", stats, flush=True)
        require(stats["mode"] == mode and not page["unavailable"], "Wrong mode or unreadable rows")
        if mode != "direct":
            require((stats["reads"], stats["reused"]) == (reads, reused), "Unexpected reuse")
        item = page["items"][0]
        detail, _ = call(child, "detail", key=item["sessionKey"])
        require(detail["blocks"][0]["content"] == item["displayTitle"], "Stale detail")
        call(child, "disconnect")
        return page


def check_index(standard):
    with worker() as child:
        call(child, "connect", standard=standard)
        call(child, "refresh")
        first, _ = call(child, "page", offset=0, limit=30)
        pending = first["cache"]["pending"]
        require(pending == (60 if standard else 30), "Unexpected outstanding work")
        times = []
        for remaining in range(pending - 1, pending - 4, -1):
            progress, elapsed = call(child, "indexStep")
            require(progress["pending"] == remaining, "Step must process exactly one file")
            times.append(elapsed)
        detail, elapsed = call(child, "detail", key=first["items"][0]["sessionKey"])
        require(detail["blocks"][0]["content"] == first["items"][0]["displayTitle"],
                "Foreground detail changed")
        offset = 30 if standard else 60
        page, page_ms = call(child, "page", offset=offset, limit=30)
        stats = page["cache"]
        require(len(page["items"]) == 30 and stats["pending"] == pending - 30,
                "Foreground page did not advance progress")
        require(stats["reads"] == first["cache"]["reads"] + 30, "Duplicate prefix read")
        print(stats["mode"], "steps ms", times, "detail ms", elapsed, "page ms", page_ms,
              "remaining", stats["pending"], flush=True)
        call(child, "disconnect")


def check():
    with disposable_profile() as root:
        path = root / "remote/ssh-lab-a/cache/metadata.sqlite"
        with worker() as child:
            request(child, "test", phase="disconnected")
        require(not path.exists(), "Test connection created a cache")
        strict = browse(False, 10, "strict", 10, 0)
        with closing(sqlite3.connect(path)) as db:
            require(db.execute("SELECT count(*) FROM session_previews").fetchone() == (0,),
                    "Strict preview leaked")
        cold = browse(True, 10, "standard", 10, 0)
        warm = browse(True, 10, "standard", 0, 10)
        require(strict["items"] == cold["items"] == warm["items"], "Changed projection")
        with fixtures(100) as guest:
            first = browse(True, 100, "standard", 30, 0)
            check_index(True)
            second = browse(True, 100, "standard", 0, 30)
            require(second["cache"]["pending"] == 30, "Lost partial index")
            check_index(False)
            second = browse(True, 100, "standard", 30, 0)
            require(second["cache"]["pending"] == 0, "Index did not finish")
            require(first["cache"]["added"] == 90 and first["items"] == second["items"],
                    "Incremental additions failed")
            guest.stdin.write(b"change\n")
            guest.stdin.flush()
            require(guest.stdout.readline().strip() == b"changed", "Fixture update failed")
            updated = browse(True, 100, "standard", 1, 29)
            require(updated["cache"]["modified"] == 1
                    and updated["items"][0]["displayTitle"].startswith("Edited 89"),
                    "Changed preview was not updated")
        # The intervening strict connection purged previews for the original
        # ten sessions, which were outside the subsequent standard pages.
        restored = browse(True, 10, "standard", 10, 0)
        require(restored["cache"]["removed"] == 0, "Premature removal")
        result = browse(True, 10, "standard", 0, 10)
        require(result["cache"]["removed"] == 90, "Missing confirmation failed")
        browse(False, 10, "strict", 10, 0)
        with closing(sqlite3.connect(path)) as db:
            require(db.execute("SELECT count(*) FROM session_previews").fetchone() == (0,),
                    "Preview not purged")
            db.execute("BEGIN IMMEDIATE")
            browse(False, 10, "direct", 10, 0)
        path.write_bytes(b"synthetic broken database")
        browse(False, 10, "direct", 10, 0)
        require(path.read_bytes() == b"synthetic broken database", "Corrupt DB overwritten")


if __name__ == "__main__":
    require(lab.main("status") == "listening", "Run npm run ssh-lab:start first")
    require(subprocess.run([WORKER, "--identity"], timeout=10).returncode == 44, "Wrong worker")
    check()
