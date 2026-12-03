# SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
# SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>
"""Generate the c03-ms-ssim-v1 native planes and direct-window goldens."""

from hashlib import sha256
from itertools import product
from math import exp, fsum, prod
from struct import pack

WEIGHTS = (0.0448, 0.2856, 0.3001, 0.2363, 0.1333)
CASES = (
    ("flat", 176, 176),
    ("ramp", 177, 179),
    ("checker", 192, 180),
    ("inverted", 192, 180),
    ("blur", 181, 177),
    ("odd_edge", 179, 177),
)
WINDOW = tuple(
    (x, y, exp(-((x - 5) ** 2 + (y - 5) ** 2) / 4.5))
    for y, x in product(range(11), repeat=2)
)
KERNEL_SUM = fsum(weight for _, _, weight in WINDOW)


def sample_pair(case, x, y, width, height, peak):
    """Return one native code value from each plane."""
    if case == "flat":
        return peak // 4, peak * 5 // 8
    if case == "ramp":
        level = (13 * x + 7 * y) % (peak + 1)
        return level, level
    if case in ("checker", "inverted"):
        cell_w, cell_h = (24, 32) if case == "inverted" else (3, 5)
        level = peak * ((x // cell_w + y // cell_h) % 2)
        return level, peak - level if case == "inverted" or 4 * x >= 3 * width else level
    if case == "blur":
        edge = width // 2 + y // 8 - 10
        a = peak // 8 if x < edge else peak * 7 // 8
        b = sum(peak // 8 if x + dx < edge else peak * 7 // 8 for dx in range(-3, 4))
        return a, b // 7
    if case == "odd_edge":
        return peak // 2, peak if x == width - 1 or y == height - 1 else peak // 2
    raise ValueError(f"Unknown fixture {case}")


def box_at_scale(plane, width, height, step):
    """Average each complete square of original samples."""
    return [
        sum(
            plane[(y + dy) * width + x + dx]
            for dy, dx in product(range(step), repeat=2)
        ) / step**2
        for y in range(0, height - step + 1, step)
        for x in range(0, width - step + 1, step)
    ]


def mean_term(a, b, width, height, peak, include_luminance):
    """Calculate population moments by centering each Gaussian window."""
    c1, c2 = (0.01 * peak) ** 2, (0.03 * peak) ** 2
    weights = [(dy * width + dx, weight / KERNEL_SUM) for dx, dy, weight in WINDOW]

    def window_term(start):
        window = [(a[start + offset], b[start + offset], w) for offset, w in weights]
        ma = fsum(x * w for x, _, w in window)
        mb = fsum(y * w for _, y, w in window)
        centered = [(x - ma, y - mb, w) for x, y, w in window]
        covariance = fsum(x * y * w for x, y, w in centered)
        variance_sum = fsum((x * x + y * y) * w for x, y, w in centered)
        cs = (2 * covariance + c2) / (variance_sum + c2)
        if include_luminance:
            return cs * (2 * ma * mb + c1) / (ma * ma + mb * mb + c1)
        return cs

    return fsum(
        window_term(y * width + x)
        for y in range(height - 10)
        for x in range(width - 10)
    ) / ((width - 10) * (height - 10))


def digest(plane, depth):
    """Hash the packed native plane, with little-endian words at 10 bits."""
    item = "B" if depth == 8 else "H"
    return sha256(pack(f"<{len(plane)}{item}", *plane)).hexdigest()


def main():
    for depth in (8, 10):
        peak = 2 ** depth - 1
        for case, width, height in CASES:
            a, b = zip(*(
                sample_pair(case, x, y, width, height, peak)
                for y, x in product(range(height), range(width))
            ))
            terms = [
                mean_term(
                    box_at_scale(a, width, height, step),
                    box_at_scale(b, width, height, step),
                    width // step, height // step, peak, step == 16,
                )
                for step in (1, 2, 4, 8, 16)
            ]
            score = prod(max(0.0, term) ** weight for term, weight in zip(terms, WEIGHTS))
            values = " ".join(f"{term:.15f}" for term in [*terms, score])
            print(f"{depth} {case} {width} {height} {values}", flush=True)
            print(f"  {digest(a, depth)} {digest(b, depth)}", flush=True)


if __name__ == "__main__":
    main()
