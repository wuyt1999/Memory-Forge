"""Select one immutable artifact from successful CI on this exact main commit."""
import json
import os
from pathlib import Path
import re
import subprocess

from tools.release import version


def api(path):
    return json.loads(subprocess.check_output(["gh", "api", path], timeout=45))


def select(repo, commit, required, get=api):
    base = f"repos/{repo}/actions"
    query = f"branch=main&event=push&status=success&head_sha={commit}"
    runs = get(f"{base}/workflows/windows.yml/runs?{query}")["workflow_runs"]
    for run in runs:
        if not (run["status"] == "completed" and run["conclusion"] == "success"
                and run["event"] == "push" and run["head_branch"] == "main"
                and run["head_sha"] == commit and run["path"] == ".github/workflows/windows.yml"
                and run["repository"]["full_name"] == repo
                and (run.get("head_repository") or {}).get("full_name") == repo):
            continue
        run_id = int(run["id"])
        url = f"{base}/runs/{run_id}"
        jobs = get(url + "/jobs?filter=latest&per_page=100")["jobs"]
        passed = {job["name"] for job in jobs if job["conclusion"] == "success"}
        if not required <= passed:
            continue
        artifacts = get(url + "/artifacts?name=windows-x64")["artifacts"]
        if len(artifacts) != 1:
            continue
        asset = artifacts[0]
        if (asset["name"] == "windows-x64" and not asset["expired"]
                and asset["size_in_bytes"] > 0
                and re.fullmatch(r"sha256:[0-9a-f]{64}", asset.get("digest") or "")):
            return run_id, int(asset["id"]), asset["digest"]
    return None


def main():
    repo = os.environ["GITHUB_REPOSITORY"]
    commit = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
    required = set(os.environ["REQUIRED_JOBS"].split())
    tag = version()
    if os.environ["GITHUB_REF_TYPE"] == "tag" and os.environ["GITHUB_REF_NAME"] != tag:
        raise SystemExit("Tag differs from the project version")
    try:
        source = select(repo, commit, required)
    except (subprocess.SubprocessError, json.JSONDecodeError):
        print("::warning::CI records unavailable, falling back to a full build")
        source = None
    if source is None:
        print(f"No verified artifact for {commit}. Full build required.")
        return
    run_id, asset_id, digest = source
    with Path(os.environ["GITHUB_OUTPUT"]).open("a") as out:
        print(f"run={run_id}\nasset={asset_id}\ntag={tag}", file=out)
    message = (f"Selected [main CI run {run_id}](https://github.com/{repo}/actions/runs/{run_id}) "
               f"for `{commit}` · artifact `{asset_id}` · `{digest}`")
    print(message)
    with Path(os.environ["GITHUB_STEP_SUMMARY"]).open("a") as summary:
        print(message, file=summary)


if __name__ == "__main__":
    main()
