# libvmaf for Splot Studio

`studio-engine` links static `libvmaf` through a narrow C FFI module (`crates/studio-engine/src/inspect/metrics/vmaf/ffi.rs`) and loads local SHA-256-verified JSON model files (owner decision, 2026-12-10, #290).

## Prerequisites and building

- **Linux (`linux-x86_64`):** `gcc`, `g++` (with static `libstdc++.a`), `nasm`, `meson`, `ninja-build`, `curl`, `tar`.
- **macOS (`macos-arm64`):** Xcode command-line tools, `meson`, `ninja`, `curl`, `tar`.
- **Windows (`windows-x86_64`)** — Use Visual Studio x64 Native Tools with C11 threads and atomics, Python 3.10 or later, Meson, Ninja, NASM, and Git Bash or MSYS2 Bash. Start Bash from the x64 Native Tools prompt. The builder checks that `cl.exe` and `link.exe` come from the selected x64 toolset.

```sh
native/vmaf/build.sh linux-x86_64     # on Linux x86_64
native/vmaf/build.sh windows-x86_64   # in Bash launched from Visual Studio x64 Native Tools
native/vmaf/build.sh macos-arm64      # on macOS arm64
```

The script downloads the Netflix VMAF archive pinned in `versions.env` and checks its SHA-256.
On Windows, `msvc/prepare.py` adapts only the extracted copy. It maps the POSIX calls to the MSVC runtime and uses MSVC vector syntax. The AVX2 and AVX-512 flags apply only to their respective objects. When you change the source pin, check the adaptations against the new source.
It checks every pinned model SHA-256, compiles static `libvmaf` in a private staging folder, and atomically publishes `out/<target>/`:

- `lib/`: `libvmaf.a` on Linux and macOS, or `vmaf-mt.lib` (`/MT` for packaged `+crt-static` builds) and `vmaf-md.lib` (`/MD` for development builds) on Windows.
- `include/libvmaf/`: C headers from the pinned release.
- `models/`: the four pinned JSON model files (`vmaf_v0.6.1.json`, `vmaf_v0.6.1neg.json`, `vmaf_4k_v0.6.1.json`, `vmaf_4k_v0.6.1neg.json`).
- `MANIFEST.json`: source URL, SHA-256, per-library Meson flags, model digests, and archive digests.
- `licenses/`: Netflix VMAF `LICENSE` (`BSD-2-Clause-Patent`), full embedded third-party licence texts in `vmaf/THIRD-PARTY.txt`, and `SOURCE.md`.

Git ignores `work/` and `out/`. Sources and compiled archives are never committed.

## Configuration

The script configures `libvmaf` with `-Dbuilt_in_models=false`, `-Denable_float=false`, `-Denable_cuda=false`, `-Denable_tests=false`, `-Denable_docs=false`, `-Denable_tools=false`, `-Ddefault_library=static`, and `-Denable_asm=true`.
Runtime CPU dispatch selects AVX2/AVX-512 on x86-64 and NEON on ARM64 without `-march=native`.
On macOS, `MACOSX_DEPLOYMENT_TARGET` defaults to `15.0`.

If `native/vmaf/out/<target>/` is absent when building `studio-engine`, the engine compiles without VMAF and reports VMAF as unavailable while MSE, PSNR, SSIM, and MS-SSIM remain usable.
