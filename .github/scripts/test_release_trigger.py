#!/usr/bin/env python3
# SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
# SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import release_trigger as trigger
import stable_release as release

COMMIT = "e" * 40
PARENT = "d" * 40
REVIEWED_HEAD = "a" * 40
OWNER = "release-owner"
APP = "studio-release-app"
TAG = "v0.1.1"
RUN = "4321"
ATTEMPT = "2"
PR = "123"
REPO = {"full_name": release.REPOSITORY}
PULL_REQUEST = {
    "number": int(PR), "user": {"login": f"{APP}[bot]", "type": "Bot"},
    "head": {"ref": "release-plz-2026", "repo": REPO, "sha": REVIEWED_HEAD},
    "base": {"ref": "main", "repo": REPO}, "merge_commit_sha": COMMIT,
    "merged_at": "2026-12-03T08:00:00Z", "merged": True, "merged_by": {"login": OWNER},
}
SYNCHRONIZED = {"status": "ahead", "merge_base_commit": {"sha": PARENT}}
BOT = "github-actions[bot]"
BOT_ENV = {
    "GITHUB_EVENT_NAME": "workflow_dispatch", "RELEASE_OWNER": OWNER, "RELEASE_APP_SLUG": APP,
    "RELEASE_ACTOR": BOT, "RELEASE_TRIGGERING_ACTOR": BOT, "RELEASE_PRODUCER_RUN_ID": RUN,
    "RELEASE_PRODUCER_RUN_ATTEMPT": ATTEMPT, "RELEASE_PR_NUMBER": PR,
}
PRODUCER = {
    "id": int(RUN), "run_attempt": int(ATTEMPT), "path": release.RELEASE_PRODUCER,
    "event": "push", "head_branch": "main",
    "head_sha": COMMIT, "head_repository": REPO, "status": "in_progress", "conclusion": None,
}
JOB = {
    "name": release.DISPATCH_JOB, "run_id": int(RUN), "run_attempt": int(ATTEMPT),
    "head_sha": COMMIT, "status": "in_progress", "conclusion": None,
}


class ReleaseTriggerTests(unittest.TestCase):
    def test_only_exact_protected_main_event_can_produce_a_release(self):
        env = {
            "GITHUB_REPOSITORY": release.REPOSITORY, "GITHUB_REF": "refs/heads/main",
            "GITHUB_REF_PROTECTED": "true", "GITHUB_EVENT_NAME": "push", "GITHUB_SHA": COMMIT,
        }
        with patch.dict(os.environ, env, clear=True), patch.object(trigger, "head", return_value=COMMIT):
            self.assertEqual(trigger.check_entry(), COMMIT)
            for name, value in (
                ("GITHUB_REPOSITORY", "user/fork"), ("GITHUB_REF", "refs/heads/other"),
                ("GITHUB_REF_PROTECTED", "false"), ("GITHUB_EVENT_NAME", "workflow_dispatch"),
                ("GITHUB_SHA", PARENT),
            ):
                with self.subTest(name=name), patch.dict(os.environ, {name: value}), self.assertRaises(ValueError):
                    trigger.check_entry()

    def test_an_ordinary_commit_has_no_release_candidate(self):
        with patch.object(trigger, "command", return_value=PARENT), \
             patch.object(trigger, "version_at", return_value="0.1.1"), \
             patch.object(trigger, "find_release_pr") as find_pull_request:
            trigger.candidate(COMMIT)
        find_pull_request.assert_not_called()

    def test_selects_the_approved_version_change(self):
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / "output"
            with patch.dict(os.environ, {**BOT_ENV, "GITHUB_OUTPUT": str(output)}), \
                 patch.object(trigger, "command", return_value=PARENT), \
                 patch.object(trigger, "version_at", side_effect=lambda ref: "0.1.1" if ref == COMMIT else "0.1.0"), \
                 patch.object(trigger, "pages", return_value=[{**PULL_REQUEST, "merge_commit_sha": PARENT},
                                                              PULL_REQUEST]), \
                 patch.object(release, "api", side_effect=[PULL_REQUEST, SYNCHRONIZED]), \
                 patch.object(release, "command", return_value=PARENT), \
                 patch.object(trigger, "check_main_commit") as check_main:
                trigger.candidate(COMMIT)
                self.assertEqual(output.read_text(), f"commit={COMMIT}\ntag={TAG}\nrelease-pr={PR}\n")
                check_main.assert_called_once_with(COMMIT)

    def test_reviewed_head_includes_the_exact_squash_parent(self):
        manual_note_head = "b" * 40
        edited_pr = {**PULL_REQUEST, "head": {**PULL_REQUEST["head"], "sha": manual_note_head}}
        with patch.dict(os.environ, BOT_ENV), patch.object(release, "command", return_value=PARENT) as git, \
             patch.object(release, "api", side_effect=[edited_pr, SYNCHRONIZED]) as api:
            self.assertEqual(release.check_release_pr(PR, COMMIT), PARENT)
            git.assert_called_once_with("git", "show", "-s", "--format=%P", COMMIT, timeout=20)
            self.assertEqual([call.args[0] for call in api.call_args_list], [
                f"{release.API}/pulls/{PR}", f"{release.API}/compare/{PARENT}...{manual_note_head}",
            ])

    def test_stale_reviewed_head_cannot_produce_a_release_candidate(self):
        with tempfile.TemporaryDirectory() as directory:
            output = Path(directory) / "output"
            for comparison in (
                {"status": "diverged", "merge_base_commit": {"sha": "c" * 40}},
                {"status": "behind", "merge_base_commit": {"sha": REVIEWED_HEAD}},
                {"status": "ahead", "merge_base_commit": {"sha": "c" * 40}},
            ):
                with self.subTest(comparison=comparison), \
                     patch.dict(os.environ, {**BOT_ENV, "GITHUB_OUTPUT": str(output)}), \
                     patch.object(trigger, "command", return_value=PARENT), \
                     patch.object(trigger, "version_at", side_effect=["0.1.1", "0.1.0"]), \
                     patch.object(trigger, "find_release_pr", return_value=PR), \
                     patch.object(release, "command", return_value=PARENT), \
                     patch.object(release, "api", side_effect=[PULL_REQUEST, comparison]), \
                     self.assertRaisesRegex(ValueError, "must include the main commit"):
                    trigger.candidate(COMMIT)
                self.assertFalse(output.exists())

    def test_product_output_must_include_exactly_one_app_and_one_shared_tag(self):
        app = {"package_name": "studio-app", "version": TAG[1:], "tag": TAG}
        engine = {**app, "package_name": "studio-engine"}
        ui = {**app, "package_name": "studio-ui"}
        ipc = {**app, "package_name": "studio-ipc"}
        trigger.check_output(json.dumps({"releases": [ipc, engine, ui, app]}), TAG)
        for result in (
            "", "null", "{", '{"releases": "bad"}', '{"releases": [null]}',
            json.dumps({"releases": [engine]}), json.dumps({"releases": [app, app]}),
            json.dumps({"releases": [app, {**engine, "tag": "v0.1.2"}]}),
            json.dumps({"releases": [app, {**engine, "package_name": "unrelated"}]}),
            json.dumps({"releases": [{**app, "version": "0.1.2"}]}),
        ):
            with self.subTest(result=result), self.assertRaises(ValueError):
                trigger.check_output(result, TAG)

    def test_existing_tag_does_not_run_release_plz(self):
        with patch.object(trigger, "check_main_commit"), patch.object(trigger, "pages", return_value=[]), \
             patch.object(trigger, "version_at", return_value=TAG[1:]), \
             patch.object(trigger, "check_commit", return_value=COMMIT) as check_remote, \
             patch.object(trigger, "command", return_value=f"{COMMIT}\trefs/tags/{TAG}") as command:
            with self.assertRaisesRegex(ValueError, "existing tag"):
                trigger.create_tag(TAG, COMMIT)
            command.assert_called_once_with("git", "ls-remote", "--refs", "origin", f"refs/tags/{TAG}", timeout=30)
            check_remote.assert_called_once_with(TAG)
            check_remote.return_value = PARENT
            with self.assertRaisesRegex(ValueError, "approved release commit"):
                trigger.create_tag(TAG, COMMIT)

    def test_tagging_checks_release_plz_output_and_protected_remote_tag(self):
        output = json.dumps({"releases": [{"package_name": "studio-app", "tag": TAG, "version": TAG[1:]}]})
        env = {"RELEASE_PLZ": "release-plz", "APP_SLUG": APP, "RELEASE_APP_SLUG": APP, "GIT_TOKEN": "fixture"}
        with patch.dict(os.environ, env), patch.object(trigger, "check_main_commit"), \
             patch.object(trigger, "pages", return_value=[]), patch.object(trigger, "version_at", return_value=TAG[1:]), \
             patch.object(trigger, "changelog_section") as validate_notes, \
             patch.object(trigger, "check_tag_only_config") as check_config, \
             patch.object(trigger, "command", side_effect=["", output]) as command, \
             patch.object(trigger, "check_commit", return_value=COMMIT) as check_remote:
            trigger.create_tag(TAG, COMMIT)
            validate_notes.assert_called_once_with(TAG, COMMIT)
            check_config.assert_called_once_with()
            check_remote.assert_called_once_with(TAG)
            self.assertEqual(command.call_args.args, (
                "release-plz", "release", "--repo-url", f"https://github.com/{release.REPOSITORY}", "-o", "json",
            ))
            for result, error in (
                ("", "one studio-app record"),
                (subprocess.CalledProcessError(1, ["release-plz"]), "protected tag creation rule"),
            ):
                with self.subTest(result=result), self.assertRaisesRegex(ValueError, error):
                    check_remote.reset_mock()
                    command.side_effect = ["", result]
                    trigger.create_tag(TAG, COMMIT)
                check_remote.assert_not_called()

            command.reset_mock()
            command.side_effect = [""]
            validate_notes.side_effect = ValueError("Missing release notes")
            with self.assertRaisesRegex(ValueError, "Missing release notes"):
                trigger.create_tag(TAG, COMMIT)
            command.assert_called_once_with("git", "ls-remote", "--refs", "origin", f"refs/tags/{TAG}", timeout=30)

    def test_dispatch_uses_the_verified_tag_and_handles_permission_errors(self):
        with patch.dict(os.environ, {"GITHUB_RUN_ID": RUN, "GITHUB_RUN_ATTEMPT": ATTEMPT}), \
             patch.object(trigger, "check_commit", return_value=COMMIT) as check, \
             patch.object(trigger, "api") as api:
            trigger.dispatch(TAG, COMMIT, PR)
            check.assert_called_once_with(TAG)
            api.assert_called_once_with(
                f"{release.API}/actions/workflows/release.yml/dispatches", "--method", "POST",
                "-f", f"ref={TAG}", "-f", f"inputs[producer-run-id]={RUN}",
                "-f", f"inputs[producer-run-attempt]={ATTEMPT}", "-f", f"inputs[release-pr-number]={PR}",
            )
            api.side_effect = subprocess.CalledProcessError(1, ["gh"])
            with self.assertRaisesRegex(ValueError, "existing tag"):
                trigger.dispatch(TAG, COMMIT, PR)
            api.reset_mock()
            check.return_value = PARENT
            with self.assertRaisesRegex(ValueError, "approved release commit"):
                trigger.dispatch(TAG, COMMIT, PR)
            api.assert_not_called()

    def test_owner_can_dispatch_without_producer_input(self):
        env = {"RELEASE_OWNER": OWNER, "RELEASE_ACTOR": OWNER, "RELEASE_TRIGGERING_ACTOR": OWNER}
        with patch.dict(os.environ, env, clear=True), patch.object(release, "api") as api:
            release.check_operator()
            os.environ["RELEASE_TRIGGERING_ACTOR"] = "unapproved-user"
            with self.assertRaisesRegex(ValueError, "release owner"):
                release.check_operator()
        api.assert_not_called()

    def test_verified_producer_can_dispatch_before_its_run_completes(self):
        with patch.dict(os.environ, BOT_ENV), patch.object(release, "head", return_value=COMMIT), \
             patch.object(release, "api", side_effect=[PRODUCER, {"jobs": [JOB]}, PULL_REQUEST, SYNCHRONIZED] * 2) as api, \
             patch.object(release, "command", return_value=PARENT):
            release.check_operator()
            os.environ["RELEASE_TRIGGERING_ACTOR"] = OWNER
            release.check_operator()
        self.assertEqual([call.args[0] for call in api.call_args_list[:4]], [
            f"{release.API}/actions/runs/{RUN}/attempts/{ATTEMPT}",
            f"{release.API}/actions/runs/{RUN}/attempts/{ATTEMPT}/jobs",
            f"{release.API}/pulls/{PR}",
            f"{release.API}/compare/{PARENT}...{REVIEWED_HEAD}",
        ])

    def test_bot_is_insufficient_without_the_producer_and_owner_merged_pr(self):
        with patch.dict(os.environ, BOT_ENV), patch.object(release, "head", return_value=COMMIT), \
             patch.object(release, "api") as api, patch.object(release, "command", return_value=PARENT):
            for run, job, pull_request in (
                ({**PRODUCER, "path": ".github/workflows/other.yml"}, JOB, PULL_REQUEST),
                ({**PRODUCER, "run_attempt": 3}, JOB, PULL_REQUEST),
                ({**PRODUCER, "head_sha": PARENT}, JOB, PULL_REQUEST),
                ({**PRODUCER, "head_repository": {"full_name": "user/fork"}}, JOB, PULL_REQUEST),
                ({**PRODUCER, "status": "completed", "conclusion": "failure"}, JOB, PULL_REQUEST),
                (PRODUCER, {**JOB, "status": "queued"}, PULL_REQUEST),
                (PRODUCER, {**JOB, "run_attempt": 3}, PULL_REQUEST),
                (PRODUCER, JOB, {**PULL_REQUEST, "merged_by": {"login": "unapproved-user"}}),
                (PRODUCER, JOB, {**PULL_REQUEST, "merge_commit_sha": PARENT}),
            ):
                with self.subTest(run=run, job=job, pull_request=pull_request):
                    api.side_effect = [run, {"jobs": [job]}, pull_request]
                    with self.assertRaises(ValueError):
                        release.check_operator()
            os.environ["RELEASE_PRODUCER_RUN_ID"] = ""
            api.reset_mock()
            with self.assertRaisesRegex(ValueError, "run ID"):
                release.check_operator()
            api.assert_not_called()


if __name__ == "__main__":
    unittest.main()
