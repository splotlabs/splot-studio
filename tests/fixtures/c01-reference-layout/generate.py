#!/usr/bin/env python3
"""Generate the deterministic C01 raw reference vectors."""

from __future__ import annotations

import hashlib
import json
import struct
from pathlib import Path


ROOT = Path(__file__).resolve().parent
WIDTH = 64
HEIGHT = 48
FRAMES = 4


def sha256(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def sample_y(x: int, y: int, output: int) -> int:
    return (x + 3 * y + 7 * output) % 200 + 16


def pack_sample(value: int, depth: int, endian: str) -> bytes:
    if depth == 8:
        return bytes((value,))
    return struct.pack("<H" if endian == "little" else ">H", value)


def frame_bytes(depth: int, endian: str, output: int) -> bytes:
    scale = 1 if depth == 8 else 4
    y = b"".join(
        pack_sample(sample_y(x, row, output) * scale, depth, endian)
        for row in range(HEIGHT)
        for x in range(WIDTH)
    )
    plane_width, plane_height = WIDTH // 2, HEIGHT // 2
    u = pack_sample(128 * scale, depth, endian) * (plane_width * plane_height)
    v = pack_sample(128 * scale, depth, endian) * (plane_width * plane_height)
    return y + u + v


def make_stream(depth: int, endian: str = "little") -> bytes:
    return b"".join(frame_bytes(depth, endian, output) for output in range(FRAMES))


def changed_sample(data: bytes, depth: int, output: int, plane: str, x: int, y: int, delta: int) -> bytes:
    sample_bytes = 1 if depth == 8 else 2
    width = WIDTH if plane == "y" else WIDTH // 2
    height = HEIGHT if plane == "y" else HEIGHT // 2
    if not (0 <= x < width and 0 <= y < height):
        raise ValueError("sample coordinate is outside the plane")
    y_bytes = WIDTH * HEIGHT * sample_bytes
    chroma_bytes = (WIDTH // 2) * (HEIGHT // 2) * sample_bytes
    plane_start = 0 if plane == "y" else y_bytes if plane == "u" else y_bytes + chroma_bytes
    frame_size = y_bytes + 2 * chroma_bytes
    offset = output * frame_size + plane_start + (y * width + x) * sample_bytes
    result = bytearray(data)
    current = result[offset] if depth == 8 else struct.unpack_from("<H", result, offset)[0]
    updated = current + delta
    limit = (1 << depth) - 1
    if not 0 <= updated <= limit:
        raise ValueError("sample change exceeds the declared bit depth")
    if depth == 8:
        result[offset] = updated
    else:
        struct.pack_into("<H", result, offset, updated)
    return bytes(result)


def write(name: str, data: bytes) -> dict[str, object]:
    path = ROOT / name
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    return {"file": name, "bytes": len(data), "sha256": sha256(data)}


def write_json(name: str, value: object) -> dict[str, object]:
    return write(name, (json.dumps(value, indent=2) + "\n").encode())


def main() -> None:
    generator_hash = sha256(Path(__file__).read_bytes())
    files = [
        write("layout-8bit-a.yuv", make_stream(8)),
        write("layout-10bit-le-a.yuv", make_stream(10)),
        write("layout-10bit-be-payload.yuv", make_stream(10, "big")),
        write("layout-8bit-truncated.yuv", make_stream(8)[:-1]),
    ]
    base_8 = make_stream(8)
    base_10 = make_stream(10)
    changed_8 = changed_sample(base_8, 8, 2, "y", 17, 9, 1)
    changed_8 = changed_sample(changed_8, 8, 3, "u", 5, 4, 1)
    changed_10 = changed_sample(base_10, 10, 2, "y", 17, 9, 1)
    changed_10 = changed_sample(changed_10, 10, 3, "u", 5, 4, 1)
    files.extend(
        [
            write("layout-8bit-changed-b.yuv", changed_8),
            write("layout-10bit-le-changed-b.yuv", changed_10),
            write("layout-8bit-earliest-b.yuv", changed_sample(base_8, 8, 0, "y", 0, 0, 1)),
            write("layout-8bit-final-b.yuv", changed_sample(base_8, 8, 3, "v", 31, 23, 1)),
            write("layout-8bit-swapped-sign-b.yuv", changed_sample(base_8, 8, 2, "y", 17, 9, -1)),
            write("layout-8bit-unequal-tail-b.yuv", base_8[: 3 * 4608]),
            write("replacement-before/reference.yuv", base_8),
            write("replacement-after/reference.yuv", changed_sample(base_8, 8, 0, "y", 0, 0, 1)),
        ]
    )
    records: list[dict[str, object]] = []
    for depth in (8, 10):
        scale = 1 if depth == 8 else 4
        sample_bytes = 1 if depth == 8 else 2
        y_stride = WIDTH * sample_bytes
        c_stride = (WIDTH // 2) * sample_bytes
        frame_size = (WIDTH * HEIGHT + 2 * (WIDTH // 2) * (HEIGHT // 2)) * sample_bytes
        records.append(
            {
                "id": f"layout-{depth}bit",
                "descriptor": {
                    "width": WIDTH,
                    "height": HEIGHT,
                    "sample_format": {"bit_depth": depth, "chroma": "yuv420"},
                    "storage_bits": 8 if depth == 8 else 16,
                    "endianness": "none" if depth == 8 else "little",
                    "planes": [
                        {"name": "y", "width": WIDTH, "height": HEIGHT, "row_bytes": y_stride},
                        {"name": "u", "width": WIDTH // 2, "height": HEIGHT // 2, "row_bytes": c_stride},
                        {"name": "v", "width": WIDTH // 2, "height": HEIGHT // 2, "row_bytes": c_stride},
                    ],
                    "frame_bytes": frame_size,
                    "frames": FRAMES,
                    "frame_rate": {"num": 24, "den": 1},
                    "primaries": 1,
                    "transfer": 1,
                    "matrix": 1,
                    "full_range": False,
                    "chroma_position": [1, 1],
                },
                "expected": {
                    "total_bytes_per_stream": frame_size * FRAMES,
                    "plane_bytes_per_frame": {
                        "y": y_stride * HEIGHT,
                        "u": c_stride * (HEIGHT // 2),
                        "v": c_stride * (HEIGHT // 2),
                    },
                    "samples": [
                        {"output": 0, "plane": "y", "x": 0, "y": 0, "value": 16 * scale},
                        {"output": 2, "plane": "y", "x": 17, "y": 9, "value": sample_y(17, 9, 2) * scale},
                        {"output": 3, "plane": "y", "x": 63, "y": 47, "value": sample_y(63, 47, 3) * scale},
                        {"output": 0, "plane": "u", "x": 0, "y": 0, "value": 128 * scale},
                        {"output": 3, "plane": "v", "x": 31, "y": 23, "value": 128 * scale},
                    ],
                },
            }
        )
        files.append(write_json(f"layout-{depth}bit.json", records[-1]["descriptor"]))
    wrong_stride = json.loads(json.dumps(records[0]["descriptor"]))
    wrong_stride["planes"][0]["row_bytes"] += 1
    wrong_stride["frame_bytes"] += HEIGHT
    files.append(write_json("layout-8bit-wrong-stride.json", wrong_stride))
    manifest = {
        "vector": "c01-reference-layout",
        "recipe_version": 1,
        "provenance": {
            "source": "Generated synthetic planar samples. No third-party media or decoder output is used.",
            "license": "PolyForm Noncommercial 1.0.0, same as the Splot Studio project.",
            "generator": "generate.py, Python 3 standard library",
            "generator_sha256": generator_hash,
            "oracle": "Expected raw samples use independent arithmetic in this generator. AVM decodes the AV2 streams.",
            "av2_oracle": {
                "name": "AVM",
                "version": "1.0.0-638-ga1ec4594d9",
                "revision": "a1ec4594d97028ebc34083ec8346616d697c2fc9",
                "command": "avmdec --codec=av2 --i420 --threads=1 --skip-film-grain --output-bit-depth=\"$depth\" --summary -o decoded.yuv \"$output\"",
                "decoded_changed_output_sha256": {
                    "8bit": "a0377ba46f174aca5b07a6bfb635aa43ce60bd4ddd7db83c0c3304acb79826d0",
                    "10bit": "32467835c3c429d670220db79fdc17f0cc810d856eb636679ca249a82f826dbc",
                },
            },
            "parameters": {"width": WIDTH, "height": HEIGHT, "frames": FRAMES, "fps": "24/1", "seed": None},
            "sample_rule": "Y=(x+3*y+7*output) mod 200 + 16; U=V=128. Ten-bit samples equal the eight-bit sample multiplied by four.",
        },
        "comparison_policy": {
            "reference_grain": "absent",
            "av2_output_grain": "absent",
            "alignment": "output index, no temporal offset",
        },
        "scan_cases": [
            {
                "id": "identity",
                "a": "layout-8bit-a.yuv",
                "b": "layout-8bit-a.yuv",
                "expected": {"outcome": "equal", "verified_outputs": 4},
            },
            {
                "id": "canonical-first-and-later-difference-8bit",
                "a": "layout-8bit-a.yuv",
                "b": "layout-8bit-changed-b.yuv",
                "expected": {
                    "outcome": "mismatch",
                    "first": {"output": 2, "plane": "y", "x": 17, "y": 9, "a": 74, "b": 75, "delta_b_minus_a": 1},
                    "later": {"output": 3, "plane": "u", "x": 5, "y": 4, "a": 128, "b": 129, "delta_b_minus_a": 1},
                },
            },
            {
                "id": "canonical-first-and-later-difference-10bit",
                "a": "layout-10bit-le-a.yuv",
                "b": "layout-10bit-le-changed-b.yuv",
                "expected": {
                    "outcome": "mismatch",
                    "first": {"output": 2, "plane": "y", "x": 17, "y": 9, "a": 296, "b": 297, "delta_b_minus_a": 1},
                    "later": {"output": 3, "plane": "u", "x": 5, "y": 4, "a": 512, "b": 513, "delta_b_minus_a": 1},
                },
            },
            {
                "id": "earliest-sample",
                "a": "layout-8bit-a.yuv",
                "b": "layout-8bit-earliest-b.yuv",
                "expected": {"outcome": "mismatch", "first": {"output": 0, "plane": "y", "x": 0, "y": 0, "a": 16, "b": 17, "delta_b_minus_a": 1}},
            },
            {
                "id": "final-sample",
                "a": "layout-8bit-a.yuv",
                "b": "layout-8bit-final-b.yuv",
                "expected": {"outcome": "mismatch", "first": {"output": 3, "plane": "v", "x": 31, "y": 23, "a": 128, "b": 129, "delta_b_minus_a": 1}},
            },
            {
                "id": "swapped-sign",
                "a": "layout-8bit-a.yuv",
                "b": "layout-8bit-swapped-sign-b.yuv",
                "expected": {"outcome": "mismatch", "first": {"output": 2, "plane": "y", "x": 17, "y": 9, "a": 74, "b": 73, "delta_b_minus_a": -1}},
            },
            {
                "id": "unequal-tail",
                "a": "layout-8bit-a.yuv",
                "b": "layout-8bit-unequal-tail-b.yuv",
                "expected": {"outcome": "unmatched-tail", "matched_outputs": 3, "unmatched_a_output": 3},
            },
            {
                "id": "crop-mismatch",
                "a": {"file": "layout-8bit-a.yuv", "display_size": [64, 48], "bit_depth": 8},
                "b": {"file": "layout-8bit-a.yuv", "display_size": [62, 48], "bit_depth": 8, "crop": [1, 0, 1, 0]},
                "expected": {"outcome": "incompatible", "reason": "Different display geometry. Do not scan samples."},
            },
            {
                "id": "sample-domain-mismatch",
                "a": {"file": "layout-8bit-a.yuv", "display_size": [64, 48], "bit_depth": 8},
                "b": {"file": "layout-10bit-le-a.yuv", "display_size": [64, 48], "bit_depth": 10},
                "expected": {"outcome": "incompatible", "reason": "Different bit depth and storage. Do not scan samples."},
            },
        ],
        "files": files,
        "invalid_inputs": [
            {
                "id": "wrong-stride",
                "file": "layout-8bit-a.yuv",
                "descriptor": "layout-8bit-wrong-stride.json",
                "expected": "Reject because the declared frame size does not match the file length.",
            },
            {
                "id": "wrong-endian-payload",
                "file": "layout-10bit-be-payload.yuv",
                "descriptor": "layout-10bit.json",
                "expected": "Reject out-of-range 10-bit samples when little-endian words are read.",
            },
            {
                "id": "one-byte-truncation",
                "file": "layout-8bit-truncated.yuv",
                "descriptor": "layout-8bit.json",
                "expected": "Reject because the final frame is incomplete by one byte.",
            },
            {
                "id": "changed-file-same-name",
                "before": "replacement-before/reference.yuv",
                "after": "replacement-after/reference.yuv",
                "expected": "Invalidate prior evidence because the file hash changed, although the basename stayed the same.",
            },
        ],
        "cases": records,
    }
    (ROOT / "manifest.json").write_text(json.dumps(manifest, indent=2) + "\n")


if __name__ == "__main__":
    main()
