# Splot Studio 0.1.0 — unsigned test build (draft)

**Status: draft for a test build, not a release.** Nothing has been published.
The packages are not code-signed or notarized and have not been installed on a
clean machine. What remains before a real release is tracked in
[#30](https://github.com/splotlabs/splot-studio/issues/30).

## What it does

Splot Studio converts local video files to **AV2**, the successor of AV1, with the
[Splot](https://github.com/splotlabs/splot) encoder. Media processing is local and needs no network connection.
Unsigned test archives and development builds do not contact the update server.

- **Output is video only:** AV2 in an IVF file or an Annex B length-delimited `.obu`
  stream. Audio, subtitles, attachments, chapters and extra video tracks of a source
  are **not carried over**. The app lists what will be left out and asks once before a
  file with such tracks is converted; nothing is dropped silently.
- **Input:** Y4M, and MP4/MOV, Matroska/WebM, MPEG-TS and AVI decoded by the bundled
  FFmpeg (video decoders: H.264, HEVC, VP8, VP9, AV1 through dav1d, MPEG-2, MPEG-4
  Part 2, ProRes, DNxHD, MJPEG, FFV1 and raw video, as configured in
  `native/ffmpeg/README.md`; tests cover each of these decoders with the bundled build
  on all three platforms, DNxHD as DNxHR HQX 10-bit).
- **Accepted video:** progressive, constant frame rate, SDR, limited range, square
  pixels, no rotation; 8-bit and 10-bit planar 4:2:0, 4:2:2, 4:4:4 and gray (plus
  `nv12`/`p010le`, repacked without changing a value). Every frame is checked before
  anything is written.
- **Refused, with a reason:** variable frame rate, interlaced, HDR (PQ, HLG, Dolby
  Vision, HDR side data), full range, non-square pixels, rotation/cropping/stereo/
  spherical side data, RGB, alpha, other bit depths, mid-stream changes of size,
  format or colour, encrypted streams, network and playlist inputs.
- A list of files that survives restarts, one encode at a time, cancel, a preview of
  the real encoded picture, and verification of every output before it appears at its
  destination (it never replaces an existing file).

## System requirements

| | Linux x86_64 | Windows x86_64 | macOS arm64 |
|---|---|---|---|
| Processor | **x86-64-v3** (AVX2, FMA, BMI1/2, F16C, LZCNT, MOVBE: Intel Haswell 2013 / AMD Excavator 2015 and newer) | **x86-64-v3**, as Linux | Apple silicon (M1 and newer) |
| OS | glibc 2.39 or newer (Ubuntu 24.04, Debian 13, Fedora 40 or newer), with fontconfig and a Wayland or X11 desktop | Windows 10 or 11, 64-bit | macOS 15 or newer |
| Built on | GitHub `ubuntu-24.04` | GitHub `windows-2025` | GitHub `macos-15` |

The exact glibc floor of a package is the `platform.glibc_required` value in its
`BUILD.json`, measured from the shipped executables (the numbers above are the build
runner's glibc; the measured value can only be lower or equal). The macOS floor is
declared in the bundle (`LSMinimumSystemVersion`) and checked against every
executable's `minos`.

On an x86-64 processor without x86-64-v3 the app shows "This processor is not
supported", names the missing features and exits; it never starts the engine there.
**Starting `splot-studio-engine` directly on such a processor crashes with an illegal
instruction**: the engine is compiled for x86-64-v3 and cannot check first. The app
itself is compiled for plain x86-64.

A 64-bit Intel Mac (x86_64 macOS), 32-bit systems, Windows on Arm and Linux on Arm
have no package.

## Unsigned: what the OS will say

- **macOS:** the app has only an ad-hoc signature (needed for Apple silicon to run it
  at all), no Developer ID and no notarization. After downloading, macOS says it
  cannot verify the app. To open it anyway: try to open it once, then System Settings
  → Privacy & Security → "Open Anyway". Only do this for a package whose SHA-256 you
  have checked.
- **Windows:** SmartScreen shows "Windows protected your PC" for an unknown publisher.
  "More info" → "Run anyway". Some antivirus products may flag unsigned executables.
- **Linux:** no warning; mark the files executable if your unpacker did not
  (`tar` keeps the modes).

Check the download first: each archive has a `.sha256` file
(`sha256sum -c <file>.sha256` on Linux, `shasum -a 256` on macOS,
`Get-FileHash -Algorithm SHA256` on Windows).

## Install, update and remove a test archive

- **Install:** unpack the archive anywhere you can write to. Linux and Windows: keep
  the folder together and start `splot-studio` (`splot-studio.exe`). macOS: move
  `Splot Studio.app` where you like, for example Applications.
- **Update:** quit the app and replace the folder (or the `.app`) with the new one.
  Your list of files and settings stay where they are.
- **Uninstall:** quit the app and delete the folder or the `.app`. The list of files
  and settings are kept in a per-user folder; delete it too to remove everything:
  Linux `~/.local/share/SplotStudio`, macOS `~/Library/Application Support/SplotStudio`,
  Windows `%LOCALAPPDATA%\SplotStudio`. Your videos and converted files are never
  touched.

## Managed installation preview

No stable installer is available yet. Managed updates require production verification keys.
The first release must verify migration, updates and removal on each target. See [#106](https://github.com/splotlabs/splot-studio/issues/106)
and [#23](https://github.com/splotlabs/splot-studio/issues/23).

- **Verify the installer.** Compare its SHA-256 with the published `SHA256SUMS.txt`
  before you open it. Windows Setup has no Authenticode signature. The macOS package
  has no Developer ID signature or notarization. The installed Mac app has an ad-hoc
  signature. Windows and macOS can show a security warning.
- **Install on macOS.** Open the verified package in Installer. It offers installation
  for your account only. Open Studio from `~/Applications` for in-app updates.
- **Migrate from an archive.** Finish active work. Quit Studio. Install the first verified
  managed version when it becomes available. Keep the existing per-user `SplotStudio` folder
  for your queue and settings. If you use `SPLOT_STUDIO_DATA_DIR`, use the same folder with
  the new installation.
- **Update or defer.** Use [Software Updates](../../README.md#software-updates) in a managed
  installation. Studio uses the stable channel for the current target. The updater prepares
  full packages and does not downgrade or switch channels.
- **Continue offline or in an unmanaged installation.** Keep using the installed version
  if a check fails. For a read-only installation, ask the administrator to update it.
  An administrator can force a system-wide macOS installation with `sudo installer`
  and an explicit `-target /`. For in-app updates, open the verified package in Installer
  and use the copy in `~/Applications`. Keep your per-user Studio data folder.
  For an archive or package-manager build, use its original installation method to update.
- **Repair.** If Windows blocks the update, close programs that have files open in the
  Studio installation. Finish active work and try **Restart to Update** again. If Studio
  cannot start after an interrupted update, use the verified stable download for your target.
  On Windows, run Setup again in the same install location. On Linux, replace the damaged
  AppImage and give the replacement execute permission. On macOS, run the verified installer
  again for your account. Keep the per-user data folder, source media and previous output.
- **Remove a managed installation.** Quit Studio. Use Windows' installed-app removal for
  Setup, remove `Splot Studio.app` on macOS, or remove the AppImage on Linux. Keep the
  separate per-user data folder to retain the queue and settings. Keep media and results
  in their own locations.

Automatic updates check GitHub for Studio releases over HTTPS. Studio authenticates the
release manifest with Ed25519. It checks the feed and full package against the manifest
before it starts the updater. The updater makes no automatic network requests in
development, unmanaged or opt-out mode. An explicit check in a managed installation can
still use the network after you opt out. **Release Notes** opens the selected release in
your default browser.

## Stable release contract

The Velopack package ID is `SplotLabs.SplotStudio`. The macOS bundle ID is
`io.github.splotlabs.studio`. The display name is Splot Studio. The executable
is `splot-studio.exe` on Windows and `splot-studio` on macOS and Linux.

The Cargo workspace supplies the Studio version. The first version is `0.1.0`.
A stable tag has the form
`vX.Y.Z` and must exceed the previous stable version. Stable downloads use the
same installer names on each complete release. The package workflow checks the
native target and executable versions before staging.

| Target | Stable channel | Installer alias |
| --- | --- | --- |
| Windows x86_64 | `win-x64-stable` | `splot-studio-windows-x86_64-setup.exe` |
| macOS arm64 | `osx-arm64-stable` | `splot-studio-macos-arm64.pkg` |
| Linux x86_64 | `linux-x64-stable` | `splot-studio-linux-x86_64.AppImage` |

Read the IDs, version, channel and installer alias for a target with
`cargo xtask release-contract --target <rust-target-triple>`.
Use `--tag <tag> --previous-stable <tag>` to check a proposed release.
For a tagged package workflow run, enter the previous stable tag. Enter
`none` only for the first stable release.
Drafts and prereleases do not supply stable downloads. The
[stable release workflow](PUBLISHING.md) publishes managed installers after
the required checks. Managed builds can contact GitHub for updates.

## Known limitations

- Encoding is slow: about 0.8 frames per second at 720p on the fastest priority, on a
  20-thread laptop processor, using under two cores. Quality and Priority mappings are
  provisional and uncalibrated.
- The encoder writes no colour description into the output, so players must guess
  how to show it (splotlabs/splot#1777); the app says so per source.
- Closing the window stops the current file; nothing runs in the background and
  nothing resumes by itself after a restart (Continue runs the rest).
- No drag and drop from the file manager; no audio, subtitles, resize or target size.
- Windows and macOS have been built and tested only on CI runners; crash recovery is
  unproven on Windows. Screen readers, keyboard-only use of the list, disk-full and
  removable-drive loss are untested by hand.
- The preview is an SDR approximation, not a reference display.

## Licences and source

- Splot Studio itself: PolyForm Noncommercial License 1.0.0 (`LICENSE.md`);
  commercial use needs a separate written licence from Bartosz Tomczyk.
  Source-available, not open source.
- Third-party Rust crates: listed with their licences in `THIRD-PARTY-NOTICES.md`
  inside the package (generated for exactly what is linked); their licence texts are
  in `licenses/RUST-CRATES.txt`.
- Slint is used under the Slint Royalty-free License 2.0; its attribution is the
  "About Slint" panel in Splot Studio's About screen.
- The Inter font embedded by Slint: SIL Open Font License 1.1.
- **FFmpeg** (`ffmpeg`, `ffprobe`) is FFmpeg 9.1, LGPL 2.1 or later, with dav1d 1.5.5
  (BSD 2-clause), built from the unmodified upstream release archives by
  `native/ffmpeg/build.sh` in the Splot Studio source repository. The package carries
  its `MANIFEST.json` (source URLs and SHA-256, configure line, toolchain) and its
  licences under `ffmpeg/`. FFmpeg source: <https://ffmpeg.org/releases/ffmpeg-9.1.tar.xz>;
  dav1d source: <https://downloads.videolan.org/pub/videolan/dav1d/1.5.5/dav1d-1.5.5.tar.xz>.
  The tools are separate programs and can be replaced by rebuilding them
  (`ffmpeg/licenses/SOURCE.md`).

## Build identity

Each archive's `BUILD.json` records the version, the Git commit and whether the tree
had uncommitted changes, the target, the `rustc` version, the CPU baseline of each
executable, the control-protocol version, the FFmpeg version, configuration and
manifest digest, the signing status and the SHA-256 of every file. The archive name
says `unsigned-test`; a package made with a placeholder FFmpeg additionally says
`placeholder-ffmpeg` and must never be distributed.

| Package | Archive | SHA-256 |
|---|---|---|
| linux-x86_64 | `splot-studio-0.1.0-unsigned-test-linux-x86_64.tar.gz` | to be filled from the CI artifact |
| windows-x86_64 | `splot-studio-0.1.0-unsigned-test-windows-x86_64.zip` | to be filled from the CI artifact |
| macos-arm64 | `splot-studio-0.1.0-unsigned-test-macos-arm64.zip` | to be filled from the CI artifact |
