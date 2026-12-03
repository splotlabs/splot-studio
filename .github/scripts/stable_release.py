#!/usr/bin/env python3
# SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
# SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

import argparse
import hashlib
from concurrent.futures import ThreadPoolExecutor
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tarfile
import time
import zipfile

from verify_stable_downloads import fingerprint, verify

REPOSITORY = "splotlabs/splot-studio"
API = f"repos/{REPOSITORY}"
ROOT = Path(__file__).resolve().parents[2]
TARGET = Path("target")
RAW = TARGET / "release-raw"
FINALIZED = TARGET / "release-finalized"
INPUTS = TARGET / "release-inputs"
SOURCES = TARGET / "release-sources"
CANDIDATE = TARGET / "release-candidate"
TAG_PATTERN = re.compile(r"v(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)")
COMMIT_PATTERN = re.compile(r"[a-f0-9]{40}")
GITHUB_ID_PATTERN = re.compile(r"[1-9][0-9]*")
RELEASE_PRODUCER = ".github/workflows/release-plz-tag.yml"
DISPATCH_JOB = "Dispatch stable release"
ASSET_PATTERN = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]*")
INSTALLER_SUFFIXES = {
    "linux-x86_64": ".AppImage",
    "macos-arm64": "-Setup.pkg",
    "windows-x86_64": "-Setup.exe",
}
CHECKSUM = "SHA256SUMS.txt"
ISSUES = (28, 21, 103, 104, 105, 106, 23, 24, 25, 26, 27, 29)
SIGNING_STATUS = {
    "linux-x86_64": "platform signing not available",
    "macos-arm64": "ad-hoc app signature; unsigned installer",
    "windows-x86_64": "unsigned",
}
SIGNING_NOTICE = (
    "The Windows installer is unsigned. SmartScreen can warn or block installation.\n\n"
    "macOS uses an ad-hoc app signature. The installer is unsigned. "
    "The distribution has no Apple notarization. Gatekeeper can warn or block installation."
)
NOTICES = {
    "LICENSE.md": Path("LICENSE.md"),
    "THIRD-PARTY-NOTICES.md": Path("THIRD-PARTY-NOTICES.md"),
    "FFmpeg-BUILD.md": Path("native/ffmpeg/README.md"),
}


def require(condition, message):
    if not condition:
        raise ValueError(message)


def command(*args, timeout=600):
    # Call sites choose the executable. Pass values as argv entries.
    return subprocess.check_output(args, timeout=timeout).decode().strip()


def api(endpoint, *args, timeout=30):
    result = command("gh", "api", endpoint, *args, timeout=timeout)
    return json.loads(result) if result else None


def pages(endpoint):
    return [record for page in api(endpoint, "--paginate", "--slurp") for record in page]


def stable(tag):
    match = TAG_PATTERN.fullmatch(tag)
    require(match, "Use a stable vX.Y.Z tag.")
    return tuple(map(int, match.groups()))


def releases_for_tag(releases, tag):
    version = stable(tag)
    matching = [release for release in releases if release["tag_name"] == tag]
    require(len(matching) <= 1, "The tag has more than one release.")
    previous = [
        release["tag_name"]
        for release in releases
        if not release["draft"] and not release["prerelease"] and release["tag_name"] != tag
        and TAG_PATTERN.fullmatch(release["tag_name"])
    ]
    latest = max(previous, key=stable, default="")
    require(not latest or version > stable(latest), f"Use a version after {latest}.")
    return (matching[0] if matching else None), latest


def release_ref():
    tag = os.environ["GITHUB_REF_NAME"]
    stable(tag)
    require(os.environ["GITHUB_REPOSITORY"] == REPOSITORY, "Use the canonical Studio repository.")
    require(os.environ["GITHUB_REF"] == f"refs/tags/{tag}", "Select the release tag.")
    require(os.environ["GITHUB_REF_PROTECTED"] == "true", "Protect the stable release tag.")
    return tag


def check_operator():
    owner = os.environ["RELEASE_OWNER"]
    actor = os.environ["RELEASE_ACTOR"]
    triggering_actor = os.environ["RELEASE_TRIGGERING_ACTOR"]
    producer = os.environ.get("RELEASE_PRODUCER_RUN_ID", "")
    attempt = os.environ.get("RELEASE_PRODUCER_RUN_ATTEMPT", "")
    pull_request = os.environ.get("RELEASE_PR_NUMBER", "")
    require(owner, "Set the release owner.")
    if owner == actor == triggering_actor and not any((producer, attempt, pull_request)):
        return
    require(
        actor == "github-actions[bot]" and triggering_actor in (actor, owner)
        and os.environ.get("GITHUB_EVENT_NAME") == "workflow_dispatch",
        "Use the release producer or start the workflow as the release owner.",
    )
    check_producer(producer, attempt, pull_request, head())


def release_pr_matches(pull_request, commit):
    app = os.environ.get("RELEASE_APP_SLUG", "")
    return (
        bool(app)
        and pull_request["user"]["login"] == f"{app}[bot]"
        and pull_request["user"]["type"] == "Bot"
        and (pull_request["head"]["repo"] or {}).get("full_name") == REPOSITORY
        and pull_request["head"]["ref"].startswith("release-plz-")
        and pull_request["base"]["repo"]["full_name"] == REPOSITORY
        and pull_request["base"]["ref"] == "main"
        and pull_request["merge_commit_sha"] == commit
        and bool(pull_request["merged_at"])
    )


def check_release_pr(number, commit):
    require(GITHUB_ID_PATTERN.fullmatch(number), "Use a merged release PR number.")
    require(COMMIT_PATTERN.fullmatch(commit), "Use the full release commit SHA.")
    pull_request = api(f"{API}/pulls/{number}")
    require(
        pull_request["number"] == int(number)
        and release_pr_matches(pull_request, commit)
        and pull_request["merged"]
        and (pull_request["merged_by"] or {}).get("login") == os.environ["RELEASE_OWNER"],
        "Use a release PR from the configured App that the release owner squash-merged into main.",
    )
    reviewed_head = pull_request["head"]["sha"]
    require(COMMIT_PATTERN.fullmatch(reviewed_head), "Use the full reviewed release PR head SHA.")
    parents = command("git", "show", "-s", "--format=%P", commit, timeout=20).split()
    require(len(parents) == 1 and commit != reviewed_head,
            "Use the squash commit from the merged release PR.")
    parent = parents[0]
    comparison = api(f"{API}/compare/{parent}...{reviewed_head}")
    require(comparison["status"] in ("identical", "ahead")
            and comparison["merge_base_commit"]["sha"] == parent,
            "The reviewed release PR must include the main commit that preceded the squash.")
    return parent


def check_producer(run_id, attempt, pull_request, commit):
    require(GITHUB_ID_PATTERN.fullmatch(run_id), "Supply the release producer run ID.")
    require(GITHUB_ID_PATTERN.fullmatch(attempt), "Supply the release producer run attempt.")
    endpoint = f"{API}/actions/runs/{run_id}/attempts/{attempt}"
    run = api(endpoint)
    require(
        run["id"] == int(run_id) and run["run_attempt"] == int(attempt)
        and run["path"] == RELEASE_PRODUCER
        and run["event"] == "push" and run["head_branch"] == "main"
        and run["head_sha"] == commit
        and (run["head_repository"] or {}).get("full_name") == REPOSITORY
        and (run["status"] == "in_progress" or run["conclusion"] == "success"),
        "Select the release producer run for this commit on main.",
    )
    job = api(f"{endpoint}/jobs")["jobs"]
    require(
        any(record["name"] == DISPATCH_JOB
            and record["run_id"] == int(run_id) and record["run_attempt"] == int(attempt)
            and record["head_sha"] == commit
            and (record["status"] == "in_progress" or record["conclusion"] == "success")
            for record in job),
        "Wait for the release producer to dispatch this commit.",
    )
    check_release_pr(pull_request, commit)


def head():
    return command("git", "rev-parse", "HEAD", timeout=20)


def check_main_commit(commit):
    main = api(f"{API}/commits/main")["sha"]
    relation = api(f"{API}/compare/{commit}...{main}")["status"]
    require(relation in ("identical", "ahead"), "The release commit must be on main.")
    require(not command("git", "status", "--porcelain", timeout=30), "Use a clean Studio checkout.")


def check_commit(tag):
    commit = head()
    ref = api(f"{API}/git/ref/tags/{tag}")
    require(ref["ref"] == f"refs/tags/{tag}", "GitHub returned a different tag.")
    tagged = ref["object"]
    if tagged["type"] == "tag":
        tagged = api(f"{API}/git/tags/{tagged['sha']}")["object"]
    require(tagged["type"] == "commit" and commit == tagged["sha"],
            "The remote tag does not point to this commit.")
    check_main_commit(commit)
    return commit


def identity():
    tag = release_ref()
    commit = check_commit(tag)
    check_operator()
    release, previous = releases_for_tag(pages(f"{API}/releases"), tag)
    if release is not None:
        require(release["draft"] is True, "The tag already has a public release.")
        check_release_owner(release, tag, commit)
    update_keys = os.environ["SPLOT_STUDIO_UPDATE_KEYS"]
    require(update_keys.strip(), "Configure the public verification keys before release packaging.")
    command(sys.executable, "-B", "packaging/velopack/sign.py", "check-keys")
    args = ["--previous-stable", previous] if previous else []
    command("rustup", "toolchain", "install")
    command("cargo", "xtask", "release-contract", "--tag", tag, *args)
    with Path(os.environ["GITHUB_OUTPUT"]).open("a") as out:
        print(f"commit={commit}\nprevious={previous}", file=out)
        print(f"update-keys={json.dumps(update_keys)}", file=out)
    summarize(f"Release candidate `{tag}` at `{commit}`.")


def summarize(message):
    with Path(os.environ["GITHUB_STEP_SUMMARY"]).open("a", encoding="utf-8") as summary:
        print(message, file=summary)


def file_digest(path):
    require(path.is_file() and not path.is_symlink(), f"Supply a regular file at {path}.")
    with path.open("rb") as stream:
        size, digest = fingerprint(stream)
    require(size > 0, f"Supply a nonempty file at {path}.")
    return size, digest


def read_json(path):
    return json.loads(path.read_text(encoding="utf-8"))


def extract(lane):
    version = release_ref()[1:]
    stage = f"splot-studio-{version}-unsigned-test-{lane}"
    suffix = "tar.gz" if lane == "linux-x86_64" else "zip"
    archive = RAW / f"{stage}.{suffix}"
    _, digest = file_digest(archive)
    recorded = archive.with_name(f"{archive.name}.sha256").read_text(encoding="ascii").strip()
    require(recorded == f"{digest}  {archive.name}", "The raw archive checksum differs.")
    output = TARGET / "release-stage"
    output.mkdir()
    if lane == "macos-arm64":
        command("ditto", "-x", "-k", str(archive), str(output))
    elif suffix == "zip":
        with zipfile.ZipFile(archive) as package:
            package.extractall(output)
    else:
        with tarfile.open(archive, "r:gz") as package:
            package.extractall(output, filter="data")
    require((output / stage / "BUILD.json").is_file(), "The raw archive has no BUILD.json.")
    print((output / stage).resolve())


def collect(lane):
    matches = list((TARGET / "managed-package").glob(f"{lane}-*/artifacts"))
    require(len(matches) == 1, "Supply one freshly finalized lane.")
    shutil.copytree(matches[0], FINALIZED)


def contracts(tag):
    lanes = json.loads(command("cargo", "xtask", "release-contract", "--all-targets", "--tag", tag))
    require(len(lanes) == len(INSTALLER_SUFFIXES)
            and {lane["package_target"] for lane in lanes} == INSTALLER_SUFFIXES.keys(),
            "The release contract must contain the three supported targets.")
    return lanes


def lane_names(contract):
    app_id = contract["package_id"]
    channel = contract["channel"]
    lane = contract["package_target"]
    version = contract["version"]
    installer = f"{app_id}-{channel}{INSTALLER_SUFFIXES[lane]}"
    return {
        "installer": installer,
        "package": f"{app_id}-{version}-{channel}-full.nupkg",
        "releases": f"releases.{channel}.json",
        "assets": f"assets.{channel}.json",
        "build": f"BUILD.{lane}.json",
        "manifest": f"studio-update.{channel}.json",
        "signature": f"studio-update.{channel}.sig",
        "alias": contract["download_alias"],
    }


def check_build(build, contract, commit):
    for field in ("version", "target", "package_target", "channel", "download_alias"):
        require(build[field] == contract[field], f"BUILD.json has a different {field}.")
    require(build["commit"] == commit and build["dirty"] is False, "BUILD.json has a different commit.")
    require(build["ffmpeg"]["placeholder"] is False, "BUILD.json records placeholder FFmpeg.")
    require(build["package_id"] == contract["package_id"], "BUILD.json has a different package ID.")
    lane = contract["package_target"]
    require(build["label"] == "managed release build", "Use a managed release build.")
    require(build["signing"] == SIGNING_STATUS[lane], f"BUILD.json has the wrong signing status for {lane}.")
    if lane == "macos-arm64":
        require(build["bundle_id"] == contract["bundle_id"], "BUILD.json has a different bundle ID.")


def asset_fingerprints(directory):
    assets = {}
    for path in directory.iterdir():
        require(ASSET_PATTERN.fullmatch(path.name), f"Use a valid release asset name for {path.name}.")
        assets[path.name] = file_digest(path)
    require(assets, "Supply release assets.")
    return assets


def source_hashes():
    settings = dict(
        line.split("=", 1) for line in Path("native/ffmpeg/versions.env").read_text().splitlines()
        if line.startswith(("FFMPEG_", "DAV1D_"))
    )
    return {
        f"{name.lower()}-{settings[f'{name}_VERSION']}.tar.xz": settings[f"{name}_SHA256"]
        for name in ("FFMPEG", "DAV1D")
    }


def checksums_text(assets):
    return "".join(f"{digest}  {name}\n" for name, (_, digest) in sorted(assets.items())
                   if name != CHECKSUM)


def manifest(command_name, contract, directory):
    require(command_name in ("manifest", "verify-manifest"), "Use a manifest signing or verification command.")
    subprocess.run(
        [sys.executable, "-B", "packaging/velopack/sign.py", command_name, "--",
         str(directory), contract["version"], contract["channel"], contract["target"]],
        check=True, timeout=30,
    )


def expected_asset_names(lane_contracts):
    native = {name for contract in lane_contracts for name in lane_names(contract).values()}
    return {CHECKSUM, *NOTICES, *source_hashes(), *native}


def check_candidate(directory, tag, commit, lane_contracts):
    files = asset_fingerprints(directory)
    require(set(files) == expected_asset_names(lane_contracts),
            "The candidate asset list differs from the release contract.")
    for name, path in NOTICES.items():
        require(files.get(name) == file_digest(path), f"The notice {name} differs from the release commit.")
    for name, digest in source_hashes().items():
        require(files.get(name, (0, ""))[1] == digest, f"The source archive {name} differs from its pin.")
    for contract in lane_contracts:
        names = lane_names(contract)
        build = read_json(directory / names["build"])
        check_build(build, contract, commit)
        recorded = build["artifacts"]
        native = {names[key] for key in ("installer", "releases", "assets", "package")}
        require(set(recorded) == native, "BUILD.json must list the complete native distribution.")
        for name, digest in recorded.items():
            require(files.get(name, (0, ""))[1] == digest, f"The asset {name} differs from BUILD.json.")
        require(files[names["alias"]] == files[names["installer"]], "The installer alias has different bytes.")
        manifest("verify-manifest", contract, directory)
    require((directory / CHECKSUM).read_text() == checksums_text(files),
            f"The checksums for {tag} differ from the finalized assets.")
    return files


def assemble():
    tag = release_ref()
    commit = head()
    lane_contracts = contracts(tag)
    require(
        {entry.name for entry in INPUTS.iterdir()} ==
        {f"studio-finalized-{contract['package_target']}" for contract in lane_contracts},
        "Supply all three finalized lanes.",
    )
    require({path.name for path in SOURCES.iterdir()} == set(source_hashes()), "Supply the pinned sources.")
    CANDIDATE.mkdir()
    for path in SOURCES.iterdir():
        shutil.copyfile(path, CANDIDATE / path.name)
    for name, path in NOTICES.items():
        shutil.copyfile(path, CANDIDATE / name)
    for contract in lane_contracts:
        names = lane_names(contract)
        lane = contract["package_target"]
        source = INPUTS / f"studio-finalized-{lane}"
        native = {names[key] for key in ("installer", "releases", "assets", "package")}
        require(set(asset_fingerprints(source)) == native | {"BUILD.json"},
                f"The finalized asset list differs for {lane}.")
        for name in native:
            shutil.copyfile(source / name, CANDIDATE / name)
        shutil.copyfile(source / "BUILD.json", CANDIDATE / names["build"])
        shutil.copyfile(source / names["installer"], CANDIDATE / names["alias"])
        manifest("manifest", contract, CANDIDATE)
    checksums = checksums_text(asset_fingerprints(CANDIDATE))
    (CANDIDATE / CHECKSUM).write_text(checksums, encoding="ascii")
    check_candidate(CANDIDATE, tag, commit, lane_contracts)
    summarize(f"Finalized and authenticated `{tag}` at `{commit}`.")
    for contract in lane_contracts:
        lane = contract["package_target"]
        summarize(f"- `{lane}` passed packaging and authenticated update checks.")
    summarize(f"\n{SIGNING_NOTICE}")


def check_gates():
    for issue in ISSUES:
        require(api(f"{API}/issues/{issue}")["state"] == "closed", f"Complete release issue #{issue}.")
    checklist = api(f"{API}/issues/30")["body"]
    section = checklist.partition("## Prepublication blockers")[2].partition("\n## ")[0]
    checked = {int(number) for number in re.findall(r"^- \[[xX]\] #(\d+)\b", section, re.M)}
    require(set(ISSUES) | {107} <= checked, "Mark all prepublication gates complete in issue #30.")


def changelog_section(tag, commit):
    stable(tag)
    try:
        changelog = command("git", "-C", str(ROOT), "show", f"{commit}:CHANGELOG.md", timeout=20)
    except subprocess.CalledProcessError:
        raise ValueError(f"Cannot read CHANGELOG.md at {commit}.") from None

    heading = re.compile(rf"^##[ \t]+\[{re.escape(tag[1:])}\](?:[ \t(]|$)")
    # A fenced example can contain text that looks like a release heading.
    starts = []
    fence = ""
    for line in changelog.splitlines(keepends=True):
        marker = re.match(r"^ {0,3}(`{3,}|~{3,})(.*)$", line.rstrip("\r\n"))
        if marker:
            run, info = marker.groups()
            if fence and run.startswith(fence) and not info.strip():
                fence = ""
            elif not fence and (run[0] == "~" or "`" not in info):
                fence = run
        if not fence and re.match(r"^##[ \t]+", line):
            starts.append([])
        if starts:
            starts[-1].append(line)
    matches = [lines for lines in starts if heading.match(lines[0].rstrip("\r\n"))]
    require(len(matches) == 1, f"Use one CHANGELOG.md section for {tag} at {commit}.")
    section = "".join(matches[0]).rstrip()
    require(section.partition("\n")[2].strip(), f"Add changelog notes for {tag} at {commit}.")
    return section


def release_notes(tag, commit):
    name = f"Splot Studio {tag}"
    body = (
        f"<!-- studio-stable {tag} {commit} -->\n\n"
        f"Built from commit [`{commit}`](https://github.com/{REPOSITORY}/commit/{commit}).\n\n"
        f"{SIGNING_NOTICE}\n\n"
        f"{changelog_section(tag, commit)}"
    )
    return name, body


def check_release_owner(release, tag, commit):
    name, body = release_notes(tag, commit)
    author = release["author"]
    require(release["tag_name"] == tag and release["prerelease"] is False
            and author["login"] == "github-actions[bot]" and author["type"] == "Bot"
            and release["name"] == name and release["body"] == body,
            "The release belongs to a different tag, commit, or publisher.")


def assert_draft(release_id, tag, commit):
    current = api(f"{API}/releases/{release_id}")
    check_release_owner(current, tag, commit)
    require(current["draft"] is True, "The release is already public.")


def match_asset(asset, expected):
    size, digest = expected
    return (asset["state"], asset["size"], asset["digest"]) == ("uploaded", size, f"sha256:{digest}")


def remote_assets(release_id):
    return pages(f"{API}/releases/{release_id}/assets")


def check_remote(release_id, files):
    assets = remote_assets(release_id)
    require(len(assets) == len(files) and {asset["name"] for asset in assets} == files.keys(),
            "The GitHub release has a different asset list.")
    for asset in assets:
        require(match_asset(asset, files[asset["name"]]), f"The GitHub asset {asset['name']} differs.")


def upload_draft(release_id, tag, commit, files):
    remote = remote_assets(release_id)
    names = {asset["name"] for asset in remote}
    require(len(remote) == len(names) and names <= files.keys(), "The draft has an unexpected asset.")
    for asset in remote:
        name = asset["name"]
        if match_asset(asset, files[name]):
            continue
        assert_draft(release_id, tag, commit)
        api(f"{API}/releases/assets/{asset['id']}", "--method", "DELETE")
        names.remove(name)
    for name in sorted(files.keys() - names):
        assert_draft(release_id, tag, commit)
        upload = f"https://uploads.github.com/{API}/releases/{release_id}/assets?name={name}"
        api(upload, "--method", "POST", "--header", "Content-Type: application/octet-stream",
            "--input", str(CANDIDATE / name), timeout=600)


def publish():
    check_operator()
    tag = release_ref()
    commit = check_commit(tag)
    name, body = release_notes(tag, commit)
    check_gates()
    files = check_candidate(CANDIDATE, tag, commit, contracts(tag))
    release, _ = releases_for_tag(pages(f"{API}/releases"), tag)
    notes = ("-f", f"name={name}", "-f", f"body={body}")
    if release is None:
        release = api(f"{API}/releases", "--method", "POST",
                      "-f", f"tag_name={tag}", "-f", f"target_commitish={commit}",
                      *notes, "-F", "draft=true", "-F", "prerelease=false", "-f", "make_latest=false")
    check_release_owner(release, tag, commit)
    release_id = release["id"]
    if release["draft"]:
        summarize(f"Draft for `{tag}` at `{commit}`. [Open the draft]({release['html_url']}).")
        upload_draft(release_id, tag, commit, files)
        # Recheck mutable external state immediately before the single publish request.
        check_gates()
        check_commit(tag)
        current, _ = releases_for_tag(pages(f"{API}/releases"), tag)
        require(current and current["id"] == release_id, "The draft changed during upload.")
        check_remote(release_id, files)
        assert_draft(release_id, tag, commit)
        release = api(f"{API}/releases/{release_id}", "--method", "PATCH",
                      *notes, "-F", "draft=false", "-f", "make_latest=true")
    else:
        # A retry after an interrupted response can finish only with the same bytes.
        check_remote(release_id, files)
    check_release_owner(release, tag, commit)
    require(release["draft"] is False, "GitHub did not publish the stable release.")
    summarize(f"Published [{tag}]({release['html_url']}) at `{commit}`. Public verification is pending.")


def immutable_fingerprints(release, tag, commit, lane_contracts):
    require(release["tag_name"] == tag and release["immutable"] is True
            and release["draft"] is False, "The expected release is not immutable and latest.")
    check_release_owner(release, tag, commit)
    # Publication compared this complete asset list and each digest with the
    # candidate. GitHub now locks the assets and tag to this release.
    assets = remote_assets(release["id"])
    expected = expected_asset_names(lane_contracts)
    require(len(assets) == len(expected) and {asset["name"] for asset in assets} == expected,
            "The immutable release has a different asset list.")
    files = {}
    for asset in assets:
        name = asset["name"]
        size, digest = asset["size"], asset["digest"]
        require(asset["state"] == "uploaded" and type(size) is int and size > 0
                and isinstance(digest, str) and re.fullmatch(r"sha256:[0-9a-f]{64}", digest),
                f"GitHub has no verified size and digest for {name}.")
        files[name] = (size, digest.removeprefix("sha256:"))

    checksum = next(asset for asset in assets if asset["name"] == CHECKSUM)
    checksum_id = checksum["id"]
    expected_checksums = checksums_text(files).encode("ascii")
    size, digest = files[CHECKSUM]
    require(type(checksum_id) is int and checksum_id > 0 and size == len(expected_checksums),
            "GitHub has no matching checksum asset.")
    raw = subprocess.check_output(
        ["gh", "api", f"{API}/releases/assets/{checksum_id}", "--header", "Accept: application/octet-stream"],
        timeout=30,
    )
    require(raw == expected_checksums and hashlib.sha256(raw).hexdigest() == digest,
            "The immutable checksum asset differs from the release digests.")
    return files


def public_delivery():
    tag = release_ref()
    commit = check_commit(tag)
    lane_contracts = contracts(tag)
    for attempt in range(3):
        try:
            release = api(f"{API}/releases/latest")
            files = immutable_fingerprints(release, tag, commit, lane_contracts)
            break
        except (ValueError, subprocess.SubprocessError):
            if attempt == 2:
                raise
            time.sleep(5)
    keys = ("alias", "releases", "manifest", "signature", "package")
    names_by_lane = [lane_names(contract) for contract in lane_contracts]
    downloads = [names[key] for names in names_by_lane for key in keys]
    with ThreadPoolExecutor(max_workers=3) as executor:
        checks = [executor.submit(verify, tag, {name: files[name]}) for name in downloads]
        result = max(check.result() for check in checks)
    summarize(f"Public delivery for [{tag}]({release['html_url']}) "
              f"{'failed' if result else 'passed'} at `{commit}`.")
    return result


def main():
    parser = argparse.ArgumentParser(description="Build and publish a complete stable Studio release.")
    parser.add_argument("step", choices=("identity", "extract", "collect", "assemble", "publish", "public"))
    parser.add_argument("lane", nargs="?")
    args = parser.parse_args()
    steps = {"identity": identity, "assemble": assemble, "publish": publish, "public": public_delivery}
    try:
        if args.step in ("extract", "collect"):
            require(args.lane in INSTALLER_SUFFIXES, "Specify a release lane.")
            return {"extract": extract, "collect": collect}[args.step](args.lane)
        return steps[args.step]()
    except (ValueError, KeyError, TypeError, OSError, subprocess.SubprocessError) as error:
        print(f"Stable release {args.step} failed. {error}", file=sys.stderr)
        if args.step == "public":
            summarize("Public delivery verification failed. Check the job log for the result.")
        return 1


if __name__ == "__main__":
    sys.exit(main())
