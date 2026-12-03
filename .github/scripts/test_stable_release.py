#!/usr/bin/env python3
# SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
# SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

import hashlib
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest
from unittest.mock import patch

import stable_release as release

TAG = "v1.10.0"
COMMIT = "e" * 40
NOTES = "## [1.10.0] - 2026-12-03\n\n### Fixed\n\n- Keep the queue after an update."
RELEASE_NAME = f"Splot Studio {TAG}"
RELEASE_BODY = (
    f"<!-- studio-stable {TAG} {COMMIT} -->\n\n"
    f"Built from commit [`{COMMIT}`](https://github.com/{release.REPOSITORY}/commit/{COMMIT}).\n\n"
    f"{release.SIGNING_NOTICE}\n\n{NOTES}"
)
DRAFT = {
    "id": 13, "tag_name": TAG, "draft": True, "prerelease": False,
    "author": {"login": "github-actions[bot]", "type": "Bot"},
    "name": RELEASE_NAME, "body": RELEASE_BODY,
    "html_url": f"https://github.com/{release.REPOSITORY}/releases/tag/{TAG}",
}
ASSET = "release.pkg"
DIGEST = "1" * 64
FILES = {ASSET: (8, DIGEST)}
REMOTE = {"name": ASSET, "id": 27, "state": "uploaded", "size": 8, "digest": f"sha256:{DIGEST}"}


class ChangelogTests(unittest.TestCase):
    def test_reads_notes_from_the_verified_commit(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp)

            def git(*args):
                return subprocess.check_output(
                    ["git", "-C", str(path), *args], stderr=subprocess.PIPE,
                ).decode().strip()

            git("init", "--quiet")
            changelog = path / "CHANGELOG.md"
            changelog.write_text(
                "# Changelog\n\n## [Unreleased]\n\n- Work in progress.\n\n"
                f"{NOTES}\n\n## [1.9.9]\n\n- Earlier notes.\n",
                encoding="utf-8",
            )
            git("add", "CHANGELOG.md")
            git("-c", "user.name=Studio Test", "-c", "user.email=studio@example.invalid",
                "-c", "commit.gpgsign=false", "commit", "--quiet", "-m", "Set release notes")
            tagged = git("rev-parse", "HEAD")
            changelog.write_text(NOTES.replace("Keep the queue", "Change the queue"), encoding="utf-8")
            git("-c", "user.name=Studio Test", "-c", "user.email=studio@example.invalid",
                "-c", "commit.gpgsign=false", "commit", "--quiet", "-am", "Change notes later")
            with patch.object(release, "ROOT", path):
                self.assertEqual(release.changelog_section(TAG, tagged), NOTES)
                self.assertNotEqual(release.changelog_section(TAG, git("rev-parse", "HEAD")), NOTES)

    def test_accepts_a_linked_release_heading(self):
        notes = "## [1.10.0](https://example.test/compare) - 2026-12-03\n\n- Update."
        with patch.object(release, "command", return_value=notes):
            self.assertEqual(release.changelog_section(TAG, COMMIT), notes)

    def test_preserves_examples_with_markdown_headings(self):
        for fence in ("````", "~~~"):
            notes = f"{NOTES}\n\n{fence}markdown\n## [1.10.0]\n```\n## Example\n{fence}\nAfter the example."
            with self.subTest(fence=fence), patch.object(
                release, "command", return_value=f"{notes}\n\n## [1.9.9]\nEarlier notes."
            ):
                self.assertEqual(release.changelog_section(TAG, COMMIT), notes)

    def test_rejects_missing_duplicate_or_empty_notes(self):
        for changelog, error in (
            (NOTES.replace("[1.10.0]", "[1.10.01]"), "Use one"),
            (f"{NOTES}\n\n{NOTES}", "Use one"),
            ("## [1.10.0]\n\n## [1.9.9]\n\n- Earlier notes.", "Add changelog notes"),
        ):
            with self.subTest(changelog=changelog), \
                 patch.object(release, "command", return_value=changelog), \
                 self.assertRaisesRegex(ValueError, error):
                release.changelog_section(TAG, COMMIT)

    def test_missing_changelog_prevents_publication(self):
        with patch.object(release, "check_operator"), \
             patch.object(release, "release_ref", return_value=TAG), \
             patch.object(release, "check_commit", return_value=COMMIT), \
             patch.object(release, "command", side_effect=subprocess.CalledProcessError(128, ["git"])), \
             patch.object(release, "api") as api, \
             self.assertRaisesRegex(ValueError, "Cannot read CHANGELOG.md"):
            release.publish()
        api.assert_not_called()


@patch.object(release, "changelog_section", new=lambda tag, commit: NOTES)
class StableReleaseTests(unittest.TestCase):
    def test_selects_latest_by_version_and_excludes_prereleases_and_drafts(self):
        previous = {"tag_name": "v1.9.9", "draft": False, "prerelease": False}
        prerelease = {"tag_name": "preview", "draft": False, "prerelease": True}
        future_draft = {"tag_name": "v2.0.0", "draft": True, "prerelease": False}
        mislabeled_rc = {"tag_name": "v2.0.0-rc.1", "draft": False, "prerelease": False}
        self.assertEqual(
            release.releases_for_tag([DRAFT, previous, prerelease, future_draft, mislabeled_rc], TAG),
            (DRAFT, "v1.9.9"),
        )
        with self.assertRaisesRegex(ValueError, "after v1.9.9"):
            release.releases_for_tag([previous], "v1.8.0")
        with self.assertRaisesRegex(ValueError, "stable vX.Y.Z"):
            release.releases_for_tag([], "v1.2.3-rc.1")

    def test_rejects_nonstable_tag(self):
        for tag in ("v1.01.0", "v1.0.0-rc.1", "1.0.0", "v1.0.0\n"):
            with self.subTest(tag=tag), self.assertRaises(ValueError):
                release.stable(tag)

    def test_rejects_unprotected_or_branch_dispatch(self):
        env = {
            "GITHUB_REPOSITORY": release.REPOSITORY,
            "GITHUB_REF_NAME": TAG,
            "GITHUB_REF": f"refs/tags/{TAG}",
            "GITHUB_REF_PROTECTED": "true",
        }
        with patch.dict(os.environ, env):
            self.assertEqual(release.release_ref(), TAG)
        with patch.dict(os.environ, {**env, "GITHUB_REF_PROTECTED": "false"}):
            with self.assertRaisesRegex(ValueError, "Protect"):
                release.release_ref()
        with patch.dict(os.environ, {**env, "GITHUB_REF": f"refs/heads/{TAG}"}):
            with self.assertRaisesRegex(ValueError, "Select"):
                release.release_ref()

    def test_identity_accepts_no_native_signing_configuration_and_requires_update_keys(self):
        with tempfile.TemporaryDirectory() as temp:
            output = Path(temp) / "output"
            env = {
                "RELEASE_TAG_DELETED": "false",
                "SPLOT_STUDIO_UPDATE_KEYS": "release-key\nbridge-key",
                "GITHUB_OUTPUT": str(output),
            }
            with patch.dict(os.environ, env, clear=True), \
                 patch.object(release, "check_operator"), \
                 patch.object(release, "release_ref", return_value=TAG), \
                 patch.object(release, "check_commit", return_value=COMMIT), \
                 patch.object(release, "pages", return_value=[]), \
                 patch.object(release, "command") as command, \
                 patch.object(release, "summarize"):
                release.identity()
                self.assertEqual(output.read_text().splitlines(), [
                    f"commit={COMMIT}", "previous=", 'update-keys="release-key\\nbridge-key"',
                ])
                command.assert_any_call(release.sys.executable, "-B", "packaging/velopack/sign.py", "check-keys")
                os.environ["SPLOT_STUDIO_UPDATE_KEYS"] = ""
                with self.assertRaisesRegex(ValueError, "Configure the public verification keys"):
                    release.identity()

    def test_checks_release_gates_with_native_signing_deferred(self):
        checklist = "## Prepublication blockers\n" + "".join(
            f"- [x] #{issue}\n" for issue in (*release.ISSUES, 107)
        ) + "- [ ] #22 Native signing.\n## Release and rollout\n- [ ] Publish.\n"

        def api(endpoint):
            if endpoint.endswith("/issues/30"):
                return {"body": checklist}
            return {"state": "open" if endpoint.endswith("/issues/22") else "closed"}

        with patch.object(release, "api", side_effect=api):
            release.check_gates()
            checklist = checklist.replace("- [x] #107", "- [ ] #107")
            with self.assertRaisesRegex(ValueError, "prepublication gates"):
                release.check_gates()
        with patch.object(release, "api", return_value={"state": "open"}):
            with self.assertRaisesRegex(ValueError, "Complete release issue"):
                release.check_gates()

    def test_build_requires_managed_release_and_correct_signing_status(self):
        contract = {
            "version": "0.1.0", "target": "target", "channel": "stable",
            "download_alias": "installer", "package_id": "SplotLabs.SplotStudio",
            "bundle_id": "com.splotlabs.splot-studio",
        }
        for lane, signing, invalid in (
            ("linux-x86_64", "platform signing not available", "unsigned"),
            ("macos-arm64", "ad-hoc app signature; unsigned installer", {
                "application": "Developer ID Application: Publisher",
                "installer": "Developer ID Installer: Publisher",
            }),
            ("windows-x86_64", "unsigned", "A" * 40),
        ):
            with self.subTest(lane=lane):
                contract["package_target"] = lane
                build = {
                    **contract, "commit": COMMIT, "dirty": False,
                    "ffmpeg": {"placeholder": False}, "label": "managed release build", "signing": signing,
                }
                release.check_build(build, contract, COMMIT)
                with self.assertRaisesRegex(ValueError, "wrong signing status"):
                    release.check_build({**build, "signing": invalid}, contract, COMMIT)
                with self.assertRaisesRegex(ValueError, "Use a managed release build"):
                    release.check_build({**build, "label": "unsigned managed test build"}, contract, COMMIT)
                if lane == "macos-arm64":
                    with self.assertRaisesRegex(ValueError, "different bundle ID"):
                        release.check_build({**build, "bundle_id": "changed"}, contract, COMMIT)

    def test_checks_remote_asset_list_state_size_and_digest(self):
        for expected in [[], [REMOTE, REMOTE], [{**REMOTE, "size": 7}],
                         [{**REMOTE, "state": "starter"}], [{**REMOTE, "digest": None}]]:
            with self.subTest(assets=expected), patch.object(release, "remote_assets", return_value=expected):
                with self.assertRaises(ValueError):
                    release.check_remote(13, FILES)
        with patch.object(release, "remote_assets", return_value=[REMOTE]):
            release.check_remote(13, FILES)

    def test_retains_matching_draft_assets(self):
        with patch.object(release, "remote_assets", return_value=[REMOTE]), patch.object(release, "api") as api:
            release.upload_draft(13, TAG, COMMIT, FILES)
        api.assert_not_called()

    def test_retries_failed_assets_only_in_owned_draft(self):
        def api(endpoint, *args, **_kwargs):
            if endpoint.endswith("/releases/13"):
                return DRAFT
            self.assertIn(args[:2], [("--method", "DELETE"), ("--method", "POST")])
            return None

        with patch.object(release, "remote_assets", return_value=[{**REMOTE, "state": "starter"}]), \
             patch.object(release, "api", side_effect=api) as api_mock:
            release.upload_draft(13, TAG, COMMIT, FILES)

        get_draft, delete_asset, recheck, upload_asset = api_mock.call_args_list
        self.assertEqual(get_draft, recheck)
        self.assertTrue(delete_asset.args[0].endswith("/releases/assets/27"))
        self.assertTrue(upload_asset.args[0].endswith(f"/releases/13/assets?name={ASSET}"))

    def test_refuses_to_mutate_public_or_foreign_draft(self):
        for current in (
            {**DRAFT, "draft": False},
            {**DRAFT, "name": "Edited release title"},
            {**DRAFT, "body": RELEASE_BODY + "\nEdited release notes"},
            {**DRAFT, "author": {"login": "maintainer", "type": "User"}},
        ):
            with self.subTest(current=current), \
                 patch.object(release, "remote_assets", return_value=[{**REMOTE, "state": "starter"}]), \
                 patch.object(release, "api", return_value=current) as api:
                with self.assertRaises(ValueError):
                    release.upload_draft(13, TAG, COMMIT, FILES)
                api.assert_called_once_with(f"{release.API}/releases/13")

    def test_publication_requires_completed_draft_check(self):
        for valid in (False, True):
            with self.subTest(valid=valid), \
                 patch.object(release, "check_operator"), \
                 patch.object(release, "release_ref", return_value=TAG), \
                 patch.object(release, "check_commit", return_value=COMMIT), \
                 patch.object(release, "check_gates"), \
                 patch.object(release, "contracts", return_value=[]), \
                 patch.object(release, "check_candidate", return_value=FILES), \
                 patch.object(release, "pages", return_value=[DRAFT]), \
                 patch.object(release, "upload_draft"), \
                 patch.object(release, "check_remote", side_effect=None if valid else ValueError("wrong bytes")), \
                 patch.object(release, "assert_draft") as assert_draft, \
                 patch.object(release, "api", return_value={**DRAFT, "draft": False}) as api, \
                 patch.object(release, "summarize"):
                if valid:
                    release.publish()
                    assert_draft.assert_called_once_with(13, TAG, COMMIT)
                    api.assert_called_once_with(
                        f"{release.API}/releases/13", "--method", "PATCH",
                        "-f", f"name={RELEASE_NAME}", "-f", f"body={RELEASE_BODY}",
                        "-F", "draft=false", "-f", "make_latest=true",
                    )
                else:
                    with self.assertRaisesRegex(ValueError, "wrong bytes"):
                        release.publish()
                    api.assert_not_called()

    def test_published_retry_checks_notes_and_assets_without_mutating_the_release(self):
        published = {**DRAFT, "draft": False}
        with patch.object(release, "check_operator"), \
             patch.object(release, "release_ref", return_value=TAG), \
             patch.object(release, "check_commit", return_value=COMMIT), \
             patch.object(release, "check_gates"), \
             patch.object(release, "contracts", return_value=[]), \
             patch.object(release, "check_candidate", return_value=FILES), \
             patch.object(release, "pages", return_value=[published]), \
             patch.object(release, "check_remote") as check_remote, \
             patch.object(release, "api") as api, \
             patch.object(release, "summarize"):
            release.publish()
            check_remote.assert_called_once_with(13, FILES)

            published["body"] = published["body"].replace(NOTES, "Notes from another commit")
            with self.assertRaisesRegex(ValueError, "different tag, commit, or publisher"):
                release.publish()
            api.assert_not_called()

    def test_new_draft_and_promotion_use_the_same_reviewed_body(self):
        body = ("-f", f"name={RELEASE_NAME}", "-f", f"body={RELEASE_BODY}")
        with patch.object(release, "check_operator"), \
             patch.object(release, "release_ref", return_value=TAG), \
             patch.object(release, "check_commit", return_value=COMMIT), \
             patch.object(release, "check_gates"), \
             patch.object(release, "contracts", return_value=[]), \
             patch.object(release, "check_candidate", return_value=FILES), \
             patch.object(release, "pages", side_effect=[[], [DRAFT]]), \
             patch.object(release, "upload_draft"), \
             patch.object(release, "check_remote"), \
             patch.object(release, "assert_draft"), \
             patch.object(release, "api", side_effect=[DRAFT, {**DRAFT, "draft": False}]) as api, \
             patch.object(release, "summarize"):
            release.publish()

        draft, promotion = api.call_args_list
        self.assertEqual(draft.args, (
            f"{release.API}/releases", "--method", "POST",
            "-f", f"tag_name={TAG}", "-f", f"target_commitish={COMMIT}",
            *body, "-F", "draft=true", "-F", "prerelease=false", "-f", "make_latest=false",
        ))
        self.assertEqual(promotion.args, (
            f"{release.API}/releases/13", "--method", "PATCH",
            *body, "-F", "draft=false", "-f", "make_latest=true",
        ))

    def test_checks_lightweight_tag_without_peeling_an_object(self):
        with patch.object(release, "head", return_value=COMMIT), \
             patch.object(release, "command", return_value=""), \
             patch.object(release, "api", side_effect=[
                 {"ref": f"refs/tags/{TAG}", "object": {"type": "commit", "sha": COMMIT}},
                 {"sha": COMMIT},
                 {"status": "identical"},
             ]) as api:
            self.assertEqual(release.check_commit(TAG), COMMIT)
            self.assertEqual([request.args[0] for request in api.call_args_list], [
                f"{release.API}/git/ref/tags/{TAG}",
                f"{release.API}/commits/main",
                f"{release.API}/compare/{COMMIT}...{COMMIT}",
            ])

    def test_checks_exact_remote_tag_and_main_reachability(self):
        def api(endpoint):
            if "/git/ref/tags/" in endpoint:
                return {"ref": f"refs/tags/{TAG}", "object": {"type": "tag", "sha": "a" * 40}}
            if "/git/tags/" in endpoint:
                return {"object": {"type": "commit", "sha": tagged_sha}}
            if endpoint.endswith("/commits/main"):
                return {"sha": "b" * 40}
            return {"status": relation}

        tagged_sha, relation = COMMIT, "ahead"
        with patch.object(release, "head", return_value=COMMIT), \
             patch.object(release, "command", return_value=""), \
             patch.object(release, "api", side_effect=api):
            self.assertEqual(release.check_commit(TAG), COMMIT)
            relation = "diverged"
            with self.assertRaisesRegex(ValueError, "must be on main"):
                release.check_commit(TAG)
            tagged_sha = "c" * 40
            with self.assertRaisesRegex(ValueError, "does not point"):
                release.check_commit(TAG)

    def test_candidate_rejects_changed_alias(self):
        contract = {
            "package_target": "linux-x86_64", "package_id": "SplotLabs.SplotStudio",
            "target": "x86_64-unknown-linux-gnu", "channel": "linux-x64-stable",
            "version": "1.10.0", "download_alias": "splot-studio-linux-x86_64.AppImage",
        }
        names = release.lane_names(contract)
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp)
            for name in names.values():
                (path / name).write_bytes(b"fixture")
            build = {
                **contract, "commit": COMMIT, "dirty": False,
                "ffmpeg": {"placeholder": False}, "label": "managed release build",
                "signing": "platform signing not available",
                "artifacts": {
                    names[key]: release.file_digest(path / names[key])[1]
                    for key in ("installer", "releases", "assets", "package")
                },
            }
            (path / names["build"]).write_text(json.dumps(build))
            (path / release.CHECKSUM).write_text(release.checksums_text(release.asset_fingerprints(path)))
            with patch.object(release, "NOTICES", {}), patch.object(release, "source_hashes", return_value={}), \
                 patch.object(release, "manifest") as manifest:
                release.check_candidate(path, TAG, COMMIT, [contract])
                manifest.assert_called_once_with("verify-manifest", contract, path)
                (path / names["alias"]).write_bytes(b"changed")
                with self.assertRaisesRegex(ValueError, "alias has different bytes"):
                    release.check_candidate(path, TAG, COMMIT, [contract])

    def test_public_retry_uses_the_locked_release_instead_of_local_artifacts(self):
        contract = {
            "package_target": "linux-x86_64", "package_id": "SplotLabs.SplotStudio",
            "target": "x86_64-unknown-linux-gnu", "channel": "linux-x64-stable",
            "version": "1.10.0", "download_alias": "splot-studio-linux-x86_64.AppImage",
        }
        published = {**DRAFT, "draft": False, "immutable": True}
        names = release.expected_asset_names([contract])
        checksums = release.checksums_text({name: (8, DIGEST) for name in names}).encode("ascii")
        assets = [{**REMOTE, "name": name} for name in names - {release.CHECKSUM}]
        assets.append({**REMOTE, "name": release.CHECKSUM, "id": 28, "size": len(checksums),
                       "digest": f"sha256:{hashlib.sha256(checksums).hexdigest()}"})
        with patch.object(release, "release_ref", return_value=TAG), \
             patch.object(release, "check_commit", return_value=COMMIT), \
             patch.object(release, "contracts", return_value=[contract]), \
             patch.object(release, "api", return_value=published) as api, \
             patch.object(release, "remote_assets", return_value=assets), \
             patch.object(release.subprocess, "check_output", return_value=checksums) as download, \
             patch.object(release, "asset_fingerprints", side_effect=AssertionError("candidate expired")), \
             patch.object(release, "verify", return_value=0) as check, \
             patch.object(release, "summarize"):
            self.assertEqual(release.public_delivery(), 0)
            api.assert_called_once_with(f"{release.API}/releases/latest")
            download.assert_called_once_with(
                ["gh", "api", f"{release.API}/releases/assets/28", "--header", "Accept: application/octet-stream"],
                timeout=30,
            )
            download.return_value = b"changed checksums"
            with self.assertRaisesRegex(ValueError, "checksum asset differs"):
                release.immutable_fingerprints(published, TAG, COMMIT, [contract])
            names = release.lane_names(contract)
            self.assertEqual(
                {next(iter(call.args[1])): next(iter(call.args[1].values())) for call in check.call_args_list},
                {names[key]: (8, DIGEST) for key in ("alias", "releases", "manifest", "signature", "package")},
            )

    def test_immutable_retry_rejects_mutable_incomplete_or_unhashed_release(self):
        published = {**DRAFT, "draft": False, "immutable": True}
        for fields, assets in (
            ({"immutable": False}, [REMOTE]),
            ({}, []),
            ({}, [REMOTE, REMOTE]),
            ({}, [{**REMOTE, "digest": None}]),
            ({}, [{**REMOTE, "size": 0}]),
        ):
            with self.subTest(fields=fields, assets=assets), \
                 patch.object(release, "expected_asset_names", return_value={ASSET}), \
                 patch.object(release, "remote_assets", return_value=assets):
                with self.assertRaises(ValueError):
                    release.immutable_fingerprints({**published, **fields}, TAG, COMMIT, [])

    def test_refuses_symlink_candidate_asset(self):
        with tempfile.TemporaryDirectory() as temp:
            path = Path(temp)
            (path / "file").write_bytes(b"file")
            (path / "link").symlink_to(path / "file")
            with self.assertRaisesRegex(ValueError, "regular file"):
                release.asset_fingerprints(path)


if __name__ == "__main__":
    unittest.main()
