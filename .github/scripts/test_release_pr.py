# SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
# SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

import os
from pathlib import Path
import subprocess
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

from release_pr import (
    edited_by_reviewer,
    external_packages,
    mark_ready,
    open_release_pr,
    pr_state,
    require_pushed_pr_state,
    update_draft,
)


REPOSITORY = "splotlabs/splot-studio"
APP = "splotlabs-release-automation[bot]"
PR = {
    "number": 43,
    "draft": True,
    "base": {"ref": "main", "repo": {"full_name": REPOSITORY}},
    "head": {"ref": "release-plz-test", "sha": "candidate", "repo": {"full_name": REPOSITORY}},
    "user": {"login": APP, "type": "Bot"},
}


class ReleasePrTests(unittest.TestCase):
    def test_selects_only_the_reserved_release_branch(self):
        ordinary = {**PR, "head": {"ref": "another-branch"}}
        with patch("release_pr.pages", return_value=[ordinary, PR]):
            self.assertEqual(open_release_pr(REPOSITORY, APP), PR)

    def test_ignores_forks_wrong_bases_and_other_authors(self):
        fork = {**PR, "head": {**PR["head"], "repo": {"full_name": "someone/studio"}}}
        wrong_base = {**PR, "base": {**PR["base"], "ref": "release-branch"}}
        human = {**PR, "user": {"login": APP, "type": "User"}}
        with patch("release_pr.pages", return_value=[fork, wrong_base, human, PR]):
            self.assertEqual(open_release_pr(REPOSITORY, APP), PR)

    def test_rejects_multiple_trusted_candidates(self):
        with patch("release_pr.pages", return_value=[PR, PR]):
            with self.assertRaises(SystemExit):
                open_release_pr(REPOSITORY, APP)

    def test_marks_only_the_exact_current_proposal_ready(self):
        for proposal, head, ancestry, main_tip, calls in (
            (PR, "wrong", 0, "main", []),
            (PR, "candidate", 1, "main", []),
            (PR, "candidate", 0, "new-main", []),
            ({**PR, "draft": False}, "candidate", 0, "main", []),
            (PR, "candidate", 0, "main", [["gh", "pr", "ready", "43", "--repo", REPOSITORY]]),
        ):
            with self.subTest(head=head, ancestry=ancestry, draft=proposal["draft"]):
                with (patch("release_pr.output", side_effect=["candidate", "main", main_tip]),
                      patch("release_pr.open_release_pr", return_value=proposal),
                      patch("release_pr.subprocess.run") as run):
                    run.return_value.returncode = ancestry
                    if head != "candidate" or ancestry or main_tip != "main":
                        with self.assertRaises(SystemExit):
                            mark_ready(REPOSITORY, APP, proposal, head)
                    else:
                        mark_ready(REPOSITORY, APP, proposal, head)
                    self.assertEqual([call.args[0] for call in run.call_args_list if call.args[0][0] == "gh"],
                                     calls)

    def test_holds_human_and_unattributed_commits(self):
        for author in ({"login": APP}, {"login": "reviewer"}, None):
            with patch("release_pr.pages", return_value=[{"author": author}]):
                self.assertEqual(edited_by_reviewer(REPOSITORY, PR, APP), author != {"login": APP})

    def test_detects_new_commits_or_review_state_changes(self):
        self.assertNotEqual(pr_state(PR), pr_state({**PR, "draft": False}))
        self.assertNotEqual(pr_state(PR), pr_state({**PR, "head": {**PR["head"], "sha": "edited"}}))

    def test_post_push_checks_stop_for_concurrent_changes(self):
        ref = f"refs/heads/{PR['head']['ref']}"
        pushed = {**PR, "head": {**PR["head"], "sha": "pushed"}}
        for proposal, tip, error in (
            (None, "pushed", "release PR state"),
            ({**PR, "number": 44}, "pushed", "release PR state"),
            ({**PR, "draft": False}, "pushed", "release PR state"),
            ({**PR, "head": {**PR["head"], "sha": "competing"}}, "pushed", "release PR state"),
            (PR, "competing", "release branch changed"),
            (pushed, "competing", "release branch changed"),
            (PR, "", "release branch changed"),
        ):
            with self.subTest(proposal=proposal, tip=tip):
                with (patch("release_pr.open_release_pr", return_value=proposal),
                      patch("release_pr.output", return_value=f"{tip}\t{ref}" if tip else ""),
                      patch("release_pr.time.sleep") as sleep):
                    with self.assertRaisesRegex(SystemExit, error):
                        require_pushed_pr_state(REPOSITORY, APP, PR, ref, "pushed")
                sleep.assert_not_called()

    def test_post_push_check_detects_branch_change_during_pr_read(self):
        ref = f"refs/heads/{PR['head']['ref']}"
        tip = "pushed"
        pushed = {**PR, "head": {**PR["head"], "sha": tip}}

        def read_draft(*_):
            nonlocal tip
            tip = "competing"
            return pushed

        with (patch("release_pr.open_release_pr", side_effect=read_draft),
              patch("release_pr.output", side_effect=lambda *_: f"{tip}\t{ref}"),
              patch("release_pr.time.sleep") as sleep):
            with self.assertRaisesRegex(SystemExit, "release branch changed"):
                require_pushed_pr_state(REPOSITORY, APP, PR, ref, "pushed")
        sleep.assert_not_called()

    def test_post_push_wait_is_bounded(self):
        ref = f"refs/heads/{PR['head']['ref']}"
        with (patch("release_pr.open_release_pr", return_value=PR) as current,
              patch("release_pr.output", return_value=f"pushed\t{ref}") as remote,
              patch("release_pr.time.sleep") as sleep):
            with self.assertRaisesRegex(SystemExit, "Expected .*pushed.*found .*candidate"):
                require_pushed_pr_state(REPOSITORY, APP, PR, ref, "pushed")
        self.assertEqual(current.call_count, 6)
        self.assertEqual(remote.call_count, 6)
        self.assertEqual(sleep.call_count, 5)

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


class DraftBranchTests(unittest.TestCase):
    def test_creates_refreshes_and_preserves_a_racing_commit(self):
        def git(*args):
            return subprocess.check_output(["git", *args], text=True).strip()

        def run(args, **kwargs):
            self.assertEqual(args[0], "git")
            if "push" in args and competing_commit:
                native_run(["git", "push", "--quiet", "origin", f"{competing_commit[0]}:{ref}"],
                           check=True)
                kwargs["stderr"] = subprocess.PIPE
            return native_run(args, **kwargs)

        with TemporaryDirectory() as directory:
            self.addCleanup(os.chdir, Path.cwd())
            os.chdir(directory)
            git("init", "--quiet", "--initial-branch=main")
            git("config", "user.name", "Fixture")
            git("config", "user.email", "fixture@example.invalid")
            with TemporaryDirectory() as remote:
                git("init", "--quiet", "--bare", remote)
                git("remote", "add", "origin", remote)
                for name in ("Cargo.toml", "Cargo.lock", "CHANGELOG.md"):
                    Path(name).write_text("baseline\n")
                git("add", ".")
                git("commit", "--quiet", "-m", "baseline")
                git("push", "--quiet", "origin", "main")
                first_main = git("rev-parse", "HEAD")
                Path("CHANGELOG.md").write_text("first draft\n")
                native_run = subprocess.run
                native_output = subprocess.check_output
                edits = []
                competing_commit = []
                ref = "refs/heads/release-plz-1-1"

                def capture(args, **kwargs):
                    if tuple(args[:2]) == ("gh", "api"):
                        if args[2].startswith("users/"):
                            return "100"
                        edits.append(args)
                        return "https://example.invalid/pull/43"
                    return native_output(args, **kwargs)

                with (patch.dict(os.environ, {"GITHUB_RUN_ID": "1", "GITHUB_RUN_ATTEMPT": "1"}),
                      patch("release_pr.subprocess.run", side_effect=run),
                      patch("release_pr.subprocess.check_output", side_effect=capture),
                      patch("release_pr.open_release_pr", return_value=None) as current):
                    update_draft(REPOSITORY, APP, None, first_main, "chore: release v0.2.0")
                    self.assertIn("draft=true", edits[0])
                    first_draft = git("ls-remote", "origin", ref).split()[0]
                    self.assertEqual(git("rev-parse", f"{first_draft}^1"), first_main)

                    git("restore", "--source=HEAD", "--staged", "--worktree", "CHANGELOG.md")
                    Path("product").write_text("new main input\n")
                    git("add", "product")
                    git("commit", "--quiet", "-m", "product change")
                    git("push", "--quiet", "origin", "main")
                    main = git("rev-parse", "HEAD")
                    Path("CHANGELOG.md").write_text("refreshed draft\n")
                    pr = {**PR, "title": "chore: release v0.2.0",
                          "head": {**PR["head"], "ref": ref.removeprefix("refs/heads/"), "sha": first_draft}}

                    def read_draft(*_):
                        tip = git("ls-remote", "origin", ref).split()[0]
                        if tip == first_draft or not sleep.called:
                            return pr
                        return {**pr, "head": {**pr["head"], "sha": tip}}

                    current.side_effect = read_draft
                    title = "chore: release v0.3.0"
                    with patch("time.sleep") as sleep:
                        update_draft(REPOSITORY, APP, pr, main, title)
                    sleep.assert_called_once_with(1)
                    current.side_effect = None
                    refreshed = git("ls-remote", "origin", ref).split()[0]
                    self.assertEqual(git("rev-list", "--parents", "-1", refreshed).split()[1:],
                                     [first_draft, main])
                    self.assertEqual(git("diff", "--name-only", main, refreshed), "CHANGELOG.md")
                    self.assertEqual(len(edits), 2)
                    self.assertIn("PATCH", edits[1])
                    self.assertIn(f"title={title}", edits[1])
                    self.assertEqual(git("show", f"{refreshed}:product"), "new main input")

                    current.return_value = {**pr, "title": title,
                                            "head": {**pr["head"], "sha": refreshed}}
                    update_draft(REPOSITORY, APP, current.return_value, main, title)
                    self.assertEqual(git("ls-remote", "origin", ref).split()[0], refreshed)
                    self.assertEqual(len(edits), 2)
                    Path("CHANGELOG.md").write_text("concurrent draft\n")
                    competing_commit.append(git("commit-tree", git("rev-parse", f"{refreshed}^{{tree}}"),
                                                "-p", refreshed, "-m", "reviewer edit"))
                    with self.assertRaises(subprocess.CalledProcessError) as rejected:
                        update_draft(REPOSITORY, APP, current.return_value, main, title)
                    self.assertIn(b"non-fast-forward", rejected.exception.stderr)
                    self.assertEqual(git("ls-remote", "origin", ref).split()[0], competing_commit[0])
                os.chdir("..")


if __name__ == "__main__":
    unittest.main()
