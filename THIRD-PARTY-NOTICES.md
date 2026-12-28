# Third-party notices

Original Splot Studio material is licensed under the PolyForm Noncommercial License 1.0.0,
copyright (c) 2026 Bartosz Tomczyk (see `LICENSE.md`). That licence does not cover third-party
components, which keep their own licences and copyright notices.

## Direct dependencies

Declared licence expressions below are taken from each crate's `Cargo.toml` metadata as
resolved in `Cargo.lock`, not from a licence audit. Transitive dependencies are not listed
here. A package made by `cargo xtask package` appends the complete list of crates linked
into its executables, generated from `cargo metadata` for its target, and carries their
licence texts in `licenses/RUST-CRATES.txt`; the build fails if a shipped crate's licence
is missing or not among the reviewed identifiers in `xtask/src/notices.rs`.

| Crate | Version | Declared licence | Used by |
|---|---|---|---|
| `serde` | 1.0.230 | MIT OR Apache-2.0 | studio-domain, studio-engine, studio-app |
| `serde_json` | 1.0.157 | MIT OR Apache-2.0 | studio-domain, studio-engine, studio-app, xtask |
| `thiserror` | 2.0.21 | MIT OR Apache-2.0 | studio-domain, studio-engine, studio-app |
| `slint` | 1.19.1 | GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0 | studio-app, studio-ui |
| `slint-build` | 1.19.1 | GPL-3.0-only OR LicenseRef-Slint-Royalty-free-2.0 OR LicenseRef-Slint-Software-3.0 | studio-ui (build) |
| `velopack` | 1.2.161 | MIT | studio-app |
| `ureq` | 3.6.0 | MIT OR Apache-2.0 | studio-app |
| `ring` | 0.17.14 | Apache-2.0 AND ISC | studio-app |
| `rfd` | 0.18.0 | MIT | studio-app |
| `rustix` | 1.1.6 | Apache-2.0 WITH LLVM-exception OR Apache-2.0 OR MIT | studio-engine (Unix), studio-app (Unix), studio-ipc (Unix) |
| `windows-sys` | 0.61.2 | MIT OR Apache-2.0 | studio-engine (Windows), studio-app (Windows), studio-ipc (Windows) |
| `tempfile` | 3.27.0 | MIT OR Apache-2.0 | studio-engine |
| `directories` | 6.0.0 | MIT OR Apache-2.0 | studio-app |
| `splot-encode`, `splot-decode`, `splot-validate`, `splot-parser`, `splot-core`, `splot-recon` | Git release tag in `Cargo.toml`, commit in `Cargo.lock` | PolyForm-Noncommercial-1.0.0 (same owner) | studio-engine |

## Slint

Splot Studio uses Slint under the **Slint Royalty-free License 2.0** option, which requires
attribution. Project policy is to show the official `AboutSlint` widget in an About screen
reachable from the top-level menu. The licence terms are Slint's; read them rather than any summary here:

- <https://github.com/slint-ui/slint/blob/v1.19.1/LICENSES/LicenseRef-Slint-Royalty-free-2.0.md>
- <https://slint.dev>

The same `LICENSES/` directory is shipped inside the `slint` crate.

## Inter font (embedded by Slint)

Slint embeds the Inter variable font (`i-slint-common`, `sharedfontique/`) as its default
font; it is part of the `splot-studio` executable. Copyright 2020 The Inter Project
Authors, licensed under the **SIL Open Font License 1.1** (Reserved Font Name). Packages
reproduce the crate's notice for it.

## Velopack and the TLS root store

Studio uses Velopack to install verified updates. The Velopack Rust package omits its
MIT licence text. Studio includes the text from the [upstream 1.2.161 tag] in the
generated Rust crate notices. The same licence applies to the Velopack-owned helpers
that `vpk 1.2.161` adds to the managed packages.

The TLS stack uses the `webpki-roots 1.0.12` certificate dataset under
CDLA-Permissive-2.0. Packages include the agreement from that crate in
`licenses/RUST-CRATES.txt`.

[upstream 1.2.161 tag]: https://github.com/velopack/velopack/blob/92d6a1c91716729d449034df5c50307dcce39493/LICENSE

## FFmpeg (bundled in packages only)

Packages ship `ffmpeg` and `ffprobe`, built by `native/ffmpeg/build.sh` from the
unmodified FFmpeg and dav1d release archives pinned in `native/ffmpeg/versions.env`:
FFmpeg under the **GNU Lesser General Public License 2.1 or later** (configured without
`--enable-gpl`, `--enable-nonfree` or `--enable-version3`), dav1d under the BSD 2-clause
licence. They are separate programs that the engine runs; they are not covered by Splot
Studio's licence. Each package carries the build's `MANIFEST.json` (source URLs and
SHA-256, configuration, toolchain) and the licence texts under `ffmpeg/`. The source
repository contains no FFmpeg binaries or sources.

## libvmaf (optional static native metric runtime)

When built with `native/vmaf/build.sh`, `splot-studio-engine` links static `libvmaf`
from the unmodified Netflix VMAF release pinned in `native/vmaf/versions.env` under
the **BSD-2-Clause-Patent** licence and loads local SHA-256-verified JSON model files
from the same release. Embedded third-party code in `libvmaf` includes `libsvm`
(BSD-3-Clause), `iqa` (BSD-3-Clause), Xiph.Org `psnr_hvs` (BSD-2-Clause), and
`pdjson` (Unlicense / Public Domain). The source repository contains no `libvmaf`
binaries, sources, or model JSON files.

