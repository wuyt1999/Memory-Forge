"""Wall-clock timing for a mirror and for GitHub Actions jobs."""
from contextlib import contextmanager
from datetime import datetime
import json
import os
import subprocess
from threading import Lock
from time import perf_counter


def write_summary(text):
    print(text, flush=True)
    if path := os.environ.get("GITHUB_STEP_SUMMARY"):
        try:
            with open(path, "a", encoding="utf8") as out:
                print(text, file=out)
        except OSError:
            print("::warning::Could not append timing summary")


class Timeline:
    def __init__(self):
        self.start = perf_counter()
        self.rows = []
        self.lock = Lock()

    @contextmanager
    def stage(self, label):
        start = perf_counter()
        status = "failed"
        try:
            yield
            status = "ok"
        finally:
            elapsed = perf_counter() - start
            with self.lock:
                self.rows.append((start, label, elapsed, status))

    def report(self, workers):
        total = perf_counter() - self.start
        lines = [f"## Gitee · {total:.2f} s · concurrency limit {workers}",
                 "Times overlap. Waits are shown separately from requests.",
                 "", "| Start (s) | Operation | Time (s) | Result |", "|---:|---|---:|---|"]
        for start, label, elapsed, status in sorted(self.rows):
            lines.append(f"| {start-self.start:.2f} | {label} | {elapsed:.2f} | {status} |")
        return "\n".join(lines)


def summary(jobs):
    def interval(item):
        return tuple(datetime.fromisoformat(item[key].replace("Z", "+00:00"))
                     for key in ("started_at", "completed_at"))

    def finished(item):
        return (item.get("started_at") and item.get("completed_at")
                and item.get("conclusion") not in (None, "skipped"))

    active = [job for job in jobs if job["name"] != "timing" and finished(job)]
    if not active:
        return "No completed jobs with timestamps."
    spans = [interval(job) for job in active]
    elapsed = (max(end for _, end in spans) - min(start for start, _ in spans)).total_seconds()
    lines = [f"## Pipeline · {elapsed:.0f} s",
             "First job start to last completion in this attempt. Parallel jobs overlap.",
             "", "| Job / step | Time (s) | Result |", "|---|---:|---|"]
    for job in active:
        for item in [job] + [s for s in job.get("steps", []) if finished(s)]:
            start, end = interval(item)
            label = item["name"].replace("|", " / ").replace("\n", " ")
            if item is job:
                label = f"**{label}**"
            lines.append(f"| {label} | {(end-start).total_seconds():.0f} | {item['conclusion']} |")
    return "\n".join(lines)


if __name__ == "__main__":
    repo = os.environ["GITHUB_REPOSITORY"]
    run = os.environ["GITHUB_RUN_ID"]
    attempt = os.environ["GITHUB_RUN_ATTEMPT"]
    url = f"repos/{repo}/actions/runs/{run}/attempts/{attempt}/jobs?per_page=100"
    jobs = json.loads(subprocess.check_output(["gh", "api", url], timeout=45))["jobs"]
    write_summary(summary(jobs))
