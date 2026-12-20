"""Explicit Lab-A only. The browser can request bounded reads, never choose an endpoint."""
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile

import ssh_lab as lab
from ssh_lab import require
from ssh_lab_generic import Generic
from ssh_lab_scale import fixtures
from ssh_lab_smoke import request


def bridge():
    require(os.environ.get("MF_SEARCH_FIXTURE") == lab.NAME and
            lab.main("status") == "listening", "Dedicated fixture unavailable")
    with tempfile.TemporaryDirectory(prefix="mf-search-") as directory:
        profile = Generic(Path(directory))
        profile.manage("confirm", host=profile.host, public=profile.public)
        with profile.session() as child:
            for line in sys.stdin:
                args = json.loads(line)
                op = args["op"]
                if op == "connect":
                    data = request(child, op, mode="sftp")
                    require(not data["synthetic"], "Expected real SFTP")
                elif op == "refresh":
                    data = request(child, op)
                    require(data["total"] == 100, "Wrong inventory")
                elif op == "page":
                    require(args["offset"] in (0, 30, 60, 90), "Unexpected page")
                    data = request(child, op, offset=args["offset"], limit=30)
                elif op == "detail":
                    require(re.fullmatch("[0-9a-f]{64}", args["key"]), "Invalid session key")
                    data = request(child, op, key=args["key"])
                elif op == "disconnect":
                    data = request(child, op, "disconnected")
                else:
                    raise RuntimeError("Unsupported browser operation")
                print(json.dumps(data), flush=True)
                if op == "disconnect":
                    break


def main():
    require(lab.main("status") == "stopped", "Lab-A must initially be stopped")
    before = None
    try:
        print(lab.main("start"))
        before = lab.guest("digest")
        with fixtures(100):
            env = dict(os.environ, MF_SEARCH_FIXTURE=lab.NAME, MF_E2E_PORT="31436")
            subprocess.run(["node", "node_modules/@playwright/test/cli.js", "test",
                            "--config=playwright.lab.config.ts"], env=env, check=True, timeout=300)
    finally:
        try:
            if before:
                require(before == lab.guest("digest"), "Changed Lab-A data")
                print("Lab-A SHA256 unchanged", before)
        finally:
            print(lab.main("stop"))


if __name__ == "__main__":
    if sys.argv[1:] == ["--bridge"]:
        bridge()
    else:
        main()
