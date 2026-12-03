# SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
# SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

"""Generate the synthetic c03-ssim fixture and calculate its reference scores.

Run python3 c03-ssim.py in this directory. The script prints the SHA-256 and
scores. It writes one binary file with the planes in the order below. Each
case stores plane A, then plane B, in row order as bytes or little-endian u16
code values. The last three planes form one odd YUV 4:2:0 picture pair.
The recipe uses no random seed or external media.

Reference: Wang, Bovik, Sheikh and Simoncelli, IEEE TIP 13(4), 2004,
DOI 10.1109/TIP.2003.819861, equations 13 to 17.
https://ece.uwaterloo.ca/~z70wang/publications/ssim.pdf
The authors' ssim_index.m version 1.0 specifies the same valid windows:
https://github.com/utlive/ssim/blob/83e0b38babb10d444416f2596d65a29d12317453/ssim_index.m
This original oracle evaluates full 2D windows with centered moments and
50 decimal digits. The Studio implementation uses a separable f64 filter.
"""


from decimal import Decimal as D, getcontext
from hashlib import sha256
from pathlib import Path


getcontext().prec = 50
WINDOW = 11
GAUSSIAN = [
    (D(-(x * x + y * y)) / D("4.5")).exp()
    for y in range(-5, 6)
    for x in range(-5, 6)
]
TOTAL = sum(GAUSSIAN)
WEIGHTS = [value / TOTAL for value in GAUSSIAN]


def oracle(a_plane, b_plane, width, height, depth):
    peak = (1 << depth) - 1
    c1 = (D("0.01") * peak) ** 2
    c2 = (D("0.03") * peak) ** 2
    offsets = [y * width + x for y in range(WINDOW) for x in range(WINDOW)]
    scores = []
    for y in range(height - WINDOW + 1):
        for x in range(width - WINDOW + 1):
            start = y * width + x
            a = [a_plane[start + offset] for offset in offsets]
            b = [b_plane[start + offset] for offset in offsets]
            mean_a = sum(w * v for w, v in zip(WEIGHTS, a))
            mean_b = sum(w * v for w, v in zip(WEIGHTS, b))
            delta_a = [v - mean_a for v in a]
            delta_b = [v - mean_b for v in b]
            var_a = sum(w * v * v for w, v in zip(WEIGHTS, delta_a))
            var_b = sum(w * v * v for w, v in zip(WEIGHTS, delta_b))
            cov = sum(w * da * db for w, da, db in zip(WEIGHTS, delta_a, delta_b))
            luminance = (2 * mean_a * mean_b + c1) / (mean_a**2 + mean_b**2 + c1)
            structure = (2 * cov + c2) / (var_a + var_b + c2)
            scores.append(luminance * structure)
    return sum(scores) / len(scores)


def ramp(x, y):
    return (39 * x + 7 * y + 125) % 1024


def add_chroma(x, y):
    return (ramp(x, y) + 71) % 1024 if x < 5 else ramp(x, y)


def dark_edge(x, _y):
    return 64 if x < 6 else 940


def tile_edge(x, y):
    return 190 if x < 132 else 40 + y


CASES = (
    ("identity-8", 13, 15, 8, lambda x, y: (17 * x + 9 * y) % 256, None),
    ("identity-10", 17, 13, 10, lambda x, y: (53 * x + 27 * y) % 1024, None),
    ("flat-8", 11, 11, 8, lambda x, y: 64, lambda x, y: 96),
    ("flat-10", 11, 11, 10, lambda x, y: 253, lambda x, y: 389),
    ("impulse", 17, 13, 8, lambda x, y: 64, lambda x, y: 224 if (x, y) == (1, 8) else 64),
    ("edge", 13, 11, 10, dark_edge, lambda x, y: 1023 - dark_edge(x, y)),
    ("tile-edge", 141, 13, 8, tile_edge, lambda x, y: tile_edge(x + 2, y)),
    ("420-y", 23, 25, 10, ramp, None),
    ("420-u", 12, 13, 10, ramp, add_chroma),
    ("420-v", 12, 13, 10, lambda x, y: (13 * x + 21 * y) % 1024, None),
)


def main():
    data = b""
    for name, width, height, depth, make_a, make_b in CASES:
        a = [make_a(x, y) for y in range(height) for x in range(width)]
        b = a if make_b is None else [make_b(x, y) for y in range(height) for x in range(width)]
        score = oracle(a, b, width, height, depth)
        print(f"{name} {width}x{height} {depth}-bit {score:.17f}")
        sample_bytes = 1 if depth == 8 else 2
        data += b"".join(v.to_bytes(sample_bytes, "little") for v in a + b)
    Path(__file__).with_suffix(".bin").write_bytes(data)
    print(f"SHA-256 {sha256(data).hexdigest()}")


if __name__ == "__main__":
    main()
