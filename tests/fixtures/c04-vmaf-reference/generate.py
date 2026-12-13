#!/usr/bin/env python3
# SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
# SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

"""Generate and verify the deterministic c04-vmaf-reference qualification vector.

Usage:
  python3 generate.py --vmaf /path/to/vmaf --models-dir /path/to/vmaf-3.2.1/model
  python3 generate.py --verify
"""

from __future__ import annotations

import argparse
import hashlib
import json
import os
import platform
import struct
import subprocess
import tempfile
from pathlib import Path


ROOT = Path(__file__).resolve().parent
WIDTH = 64
HEIGHT = 48
FRAMES = 4

# Disable every SIMD instruction-set bit defined in libvmaf v3.2.1 (bits 0..5:
# SSE2/NEON, SSE3/SSSE3, SSE4.1, AVX2, AVX512, AVX512ICL).
SCALAR_CPUMASK = 63
SAME_CPUMASK_TOLERANCE = 1e-6
SIMD_8BIT_TOLERANCE = 0.15
SIMD_10BIT_TOLERANCE = 1e-6

UPSTREAM_RELEASE = {
    "repository": "https://github.com/Netflix/vmaf",
    "tag": "v3.2.1",
    "archive_url": "https://github.com/Netflix/vmaf/archive/refs/tags/v3.2.1.tar.gz",
    "archive_sha256": "5df7386911bc15fd1ca783132528748d219768ae4fc5f8e0b61184f041648092",
    "reported_version": "3.2.0",
    "license": "BSD-2-Clause-Patent",
    "embedded_third_party_licenses": [
        "libsvm (src/svm.cpp): BSD-3-Clause",
        "iqa (src/feature/iqa/): BSD-3-Clause",
        "xiph psnr_hvs (src/feature/third_party/xiph/psnr_hvs.c): BSD-2-Clause",
        "pdjson (src/pdjson.c): Unlicense / Public Domain",
    ],
}

PINNED_MODELS = {
    "vmaf_v0.6.1": {
        "file": "vmaf_v0.6.1.json",
        "sha256": "5950d61fa1f861bd45d8149d80539ed9f3376cfc2495b8f0fa8e9f57cb131ee3",
        "bytes": 19101,
        "viewing_condition": "1080p HDTV at 3H",
        "score_range": [0.0, 100.0],
        "enhancement_gain": "enabled",
        "flags": "VMAF_MODEL_FLAGS_DEFAULT (transform disabled, clip [0, 100])",
        "features": [
            "VMAF_integer_feature_adm2_score",
            "VMAF_integer_feature_motion2_score",
            "VMAF_integer_feature_vif_scale0_score",
            "VMAF_integer_feature_vif_scale1_score",
            "VMAF_integer_feature_vif_scale2_score",
            "VMAF_integer_feature_vif_scale3_score",
        ],
        "evaluates_planes": ["y"],
        "sdr_only": True,
    },
    "vmaf_v0.6.1neg": {
        "file": "vmaf_v0.6.1neg.json",
        "sha256": "1fcda193aaa2a3136471b7516b3c5dc344546c05fcde2d58609f8c60a2387392",
        "bytes": 19519,
        "viewing_condition": "1080p HDTV at 3H (No Enhancement Gain)",
        "score_range": [0.0, 100.0],
        "enhancement_gain": "disabled (adm_enhn_gain_limit=1.0, vif_enhn_gain_limit=1.0)",
        "flags": "VMAF_MODEL_FLAGS_DEFAULT (transform disabled, clip [0, 100])",
        "features": [
            "VMAF_integer_feature_adm2_score",
            "VMAF_integer_feature_motion2_score",
            "VMAF_integer_feature_vif_scale0_score",
            "VMAF_integer_feature_vif_scale1_score",
            "VMAF_integer_feature_vif_scale2_score",
            "VMAF_integer_feature_vif_scale3_score",
        ],
        "evaluates_planes": ["y"],
        "sdr_only": True,
    },
    "vmaf_4k_v0.6.1": {
        "file": "vmaf_4k_v0.6.1.json",
        "sha256": "73b187001309703c89d57cf58baab01660bd11e4ea6fac62bc064c5f5da6dac8",
        "bytes": 22910,
        "viewing_condition": "2160p 4KTV at 1.5H",
        "score_range": [0.0, 100.0],
        "enhancement_gain": "enabled",
        "flags": "VMAF_MODEL_FLAGS_DEFAULT (clip [0, 100])",
        "features": [
            "VMAF_integer_feature_adm2_score",
            "VMAF_integer_feature_motion2_score",
            "VMAF_integer_feature_vif_scale0_score",
            "VMAF_integer_feature_vif_scale1_score",
            "VMAF_integer_feature_vif_scale2_score",
            "VMAF_integer_feature_vif_scale3_score",
        ],
        "evaluates_planes": ["y"],
        "sdr_only": True,
    },
    "vmaf_4k_v0.6.1neg": {
        "file": "vmaf_4k_v0.6.1neg.json",
        "sha256": "f92048bf94401a5b915f551eb248709275c61df5f20d062a3ae010dcf4d4e8fc",
        "bytes": 23328,
        "viewing_condition": "2160p 4KTV at 1.5H (No Enhancement Gain)",
        "score_range": [0.0, 100.0],
        "enhancement_gain": "disabled (adm_enhn_gain_limit=1.0, vif_enhn_gain_limit=1.0)",
        "flags": "VMAF_MODEL_FLAGS_DEFAULT (clip [0, 100])",
        "features": [
            "VMAF_integer_feature_adm2_score",
            "VMAF_integer_feature_motion2_score",
            "VMAF_integer_feature_vif_scale0_score",
            "VMAF_integer_feature_vif_scale1_score",
            "VMAF_integer_feature_vif_scale2_score",
            "VMAF_integer_feature_vif_scale3_score",
        ],
        "evaluates_planes": ["y"],
        "sdr_only": True,
    },
}

PRIMARY_MODELS = ("vmaf_v0.6.1", "vmaf_v0.6.1neg")


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def reference_luma(output: int, depth: int) -> list[int]:
    scale = 1 if depth == 8 else 4
    dx = output
    dy = output // 2
    plane = [0] * (WIDTH * HEIGHT)
    for y in range(HEIGHT):
        for x in range(WIDTH):
            sx = (x + dx) % WIDTH
            sy = (y + dy) % HEIGHT
            if (sx // 16 + sy // 16) % 2 == 0:
                base = 44 + ((sx * 5 + sy * 3) % 36)
            else:
                base = 176 + ((sx * 3 + sy * 7) % 44)
            if 24 <= sx < 32:
                base = 224 if (sy // 8) % 2 == 0 else 28
            plane[y * WIDTH + x] = base * scale
    return plane


def box_blur_5x5(plane: list[int]) -> list[int]:
    out = [0] * (WIDTH * HEIGHT)
    for y in range(HEIGHT):
        y0 = max(0, y - 2)
        y1 = min(HEIGHT, y + 3)
        for x in range(WIDTH):
            x0 = max(0, x - 2)
            x1 = min(WIDTH, x + 3)
            total = 0
            count = 0
            for yy in range(y0, y1):
                row = yy * WIDTH
                for xx in range(x0, x1):
                    total += plane[row + xx]
                    count += 1
            out[y * WIDTH + x] = total // count
    return out


def edge_ringing(plane: list[int], depth: int) -> list[int]:
    limit = (1 << depth) - 1
    amp = 28 if depth == 8 else 112
    thresh = 50 if depth == 8 else 200
    out = list(plane)
    for y in range(HEIGHT):
        row = y * WIDTH
        for x in range(1, WIDTH - 1):
            grad = plane[row + x] - plane[row + x - 1]
            if abs(grad) > thresh:
                sign = 1 if grad > 0 else -1
                for k, mult in ((0, 1), (1, -1), (2, 1), (3, -1)):
                    right = x + k
                    if 0 <= right < WIDTH:
                        val = out[row + right] + sign * mult * (amp // (k + 1))
                        out[row + right] = max(0, min(limit, val))
                    left = x - 1 - k
                    if 0 <= left < WIDTH:
                        val = out[row + left] - sign * mult * (amp // (k + 1))
                        out[row + left] = max(0, min(limit, val))
    return out


def pack_stream(luma_frames: list[list[int]], depth: int) -> bytes:
    scale = 1 if depth == 8 else 4
    chroma_sample = 128 * scale
    chroma_count = (WIDTH // 2) * (HEIGHT // 2) * 2
    buf = bytearray()
    for plane in luma_frames:
        if depth == 8:
            buf.extend(bytes(plane))
            buf.extend(bytes((chroma_sample,)) * chroma_count)
        else:
            for value in plane:
                buf.extend(struct.pack("<H", value))
            buf.extend(struct.pack("<H", chroma_sample) * chroma_count)
    return bytes(buf)


def layout_descriptor(
    depth: int,
    *,
    width: int = WIDTH,
    height: int = HEIGHT,
    primaries: int = 1,
    transfer: int = 1,
    matrix: int = 1,
) -> dict[str, object]:
    sample_bytes = 1 if depth == 8 else 2
    cw, ch = width // 2, height // 2
    frame_bytes = (width * height + 2 * cw * ch) * sample_bytes
    return {
        "width": width,
        "height": height,
        "sample_format": {"bit_depth": depth, "chroma": "yuv420"},
        "storage_bits": 8 if depth == 8 else 16,
        "endianness": "none" if depth == 8 else "little",
        "planes": [
            {"name": "y", "width": width, "height": height, "row_bytes": width * sample_bytes},
            {"name": "u", "width": cw, "height": ch, "row_bytes": cw * sample_bytes},
            {"name": "v", "width": cw, "height": ch, "row_bytes": cw * sample_bytes},
        ],
        "frame_bytes": frame_bytes,
        "frames": FRAMES,
        "frame_rate": {"num": 24, "den": 1},
        "primaries": primaries,
        "transfer": transfer,
        "matrix": matrix,
        "full_range": False,
        "chroma_position": [1, 1],
    }


def stage_file(stage_dir: Path, name: str, data: bytes) -> dict[str, object]:
    (stage_dir / name).write_bytes(data)
    return {"file": name, "bytes": len(data), "sha256": sha256(data)}


def stage_json_file(stage_dir: Path, name: str, payload: object) -> dict[str, object]:
    text = json.dumps(payload, indent=2) + "\n"
    return stage_file(stage_dir, name, text.encode("utf-8"))


def run_vmaf(
    vmaf_bin: Path,
    ref_path: Path,
    dist_path: Path,
    depth: int,
    model_path: Path,
    *,
    threads: int,
    cpumask: int,
) -> dict[str, object]:
    with tempfile.TemporaryDirectory() as tmp:
        out_path = Path(tmp) / "out.json"
        cmd = [
            str(vmaf_bin),
            "--reference",
            str(ref_path),
            "--distorted",
            str(dist_path),
            "--width",
            str(WIDTH),
            "--height",
            str(HEIGHT),
            "--pixel_format",
            "420",
            "--bitdepth",
            str(depth),
            "--model",
            f"path={model_path}",
            "--json",
            "--output",
            str(out_path),
            "--threads",
            str(threads),
            "--cpumask",
            str(cpumask),
            "--quiet",
        ]
        proc = subprocess.run(cmd, capture_output=True, text=True, check=False)
        if proc.returncode != 0:
            raise RuntimeError(
                f"vmaf exited with {proc.returncode}: {proc.stderr.strip()}"
            )
        raw = json.loads(out_path.read_text(encoding="utf-8"))
        per_frame = [frame["metrics"]["vmaf"] for frame in raw["frames"]]
        pooled = raw["pooled_metrics"]["vmaf"]
        return {
            "version": raw["version"],
            "per_frame": per_frame,
            "pooled": {
                "min": pooled["min"],
                "max": pooled["max"],
                "mean": pooled["mean"],
                "harmonic_mean": pooled["harmonic_mean"],
            },
        }


def run_expected_failure(
    vmaf_bin: Path, work_dir: Path, ref_name: str, model_name: str
) -> dict[str, object]:
    with tempfile.TemporaryDirectory() as tmp:
        out_path = Path(tmp) / "out.json"
        cmd = [
            str(vmaf_bin),
            "--reference",
            ref_name,
            "--distorted",
            ref_name,
            "--width",
            str(WIDTH),
            "--height",
            str(HEIGHT),
            "--pixel_format",
            "420",
            "--bitdepth",
            "8",
            "--model",
            f"path={model_name}",
            "--json",
            "--output",
            str(out_path),
            "--threads",
            "1",
            "--cpumask",
            str(SCALAR_CPUMASK),
            "--quiet",
        ]
        proc = subprocess.run(
            cmd, cwd=work_dir, capture_output=True, text=True, check=False
        )
        if proc.returncode == 0:
            raise RuntimeError(f"Expected failure for model {model_name}, got exit 0")
        if out_path.exists():
            raise RuntimeError(
                f"Expected no output file for failed model {model_name}, found {out_path}"
            )
        first_line = (
            proc.stderr.strip().splitlines()[0] if proc.stderr.strip() else ""
        )
        if "could not read model" not in first_line:
            raise RuntimeError(
                f"Unexpected diagnostic for failed model {model_name}: {first_line!r}"
            )
        return {
            "exit_code": proc.returncode,
            "stderr_first_line": first_line,
            "output_created": False,
        }


def snapshot_pinned_models(models_dir: Path, snapshot_dir: Path) -> dict[str, Path]:
    """Hash each pinned model and write a private verified copy to prevent TOCTOU swaps."""
    paths: dict[str, Path] = {}
    for model_id, info in PINNED_MODELS.items():
        source_path = models_dir / str(info["file"])
        if not source_path.is_file():
            raise FileNotFoundError(f"Missing pinned model file: {source_path}")
        raw = source_path.read_bytes()
        digest = sha256(raw)
        if digest != info["sha256"]:
            raise ValueError(
                f"Model {model_id} SHA-256 is {digest}, expected {info['sha256']}"
            )
        copy_path = snapshot_dir / str(info["file"])
        copy_path.write_bytes(raw)
        paths[model_id] = copy_path
    return paths


def generate(vmaf_bin: Path, models_dir: Path) -> None:
    resolved_vmaf = vmaf_bin.resolve()
    if not resolved_vmaf.is_file():
        raise FileNotFoundError(f"Missing vmaf executable: {resolved_vmaf}")
    resolved_models_dir = models_dir.resolve()

    version_proc = subprocess.run(
        [str(resolved_vmaf), "--version"], capture_output=True, text=True, check=True
    )
    vmaf_reported_version = (version_proc.stdout or version_proc.stderr).strip()
    if vmaf_reported_version != UPSTREAM_RELEASE["reported_version"]:
        raise RuntimeError(
            f"Expected vmaf --version {UPSTREAM_RELEASE['reported_version']!r}, "
            f"got {vmaf_reported_version!r}"
        )

    with tempfile.TemporaryDirectory(dir=ROOT) as staging_tmp:
        stage = Path(staging_tmp)
        model_snapshot = stage / "_models"
        model_snapshot.mkdir()
        model_paths = snapshot_pinned_models(resolved_models_dir, model_snapshot)

        files: list[dict[str, object]] = []
        stream_names: dict[tuple[int, str], str] = {}

        for depth in (8, 10):
            suffix = "8bit" if depth == 8 else "10bit-le"
            ref = [reference_luma(output, depth) for output in range(FRAMES)]
            blur = [box_blur_5x5(plane) for plane in ref]
            ring = [edge_ringing(plane, depth) for plane in ref]
            bad_frame = [ref[0], ref[1], [1 << (depth - 1)] * (WIDTH * HEIGHT), ref[3]]

            variants = [
                ("ref", ref),
                ("blurred-edge", blur),
                ("ringing", ring),
                ("one-bad-frame", bad_frame),
            ]
            for variant, frames in variants:
                name = f"{variant}-{suffix}.yuv"
                files.append(stage_file(stage, name, pack_stream(frames, depth)))
                stream_names[(depth, variant)] = name

        files.append(stage_json_file(stage, "layout-8bit.json", layout_descriptor(8)))
        files.append(stage_json_file(stage, "layout-10bit.json", layout_descriptor(10)))
        files.append(
            stage_json_file(
                stage,
                "layout-hdr-pq-10bit.json",
                layout_descriptor(10, primaries=9, transfer=16, matrix=9),
            )
        )
        files.append(
            stage_json_file(
                stage,
                "layout-hdr-hlg-10bit.json",
                layout_descriptor(10, primaries=9, transfer=18, matrix=9),
            )
        )
        files.append(stage_file(stage, "corrupt-model.json", b'{"model_dict": [truncated\n'))
        files.append(
            stage_json_file(
                stage,
                "wrong-model.json",
                {"not_a_vmaf_model": True, "purpose": "c04-vmaf-reference negative fixture"},
            )
        )

        reference_cases: list[dict[str, object]] = []
        by_id: dict[str, dict[str, object]] = {}
        max_thread_delta = 0.0
        max_simd_delta = {8: 0.0, 10: 0.0}

        for depth in (8, 10):
            ref_file = stream_names[(depth, "ref")]
            ref_path = stage / ref_file
            layout_file = f"layout-{depth}bit.json"
            for case_kind, dist_variant in (
                ("identity", "ref"),
                ("blurred-edge", "blurred-edge"),
                ("ringing", "ringing"),
                ("one-bad-frame", "one-bad-frame"),
            ):
                dist_file = stream_names[(depth, dist_variant)]
                dist_path = stage / dist_file
                for model_id in PRIMARY_MODELS:
                    model_path = model_paths[model_id]
                    scalar_t1 = run_vmaf(
                        resolved_vmaf,
                        ref_path,
                        dist_path,
                        depth,
                        model_path,
                        threads=1,
                        cpumask=SCALAR_CPUMASK,
                    )
                    scalar_t4 = run_vmaf(
                        resolved_vmaf,
                        ref_path,
                        dist_path,
                        depth,
                        model_path,
                        threads=4,
                        cpumask=SCALAR_CPUMASK,
                    )
                    simd_t1 = run_vmaf(
                        resolved_vmaf,
                        ref_path,
                        dist_path,
                        depth,
                        model_path,
                        threads=1,
                        cpumask=0,
                    )
                    simd_t4 = run_vmaf(
                        resolved_vmaf,
                        ref_path,
                        dist_path,
                        depth,
                        model_path,
                        threads=4,
                        cpumask=0,
                    )
                    dt_scalar = max(
                        abs(a - b)
                        for a, b in zip(scalar_t1["per_frame"], scalar_t4["per_frame"])
                    )
                    dt_simd = max(
                        abs(a - b)
                        for a, b in zip(simd_t1["per_frame"], simd_t4["per_frame"])
                    )
                    d_simd = max(
                        abs(a - b)
                        for a, b in zip(scalar_t1["per_frame"], simd_t1["per_frame"])
                    )
                    thread_delta = max(dt_scalar, dt_simd)
                    if thread_delta > SAME_CPUMASK_TOLERANCE:
                        raise RuntimeError(
                            f"{case_kind}-{depth}bit-{model_id} thread delta {thread_delta} "
                            f"exceeded tolerance {SAME_CPUMASK_TOLERANCE}"
                        )
                    simd_limit = SIMD_8BIT_TOLERANCE if depth == 8 else SIMD_10BIT_TOLERANCE
                    if d_simd > simd_limit:
                        raise RuntimeError(
                            f"{case_kind}-{depth}bit-{model_id} SIMD delta {d_simd} "
                            f"exceeded tolerance {simd_limit}"
                        )
                    max_thread_delta = max(max_thread_delta, thread_delta)
                    max_simd_delta[depth] = max(max_simd_delta[depth], d_simd)

                    case_id = f"{case_kind}-{depth}bit-{model_id}"
                    entry = {
                        "id": case_id,
                        "case": case_kind,
                        "bit_depth": depth,
                        "model": model_id,
                        "model_sha256": PINNED_MODELS[model_id]["sha256"],
                        "reference": ref_file,
                        "distorted": dist_file,
                        "layout": layout_file,
                        "command_template": (
                            f"vmaf --reference {ref_file} --distorted {dist_file} "
                            f"--width {WIDTH} --height {HEIGHT} --pixel_format 420 "
                            f"--bitdepth {depth} --model path=<models_dir>/{PINNED_MODELS[model_id]['file']} "
                            f"--json --output <out.json> --threads 1 --cpumask {SCALAR_CPUMASK} --quiet"
                        ),
                        "scalar_reference": {
                            "cpumask": SCALAR_CPUMASK,
                            "per_frame": scalar_t1["per_frame"],
                            "pooled": scalar_t1["pooled"],
                        },
                        "host_simd_observation": {
                            "cpumask": 0,
                            "per_frame": simd_t1["per_frame"],
                            "pooled": simd_t1["pooled"],
                            "max_abs_delta_vs_scalar": round(d_simd, 9),
                        },
                        "max_abs_delta_threads_1_vs_4": round(thread_delta, 9),
                    }
                    reference_cases.append(entry)
                    by_id[case_id] = entry

        # Enforce distinct model behavior between standard and NEG models.
        ring_std = by_id["ringing-8bit-vmaf_v0.6.1"]["scalar_reference"]["per_frame"][0]
        ring_neg = by_id["ringing-8bit-vmaf_v0.6.1neg"]["scalar_reference"]["per_frame"][0]
        if not (ring_neg + 2.0 < ring_std):
            raise RuntimeError(
                f"Expected NEG model to score >2 points below standard on ringing ({ring_neg} vs {ring_std})"
            )

        # Verify a distinct pinned model (4K) yields distinct scores on the same clip.
        distinct_4k = run_vmaf(
            resolved_vmaf,
            stage / stream_names[(8, "ref")],
            stage / stream_names[(8, "blurred-edge")],
            8,
            model_paths["vmaf_4k_v0.6.1"],
            threads=1,
            cpumask=SCALAR_CPUMASK,
        )
        blur_1080 = by_id["blurred-edge-8bit-vmaf_v0.6.1"]["scalar_reference"]["pooled"]["mean"]
        blur_4k = distinct_4k["pooled"]["mean"]
        if abs(blur_4k - blur_1080) < 5.0:
            raise RuntimeError(
                f"Expected 4K and 1080p models to diverge on blurred-edge ({blur_4k} vs {blur_1080})"
            )

        missing_probe = run_expected_failure(
            resolved_vmaf, stage, stream_names[(8, "ref")], "missing-model.json"
        )
        corrupt_probe = run_expected_failure(
            resolved_vmaf, stage, stream_names[(8, "ref")], "corrupt-model.json"
        )
        wrong_probe = run_expected_failure(
            resolved_vmaf, stage, stream_names[(8, "ref")], "wrong-model.json"
        )

        generator_bytes = Path(__file__).read_bytes()
        manifest = {
            "vector": "c04-vmaf-reference",
            "recipe_version": 1,
            "provenance": {
                "source": "Generated synthetic 4:2:0 planar samples. No third-party media or decoder output is used.",
                "license": "PolyForm Noncommercial 1.0.0, same as the Splot Studio project.",
                "generator": "generate.py, Python 3 standard library",
                "generator_sha256": sha256(generator_bytes),
                "oracle": {
                    **UPSTREAM_RELEASE,
                    "build_options": [
                        "--buildtype=release",
                        "--default-library=static",
                        "-Dbuilt_in_models=false",
                        "-Denable_float=false",
                        "-Denable_cuda=false",
                        "-Denable_tests=false",
                        "-Denable_docs=false",
                        "-Denable_tools=true",
                        "-Denable_asm=true",
                    ],
                    "host": f"{platform.system()} {platform.machine()}",
                },
                "parameters": {
                    "width": WIDTH,
                    "height": HEIGHT,
                    "frames": FRAMES,
                    "fps": "24/1",
                    "chroma": "yuv420",
                    "seed": None,
                },
                "sample_rule": (
                    "Reference pans by (dx=output, dy=output//2) over 16x16 textured blocks plus a "
                    "vertical bar at sx in [24, 32). Chroma is U=V=128 (8-bit) or 512 (10-bit). "
                    "Ten-bit reference samples equal eight-bit samples multiplied by 4. "
                    "blurred-edge applies a 5x5 integer box filter. "
                    "ringing adds damped overshoot at horizontal edges with |delta| > 50 (8-bit) or 200 (10-bit). "
                    "one-bad-frame replaces frame 2 luma with flat mid-grey."
                ),
            },
            "measurement_policy": {
                "preprocessing": "None. Use the native visible luma plane with no crop, scale, depth conversion, colour conversion or tone mapping.",
                "supported_bit_depths": [8, 10],
                "supported_chroma": ["monochrome", "yuv420", "yuv422", "yuv444"],
                "minimum_luma_size": [34, 34],
                "hdr_policy": "Refuse H.273 transfer 16 (PQ), 18 (HLG), 8 (linear), 9 and 10 (log) and 17 (SMPTE 428). SDR models never claim HDR validity.",
                "grain_policy": "Match C03: film grain must be applied on both outputs or signaled on neither.",
                "pooling_methods": ["mean", "harmonic_mean", "min", "max"],
                "subsample": 1,
                "gpu_enabled": False,
                "model_asset_policy": "Local SHA-256-verified JSON model files only. Never download models or load unpinned paths.",
            },
            "tolerances": {
                "scalar_cpumask": SCALAR_CPUMASK,
                "same_cpumask_abs_max": SAME_CPUMASK_TOLERANCE,
                "cross_isa_simd_8bit_abs_max": SIMD_8BIT_TOLERANCE,
                "cross_isa_simd_10bit_abs_max": SIMD_10BIT_TOLERANCE,
                "observed_max_thread_delta": round(max_thread_delta, 9),
                "observed_max_simd_delta_8bit": round(max_simd_delta[8], 9),
                "observed_max_simd_delta_10bit": round(max_simd_delta[10], 9),
                "rationale": (
                    "libvmaf v3.2.1 is exact across thread counts (1 vs 4: 0.000000). "
                    "ARM64 NEON 8-bit integer_adm2 differs from scalar C (cpumask=63) by up to "
                    "0.081186 on 8-bit blurred-edge. 10-bit NEON matches scalar C exactly (0.000000). "
                    "Pin exact scalar outputs (<= 1e-6) for cpumask=63 and allow <= 0.15 on 8-bit "
                    "when hardware SIMD (cpumask=0) is active."
                ),
            },
            "pinned_models": PINNED_MODELS,
            "reference_cases": reference_cases,
            "distinct_model_check": {
                "id": "blurred-edge-8bit-vmaf_4k_v0.6.1",
                "model": "vmaf_4k_v0.6.1",
                "model_sha256": PINNED_MODELS["vmaf_4k_v0.6.1"]["sha256"],
                "scalar_reference": {
                    "cpumask": SCALAR_CPUMASK,
                    "per_frame": distinct_4k["per_frame"],
                    "pooled": distinct_4k["pooled"],
                },
                "purpose": "Confirms that 4K and 1080p models yield distinct scores and must never be compared as one metric.",
            },
            "failure_cases": [
                {
                    "id": "missing-model",
                    "category": "model_missing",
                    "model_file": "missing-model.json",
                    "expected": "Refuse before pixel processing. Leave MSE, PSNR, SSIM and MS-SSIM usable.",
                    "oracle_probe": missing_probe,
                },
                {
                    "id": "corrupt-model",
                    "category": "model_corrupt",
                    "model_file": "corrupt-model.json",
                    "expected": "Refuse on SHA-256 check before calling libvmaf. libvmaf also rejects the truncated JSON.",
                    "oracle_probe": corrupt_probe,
                },
                {
                    "id": "wrong-model",
                    "category": "model_identity_mismatch",
                    "model_file": "wrong-model.json",
                    "substituted_valid_model": "vmaf_v0.6.1neg.json",
                    "expected": "Refuse any file whose SHA-256 does not match the selected pinned model. libvmaf accepts any structurally valid model file, so Studio enforces SHA-256 identity before loading.",
                    "oracle_probe": wrong_probe,
                },
                {
                    "id": "wrong-bit-depth",
                    "category": "incompatible_domain",
                    "a": {"file": "ref-8bit.yuv", "layout": "layout-8bit.json"},
                    "b": {"file": "ref-10bit-le.yuv", "layout": "layout-10bit.json"},
                    "expected": "Refuse mismatched 8-bit and 10-bit sample domains. Never convert bit depth silently.",
                },
                {
                    "id": "geometry-mismatch",
                    "category": "incompatible_domain",
                    "a": {"width": 64, "height": 48},
                    "b": {"width": 62, "height": 48},
                    "expected": "Refuse mismatched display geometry. Never crop or scale silently.",
                },
                {
                    "id": "too-small-geometry",
                    "category": "unsupported_geometry",
                    "tested_sizes": [
                        {"width": 16, "height": 16, "oracle_result": "SIGBUS crash (exit -10) in libvmaf integer_vif"},
                        {"width": 26, "height": 26, "oracle_result": "Unstable identity score 19.741606"},
                        {"width": 34, "height": 34, "oracle_result": "Stable identity score 97.428043"},
                    ],
                    "expected": "Refuse any picture with visible width < 34 or height < 34 before calling libvmaf.",
                },
                {
                    "id": "hdr-pq-domain",
                    "category": "unsupported_hdr",
                    "layout": "layout-hdr-pq-10bit.json",
                    "transfer": 16,
                    "expected": "Refuse HDR10/PQ (H.273 transfer 16) for SDR VMAF models. Never tone-map silently.",
                },
                {
                    "id": "hdr-hlg-domain",
                    "category": "unsupported_hdr",
                    "layout": "layout-hdr-hlg-10bit.json",
                    "transfer": 18,
                    "expected": "Refuse HLG (H.273 transfer 18) for SDR VMAF models. Never tone-map silently.",
                },
            ],
            "files": files,
        }

        staged_manifest = stage / "manifest.json"
        staged_manifest.write_text(json.dumps(manifest, indent=2) + "\n", encoding="utf-8")

        # Publish all staged files only after every oracle and invariant check passes.
        for entry in files:
            name = str(entry["file"])
            os.replace(stage / name, ROOT / name)
        os.replace(staged_manifest, ROOT / "manifest.json")

    print(
        f"Wrote {ROOT / 'manifest.json'} ({len(files)} fixture files, {len(reference_cases)} reference cases)"
    )


def verify() -> None:
    manifest_path = ROOT / "manifest.json"
    manifest = json.loads(manifest_path.read_text(encoding="utf-8"))
    gen_hash = sha256(Path(__file__).read_bytes())
    if manifest["provenance"]["generator_sha256"] != gen_hash:
        raise ValueError("generate.py SHA-256 does not match manifest.json")
    for entry in manifest["files"]:
        path = ROOT / entry["file"]
        raw = path.read_bytes()
        if len(raw) != entry["bytes"]:
            raise ValueError(f"{entry['file']}: byte count mismatch")
        if sha256(raw) != entry["sha256"]:
            raise ValueError(f"{entry['file']}: SHA-256 mismatch")
    print(f"Verified {len(manifest['files'])} files in {manifest_path}")


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--vmaf", type=Path, help="Path to pinned vmaf executable (v3.2.1)")
    parser.add_argument("--models-dir", type=Path, help="Path to pinned vmaf v3.2.1 model directory")
    parser.add_argument("--verify", action="store_true", help="Verify committed files against manifest.json")
    args = parser.parse_args()
    if args.verify:
        verify()
        return
    if not args.vmaf or not args.models_dir:
        parser.error("Provide --vmaf and --models-dir, or --verify")
    generate(args.vmaf, args.models_dir)


if __name__ == "__main__":
    main()
