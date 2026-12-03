# SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
# SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

import unittest

from pr_package_check import select


class PackageChecks(unittest.TestCase):
    def test_dependency_changes_run_the_archive_smoke_test(self):
        for manifest in ("Cargo.lock", "Cargo.toml", "crates/studio-engine/Cargo.toml"):
            with self.subTest(manifest=manifest):
                self.assertEqual(select([manifest, "crates/studio-app/release-inputs.json"], False), "smoke")

    def test_full_checks_take_precedence_over_the_smoke_test(self):
        for path in ("packaging/velopack/sign.py", ".github/workflows/release.yml",
                     "crates/studio-app/src/update_install/linux.rs", "xtask/src/package.rs"):
            with self.subTest(path=path):
                self.assertEqual(select(["Cargo.lock", path], False), "full")
        self.assertEqual(select(["Cargo.toml"], True), "full")

    def test_ordinary_source_and_documentation_use_the_studio_gate(self):
        self.assertEqual(select(["crates/studio-engine/src/lib.rs", "README.md"], False), "none")


if __name__ == "__main__":
    unittest.main()
