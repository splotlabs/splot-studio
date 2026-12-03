#!/usr/bin/env bash
# SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
# SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

set -euo pipefail

directory=$1
archive=$(mktemp)
trap 'rm -f "$archive"' EXIT
mkdir -p "$directory"
curl --fail --silent --show-error --location --proto '=https' --proto-redir '=https' \
    --connect-timeout 10 --max-time 120 --retry 3 --output "$archive" \
    https://github.com/release-plz/release-plz/releases/download/release-plz-v0.4.3/release-plz-x86_64-unknown-linux-gnu.tar.gz
printf '%s  %s\n' f4b0cc404cd9a58cd1b33f49e439bba65186773f63e323ea47f3ea57e557a3d3 "$archive" | sha256sum --check
tar -xzf "$archive" --directory "$directory" release-plz
"$directory/release-plz" --version
