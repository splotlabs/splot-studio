# SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
# SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

import unittest
from unittest.mock import patch

from release_pr import edited_by_reviewer, external_packages, open_release_pr, pr_state


REPOSITORY = "splotlabs/splot-studio"
APP = "splotlabs-release-automation[bot]"
PR = {
    "number": 43,
    "draft": True,
    "base": {"ref": "main"},
    "head": {"ref": "release-plz-test", "sha": "candidate", "repo": {"full_name": REPOSITORY}},
    "user": {"login": APP},
}


class ReleasePrTests(unittest.TestCase):
    def test_selects_only_the_reserved_release_branch(self):
        ordinary = {**PR, "head": {"ref": "another-branch"}}
        with patch("release_pr.pages", return_value=[ordinary, PR]):
            self.assertEqual(open_release_pr(REPOSITORY, APP), PR)

    def test_rejects_an_untrusted_release_pr_or_multiple_candidates(self):
        for candidates in ([{**PR, "user": {"login": "someone-else"}}], [PR, PR]):
            with patch("release_pr.pages", return_value=candidates):
                with self.assertRaises(SystemExit):
                    open_release_pr(REPOSITORY, APP)

    def test_holds_human_and_unattributed_commits(self):
        for author in ({"login": APP}, {"login": "reviewer"}, None):
            with patch("release_pr.pages", return_value=[{"author": author}]):
                self.assertEqual(edited_by_reviewer(REPOSITORY, PR, APP), author != {"login": APP})

    def test_detects_new_commits_or_review_state_changes(self):
        self.assertNotEqual(pr_state(PR), pr_state({**PR, "draft": False}))
        self.assertNotEqual(pr_state(PR), pr_state({**PR, "head": {**PR["head"], "sha": "edited"}}))

    def test_ignores_workspace_bumps_and_detects_external_updates(self):
        template = '''
[[package]]
name = "studio-app"
version = "{workspace}"

[[package]]
name = "splot-core"
version = "0.1.0"
source = "git+https://github.com/splotlabs/splot#{revision}"

[[package]]
name = "example-dependency"
version = "1.2.3"
source = "registry+https://github.com/rust-lang/crates.io-index"
checksum = "{checksum}"
'''
        baseline = external_packages(template.format(workspace="0.1.0", revision="old", checksum="a"))
        self.assertEqual(baseline, external_packages(template.format(
            workspace="0.2.0", revision="old", checksum="a",
        )))
        for revision, checksum in (("new", "a"), ("old", "b")):
            self.assertNotEqual(baseline, external_packages(template.format(
                workspace="0.2.0", revision=revision, checksum=checksum,
            )))


if __name__ == "__main__":
    unittest.main()
