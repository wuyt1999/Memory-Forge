"""Mirror verified public GitHub assets. Never delete or replace a remote file."""
from http.client import IncompleteRead
import json
import os
from pathlib import Path
import re
import socket
import ssl
import subprocess
import sys
import time
from urllib.error import HTTPError, URLError
from urllib.parse import urlencode
from urllib.request import HTTPRedirectHandler, Request, build_opener, urlopen
from uuid import uuid4

from tools.release import ROOT, PRODUCT, filenames, sha, verify


UPLOAD_TIMEOUT = 300
RETRY_DELAYS = (5, 15)
RECOVERY_DELAY = 60


class TemporaryFailure(RuntimeError):
    def __init__(self, message, retry_after):
        super().__init__(message)
        self.retry_after = retry_after


def transient(exc):
    if isinstance(exc, HTTPError):
        return exc.code in (408, 429, 500, 502, 503, 504)
    if isinstance(exc, URLError):
        return transient(exc.reason)
    if isinstance(exc, subprocess.CalledProcessError):
        return exc.returncode == 128
    return isinstance(exc, (TimeoutError, ConnectionError, socket.gaierror,
                            IncompleteRead, ssl.SSLEOFError, subprocess.TimeoutExpired))


def retry(label, operation):
    for attempt in range(len(RETRY_DELAYS) + 1):
        try:
            return operation(attempt)
        except (OSError, IncompleteRead, subprocess.SubprocessError) as exc:
            if not transient(exc):
                raise
            reason = f"HTTP {exc.code}" if isinstance(exc, HTTPError) else type(exc).__name__
            wait = (exc.headers or {}).get("Retry-After", "") if isinstance(exc, HTTPError) else ""
            minimum = int(wait) if wait.isdecimal() else 0
            if attempt == len(RETRY_DELAYS):
                raise TemporaryFailure(f"{label}: {reason}", minimum) from None
            delay = max(RETRY_DELAYS[attempt], minimum)
            print(f"{label}: {reason}. Retry {attempt + 1} in {delay}s", flush=True)
            time.sleep(delay)


class NoRedirect(HTTPRedirectHandler):
    def redirect_request(self, *args, **kwargs):
        return None


def tag_commit(url, tag):
    filenames(tag)
    ref = f"refs/tags/{tag}"
    result = subprocess.check_output(
        ["git", "ls-remote", "--exit-code", url, ref, ref + "^{}"], text=True,
        env={**os.environ, "GIT_TERMINAL_PROMPT": "0", "GITEE_TOKEN": ""},
        timeout=60,
    )
    refs = {line.split()[1]: line.split()[0] for line in result.splitlines()}
    return refs.get(ref + "^{}", refs[ref])


class Gitee:
    def __init__(self, repo, token):
        self.url = f"https://gitee.com/api/v5/repos/{repo}/releases"
        self.token = token

    def request(self, path, fields=None, file=None):
        request = Request(self.url + path, headers={"Accept": "application/json"})
        if file:
            boundary = uuid4().hex
            request.add_header("Content-Type", "multipart/form-data; boundary=" + boundary)
            request.data = (
                f'--{boundary}\r\nContent-Disposition: form-data; name="access_token"\r\n\r\n'
                f'{self.token}\r\n--{boundary}\r\nContent-Disposition: form-data; name="file"; '
                f'filename="{file.name}"\r\nContent-Type: application/octet-stream\r\n\r\n'
            ).encode() + file.read_bytes() + f"\r\n--{boundary}--\r\n".encode()
        elif fields:
            request.data = urlencode({**fields, "access_token": self.token}).encode()
        try:
            with build_opener(NoRedirect).open(request, timeout=UPLOAD_TIMEOUT if file else 120) as response:
                return json.load(response)
        except HTTPError as exc:
            if exc.code == 404 and path.startswith("/tags/") and not request.data:
                return None
            if transient(exc):
                raise
            raise RuntimeError(f"Gitee {request.get_method()} {path}: HTTP {exc.code}") from None

    def download(self, path, size):
        # No credentials on downloads, which may redirect to object storage.
        with urlopen(self.url + path, timeout=120) as response:
            length = response.headers.get("Content-Length", "")
            data = response.read(size + 1)
            if length.isdecimal() and len(data) < int(length) <= size:
                raise IncompleteRead(data, int(length) - len(data))
            return data


def mirror(api, tag, commit, notes, directory):
    verify(directory, tag)

    def ensure_release(_):
        # A lost POST response does not mean the write failed.
        release = api.request("/tags/" + tag)
        if release is None:
            release = api.request("", fields=dict(tag_name=tag, target_commitish=commit,
                                  name=f"{PRODUCT} {tag}", body=notes, prerelease="false"))
        if release["tag_name"] != tag or release.get("prerelease"):
            raise ValueError("Unexpected Gitee release")
        return release

    release = retry("Gitee release", ensure_release)
    path = f"/{int(release['id'])}/attach_files"

    def inventory(_=None):
        items = api.request(path + "?per_page=100")
        assets = {item["name"]: item for item in items}
        if len(items) >= 100 or len(assets) != len(items):
            raise ValueError("Incomplete or ambiguous Gitee attachment list")
        return assets

    assets = retry("Gitee attachments", inventory)

    def ensure_asset(name, first_lookup):
        file = directory / name
        # Never repeat a POST using cached state after a network failure.
        known = assets if first_lookup else inventory()
        asset = known.get(name)
        if asset is None:
            asset = api.request(path, file=file)
        if asset["name"] != name:
            raise ValueError("Unexpected attachment name")
        return int(asset["id"])

    # Validate existing files before filling gaps in a partial release.
    for name in sorted(filenames(tag), key=lambda n: n not in assets):
        asset_id = retry(name, lambda attempt: ensure_asset(name, attempt == 0))
        file = directory / name
        size = file.stat().st_size

        def download(_):
            return api.download(f"{path}/{asset_id}/download", size)

        if sha(retry("Download " + name, download)) != sha(file.read_bytes()):
            raise ValueError(f"Gitee checksum mismatch: {name}. No assets overwritten.")
        print("Verified", name, flush=True)


def checked_commit(tag):
    project = json.loads((ROOT / "project.json").read_text(encoding="utf8"))
    github, gitee = project["github"], project["gitee"]
    if not all(re.fullmatch(r"[\w-]+/[\w.-]+", r, re.ASCII) for r in (github, gitee)):
        sys.exit("Invalid repository configuration")
    commit = retry("GitHub tag", lambda _: tag_commit(f"https://github.com/{github}.git", tag))
    if commit != retry("Gitee tag", lambda _: tag_commit(f"https://gitee.com/{gitee}.git", tag)):
        sys.exit("The two release tags point to different commits. Sync tags first.")
    return gitee, commit


def main(tag, directory, notes_file):
    verify(directory, tag)
    token = os.environ.pop("GITEE_TOKEN", "")
    if not token:
        sys.exit("Configure GITEE_TOKEN and retry the mirror job.")
    notes = notes_file.read_text(encoding="utf8")
    original = None
    for recovery in (False, True):
        try:
            target = checked_commit(tag)
            if original and original != target:
                sys.exit("Release tag moved during recovery")
            original = target
            gitee, commit = target
            mirror(Gitee(gitee, token), tag, commit, notes, directory)
            return
        except TemporaryFailure as exc:
            if recovery:
                sys.exit(f"{exc}. Retry from main with mirror_tag={tag}")
            delay = max(RECOVERY_DELAY, exc.retry_after)
            print(f"{exc}. Rechecking release and resuming in {delay}s", flush=True)
            time.sleep(delay)


if __name__ == "__main__":
    if sys.argv[1] == "--check-tags":
        _, commit = checked_commit(sys.argv[2])
        if commit != subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip():
            sys.exit("Release tag moved since checkout")
    else:
        main(sys.argv[1], Path(sys.argv[2]), Path(sys.argv[3]))
