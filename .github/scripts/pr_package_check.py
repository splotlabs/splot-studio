# SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
# SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

"""Select package checks for the changes introduced by a pull request."""

from fnmatch import fnmatchcase
import os
import subprocess
import tomllib

FULL = (
    "packaging/*", "native/ffmpeg/*", "global.json", ".cargo/config.toml",
    ".github/workflows/*package*.yml", ".github/workflows/installed-updates.yml",
    ".github/workflows/release*.yml", "release-plz.toml", ".github/scripts/*release*",
    ".github/scripts/*stable_downloads*", ".github/scripts/*pr_package_check.py",
    "xtask/src/identity.rs", "xtask/src/inspect.rs", "xtask/src/main.rs",
    "xtask/src/managed_package.rs", "xtask/src/notices.rs", "xtask/src/package.rs",
    "xtask/src/release*.rs", "xtask/src/run.rs", "xtask/src/sha256.rs",
    "xtask/src/smoke.rs", "crates/studio-app/build.rs",
    "crates/studio-app/update-keys.txt", "crates/studio-app/src/update_*",
    "crates/studio-app/src/installed_*", "crates/studio-app/src/controller/updates.rs",
    "crates/studio-app/src/main.rs", "crates/studio-app/tests/update_*",
)


def select(paths, release_profile_changed):
    if release_profile_changed or any(fnmatchcase(path, rule) for path in paths for rule in FULL):
        return "full"
    if any(path in {"Cargo.lock", "rust-toolchain.toml", "Cargo.toml"}
           or path.endswith("/Cargo.toml") for path in paths):
        return "smoke"
    return "none"


def release_profile(revision):
    manifest = subprocess.check_output(["git", "show", f"{revision}:Cargo.toml"])
    return tomllib.loads(manifest.decode()).get("profile", {}).get("release", {})


if __name__ == "__main__":
    # GitHub checks out the PR merge commit. Its first parent is the tested base.
    changed = subprocess.check_output(["git", "diff", "--no-renames", "--name-only",
                                       "-z", "HEAD^1", "HEAD"])
    paths = {os.fsdecode(path) for path in changed.split(b"\0") if path}
    profile_changed = "Cargo.toml" in paths and release_profile("HEAD^1") != release_profile("HEAD")
    print(select(paths, profile_changed))
