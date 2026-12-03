# SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
# SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

"""Maintain the Studio release PR from a trusted checkout of main."""

from datetime import datetime, timezone
import json
import os
from pathlib import Path
import subprocess
import tomllib


RELEASE_FILES = ("Cargo.toml", "Cargo.lock", "CHANGELOG.md")
BRANCH_PREFIX = "release-plz-"


def output(*args):
    return subprocess.check_output(args, text=True).strip()


def pages(endpoint):
    return [
        item
        for page in json.loads(output("gh", "api", "--paginate", "--slurp", endpoint))
        for item in page
    ]


def open_release_pr(repository, app_login):
    candidates = [
        pr for pr in pages(f"repos/{repository}/pulls?state=open&per_page=100")
        if pr["head"]["ref"].startswith(BRANCH_PREFIX)
    ]
    if len(candidates) > 1:
        raise SystemExit("Keep one open Studio release PR.")
    if not candidates:
        return None
    pr = candidates[0]
    if (pr["base"]["ref"] != "main"
            or (pr["head"]["repo"] or {}).get("full_name") != repository
            or pr["user"]["login"] != app_login):
        raise SystemExit(f"Check the author and branches of release PR #{pr['number']}.")
    return pr


def edited_by_reviewer(repository, pr, app_login):
    commits = pages(f"repos/{repository}/pulls/{pr['number']}/commits?per_page=100")
    return not commits or any((commit["author"] or {}).get("login") != app_login for commit in commits)


def pr_state(pr):
    if pr:
        return pr["number"], pr["draft"], pr["head"]["sha"]
    return None


def external_packages(lockfile):
    return sorted(
        (package["name"], package["version"], package["source"], package.get("checksum", ""))
        for package in tomllib.loads(lockfile)["package"] if "source" in package
    )


def main():
    repository = os.environ["GITHUB_REPOSITORY"]
    repo_url = f"{os.environ['GITHUB_SERVER_URL']}/{repository}"
    app_slug = os.environ["APP_SLUG"]
    if not app_slug or app_slug != os.environ["EXPECTED_APP_SLUG"]:
        raise SystemExit("Set RELEASE_PLZ_APP_SLUG to the Studio release App slug.")
    if output("git", "status", "--porcelain"):
        raise SystemExit("Use a clean checkout of main.")
    app_login = f"{app_slug}[bot]"
    pr = open_release_pr(repository, app_login)
    if pr and (not pr["draft"] or edited_by_reviewer(repository, pr, app_login)):
        print(f"Release PR #{pr['number']} is ready for review or has manual edits. Leave it for review.")
        return

    env = dict(os.environ, GIT_TOKEN=os.environ["GH_TOKEN"])
    date = datetime.now(timezone.utc).date().isoformat()
    options = ["--repo-url", repo_url, "--release-date", date]
    # Compare dependencies before release-plz can write to GitHub.
    subprocess.run(["release-plz", "update", *options], env=env, check=True)
    changed = set(output("git", "diff", "--name-only", "HEAD").splitlines())
    if changed - set(RELEASE_FILES) or output("git", "ls-files", "--others", "--exclude-standard"):
        raise SystemExit("Limit release changes to the workspace version, lockfile, and changelog.")
    if not changed:
        return
    baseline = output("git", "show", "HEAD:Cargo.lock")
    if external_packages(baseline) != external_packages(Path("Cargo.lock").read_text()):
        raise SystemExit("Keep the locked Splot revision and external dependencies.")
    expected = {name: Path(name).read_bytes() for name in RELEASE_FILES}

    if pr and all(
        subprocess.check_output(["gh", "api", "-H", "Accept: application/vnd.github.raw+json",
                                 f"repos/{repository}/contents/{name}?ref={pr['head']['sha']}"])
        == data
        for name, data in expected.items()
    ):
        print(f"Release PR #{pr['number']} already has the prepared version and notes.")
        return

    head = output("git", "rev-parse", "HEAD")
    if output("git", "ls-remote", "--exit-code", "origin", "refs/heads/main").split()[0] != head:
        print("A newer revision of main is available.")
        return
    current = open_release_pr(repository, app_login)
    if pr_state(current) != pr_state(pr):
        raise SystemExit("The release PR changed. Run the workflow again.")

    # Restore only the files generated above in this disposable checkout.
    subprocess.run(["git", "restore", "--source", "HEAD", "--", *RELEASE_FILES], check=True)
    subprocess.run(["release-plz", "release-pr", *options], env=env, check=True)


if __name__ == "__main__":
    main()
