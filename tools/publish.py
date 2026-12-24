"""Run from main. No credentials, builds or release uploads on the developer PC."""
import argparse
import json
import subprocess
import sys

from tools.release import ROOT, filenames, version


def git(*args):
    return subprocess.check_output(["git", "--no-replace-objects", *args],
                                   text=True, timeout=120).strip()


def remote_refs(url, ref):
    lines = git("ls-remote", url, ref, ref + "^{}").splitlines()
    return {key: oid for oid, key in (line.split() for line in lines)}


def publish(tag, dry_run):
    filenames(tag)
    if tag != version():
        sys.exit("Expected " + version())
    if git("branch", "--show-current") != "main" or git("status", "--porcelain"):
        sys.exit("Commit changes on a clean main branch first.")
    subprocess.run([sys.executable, "-B", "-X", "utf8", "tools/release.py", "notes", tag],
                   check=True, stdout=subprocess.DEVNULL)
    head = git("rev-parse", "HEAD")
    ref = "refs/tags/" + tag
    project = json.loads((ROOT / "project.json").read_bytes())
    urls = {host: f"git@{host}.com:{project[host]}.git" for host in ("gitee", "github")}
    remotes = set(git("remote").splitlines())
    names = {"gitee": "gitee", "github": "github" if "github" in remotes else "origin"}
    local = git("tag", "--list", tag)
    if local and (git("cat-file", "-t", ref) != "tag" or git("rev-parse", ref + "^{commit}") != head):
        sys.exit("Local tag conflict")
    oid = git("rev-parse", ref) if local else None
    pending = []
    for host, url in urls.items():
        remote = names[host]
        if git("remote", "get-url", "--all", remote) != url:
            sys.exit("Unexpected fetch URL for " + remote)
        if remote_refs(remote, "refs/heads/main").get("refs/heads/main") != head:
            sys.exit("Sync main first: " + host)
        old = remote_refs(remote, ref)
        if old:
            if host == "github" or old != {ref: oid, ref + "^{}": head}:
                sys.exit("Existing release tag protected: " + host + " " + tag)
            continue  # Resume only after a matching Gitee-first push.
        targets = git("remote", "get-url", "--push", "--all", remote).splitlines()
        if targets != [url] and not (host == "github" and targets == [url, urls["gitee"]]):
            sys.exit("Push disabled or unexpected destination: " + remote)
        pending.append(remote)
    for remote in pending:
        git("push", "--dry-run", "--no-follow-tags", remote, f"{oid or head}:{ref}")
    print("Checked", tag, head)
    if dry_run:
        return
    if not local:
        git("tag", "-a", tag, "-m", tag, head)
        oid = git("rev-parse", ref)
    for remote in pending:
        if remote_refs(remote, ref) or remote_refs(remote, "refs/heads/main").get("refs/heads/main") != head:
            sys.exit("Remote moved. Stop and inspect " + remote)
        git("push", "--no-follow-tags", remote, f"{oid}:{ref}")
        if remote_refs(remote, ref) != {ref: oid, ref + "^{}": head}:
            sys.exit("Check remote tag: " + remote)
    print("Tags verified. Follow https://github.com/" + project["github"] + "/actions")


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("version")
    parser.add_argument("--dry-run", action="store_true")
    args = parser.parse_args()
    publish("v" + args.version, args.dry_run)
