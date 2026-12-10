# libvmaf for Splot Studio

`studio-engine` links static `libvmaf` through a narrow C FFI module (`crates/studio-engine/src/inspect/metrics/vmaf/ffi.rs`) and loads local SHA-256-verified JSON model files (owner decision, 2026-12-10, #290).

## Building

```sh
native/vmaf/build.sh linux-x86_64     # on Linux x86_64
native/vmaf/build.sh windows-x86_64   # in a Visual Studio x64 Native Tools shell on Windows x86_64
native/vmaf/build.sh macos-arm64      # on macOS arm64
```

The script downloads the Netflix VMAF archive pinned in `versions.env`, checks its SHA-256, checks every pinned model SHA-256, compiles static `libvmaf`, and writes `out/<target>/`:

- `lib/`: `libvmaf.a` on Linux and macOS, or `vmaf-mt.lib` (`/MT` for packaged `+crt-static` builds) and `vmaf-md.lib` (`/MD` for development builds) on Windows.
- `include/libvmaf/`: C headers from the pinned release.
- `models/`: the four pinned JSON model files (`vmaf_v0.6.1.json`, `vmaf_v0.6.1neg.json`, `vmaf_4k_v0.6.1.json`, `vmaf_4k_v0.6.1neg.json`).
- `MANIFEST.json`: source URL, SHA-256, Meson options, model digests, and archive sizes.
- `licenses/`: Netflix VMAF `LICENSE` (`BSD-2-Clause-Patent`), `vmaf/THIRD-PARTY.txt`, and `SOURCE.md`.

`work/` and `out/` are ignored by Git. Sources and compiled archives are never committed.

## Configuration

`libvmaf` is built with `-Dbuilt_in_models=false`, `-Denable_float=false`, `-Denable_cuda=false`, `-Denable_tests=false`, `-Denable_docs=false`, `-Denable_tools=false`, `-Ddefault_library=static`, and `-Denable_asm=true`.
Runtime CPU dispatch selects AVX2/AVX-512 on x86-64 and NEON on ARM64 without `-march=native`.
On macOS, `MACOSX_DEPLOYMENT_TARGET` defaults to `15.0`.

If `native/vmaf/out/<target>/` is absent when building `studio-engine`, the engine compiles without VMAF and reports VMAF as unavailable while MSE, PSNR, SSIM, and MS-SSIM remain usable.
