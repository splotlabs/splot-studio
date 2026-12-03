# Splot Studio 0.1.0

Splot Studio 0.1.0 is pre-alpha. The stable channel distributes complete, verified
installers and updates.

## What it does

Splot Studio converts local video files to **AV2**, the successor of AV1, with the
[Splot](https://github.com/splotlabs/splot) encoder. Media processing is local and needs no network connection.
The managed updater uses the network as described below.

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

## Managed installation

Find the `v0.1.0` entry on [GitHub Releases](https://github.com/splotlabs/splot-studio/releases).
Use the installer for your operating system and processor.

| Target | Installer filename |
| --- | --- |
| Windows x86_64 | `splot-studio-windows-x86_64-setup.exe` |
| macOS Apple silicon | `splot-studio-macos-arm64.pkg` |
| Linux x86_64 | `splot-studio-linux-x86_64.AppImage` |

Compare the installer's SHA-256 with the value in the release's `SHA256SUMS.txt`
before you open it.

- **Windows:** Run the verified Setup file. It has no Authenticode signature.
  SmartScreen can warn or block installation.
- **macOS:** Open the verified package in Installer. The package has no Developer ID
  signature or notarization. The installed app has an ad-hoc signature. Gatekeeper can
  warn or block installation. If it blocks the package, select **Open Anyway** for
  that package in **System Settings → Privacy & Security**. Open Studio from
  `~/Applications` for in-app updates.
- **Linux:** Give the verified AppImage execute permission and run it from a writable
  directory. If Studio cannot identify the AppImage in FUSE mode, run it with
  `APPIMAGE_EXTRACT_AND_RUN=1 ./splot-studio-linux-x86_64.AppImage`.

## Migration, updates and removal

- **Migrate from an old test archive.** Finish active work. Quit Studio. Install the
  managed version. Keep the existing per-user `SplotStudio` folder for the queue
  and settings. If you use `SPLOT_STUDIO_DATA_DIR`, use the same folder with the new
  installation. Old test archives do not use managed updates.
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
  separate per-user data folder to retain the queue and settings. The default folders are
  `%LOCALAPPDATA%\SplotStudio` on Windows, `~/Library/Application Support/SplotStudio`
  on macOS, and `~/.local/share/SplotStudio` on Linux. Keep media and results in their
  own locations.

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

The release tag is `v0.1.0`. The update channel depends on the installation target.

| Target | Stable update channel |
| --- | --- |
| Windows x86_64 | `win-x64-stable` |
| macOS arm64 | `osx-arm64-stable` |
| Linux x86_64 | `linux-x64-stable` |

The [stable release procedure](PUBLISHING.md) documents publication and verification.
Issue [#30](https://github.com/splotlabs/splot-studio/issues/30) records the release
checks and their evidence.

## Known limitations

- Encoding is slow: about 0.8 frames per second at 720p on the fastest priority, on a
  20-thread laptop processor, using under two cores. Quality and Priority mappings are
  provisional and uncalibrated.
- The encoder writes no colour description into the output, so players must guess
  how to show it (splotlabs/splot#1777); the app says so per source.
- Closing the window stops the current file; nothing runs in the background and
  nothing resumes by itself after a restart (Continue runs the rest).
- Use the file picker to add files. Drag and drop from the file manager is unavailable.
- Use **Output resize** in Advanced or `--option resize_denominator` in the engine
  CLI to reduce the output dimensions. Bitrate modes target a data rate. Studio
  has no direct target-file-size control.
- The release checks cover specific system configurations. See the
  [installer verification record](https://github.com/splotlabs/splot-studio/issues/23).
  Windows crash recovery, screen readers, keyboard-only use of the list, disk-full
  behavior and removable-drive loss have limited coverage.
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

The `BUILD.json` included in the application records the Studio version, source commit,
target, toolchain, CPU baseline, control protocol and FFmpeg build. The release includes
a separate `BUILD.<target>.json` record with the platform signing status and SHA-256
digests of the finalized assets and native payload. Use the published `SHA256SUMS.txt`
to verify a downloaded installer. The release also carries the source archives for
the FFmpeg and dav1d versions in the shipped build.
