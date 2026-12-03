# SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
# SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

"""Maintain the Studio release PR from a trusted checkout of main."""

from datetime import datetime, timezone
import json
import os
from pathlib import Path
import subprocess
import time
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
        and (pr["head"]["repo"] or {}).get("full_name") == repository
        and pr["base"]["ref"] == "main"
        and pr["base"]["repo"]["full_name"] == repository
        and pr["user"]["login"] == app_login
        and pr["user"]["type"] == "Bot"
    ]
    if len(candidates) > 1:
        raise SystemExit("Keep one open Studio release PR.")
    return candidates[0] if candidates else None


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


def remote_main():
    return output("git", "ls-remote", "--exit-code", "origin", "refs/heads/main").split()[0]


def require_pr_state(repository, app_login, expected):
    if pr_state(open_release_pr(repository, app_login)) != expected:
        raise SystemExit("The release PR changed. Run the workflow again.")


def require_pushed_pr_state(repository, app_login, pr, ref, commit):
    previous = pr_state(pr)
    expected = (pr["number"], True, commit)
    for check in range(6):
        head = output("git", "ls-remote", "origin", ref).partition("\t")[0]
        if head != commit:
            raise SystemExit(
                f"The release branch changed. Expected {commit}, found {head or 'no ref'}."
                " Run the workflow again."
            )
        actual = pr_state(open_release_pr(repository, app_login))
        if actual == expected:
            return
        if actual != previous:
            break
        if check < 5:
            print(f"Wait for GitHub to report release PR #{pr['number']} at {commit}.", flush=True)
            time.sleep(1)
    raise SystemExit(
        f"The release PR state did not match. Expected {expected}, found {actual}."
        " Run the workflow again."
    )


def mark_ready(repository, app_login, pr, reviewed_head):
    if not pr or pr["head"]["sha"] != reviewed_head:
        raise SystemExit("Specify the current release PR head. Review it before retrying.")
    ref = f"refs/heads/{pr['head']['ref']}"
    subprocess.run(["git", "fetch", "--no-tags", "origin", ref], check=True)
    if output("git", "rev-parse", "FETCH_HEAD") != reviewed_head:
        raise SystemExit("The release branch changed. Review it before retrying.")
    subprocess.run(["git", "fetch", "--no-tags", "origin", "refs/heads/main"], check=True)
    main = output("git", "rev-parse", "FETCH_HEAD")
    if subprocess.run(["git", "merge-base", "--is-ancestor", main, reviewed_head]).returncode != 0:
        raise SystemExit("Refresh the release PR against current main. Review it before retrying.")
    if not pr["draft"]:
        print(f"Release PR #{pr['number']} is already ready at {reviewed_head}.")
        return
    require_pr_state(repository, app_login, pr_state(pr))
    if remote_main() != main:
        raise SystemExit("Main changed. Refresh the release PR before retrying.")
    subprocess.run(["gh", "pr", "ready", str(pr["number"]), "--repo", repository], check=True)
    print(f"Marked release PR #{pr['number']} ready at {reviewed_head}.")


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
    if remote_main() != main:
        print("A newer revision of main is available.")
        return
    expected = pr_state(pr)
    pushed = None
    if not pr or len(parents) > 1 or output("git", "rev-parse", f"{parents[0]}^{{tree}}") != tree:
        app_id = output("gh", "api", f"users/{quote(app_login, safe='')}", "--jq", ".id")
        email = f"{app_id}+{app_login}@users.noreply.github.com"
        # Use the prepared main tree and retain both parents. A normal push
        # rejects a new remote commit that the prepared commit does not contain.
        parent_args = [arg for parent in parents for arg in ("-p", parent)]
        pushed = output(
            "git", "-c", f"user.name={app_login}", "-c", f"user.email={email}",
            "commit-tree", tree, *parent_args, "-m", title,
        )
        require_pr_state(repository, app_login, expected)
        subprocess.run(
            ["git", "-c", "credential.helper=", "-c", "credential.helper=!gh auth git-credential",
             "push", "origin", f"{pushed}:{ref}"],
            check=True,
        )

    if pr:
        if pr["title"] != title:
            if pushed is None:
                require_pr_state(repository, app_login, expected)
            else:
                require_pushed_pr_state(repository, app_login, pr, ref, pushed)
            print(output("gh", "api", "--method", "PATCH", f"repos/{repository}/pulls/{pr['number']}",
                         "-f", f"title={title}", "--jq", ".html_url"))
    else:
        require_pr_state(repository, app_login, None)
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
    if reviewed_head := os.environ.get("REVIEWED_HEAD"):
        mark_ready(repository, app_login, pr, reviewed_head)
        return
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
