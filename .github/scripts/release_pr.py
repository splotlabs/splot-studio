# SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
# SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

"""Maintain the Studio release PR from a trusted checkout of main."""

from datetime import datetime, timezone
import json
import os
from pathlib import Path
import subprocess
import tomllib
from urllib.parse import quote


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
            or pr["base"]["repo"]["full_name"] != repository
            or (pr["head"]["repo"] or {}).get("full_name") != repository
            or pr["user"]["login"] != app_login or pr["user"]["type"] != "Bot"):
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


def update_draft(repository, app_login, pr, main, title):
    branch = (pr["head"]["ref"] if pr else
              f"{BRANCH_PREFIX}{os.environ['GITHUB_RUN_ID']}-{os.environ['GITHUB_RUN_ATTEMPT']}")
    ref = f"refs/heads/{branch}"
    subprocess.run(["git", "check-ref-format", ref], check=True)

    parents = [main]
    if pr:
        subprocess.run(["git", "fetch", "--no-tags", "origin", ref], check=True)
        old_head = output("git", "rev-parse", "FETCH_HEAD")
        if old_head != pr["head"]["sha"]:
            raise SystemExit("The release branch changed. Run the workflow again.")
        parents = [old_head]
        if subprocess.run(["git", "merge-base", "--is-ancestor", main, old_head]).returncode != 0:
            parents.append(main)

    subprocess.run(["git", "add", "--", *RELEASE_FILES], check=True)
    tree = output("git", "write-tree")
    if output("git", "ls-remote", "--exit-code", "origin", "refs/heads/main").split()[0] != main:
        print("A newer revision of main is available.")
        return
    if pr_state(open_release_pr(repository, app_login)) != pr_state(pr):
        raise SystemExit("The release PR changed. Run the workflow again.")

    if not pr or len(parents) > 1 or output("git", "rev-parse", f"{parents[0]}^{{tree}}") != tree:
        app_id = output("gh", "api", f"users/{quote(app_login, safe='')}", "--jq", ".id")
        email = f"{app_id}+{app_login}@users.noreply.github.com"
        # Use the prepared main tree and retain both parents. A normal push
        # rejects a new remote commit that the prepared commit does not contain.
        parent_args = [arg for parent in parents for arg in ("-p", parent)]
        commit = output(
            "git", "-c", f"user.name={app_login}", "-c", f"user.email={email}",
            "commit-tree", tree, *parent_args, "-m", title,
        )
        subprocess.run(
            ["git", "-c", "credential.helper=", "-c", "credential.helper=!gh auth git-credential",
             "push", "origin", f"{commit}:{ref}"],
            check=True,
        )

    if pr:
        if pr["title"] != title:
            print(output("gh", "api", "--method", "PATCH", f"repos/{repository}/pulls/{pr['number']}",
                         "-f", f"title={title}", "--jq", ".html_url"))
    else:
        if open_release_pr(repository, app_login):
            raise SystemExit("A release PR already exists. Run the workflow again.")
        print(output(
            "gh", "api", "--method", "POST", f"repos/{repository}/pulls",
            "-f", "base=main", "-f", f"head={branch}", "-F", "draft=true", "-f", f"title={title}",
            "-f", "body=Review the Studio version and notes in `CHANGELOG.md` before merging.",
            "--jq", ".html_url",
        ))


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
    # Check the generated files before updating the release branch.
    subprocess.run(["release-plz", "update", *options], env=env, check=True)
    changed = set(output("git", "diff", "--name-only", "HEAD").splitlines())
    if changed - set(RELEASE_FILES) or output("git", "ls-files", "--others", "--exclude-standard"):
        raise SystemExit("Limit release changes to the workspace version, lockfile, and changelog.")
    if not changed:
        return
    baseline = output("git", "show", "HEAD:Cargo.lock")
    if external_packages(baseline) != external_packages(Path("Cargo.lock").read_text()):
        raise SystemExit("Keep the locked Splot revision and external dependencies.")
    version = tomllib.loads(Path("Cargo.toml").read_text())["workspace"]["package"]["version"]
    update_draft(repository, app_login, pr, output("git", "rev-parse", "HEAD"), f"chore: release v{version}")


if __name__ == "__main__":
    main()
