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
    replacement = bytearray(base_8)
    replacement[0] += 1
    files.extend(
        [
            write("replacement-before/reference.yuv", base_8),
            write("replacement-after/reference.yuv", bytes(replacement)),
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
            "oracle": "Independent arithmetic in this generator. No AV2 decoder is used.",
            "parameters": {"width": WIDTH, "height": HEIGHT, "frames": FRAMES, "fps": "24/1", "seed": None},
            "sample_rule": "Y=(x+3*y+7*output) mod 200 + 16; U=V=128. Ten-bit samples equal the eight-bit sample multiplied by four.",
        },
        "comparison_policy": {
            "reference_grain": "absent",
            "av2_output_grain": "absent",
            "alignment": "output index, no temporal offset",
        },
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
