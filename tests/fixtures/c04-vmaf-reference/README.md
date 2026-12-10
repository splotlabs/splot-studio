# C04 VMAF reference vector

This directory holds the deterministic qualification vector for Epic C04 (#258, #290).
It pins independent VMAF reference outputs from `Netflix/vmaf` `v3.2.1` without adding any unapproved runtime dependency to Splot Studio.

## Regenerating and checking

Check the committed fixture files against `manifest.json`:

```sh
python3 generate.py --verify
```

Regenerate `manifest.json` against a pinned `Netflix/vmaf` `v3.2.1` build (`SHA-256 5df7386911bc15fd1ca783132528748d219768ae4fc5f8e0b61184f041648092`):

```sh
python3 generate.py --vmaf /path/to/vmaf --models-dir /path/to/vmaf-3.2.1/model
```

The script checks the SHA-256 of each pinned upstream JSON model file before running `vmaf`.

## Contents

- Four 64 × 48 4:2:0 frames at 24/1 fps in 8-bit (`*-8bit.yuv`, 18,432 bytes each) and 10-bit little-endian (`*-10bit-le.yuv`, 36,864 bytes each).
- Four pairs per bit depth: `identity`, `blurred-edge` (5 × 5 box blur), `ringing` (damped edge overshoot), and `one-bad-frame` (flat mid-grey frame 2).
- Layout descriptors (`layout-8bit.json`, `layout-10bit.json`, `layout-hdr-pq-10bit.json`, `layout-hdr-hlg-10bit.json`) matching Studio's raw reference schema.
- Negative model stubs (`corrupt-model.json`, `wrong-model.json`) for failure-mode checks.
- `manifest.json`: upstream source and model hashes, scalar (`--cpumask 63`) and host-SIMD (`--cpumask 0`) reference scores for `vmaf_v0.6.1.json` and `vmaf_v0.6.1neg.json`, a distinct-model check for `vmaf_4k_v0.6.1.json`, measured tolerances, and documented refusal cases.

## Key oracle properties

- `identity` frame 0 scores `97.428443` (`vmaf_v0.6.1`) and `97.425790` (`vmaf_v0.6.1neg`), not `100.0`.
- `ringing` frame 0 scores higher than `identity` under `vmaf_v0.6.1` (`98.079657`) and drops under `vmaf_v0.6.1neg` (`94.340217`).
- `one-bad-frame` separates arithmetic mean (`75.981813`) from harmonic mean (`23.492372`).
- `vmaf` `v3.2.1` prints `3.2.0` for `--version` because upstream `libvmaf/meson.build` keeps version `3.2.0`.
- `libvmaf` crashes with `SIGBUS` at 16 × 16 and produces unstable scores below 34 × 34. Studio must refuse visible luma sides smaller than 34 × 34 before calling VMAF.
