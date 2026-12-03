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
EXPECTED_LAYOUTS = {
    8: {
        "frame_bytes": 4608,
        "total_bytes_per_stream": 18432,
        "plane_bytes_per_frame": {"y": 3072, "u": 768, "v": 768},
        "samples": (
            (0, "y", 0, 0, 0, 16),
            (2, "y", 17, 9, 9809, 74),
            (3, "y", 63, 47, 16895, 41),
            (0, "u", 0, 0, 3072, 128),
            (3, "v", 31, 23, 18431, 128),
        ),
    },
    10: {
        "frame_bytes": 9216,
        "total_bytes_per_stream": 36864,
        "plane_bytes_per_frame": {"y": 6144, "u": 1536, "v": 1536},
        "samples": (
            (0, "y", 0, 0, 0, 64),
            (2, "y", 17, 9, 19618, 296),
            (3, "y", 63, 47, 33790, 164),
            (0, "u", 0, 0, 6144, 512),
            (3, "v", 31, 23, 36862, 512),
        ),
    },
}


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


def verify_expected_stream(data: bytes, depth: int) -> None:
    expected = EXPECTED_LAYOUTS[depth]
    if expected["total_bytes_per_stream"] != expected["frame_bytes"] * FRAMES:
        raise ValueError(f"{depth}-bit fixed lengths do not match the frame count")
    if len(data) != expected["total_bytes_per_stream"]:
        raise ValueError(f"{depth}-bit stream length does not match the fixed expected length")
    sample_bytes = 1 if depth == 8 else 2
    for output, plane, x, y, offset, expected_value in expected["samples"]:
        actual = int.from_bytes(data[offset : offset + sample_bytes], "little")
        if actual != expected_value:
            raise ValueError(
                f"{depth}-bit output {output} {plane} ({x},{y}) has value {actual}, "
                f"expected {expected_value}"
            )


def write(name: str, data: bytes) -> dict[str, object]:
    path = ROOT / name
    path.parent.mkdir(parents=True, exist_ok=True)
    path.write_bytes(data)
    return {"file": name, "bytes": len(data), "sha256": sha256(data)}


def write_json(name: str, value: object) -> dict[str, object]:
    return write(name, (json.dumps(value, indent=2) + "\n").encode())


def main() -> None:
    generator_hash = sha256(Path(__file__).read_bytes())
    streams = {depth: make_stream(depth) for depth in (8, 10)}
    for depth, data in streams.items():
        verify_expected_stream(data, depth)
    files = [
        write("layout-8bit-a.yuv", streams[8]),
        write("layout-10bit-le-a.yuv", streams[10]),
        write("layout-10bit-be-payload.yuv", make_stream(10, "big")),
        write("layout-8bit-truncated.yuv", streams[8][:-1]),
    ]
    base_8 = streams[8]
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
        sample_bytes = 1 if depth == 8 else 2
        y_stride = WIDTH * sample_bytes
        c_stride = (WIDTH // 2) * sample_bytes
        frame_size = (WIDTH * HEIGHT + 2 * (WIDTH // 2) * (HEIGHT // 2)) * sample_bytes
        expected = EXPECTED_LAYOUTS[depth]
        if frame_size != expected["frame_bytes"]:
            raise ValueError(f"{depth}-bit descriptor frame length does not match the fixed expected length")
        plane_bytes = {
            "y": y_stride * HEIGHT,
            "u": c_stride * (HEIGHT // 2),
            "v": c_stride * (HEIGHT // 2),
        }
        if plane_bytes != expected["plane_bytes_per_frame"]:
            raise ValueError(f"{depth}-bit descriptor plane lengths do not match the fixed expected lengths")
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
                    "frame_bytes": expected["frame_bytes"],
                    "total_bytes_per_stream": expected["total_bytes_per_stream"],
                    "plane_bytes_per_frame": expected["plane_bytes_per_frame"],
                    "samples": [
                        {"output": output, "plane": plane, "x": x, "y": y, "value": value}
                        for output, plane, x, y, _, value in expected["samples"]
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
