# Managed package tests

Build the controlled FFmpeg tools for this machine with
`native/ffmpeg/build.sh <lane>`. Install the .NET SDK version in
[`global.json`](../../global.json). On Linux, install `squashfs-tools` and
`unzip`.

Run `cargo xtask managed-package` to build and verify a local test package.
To reuse a raw package, give `--stage DIR` the unpacked package directory
that contains its `BUILD.json`. Use a raw package from the same Studio
checkout and host. The command checks its file hashes before packaging it.

Find verified artifacts under `target/managed-package/<lane>-<pid>/artifacts/`.
The installer is unsigned. On macOS, the app has an ad-hoc signature.
The feed contains one full update package for the lane. The test command
does not publish the installer or feed.

The stable workflow runs `cargo xtask managed-package --stage DIR --release`.
It produces a managed package for publication with the same platform signature policy
as the local test build. The release workflow signs the update manifest with Ed25519
before it publishes. Use `--signed` only for an explicit optional platform-signed build.
See [Release signing](../../docs/release/SIGNING.md).

The in-app `BUILD.json` identifies the Studio version, commit, protocol,
platform and FFmpeg build. The separate `BUILD.json` lists SHA-256 hashes
of the final artifacts and extracted native payload. This includes the
re-signed app bytes on macOS. Hash keys are paths relative to their
respective artifact and payload directories.

The command downloads the pinned Velopack tool package from NuGet and
checks its SHA-256 before installation. It includes the
[Velopack MIT notice](LICENSE.txt) with the app, along with the
[Zstandard notice](ZSTANDARD-LICENSE.txt) for compiled code in the helper.
The Linux package also carries the [AppImage runtime notices](appimage/).
The Windows package carries notices for ring 0.17.14, which is present
in the setup and updater binaries.
