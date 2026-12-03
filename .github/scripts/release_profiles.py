# SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
# SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

"""Read the Cargo profiles used to build the Studio release binaries."""

import json
from pathlib import Path
import tomllib


if __name__ == "__main__":
    profiles = {}
    for name in ("Cargo.toml", ".cargo/config.toml"):
        with Path(name).open("rb") as source:
            config = tomllib.load(source)
        profiles[name] = config.get("profile", {}).get("release", {})
    print(json.dumps(profiles, sort_keys=True))
