#!/usr/bin/env python3
# SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
# SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

"""Tag one approved Studio release and dispatch the stable workflow."""

import argparse
import json
import os
from pathlib import Path
import subprocess
import sys
import time
import tomllib

from stable_release import (
    API, COMMIT_PATTERN, GITHUB_ID_PATTERN, REPOSITORY, api, changelog_section, check_commit, check_main_commit,
    check_release_pr, command, head, pages, release_pr_matches, releases_for_tag, require, stable,
)

TAG_TEMPLATE = "v{{ version }}"


def version_at(commit):
    manifest = tomllib.loads(command("git", "show", f"{commit}:Cargo.toml", timeout=20))
    require(manifest["workspace"]["package"]["publish"] is False, "Disable Cargo publishing for Studio.")
    return manifest["workspace"]["package"]["version"]


def check_entry():
    require(
        os.environ["GITHUB_REPOSITORY"] == REPOSITORY
        and os.environ["GITHUB_REF"] == "refs/heads/main"
        and os.environ["GITHUB_REF_PROTECTED"] == "true"
        and os.environ["GITHUB_EVENT_NAME"] == "push",
        "Use a protected main push in the canonical Studio repository.",
    )
    commit = os.environ["GITHUB_SHA"]
    require(COMMIT_PATTERN.fullmatch(commit) and head() == commit, "Check out the exact main push commit.")
    return commit


def find_release_pr(commit):
    # GitHub can associate the commit with its PR after it sends the push event.
    for attempt in range(6):
        matches = [
            pull_request["number"] for pull_request in pages(f"{API}/commits/{commit}/pulls")
            if release_pr_matches(pull_request, commit)
        ]
        if matches or attempt == 5:
            break
        time.sleep(10)
    require(len(matches) == 1, "Change the Studio version through one release PR from the configured App.")
    return str(matches[0])


def candidate(commit):
    parents = command("git", "show", "-s", "--format=%P", commit, timeout=20).split()
    if not parents or version_at(commit) == version_at(parents[0]):
        print("This main commit does not change the Studio version.")
        return
    require(os.environ.get("RELEASE_APP_SLUG"), "Set the release App slug.")
    require(os.environ.get("RELEASE_OWNER"), "Set the release owner.")
    pull_request = find_release_pr(commit)
    parent = check_release_pr(pull_request, commit)
    tag = f"v{version_at(commit)}"
    require(stable(tag) > stable(f"v{version_at(parent)}"), "Increase the Studio version.")
    check_main_commit(commit)
    with Path(os.environ["GITHUB_OUTPUT"]).open("a", encoding="utf-8") as output:
        print(f"commit={commit}\ntag={tag}\nrelease-pr={pull_request}", file=output)


def check_tag_only_config():
    config = tomllib.loads(Path("release-plz.toml").read_text(encoding="utf-8"))
    workspace = config["workspace"]
    require(
        workspace.get("git_only") is True
        and workspace.get("release_always") is False
        and workspace.get("git_tag_enable") is False
        and workspace.get("git_release_enable") is False
        and workspace.get("git_tag_name") == TAG_TEMPLATE,
        "Configure release-plz to create only Studio product tags after a release PR.",
    )
    tagged = []
    for package in config["package"]:
        require(
            package.get("git_only", True) is True
            and package.get("git_release_enable", False) is False,
            "Disable package publishing in release-plz.",
        )
        if package.get("git_tag_enable"):
            require(package.get("git_tag_name", TAG_TEMPLATE) == TAG_TEMPLATE, "Use the Studio product tag.")
            tagged.append(package["name"])
    require(tagged == ["studio-app"], "Enable tag creation only for studio-app.")


def check_output(result, tag):
    output = json.loads(result) if result else {}
    require(isinstance(output, dict), "Check the release-plz JSON output.")
    releases = output.get("releases", [])
    require(isinstance(releases, list) and all(isinstance(item, dict) for item in releases),
            "Check the release-plz JSON output.")
    product = [item for item in releases if item.get("package_name") == "studio-app"]
    require(len(product) == 1, "Require one studio-app record in the release-plz output.")
    require(
        all(item.get("package_name") in ("studio-app", "studio-engine", "studio-domain", "studio-ipc", "studio-ui")
            and item.get("version") == tag[1:] and item.get("tag") == tag for item in releases),
        "Check the release-plz product packages, version and tag.",
    )


def create_tag(tag, commit):
    check_main_commit(commit)
    require(tag == f"v{version_at(commit)}", "Use the tag for the checked-out Studio version.")
    release, _ = releases_for_tag(pages(f"{API}/releases"), tag)
    existing_tag = command("git", "ls-remote", "--refs", "origin", f"refs/tags/{tag}", timeout=30)
    if existing_tag:
        require(check_commit(tag) == commit, "The existing tag must match the approved release commit.")
        require(release is None or release["draft"], "Use the public delivery check for the published tag.")
        raise ValueError(f"Dispatch the stable workflow at existing tag {tag} as the release owner.")
    require(release is None, "Use a version without a GitHub Release.")
    check_tag_only_config()
    changelog_section(tag, commit)
    require(os.environ.get("GIT_TOKEN"), "Configure the release App token for tag creation.")
    require(os.environ.get("APP_SLUG") == os.environ["RELEASE_APP_SLUG"], "Use the configured release App.")
    try:
        result = command(os.environ["RELEASE_PLZ"], "release", "--repo-url",
                         f"https://github.com/{REPOSITORY}", "-o", "json")
    except subprocess.SubprocessError as error:
        raise ValueError(f"Check release-plz and the protected tag creation rule for {tag}.") from error
    check_output(result, tag)
    require(check_commit(tag) == commit, "Keep the tag at the approved release commit.")


def dispatch(tag, commit, pull_request):
    require(check_commit(tag) == commit, "Keep the tag at the approved release commit.")
    run_id = os.environ["GITHUB_RUN_ID"]
    attempt = os.environ["GITHUB_RUN_ATTEMPT"]
    require(GITHUB_ID_PATTERN.fullmatch(run_id), "Use the GitHub run ID for the dispatch.")
    require(GITHUB_ID_PATTERN.fullmatch(attempt), "Use the GitHub run attempt for the dispatch.")
    try:
        api(f"{API}/actions/workflows/release.yml/dispatches", "--method", "POST",
            "-f", f"ref={tag}", "-f", f"inputs[producer-run-id]={run_id}",
            "-f", f"inputs[producer-run-attempt]={attempt}",
            "-f", f"inputs[release-pr-number]={pull_request}")
    except subprocess.SubprocessError as error:
        raise ValueError(f"Dispatch the stable workflow at existing tag {tag} as the release owner.") from error
    print(f"Requested stable delivery for {tag} at {commit}.")


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("step", choices=("candidate", "tag", "dispatch"))
    args = parser.parse_args()
    try:
        commit = check_entry()
        if args.step == "candidate":
            candidate(commit)
        else:
            require(commit == os.environ["RELEASE_COMMIT"], "Check out the approved release commit.")
            tag = os.environ["RELEASE_TAG"]
            stable(tag)
            pull_request = os.environ["RELEASE_PR_NUMBER"]
            check_release_pr(pull_request, commit)
            if args.step == "tag":
                create_tag(tag, commit)
            else:
                dispatch(tag, commit, pull_request)
    except (ValueError, KeyError, TypeError, OSError, subprocess.SubprocessError) as error:
        print(f"Release {args.step} failed. {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    sys.exit(main())
