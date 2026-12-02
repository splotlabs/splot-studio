#!/usr/bin/env python3
# SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
# SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

import argparse
import hashlib
import json
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import time
from urllib.parse import urljoin

ROOT = Path(__file__).resolve().parents[2]
RELEASES = "https://github.com/splotlabs/splot-studio/releases"
ATTEMPTS = 3
CHUNK_SIZE = 64 * 1024


def fingerprint(stream, max_size=None):
    digest = hashlib.sha256()
    size = 0
    while chunk := stream.read(CHUNK_SIZE):
        size += len(chunk)
        if max_size is not None and size > max_size:
            raise ValueError("The download exceeds the local installer size.")
        digest.update(chunk)
    return size, digest.hexdigest()


def response_blocks(headers):
    return [
        block for block in headers.replace(b"\r\n", b"\n").split(b"\n\n")
        if block.startswith(b"HTTP/")
    ]


def check_latest_response(headers, latest_url, expected_url):
    blocks = response_blocks(headers)
    if not blocks:
        raise ValueError("The latest URL did not return HTTP headers.")
    status_line, _, fields = blocks[0].partition(b"\n")
    _, _, status = status_line.partition(b" ")
    status = status.partition(b" ")[0]
    locations = []
    for line in fields.splitlines():
        name, _, value = line.partition(b":")
        if name.lower() == b"location":
            locations.append(value.strip())
    if status not in (b"301", b"302", b"303", b"307", b"308"):
        raise ValueError("The latest URL did not return a redirect.")
    if len(locations) != 1 or urljoin(latest_url, locations[0].decode("ascii")) != expected_url:
        raise ValueError(f"The latest URL did not redirect to {expected_url}.")


def get(url, headers, max_size, protocol, redirects):
    with subprocess.Popen(
        [
            "curl", "--disable", "--silent", "--show-error", "--fail",
            *redirects, "--suppress-connect-headers",
            "--proto", protocol, "--proto-redir", protocol,
            "--connect-timeout", "10", "--max-time", "120",
            "--max-filesize", str(max_size), "--dump-header", str(headers),
            "--output", "-", url,
        ],
        stdout=subprocess.PIPE,
    ) as process:
        try:
            actual = fingerprint(process.stdout, max_size=max_size)
        except BaseException:
            process.kill()
            raise
        if process.wait():
            raise ValueError("curl could not get the public installer.")
    return actual


def check_download(latest_url, expected_url, expected, protocol="=https"):
    with tempfile.TemporaryDirectory() as temporary:
        headers = Path(temporary) / "headers"
        get(latest_url, headers, CHUNK_SIZE, protocol, [])
        check_latest_response(headers.read_bytes(), latest_url, expected_url)

        actual = get(expected_url, headers, expected[0], protocol, ["--location", "--max-redirs", "3"])
        blocks = response_blocks(headers.read_bytes())
        if not blocks or blocks[-1].splitlines()[0].split()[1:2] != [b"200"]:
            raise ValueError("The installer URL did not return HTTP 200.")
    if actual != expected:
        raise ValueError("The public download differs from the local installer.")


def local_installers(tag, directory):
    output = subprocess.check_output(
        ["cargo", "xtask", "release-contract", "--all-targets", "--tag", tag],
        cwd=ROOT,
        timeout=120,
    )
    contracts = json.loads(output)
    if not isinstance(contracts, list) or not contracts:
        raise ValueError("The release contract returned no targets.")
    installers = {}
    for contract in contracts:
        if not isinstance(contract, dict) or contract.get("tag") != tag:
            raise ValueError("The release contract returned the wrong tag.")
        alias = contract["download_alias"]
        if not isinstance(alias, str) or not re.fullmatch(r"[a-zA-Z0-9][a-zA-Z0-9._-]*", alias):
            raise ValueError("The release contract returned an invalid alias.")
        if alias in installers:
            raise ValueError("The release contract returned a duplicate alias.")
        path = directory / alias
        if not path.is_file():
            raise ValueError(f"Supply the finalized installer at {path}.")
        with path.open("rb") as stream:
            expected = fingerprint(stream)
        if expected[0] == 0:
            raise ValueError(f"Supply a nonempty finalized installer at {path}.")
        installers[alias] = expected
    return installers


def verify(tag, installers, check=check_download, pause=time.sleep):
    failed = False
    for alias, expected in installers.items():
        latest_url = f"{RELEASES}/latest/download/{alias}"
        expected_url = f"{RELEASES}/download/{tag}/{alias}"
        for attempt in range(1, ATTEMPTS + 1):
            try:
                check(latest_url, expected_url, expected)
            except (OSError, ValueError) as error:
                print(f"{alias} (attempt {attempt}/{ATTEMPTS}) — {error}", file=sys.stderr)
                if attempt < ATTEMPTS:
                    pause(5)
            else:
                print(f"Verified {tag} {alias} ({expected[0]} bytes, SHA-256 {expected[1]}).")
                break
        else:
            failed = True
    return int(failed)


def main():
    parser = argparse.ArgumentParser(description="Check all public stable Studio installers.")
    parser.add_argument("--tag", required=True, help="Specify the intended stable release tag.")
    parser.add_argument(
        "--installers", required=True, type=Path,
        help="Specify the directory that holds the finalized installers under their stable alias names.",
    )
    args = parser.parse_args()
    try:
        installers = local_installers(args.tag, args.installers)
    except (OSError, ValueError, KeyError, subprocess.SubprocessError) as error:
        print(f"Cannot read the release contract and local installers. {error}", file=sys.stderr)
        return 1
    return verify(args.tag, installers)


if __name__ == "__main__":
    sys.exit(main())
