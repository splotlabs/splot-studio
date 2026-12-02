# Publish a stable Studio release

The stable release workflow builds the tagged commit on Windows x64, macOS
arm64 and Linux x64. It runs the full CI gate and the package checks for all
three targets. It runs the installed upgrade tests on each native runner.
It signs or notarizes the native files where the platform supports this. It authenticates update metadata for every target.

The publisher checks the native files, authenticated manifests and source
archives before it uploads them. It compares all GitHub draft asset digests
with the finalized candidate. It publishes the verified draft and sets it as
latest in one request. The same workflow then checks public downloads.

## One-time setup

1. Set the repository variable `STUDIO_RELEASE_OWNER` to the release owner's
   GitHub login.
2. Protect `main`. Restrict creation of `v*` tags to the release owner. Block
   changes to and deletion of those tags.
3. Enable immutable releases in the repository settings.
4. Create the `studio-sign-windows-x86_64`, `studio-sign-macos-arm64`,
   `studio-sign-linux-x86_64`, `studio-sign-update`, and
   `studio-publish-stable` environments. Permit protected `v*` tags only. Keep
   existing protection rules. Do not configure other jobs to use these
   environments.
5. Set the `STUDIO_RELEASE_SETTINGS_TOKEN` secret in `studio-publish-stable`.
   Use a fine-grained credential scoped to this repository with
   **Administration: Read**. This permission lets the publisher check the
   immutable release setting through GitHub's repository API.
6. Provision the Windows signing method described in [Signing](SIGNING.md).
   Set `STUDIO_WINDOWS_SIGNING_RUNNER` to the JSON runner specification for
   that method. If it uses a private runner group, restrict that group to this
   repository and the stable release workflow. Use a fresh runner for each
   job. Install Git, PowerShell, Python, rustup and the Windows SDK on it.
7. Set the code signing variables and credentials in their respective
   protected environments. See [Signing](SIGNING.md).
8. Set the repository variable `SPLOT_STUDIO_UPDATE_KEYS` to the public
   verification key lines. Use the same key IDs for the signing secrets in
   `studio-sign-update`. Keep private keys in the protected environment.
9. Complete the prepublication gates in [issue #30](https://github.com/splotlabs/splot-studio/issues/30).
   Record the evidence there, including native upgrade tests and the legal
   review. Close each required issue and check its item. For #107, check its
   prepublication item and keep the issue open until public delivery succeeds.

The workflow refuses a tag without protection or a commit outside `main`.
The GitHub workflow token can write releases only in the publisher job.
The publisher uses the settings credential only to read the immutable
release setting. It checks the setting before it creates a draft and again
immediately before publication. The public delivery job checks that the
published release is immutable.

## First release and later releases

1. Check that the release commit is on `main`. Use a workspace version greater
   than every public stable release.
2. Run `cargo xtask release-contract --all-targets --tag vX.Y.Z` from that
   commit. Use the exact version in place of `X.Y.Z`.
3. As the release owner, push the intentional `vX.Y.Z` tag.
4. Check the stable release workflow summary for all three targets and
   public delivery. Keep its link with the release evidence.
5. For the first release, coordinate website activation after public
   verification. Later releases use the same installer aliases.

To retry an unpublished tag, run `gh workflow run release.yml --ref vX.Y.Z`.
To preserve successful builds, rerun the failed jobs in the original run
while its artifacts are available.

## Recovery

- **Incomplete draft.** Fix the failed check and rerun the failed jobs.
  The publisher reuses matching assets in its draft. It replaces stale
  assets only while the matching release is still a draft. Do not edit the
  draft or upload assets during the workflow.
- **Expired signing credentials.** Renew the affected credential in its
  protected environment. Rerun the failed signing job. Check that the new
  publisher identity meets the update trust rules.
- **GitHub or Apple notary service unavailable.** Wait for service to resume.
  Rerun the failed job. Preserve the existing tag and candidate details.
- **Failed public check.** Check the release URL and the reported target.
  Rerun the public delivery job if GitHub delayed delivery. You can also run
  `gh workflow run release.yml --ref vX.Y.Z -f verify-only=true`.
  Use the published tag while it is still latest. The job compares the locked
  asset digests with `SHA256SUMS.txt` and checks the public download bytes.
  This check works after the original build artifacts expire. If the release
  contains a defect, fix it in a higher release version.
  A public verification failure cannot reverse downloads.
- **Update key rotation.** Follow the rotation procedure in
  [Signing](SIGNING.md). Test the bridge release with both old and new clients
  before retiring the old signing key.
- **Corrective release.** Keep earlier full packages and signed tags. Publish
  a newer stable version with the correction. A change to the latest pointer
  cannot revert an already updated client.

## Local checks

Run the publication logic tests without GitHub writes.

```sh
python3 -B .github/scripts/test_stable_release.py
python3 -B .github/scripts/test_verify_stable_downloads.py
```
