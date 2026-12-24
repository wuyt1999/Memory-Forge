"""Select one immutable artifact from successful CI on matching main build inputs."""
import json
import os
from pathlib import Path
import re
import subprocess

from tools.release import version


def api(path):
    return json.loads(subprocess.check_output(["gh", "api", path], timeout=45))


# Kept in sync with both windows.yml path filters by test_reuse.py.
DOCS = (
    ".gitignore", "README*.md", "CHANGELOG.md", "CONTRIBUTING.md", "SECURITY.md",
    "AGENTS.md", "docs/*.md", "docs/*.png", "docs/archive/*.md",
    "docs/images/**", "docs/badges/**", "docs/mockups/**",
)


def eligible_commits(commit, cwd=None):
    """Newest first. Stop at the first parent transition that changed build inputs."""
    history = subprocess.check_output(
        ["git", "rev-list", "--first-parent", "--max-count=101", commit],
        cwd=cwd, text=True, timeout=15,
    ).splitlines()
    if not history or history[0] != commit:
        return [commit]
    exclusions = [":(top,exclude,glob)" + pattern for pattern in DOCS]
    for index, (child, parent) in enumerate(zip(history, history[1:])):
        # Comparing each edge also rejects code changes later reverted, moves
        # into a docs folder and merges that introduce non-documentation files.
        result = subprocess.run(
            ["git", "diff", "--quiet", "--no-renames", "--ignore-submodules=none",
             parent, child, "--", ":/", *exclusions], cwd=cwd, timeout=10,
        )
        if result.returncode != 0:
            return history[:index + 1]
    return history


def select(repo, commits, required, get=api):
    base = f"repos/{repo}/actions"
    rank = {sha: i for i, sha in enumerate(commits)}
    query = "branch=main&event=push&status=success&per_page=100"
    if len(commits) == 1:
        query += f"&head_sha={commits[0]}"
    runs = get(f"{base}/workflows/windows.yml/runs?{query}")["workflow_runs"]
    # Rerunning an older job must not displace a closer qualifying build.
    for run in sorted(runs, key=lambda r: rank.get(r["head_sha"], len(rank))):
        if not (run["status"] == "completed" and run["conclusion"] == "success"
                and run["event"] == "push" and run["head_branch"] == "main"
                and run["head_sha"] in rank and run["path"] == ".github/workflows/windows.yml"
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
            return run_id, int(asset["id"]), asset["digest"], run["head_sha"]
    return None


def main():
    repo = os.environ["GITHUB_REPOSITORY"]
    commit = subprocess.check_output(["git", "rev-parse", "HEAD"], text=True).strip()
    required = set(os.environ["REQUIRED_JOBS"].split())
    tag = version()
    if os.environ["GITHUB_REF_TYPE"] == "tag" and os.environ["GITHUB_REF_NAME"] != tag:
        raise SystemExit("Tag differs from the project version")
    try:
        commits = eligible_commits(commit)
        trigger = os.environ.get("TRIGGER_SHA")
        if trigger and trigger not in commits:
            print("New build inputs on main. Skip the superseded CI rehearsal.")
            with Path(os.environ["GITHUB_OUTPUT"]).open("a") as out:
                print("superseded=true", file=out)
            return
        source = select(repo, commits, required)
    except (subprocess.SubprocessError, json.JSONDecodeError):
        print("::warning::CI records unavailable, falling back to a full build")
        source = None
    if source is None:
        print(f"No verified artifact for {commit}. Full build required.")
        return
    run_id, asset_id, digest, built = source
    with Path(os.environ["GITHUB_OUTPUT"]).open("a") as out:
        print(f"run={run_id}\nasset={asset_id}\ntag={tag}", file=out)
    message = (f"Selected [main CI run {run_id}](https://github.com/{repo}/actions/runs/{run_id}) "
               f"built from `{built}` for `{commit}` ({commits.index(built)} docs-only commits) · artifact `{asset_id}` · `{digest}`")
    print(message)
    with Path(os.environ["GITHUB_STEP_SUMMARY"]).open("a") as summary:
        print(message, file=summary)


if __name__ == "__main__":
    main()
