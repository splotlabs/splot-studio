# Publish a stable Studio release

Review the draft release PR that release-plz prepares. The release owner
squash-merges the approved PR. The tag workflow creates one product tag at the
squash commit and dispatches the stable release workflow for that tag.
The stable release workflow owns GitHub Releases and their assets.

The stable release workflow builds the tagged commit on Windows x64, macOS
arm64 and Linux x64. It runs the full CI gate and the package checks for all
three targets. It runs the installed upgrade tests on each native runner.
It produces Windows Setup without Authenticode and the macOS installer without
Developer ID or notarization. The macOS app has an ad-hoc signature. This policy
applies to 0.1.0 and every later stable release. Each target still requires an
Ed25519 signature on its update manifest.
Native publisher certificates remain optional. [Certificate tracking #22](https://github.com/splotlabs/splot-studio/issues/22)

The publisher checks the native files, authenticated manifests and source
archives before it uploads them. It compares all GitHub draft asset digests
with the finalized candidate. It publishes the verified draft and sets it as
latest in one request. The same workflow then checks public downloads.

## One-time setup

1. Set the repository variable `STUDIO_RELEASE_OWNER` to the release owner's
   GitHub login.
2. Add Studio to the selected repositories for the SplotLabs release App. Give it
   repository Contents and Pull requests write permissions. Set repository
   variables `RELEASE_PLZ_APP_CLIENT_ID` and `RELEASE_PLZ_APP_SLUG`.
   Use the App slug without the `[bot]` suffix. Each Studio job requests a token scoped to Studio.
3. Create the `studio-release-automation` environment. Permit the `main`
   branch only. Store `RELEASE_PLZ_APP_PRIVATE_KEY` as a secret in that
   environment. Use the environment for the proposal and tag jobs.
4. Protect `main` and keep the required PR checks. Restrict creation of
   `v*` tags to the release App and release owner. Block updates and
   deletion of those tags, including for the App.
5. Enable immutable releases in the repository settings.
6. Create the `studio-sign-windows-x86_64`, `studio-sign-macos-arm64`,
   `studio-sign-linux-x86_64`, `studio-sign-update`, and
   `studio-publish-stable` environments. Permit protected `v*` tags only. Keep
   existing protection rules. Do not configure other jobs to use these
   environments.
7. Set the repository variable `SPLOT_STUDIO_UPDATE_KEYS` to the public
   verification key lines. Use the same key IDs for the signing secrets in
   `studio-sign-update`. Keep private keys in the protected environment.
   Follow the [update manifest signing procedure](SIGNING.md#update-manifest-and-key-rotation).
8. Complete the prepublication gates in [issue #30](https://github.com/splotlabs/splot-studio/issues/30).
   Record the evidence there, including native upgrade tests and the legal
   review. Close each required issue and check its item. For #107, check its
   prepublication item and keep the issue open until public delivery succeeds.

The App creates or refreshes the draft PR and creates the protected tag.
Only the dispatch job needs Actions write permission. It uses its workflow
token to start the stable release workflow.
The workflow refuses a tag without protection or a commit outside `main`.
The GitHub workflow token can write releases only in the publisher job.
The public delivery job checks that the published release is immutable.

### Provision or replace the release App key

Use the RSA private key that GitHub generated for the release App. Studio
uses this key in GitHub Actions to create proposals and tags. Installed
copies of Studio use the separate Ed25519 public key to verify updates.

To provision the App key from its downloaded PEM file, run this command.
Replace `PATH_TO_APP_PEM` with the local path of that file.

```sh
gh secret set RELEASE_PLZ_APP_PRIVATE_KEY --repo splotlabs/splot-studio \
  --env studio-release-automation < PATH_TO_APP_PEM
```

If **Create the release App token** reports `Invalid key type`, replace
the environment secret with the complete App PEM. The release owner reruns
the failed job in its original **Release PR** or **Studio release tag** run.
For a `reviewed-head` request, GitHub must identify the release owner as
both the original actor and the actor who starts the retry. A successful
token step confirms that GitHub accepted the credential. [GitHub App key management](https://docs.github.com/en/apps/creating-github-apps/authenticating-with-a-github-app/managing-private-keys-for-github-apps)

## Normal release

1. Use Conventional Commit subjects for product changes. In the 0.x series,
   fixes increase the patch version. Features and breaking changes increase
   the minor version. When a shipped input changes outside the Cargo
   packages, run `cargo xtask release-inputs` and commit the updated manifest
   in the same PR.
2. Open the App's draft release PR after the change merges to `main`.
   The workflow updates that draft as more changes merge. To request a check
   on demand, run `gh workflow run release-plz.yml --ref main`.
3. Record the full head SHA of the draft with
   `gh pr view PR --json headRefOid --jq .headRefOid`. Review that commit's
   version, lockfile and changelog. Check that the Splot revision and external
   dependencies match `main`. In these commands, replace `PR` with the PR
   number and `SHA` with the commit you reviewed.
4. As the release owner, run
   `gh workflow run release-plz.yml --ref main -f reviewed-head=SHA`.
   Wait for the run to succeed. This marks that proposal ready for review
   in the same queue that refreshes drafts. If the proposal changed,
   review the new commit before retrying.
5. Check that the proposal includes current `main`. Wait for the required
   checks on the reviewed commit. Squash-merge with
   `gh pr merge PR --squash --match-head-commit SHA`. GitHub refuses this
   command if the head changed. If newer changes reached `main`, return the
   PR to draft and run the proposal workflow again. For a manually edited
   proposal, close the stale PR, generate the new draft, and review the
   changes before applying any overrides.
6. Check all three targets and public delivery in the stable release
   workflow summary. Keep links to the tag workflow and the stable release
   workflow with the release evidence.

The workflow prepares a new release PR only after the current workspace
version is public and immutable. The app, engine and domain use the same
version. The publisher uses the changelog section from the tagged
commit. Installer aliases remain the same for later releases.

### Review native qualification

Open the run summary for full CI or a stable release. Each native job
shows its results and the exact JSON evidence in the summary.
Expand **Native evidence** to read the JSON. CI does not upload report
files, cache them or add them to the release assets.

To generate local files, follow these steps.

Use a clean checkout of the exact release commit. Run the full gate on the
native target after the prerequisites for `cargo xtask doctor` are ready.
Use a new report directory under `target` or outside the checkout.

```sh
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0
python3 -B .github/scripts/test_qualification.py
python3 -B .github/scripts/qualification.py target/c18
python3 -B .github/scripts/qualification.py target/c18 --check --build PATH_TO_BUILD.json
```

The first command after the export runs the synthetic `c18-report-fixture`.
The next command runs `cargo xtask ci` once. The last command checks the
report and the package identity. Omit `--build PATH_TO_BUILD.json` if no
package is available. Use the same host target and pinned compiler.

Read `qualification.md` with `evidence.json`. Check failures against the
run log and visual diff artifacts. A stopped gate leaves later tests
unverified. A passed refusal confirms the documented limit. A passed
local regression does not supply an independent decoder result.
Only Linux x64 compares pixels with the committed baseline. The headless
tests cannot verify a physical display or an installed release.

See the [fixtures and load policy](../../crates/studio-engine/tests/preview/fixtures/README.md#c18-coverage-gate).
The trace test uses three generated 64 × 64 frames at each depth. It times
the complete in-process job with tracing off, then on, and checks output
equality. The trace write time is part of the second job. Do not infer a
regression from one pair. Keep the report with the run evidence. Do not
add reports or media to the public release assets.

### Override the version or release notes

Use the release workflow's `reviewed-head` input to mark the proposal
ready for review. Edit its existing branch. Use the pinned release-plz
tool if the workspace version must change.
Use the version in the [workflow installer script](../../.github/scripts/install-release-plz.sh).
The script installs the Linux x64 binary.
Replace `X.Y.Z` with the approved version.

```sh
release-plz --version
release-plz set-version X.Y.Z
cargo update --workspace
cargo xtask release-inputs --check
cargo xtask release-contract --all-targets --tag vX.Y.Z
```

Keep one nonempty changelog section for the approved version. Review the
rendered notes and the lockfile diff. Commit the changes to the release PR.
Review the new head SHA. Wait for the checks on that SHA. Use that SHA
for the final merge command.

### First public release

Studio uses the existing public `v0.1.0` release as the automation baseline.
Before a repository has a public baseline, the proposal job waits. To
bootstrap, review the first version and changelog for the exact commit on
`main`. Run the release contract checks above. Complete the prepublication
gates and obtain release authorization. The release owner creates the
protected version tag at that commit. Dispatch the stable workflow for that
tag as described under [Recovery](#recovery). Activate the website downloads
after public verification.

See the [delivery epic #102](https://github.com/splotlabs/splot-studio/issues/102),
[release identity #28](https://github.com/splotlabs/splot-studio/issues/28),
[authenticated updates #103](https://github.com/splotlabs/splot-studio/issues/103),
[publication #107](https://github.com/splotlabs/splot-studio/issues/107),
and [website activation #6](https://github.com/splotlabs/website/issues/6).

## Recovery

- **The approved proposal was stale at merge.** The tag workflow stops if
  the PR head did not include the final base commit. If the stale version
  change reached `main`, revert it in a reviewed PR. Start a fresh proposal
  against the restored public version.
- **Tag creation failed.** Check the App token permissions and the protected
  tag creation rule. If the approved tag is absent, fix the cause. Rerun the
  failed tag job in the original run.
- **Tag exists and dispatch failed.** Check that the tag resolves to the
  approved squash commit. Check the stable workflow runs for that commit.
  Reuse a delivery only if its producer’s dispatch job is still running or
  succeeded in the recorded attempt. If dispatch failed, wait for the
  status of any delivery it started. If the release is still unpublished, run
  this command as the release owner.
  `gh workflow run release.yml --ref vX.Y.Z`. Leave producer inputs blank.
  Reuse the same tag and version.
- **Delivery failed after dispatch.** Rerun the failed jobs in the original
  stable release run while its artifacts are available. If a new run is
  necessary for an unpublished tag, the release owner dispatches it again
  with the same command.
- **Incomplete draft.** Fix the failed check and rerun the failed jobs.
  The publisher reuses matching assets in its draft. It replaces stale
  assets only while the matching release is still a draft. Do not edit the
  draft or upload assets during the workflow.
- **Update signature failure.** Check the configured update key and key ID in
  the protected environment. Check that the build trusts that key. Rerun the
  failed job after you fix the configuration.
- **GitHub unavailable.** Wait for service to resume. Rerun the failed job.
  Preserve the existing tag and candidate details.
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
- **Corrective release.** Keep earlier full packages and protected tags. Publish
  a newer stable version with the correction. A change to the latest pointer
  cannot revert an already updated client.

## Local checks

Run the proposal, tag, publication and download tests without GitHub writes.

```sh
python3 -B .github/scripts/test_release_pr.py
python3 -B .github/scripts/test_release_trigger.py
python3 -B .github/scripts/test_stable_release.py
python3 -B .github/scripts/test_verify_stable_downloads.py
cargo xtask release-inputs --check
```
