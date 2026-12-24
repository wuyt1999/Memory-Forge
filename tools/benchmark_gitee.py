"""Benchmark actual multipart requests against a loopback-only Gitee test double."""
from contextlib import redirect_stdout
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from io import StringIO
import json
import os
from pathlib import Path
import re
from statistics import median
import sys
from threading import Lock, Thread
import time

from tools.gitee_release import Gitee, mirror
from tools.release import filenames, verify, version
from tools.timings import Timeline


class Handler(BaseHTTPRequestHandler):
    def log_message(self, *args):
        pass

    def reply(self, value):
        payload = value if isinstance(value, bytes) else json.dumps(value).encode()
        time.sleep(0.1 + len(payload) / (8 * 1024**2))
        self.send_response(200)
        self.send_header("Content-Length", str(len(payload)))
        self.end_headers()
        self.wfile.write(payload)

    def do_GET(self):
        if "/tags/" in self.path:
            self.reply({"tag_name": version(), "id": 1})
        elif self.path.endswith("/download"):
            self.reply(self.server.files[int(self.path.split("/")[-2])])
        else:
            self.reply([])

    def do_POST(self):
        server = self.server
        raw = self.rfile.read(int(self.headers["Content-Length"]))
        name = re.search(rb'filename="([^"]+)"', raw)[1].decode()
        index = filenames(version()).index(name)
        boundary = self.headers.get_boundary().encode()
        data = raw.split(b"Content-Type: application/octet-stream\r\n\r\n", 1)[1]
        data = data.removesuffix(b"\r\n--" + boundary + b"--\r\n")
        with server.lock:
            server.active += 1
            server.peak = max(server.active, server.peak)
            if index in server.files:
                raise ValueError("Unexpected duplicate upload")
            server.files[index] = data
        time.sleep(len(data) / (2 * 1024**2))
        self.reply({"name": name, "id": index})
        with server.lock:
            server.active -= 1


def run(directory, server, workers):
    server.files = {}
    server.peak = server.active = 0
    api = Gitee("test/demo", "synthetic")
    api.url = f"http://127.0.0.1:{server.server_port}/releases"
    clock = Timeline()
    with redirect_stdout(StringIO()):
        mirror(api, version(), "fixture", "notes", directory, workers=workers, timeline=clock)
    elapsed = time.perf_counter() - clock.start
    if len(server.files) != len(filenames(version())):
        raise ValueError("Incomplete upload")
    print(f"workers={workers} peak={server.peak} elapsed={elapsed:.3f}s", flush=True)
    return elapsed, clock.report(workers)


if __name__ == "__main__":
    directory = Path(sys.argv[1])
    verify(directory, version())
    os.environ["NO_PROXY"] = "127.0.0.1"
    results = {1: [], 3: []}
    print("Loopback model: 100 ms per request, 2 MiB/s up and 8 MiB/s down per connection")
    with ThreadingHTTPServer(("127.0.0.1", 0), Handler) as server:
        server.lock = Lock()
        Thread(target=server.serve_forever, daemon=True).start()
        try:
            for workers in (1, 3, 3, 1, 1, 3):
                elapsed, report = run(directory, server, workers)
                results[workers].append(elapsed)
        finally:
            server.shutdown()
    a, b = map(median, results.values())
    print(report)
    print(f"Median: {a:.3f}s -> {b:.3f}s, saved {(1-b/a)*100:.1f}%")
