# AV2 fixtures for C01 reference layout

Copyright (c) 2026 Bartosz Tomczyk. PolyForm Noncommercial 1.0.0.

The fixtures use synthetic input from the C01 formula. Each IVF file has four
64 × 48 outputs at timestamps 0, 1, 2, and 3 in units of 1/24 second. The AV2
streams use 4:2:0, centered chroma, limited range, BT.709 CICP (1, 1, 1), and no
film grain. The raw planes use Y, U, V order. The 10-bit raw samples use
16-bit little-endian storage.

For zero-based output `n`, the 8-bit baseline has
`Y(x,y) = (x + 3*y + 7*n) % 200 + 16` and `U = V = 128`. Multiply all baseline
samples by four at 10 bits. Each AV2 fixture decodes to the exact samples
of the corresponding raw input.

| Fixture | IVF bytes | IVF SHA-256 | Raw bytes | Raw SHA-256 |
| --- | ---: | --- | ---: | --- |
| `c01-reference-layout-8bit.ivf` | 551 | `c5a084eb6abdad5fa89c76d359e55147ae6aa725ce70e3fb513d07fe3c177653` | 18432 | `c83b5869659a1379a9482cd32aea2bb645bfc69773102d7b0be844f0a8111bb2` |
| `c01-reference-layout-10bit.ivf` | 1819 | `28324a261c8622bda7945c25348e37bb1cb28ec5beb62058eeede59cd7016102` | 36864 | `022a9a58be1ce1c5fc13b6ff301237b1b274f4362491f6435d584fa2254fdb42` |

| Output | Plane and coordinate | 8-bit sample | 10-bit sample |
| ---: | --- | ---: | ---: |
| 0 | Y (0, 0) | 16 | 64 |
| 2 | Y (17, 9) | 74 | 296 |
| 3 | U (5, 4) | 128 | 512 |
| 3 | V (31, 23) | 128 | 512 |

## Reproduce the fixtures

Use `avmenc` and `avmdec` from AOMedia AVM revision
`a1ec4594d97028ebc34083ec8346616d697c2fc9`. The original run used macOS arm64.
The executable SHA-256 values were
`df8e39fb011c385e50351d6d1634fbb42002d026023040d4fe111ef84d5eab7a` for `avmenc`
and `5edb2e08e42d126d77ed41fdb3dd0e232fa341eebd369a57d71f8e1940a9eed4` for
`avmdec`.

Set `depth` to `8` or `10`. Set `input` to `layout-8bit-a.yuv` or
`layout-10bit-le-a.yuv`. Set `output` to the corresponding fixture filename.
Run these commands in a separate directory.

```sh
avmenc --codec=av2 --good --cpu-used=6 --threads=1 --passes=1 \
  --lag-in-frames=0 --lossless=1 --i420 --ivf --width=64 --height=48 \
  --fps=24/1 --timebase=1/24 --limit=4 --bit-depth="$depth" \
  --input-bit-depth="$depth" --color-primaries=bt709 \
  --transfer-characteristics=bt709 --matrix-coefficients=bt709 \
  --chroma-sample-position=center -o "$output" "$input" &&
avmdec --codec=av2 --i420 --threads=1 --skip-film-grain \
  --output-bit-depth="$depth" --summary -o decoded.yuv "$output" &&
cmp "$input" decoded.yuv &&
shasum -a 256 "$output" decoded.yuv
```

## AV2 fixtures with sample changes

Use the raw baseline as side A and the changed AV2 fixture as side B. The first
mismatch is Y at (17, 9) in output 2. A later U mismatch occurs at (5, 4) in
output 3. Both changes add one native sample unit after scaling the 10-bit
baseline. All other samples match the baseline.

| Output | Plane and coordinate | 8-bit A → B | 10-bit A → B | B−A |
| ---: | --- | ---: | ---: | ---: |
| 2 | Y (17, 9) | 74 → 75 | 296 → 297 | +1 |
| 3 | U (5, 4) | 128 → 129 | 512 → 513 | +1 |

Use the same commands to reproduce these fixtures. Set `input` to
`layout-8bit-changed-b.yuv` or `layout-10bit-le-changed-b.yuv`. Set `output` to
the corresponding filename in the table.

| Fixture | IVF bytes | IVF SHA-256 | Raw bytes | Raw SHA-256 |
| --- | ---: | --- | ---: | --- |
| `c01-reference-layout-changed-8bit.ivf` | 560 | `a4763ea236ddf1bdab88354a30d4d70e7d4af773fd261eb3ffeb84f4a0a67f0c` | 18432 | `a0377ba46f174aca5b07a6bfb635aa43ce60bd4ddd7db83c0c3304acb79826d0` |
| `c01-reference-layout-changed-10bit.ivf` | 1828 | `3866f37b7bbdd9c64930de8cab674da5a8f4be8739b7e6cfdf197a449ad1d94e` | 36864 | `32467835c3c429d670220db79fdc17f0cc810d856eb636679ca249a82f826dbc` |
