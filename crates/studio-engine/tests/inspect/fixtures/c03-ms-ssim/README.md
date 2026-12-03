# c03-ms-ssim

The `c03-ms-ssim-v1` recipe generates synthetic monochrome planes at 8 and
10 bits. It has no random seed or external media. The recipe and generated
values use the PolyForm Noncommercial 1.0.0 license. Copyright (c) 2026
Bartosz Tomczyk.

Run the recipe with CPython 3.9.6 to regenerate `goldens.txt`.

```sh
python3 crates/studio-engine/tests/inspect/fixtures/c03-ms-ssim/reference.py
```

The SHA-256 of `reference.py` is
`03425f9b7036aa1323bda68b6f86f1dc271af68fabf72f069f0c86a7c838de03`.
The SHA-256 of `goldens.txt` is
`68c757c013cf13eead56ae7df77bee4d441e617575f2b0bf52ffa8ac058317ad`.

Each record gives the bit depth, pattern, width, height, five pooled terms,
and final score. The second line gives the SHA-256 of each input plane.
The plane bytes are in row order, with one byte per sample at 8 bits and
little-endian 16-bit words at 10 bits. The absolute tolerance for the five
terms and the final score is `2e-10`. The identity score must equal 1.

The oracle computes each coarse sample directly from an original square of
samples. It centers the samples in each full 11 × 11 Gaussian window before
it calculates population moments. The engine instead uses successive
2 × 2 reductions and separable filters on the raw moments. Both use a
Gaussian standard deviation of 1.5 and constants
`C1 = (0.01 × (2^depth − 1))²` and `C2 = (0.03 × (2^depth − 1))²`.

The five terms are the mean contrast-structure terms at scales 1–4 and the
mean local SSIM at scale 5. The product uses the weights from Wang,
Simoncelli and Bovik (2003), section 3, DOI
[10.1109/ACSSC.2003.1292216](https://doi.org/10.1109/ACSSC.2003.1292216).
A negative pooled term becomes zero before its fractional power.
The inverted checker has negative terms at all scales and a score of zero.

A 176 × 176 plane is the smallest plane that supports all five scales.
The size checks also use a 175 × 176 plane and a 176 × 175 plane. Both
return `unsupported`. The odd-edge pair differs only in the last row and
column. These samples contribute to scale 1. They are outside the complete
2 × 2 cells, so scales 2–5 equal 1.

The engine keeps exact box sums up to 261,888 before it calculates each
average in code-value units. It rejects a sample outside its declared bit
depth or a nonfinite pooled term. It limits finite signed Gaussian means
to [−1, 1] to correct floating-point rounding error.

A measurement reuses one box-sum buffer for all plane pairs. Its limit is
128 MiB. The engine returns `limit_reached` when the buffer would exceed
that limit or allocation fails. The shared Gaussian filter has separate
scratch space for one tile.
