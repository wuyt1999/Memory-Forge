"""Mirror verified public GitHub assets. Never delete or replace a remote file."""
import json
import os
from pathlib import Path
import re
import subprocess
import sys
from urllib.error import HTTPError
from urllib.parse import urlencode
from urllib.request import HTTPRedirectHandler, Request, build_opener, urlopen
from uuid import uuid4

from tools.release import ROOT, PRODUCT, filenames, sha, verify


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
            with build_opener(NoRedirect).open(request, timeout=120) as response:
                return json.load(response)
        except HTTPError as exc:
            if exc.code == 404 and path.startswith("/tags/") and not request.data:
                return None
            raise RuntimeError(f"Gitee {request.get_method()} {path}: HTTP {exc.code}") from None

    def download(self, path, size):
        # No credentials on downloads, which may redirect to object storage.
        with urlopen(self.url + path, timeout=120) as response:
            return response.read(size + 1)


def mirror(api, tag, commit, notes, directory):
    verify(directory, tag)
    release = api.request("/tags/" + tag)
    if release is None:
        release = api.request("", fields=dict(tag_name=tag, target_commitish=commit,
                              name=f"{PRODUCT} {tag}", body=notes, prerelease="false"))
    if release["tag_name"] != tag or release.get("prerelease"):
        raise ValueError("Unexpected Gitee release")
    path = f"/{int(release['id'])}/attach_files"
    assets = {item["name"]: item for item in api.request(path + "?per_page=100")}
    for name in filenames(tag):
        file = directory / name
        asset = assets.get(name)
        if asset is None:
            asset = api.request(path, file=file)
        if asset["name"] != name:
            raise ValueError("Unexpected attachment name")
        data = api.download(f"{path}/{int(asset['id'])}/download", file.stat().st_size)
        if sha(data) != sha(file.read_bytes()):
            raise ValueError(f"Gitee checksum mismatch: {name}. No assets overwritten.")
        print("Verified", name)


def checked_commit(tag):
    project = json.loads((ROOT / "project.json").read_text(encoding="utf8"))
    github, gitee = project["github"], project["gitee"]
    if not all(re.fullmatch(r"[\w-]+/[\w.-]+", r, re.ASCII) for r in (github, gitee)):
        sys.exit("Invalid repository configuration")
    commit = tag_commit(f"https://github.com/{github}.git", tag)
    if commit != tag_commit(f"https://gitee.com/{gitee}.git", tag):
        sys.exit("The two release tags point to different commits. Sync tags first.")
    return gitee, commit


def main(tag, directory, notes_file):
    verify(directory, tag)
    token = os.environ.pop("GITEE_TOKEN", "")
    if not token:
        sys.exit("Configure GITEE_TOKEN and retry the mirror job.")
    gitee, commit = checked_commit(tag)
    mirror(Gitee(gitee, token), tag, commit, notes_file.read_text(encoding="utf8"), directory)


if __name__ == "__main__":
    if sys.argv[1] == "--check-tags":
        _, commit = checked_commit(sys.argv[2])
        if commit != subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip():
            sys.exit("Release tag moved since checkout")
    else:
        main(sys.argv[1], Path(sys.argv[2]), Path(sys.argv[3]))
