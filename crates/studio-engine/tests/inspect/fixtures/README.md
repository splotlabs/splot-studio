# Identity index fixture

Copyright (c) 2026 Bartosz Tomczyk. PolyForm Noncommercial 1.0.0.

`syn-bridge-celu-64x64.ivf` is the Splot conformance vector from commit
`7a1ef0978e69b4a0d06a2c3c3af9c97f28d8c793`. Its manifest records its origin
and expected decode and validation results. The bytes have SHA-256
`b25a12e88381d03addd8ff256f7fb65e796996f24615df9ebcf1ef3dd1cac8c8`.

One IVF packet contains two temporal delimiters and three coded frames.
The decoder returns two pictures. The fixture checks that each identity
remains distinct and that the bridge frame stays in the index.

## Layer and metadata fixtures

The layer and metadata fixtures come from the Splot conformance corpus at
commit `7a1ef0978e69b4a0d06a2c3c3af9c97f28d8c793` (and
`syn-mlayer3-ci-default-priority.obu` from the same corpus). The corpus
manifest records their expected decode and validation results.

- `syn-output-ci-2frame-64x64.ivf` checks the CI origin and the frame that
  establishes the effective metadata. SHA-256
  `77456c5add802db377847a55bef1955a1234df4f2324de4bd3dd109d2e0be4ff`.
- `syn-xlayer3-7-global-lcr-10bit.obu` checks global LCR scope and distinct
  sequences for extended layers 3 and 7. SHA-256
  `1ef9f61f15d1cbd29695158f318de46667ddfad53fa07a94c99dd26bb358597e`.
- `syn-lcr-64x64.ivf` declares a local LCR whose global parent is external.
  SHA-256 `057711a91d705882b4406c8e53062f004fca4f43d674e33af543dc4501b58f64`.
- `syn-ci-inheritance-reset.obu` uses bytes 0 through 524 of
  `syn-mlayer2-reproducible-8bit.obu` twice. Insert IVF bytes 70 through 81
  from `syn-output-ci-2frame-64x64.ivf` before byte 33 of the first copy.
  The first coded sequence inherits CI from embedded layer 0. The second
  sequence establishes unspecified values. Fixture SHA-256
  `c710fa8caeae5cc288f3aef40b487753eaef048abd575423339e5a69c97cbe38`.
  `splot-decode` (`EmbeddedLayerSelection::All`) decodes four pictures to
  24,576 raw I420 bytes with SHA-256
  `d9586c8fc72e76c784f1a7f4961a2285a894a06c34a11d0339daffa1268232c3`.

- `syn-ci-default-priority.obu` is the Splot conformance vector
  `syn-mlayer3-ci-default-priority.obu`: the first temporal unit of a
  64 × 64, 8-bit, three-embedded-layer stream where layer 2 depends on
  layers 0 and 1. A CI OBU at byte 35 signals BT.709 for layer 0; layer 1
  has no CI OBU. Effective CICP primaries are 1, 2, and 2 for layers 0, 1,
  and 2. The raw I420 output from `splot-decode` has SHA-256
  `12097703ec09269ef686ae4c30bb85dbcbc0dd9ed3ddfa8ad5d984930ebc6546`.
  The fixture SHA-256 is
  `7f43e7f7d2997ee98b9cd378a10d47719f315d70ce3cc898b809b7392a2eadbc`.

## Block records

The IVF files below come from the Splot conformance corpus at commit
`8e08378f2bbb08213f2fc89685fe471c740e3cbf`. `splot-decode` (`block-evidence`)
provides the expected mode, geometry, quantizer, and motion facts.

- `syn-2tile-zone1-edge-128x64-q192.ivf` has an 8-bit vertical intra block
  at (64, 0), size 64 × 32, in tile 1 with qindex 192.
  SHA-256 `c9fd016f591250511b12d9a28ce2608b28be98035794042b4f04468ab3507475`.
- The [padded 10-bit fixture](../../preview/fixtures/syn-mrl-padded-444-67x67-10bit-q120.ivf) has a D203 block at (32, 64)
  with size 16 × 8 and visible size 16 × 3. Its reference line is 1.
  The angle delta is 2 and the qindex is 168.
  SHA-256 `53ff44b12489cfc3e8209df5ab176598163ad553f77063f5d4e3879ff1734e42`.
- `syn-2frame-sameref-compound-64x32-10bit-q150.ivf` has a 64 × 16
  NEW_NEWMV block at (0, 0) in the second coded frame. Its quarter-sample
  vectors are (32, 0) and (-128, 0) in eighth-sample units. Both use slot 0.
  SHA-256 `d0a83ae53e5ef9ff9009a1c1c1679eca71935234601d1ec7752061957b3381d4`.
- `syn-hrect-intra-64x64-q120.ivf` has two 64 × 32 luma blocks and luma
  transforms at (0, 0) and (0, 32), both `DCT_DCT`, qindex 120 and
  segment 0. SHA-256 `0f85478c9dd5ad50bf4b5523be73b3213c8fd10e0d5b5f1c11997a46e9d21257`.
- `syn-lossless-sdp-nondc-chroma-v-intra-64x64-10bit.ivf` has distinct
  64 × 64 luma and chroma tree leaves at (0, 0).
  SHA-256 `3882ab66f3adc69279d8db24faa0511b850012858d1d6fa473cf6a76c80d190f`.
- `syn-gdf-xtile-lr-512x256-q190.ivf` has four tiles and 1,288 partition tree
  nodes in its first coded frame. It exercises capture limits and point queries.
  SHA-256 `5dd6f512faa08c00a8594e33a94f7484082c99445fdeee484011af7c987e54aa`.

## c02-cli-validation

The CLI vector reuses two project-owned Splot conformance fixtures.
Both use PolyForm Noncommercial 1.0.0. The sample layout is 64 × 64 I420.

| Fixture | Native samples | SHA-256 of input | SHA-256 of AVM output |
| --- | --- | --- | --- |
| `syn-hrect-intra-64x64-q120.ivf` | One 8-bit picture | `0f85478c9dd5ad50bf4b5523be73b3213c8fd10e0d5b5f1c11997a46e9d21257` | `6d2e94d795d46cae62d1e2cf06cf4fe5b727b0917742745af998b002a7686142` |
| [`syn-mlayer2-crossref-10bit.obu`][c02-annex-b] | Six 10-bit pictures across two embedded layers | `5e9110a00ed5c7cba80dc11dbc8af196ce8a0533054745e9b9e21a43539fcc8b` | `22240aff68d5f8bcdd886248862456ebdc731b0a978520badece7509961774a3` |

The [Splot reference records][c02-reference] give the source patterns and encoder
parameters. For the 8-bit IVF, AVM encodes a horizontal luma edge with flat
chroma at QP 120. For the 10-bit Annex B stream, AVM
`a1ec4594d97028ebc34083ec8346616d697c2fc9` encodes a moving pattern
with two embedded layers across three temporal units. The AVM decoder from that
revision produces the reference digests above. It disables film grain and
returns all embedded layers for the Annex B stream. The Studio tests do not run
AVM.

| Input or recipe | Expected validation evidence | Exit |
| --- | --- | --- |
| Complete 8-bit IVF | Three OBUs through byte 73 (exclusive). Finalization runs. No findings. | 0 |
| Complete 10-bit Annex B | Eleven OBUs through byte 2,034 (exclusive). Finalization runs. No findings. | 0 |
| Remove the final byte from the IVF | The packet declares 29 payload bytes. Only 28 bytes remain. No OBU checks or finalization. One `ivf/truncated-frame-payload` error at byte 72. | 4 |
| Remove the final byte from the Annex B stream | Ten OBUs through byte 1,999 (exclusive). The final OBU payload needs one more byte. No finalization. One `bitstream/parse-error` at byte 2,000. | 4 |
| Append byte `00` to the complete IVF | Three OBUs through byte 73 (exclusive). No finalization. One `ivf/trailing-partial-frame-header` warning at byte 74. Strict policy fails. The exit code stays the same for both policies. | 4 |
| Open a path that does not exist | The source cannot be read. No validation evidence or findings. | 1 |
| Give the complete IVF with external context bytes `01 08` | Context contains a temporal delimiter instead of a supported object. No validation evidence or findings. | 5 |
| Check `syn-lcr-64x64.ivf` with no external context | Ten OBUs through byte 259 (exclusive). Finalization runs. One `lcr/global-lcr-unavailable` error at byte 47. | 3 |

The truncated IVF has SHA-256
`400bc3ac2f5533f7e07bd0698771c82ba2bcdff22e70443192f183098944439a`.
The external context has SHA-256
`9e6282e4f25e370ce617e21d6fe265e88b9e7b8682cf00059b9d128d9381f09d`.
The tests also check the [JSON result][c02-golden] for the complete 8-bit IVF
with a fixed modification time and a Unicode file name.

[c02-annex-b]: ../../preview/fixtures/syn-mlayer2-crossref-10bit.obu
[c02-reference]: https://github.com/splotlabs/splot/blob/72e6c01b33cd52bbf6d62a3ae19a2400376faa35/docs/LOCAL-REFERENCE-EVIDENCE.toml
[c02-golden]: c02-cli-validation.json

## Structural quality metrics

`c03-ui-metrics` uses synthetic, constant-plane samples. Copyright (c)
2026 Bartosz Tomczyk. PolyForm Noncommercial 1.0.0. The recipe uses no
random seed or external media.

Generate the Y4M inputs with Python 3. Samples are unsigned native Y, U
and V codes in planar 4:2:0 order. The 10-bit input stores each sample
in two little-endian bytes.

```python
from pathlib import Path

for suffix, depth, width in [
    ("a", 8, 352), ("b", 8, 352),
    ("10-a", 10, 352), ("10-b", 10, 352),
    ("tiny", 8, 16),
]:
    tag = {8: "420jpeg", 10: "420p10"}[depth]
    stem = Path("c03-ui-metrics-" + suffix)
    sizes = [width**2, width**2 // 4, width**2 // 4]
    baseline = [64, 128, 192]
    altered = [128, 128, 96]
    pictures = [baseline] if suffix == "tiny" else [baseline] * 3
    if suffix in ("b", "10-b"):
        pictures[1] = altered
    header = f"YUV4MPEG2 W{width} H{width} F25:1 Ip A1:1 C{tag}\n"
    y4m = bytearray(header.encode("ascii"))
    raw = bytearray()
    for codes in pictures:
        picture = b"".join(
            (code << (depth - 8)).to_bytes(1 if depth == 8 else 2, "little") * samples
            for code, samples in zip(codes, sizes)
        )
        y4m += b"FRAME\n" + picture
        raw += picture
    stem.with_suffix(".y4m").write_bytes(y4m)
    stem.with_suffix(".yuv").write_bytes(raw)
```

Build the Splot CLI at tag `v0.2.0`, commit
`5ea5d95deb492aa632a39aecb81ce6be2b6c3f9c`. Run these commands in the
directory with the generated inputs. The raw comparison checks that each
decoded fixture preserves all specified samples.

```sh
for suffix in a b 10-a 10-b tiny; do
    stem="c03-ui-metrics-${suffix}"
    splot encode "${stem}.y4m" -o "${stem}.ivf" --lossless --preset 10 --threads 1 --keyint 1
    splot decode "${stem}.ivf" -o "${stem}.decoded.yuv" --output-format raw
    cmp "${stem}.yuv" "${stem}.decoded.yuv"
done
```

| Suffix | IVF SHA-256 | Raw samples SHA-256 |
| --- | --- | --- |
| `a` | `1722e1cf5c90969cb736499c55f8ba586fd1b9fbf00c83594e245d86574b044c` | `324fdbcd6fea28e13760a77f5743095d2302cfa41d1171170540cb9cb6651cc0` |
| `b` | `cf150d65e492d8837369f1ee4e1cefe6cbf2425fddee6fe9c4577458af1e81c6` | `1bd3fd52497c08e153b1906ff9008e4a8afcf300d2b0bc495972643222beac66` |
| `10-a` | `4af88b2e2d9872be875c5abdbadfc70f922fd5a6b8825ca8e21b467146c3fbea` | `cf2c8fd2e6df4b35ff55a897d0b51975295119becc0ab2d6cc384ab566d0d3ca` |
| `10-b` | `fa92b3ae8e21803adfa3db8da70aea50fc6ef69e331cf48163fd8b2ff473fff1` | `c3a7c75bc4fb22faa0676dbd03f852e3c0536d02dc54a93b71906435d2c3bc33` |
| `tiny` | `d4098cfab999ad8b56acc3998ef2b1a5ba723cc414e94d5a320d851290cad7f2` | `5e90dd27e0c848b3df5d0416bd2cbeac4018fd9348a7595694f6b20506b90cff` |

The independent oracle uses the constant-field case of the
[SSIM](https://doi.org/10.1109/TIP.2003.819861) and
[MS-SSIM](https://doi.org/10.1109/ACSSC.2003.1292216) formulas. The contrast
and structure terms are 1 for constant fields. For codes `a` and `b`, let
`C1 = (0.01 × (2^depth − 1))²`. SSIM is
`(2ab + C1) / (a² + b² + C1)`. The box downsampling preserves constant
fields, so MS-SSIM raises the same ratio to the fifth scale's weight,
`0.1333`. Python 3.15.2 `decimal` with precision 50 evaluated both
formulas. Compare each score with an absolute tolerance of `1e-12`.

| Depth | Metric | Output 1 Y | Output 1 U | Output 1 V | Output 1 all | Stream all |
| --- | --- | --- | --- | --- | --- | --- |
| 8 | SSIM | 0.800063480821 | 1 | 0.800028218674 | 0.833380356993 | 0.944460118998 |
| 8 | MS-SSIM | 0.970703261505 | 1 | 0.970697558428 | 0.975585100741 | 0.991861700247 |
| 10 | SSIM | 0.800063854667 | 1 | 0.800028384887 | 0.833380633926 | 0.944460211309 |
| 10 | MS-SSIM | 0.970703321967 | 1 | 0.970697585311 | 0.975585145530 | 0.991861715177 |

Output ordinals start at zero. Outputs 0 and 2 have a score of 1 in each
plane. Output 1 has the lowest score. The combined score weights Y, U
and V in the ratio 4:1:1. The stream score averages the three output
scores with equal weight. Both metrics refuse the `tiny` fixture
because its chroma planes are 8 × 8.

## C07 header differences

The `c07-header-diff` recipe uses the two lossless baseline streams in
[the C01 fixture notes](../../../../../tests/fixtures/c01-reference-layout/AV2.md).
Those notes give the synthetic source formula, AVM revision, licence, encoder
settings, input and output hashes and reference samples. Each stream has four
64 × 48 4:2:0 outputs. There is no random input.

Run `cargo test --locked -p studio-engine --test inspect headers::`. The test
writes the following IVF files in a private test directory.

1. For B, change the packet timestamps to 1, 2, 3 and 4. Keep the 1/24 s tick.
2. For A, insert a copy of the original first packet at tick 0 before the four
   packets of B. Set the IVF count to 5. Keep all AV2 payloads intact.

| Depth | A SHA-256 | B SHA-256 |
| --- | --- | --- |
| 8 | `94049fce644279a576773b2ada3c96945dc82bed850ba96ab9a12b332c01b73d` | `60e792977c2139f6a282342a32af9ea6cc30f48d6c9c07e23e90e2881190e29d` |
| 10 | `5cf3f9eadc2e2b794fa57e4300f7a5b4d7bbe24f717e7d0e23ebf8db871d4a9e` | `c0d22dfef830b856b54090fcfe5f1832480a920415828ded9ce35e28fe05b079` |

At tick 1, A output 1 and B output 0 use the same picture and sequence
syntax. The sequence starts at file byte 47 in B. In A it starts at byte
265 at 8 bits and byte 488 at 10 bits. The extra packet contains 218 or
441 bytes. The five bits of `obu_type` start one bit after that header
starts. The key frame OBU header byte `10` (hexadecimal) follows the
two-byte length prefix `ac 01` at 8 bits or `8c 03` at 10 bits. It is at
byte 78 or 77 in B and byte 296 or 518 in A.
A output 0 has no timestamp match. An explicit offset of +1
leaves A output 4 unmatched.

The bridge fixture above has no unique timestamp match. With a zero
output offset, its second output uses coded frame 2 at file byte 90.
Coded frame 1 at byte 85 has no display output.

The unit tests in `inspect::headers` also use synthetic observation pairs.
They change one signaled mode and the provenance of a zero flag, reverse
loop order and test opaque, repeated and missing observations. These
observations test the comparison rules. They make no decoding claim.

## c07-block-diff

Use the original files from [Block records](#block-records),
[Layer and metadata fixtures](#layer-and-metadata-fixtures) and
[Structural quality metrics](#structural-quality-metrics). Those sections give
the source revisions, recipes and input hashes. Use the default operating
point, skip grain and align output zero to zero. The rectangles below use
luma samples. Splot block evidence supplies the native facts. The overlap
expectations follow from the listed rectangles, independently of the matcher.

| Inputs and output | Expected comparison |
| --- | --- |
| `syn-output-ci-2frame` and `syn-hrect`, 8-bit I420, output 0 | At coded offsets 83 and 60, one 64 × 64 leaf at (0, 0) overlaps two 64 × 32 leaves at (0, 0) and (0, 32). Qindex changes from 21 to 120. Segment 0 stays the same. Reverse the inputs to check two to one. The transform shapes differ. No coefficient pair is valid. |
| Same pair, U plane | The separate chroma leaf overlaps both shared leaves. All 32 × 32 reference samples equal 128 on both sides. |
| `syn-lossless-sdp` and `syn-hrect`, output 0 | The 10-bit I420 luma and chroma trees cover the same area. Each selected tree has two overlaps with the 8-bit shared tree. Compare structure only. |
| `c03-ui-metrics-a` and `-b`, output 1 | At (0, 0), the 64 × 64 luma mode changes from D45 to Dc. Qindex stays at 0. |
| `syn-2frame-sameref-compound`, output 1 | Change the second observed reference slot from 0 to 1 in one reply. Only the reference comparison changes. Duplicate that leaf to make its ownership ambiguous. |
| `syn-mrl-padded`, 10-bit 4:4:4, output 0 | The 16 × 8 leaf at (32, 64) covers 16 × 3 visible samples. |
| `syn-gdf-xtile`, output 0 | The 512 × 256 request exceeds the 64-record limit. All relations remain unknown. |

For the cell tests, open the same input as two documents. Select Y at
(64, 0) on output 0 of the 8-bit two-tile fixture. The 32 × 32 grid starts
with −1 and −312 before and after dequantization. Select U at luma (128, 0)
on output 1 of the [10-bit 4:2:2 fixture](../../preview/fixtures/README.md)
`syn-3frame-padded-filters-422-134x69-10bit-q150.ivf` (input SHA-256
`81b16691fe5feef6ac15bf3e7bd20c0586df974ec4af11e354cc515440d4f7ad`).
The 4 × 16 grid starts with −18 and −27072. These are the native values
from the coefficient replay tests. Both pairs have zero changed cells.
The tests also alter individual reply fields to isolate scan, scale,
coverage and signed arithmetic checks. These changes do not modify media.

## c08-accounting

Use the project fixtures and SHA-256 values in **Layer and metadata fixtures**
and **Block records** above. Use default layer selection and skip grain.
The two I420 streams each have two coded frames and two outputs. Both use a
sequence header at byte 47. Read the IVF packet lengths at offsets 32 and
44 plus the first packet length. The 32-byte file header and two 12-byte
packet headers total 56 bytes. Each OBU has a one-byte length prefix and a
one-byte header. OBU sizes below include the header and exclude the prefix.

| Fixture | File | Packet payloads | OBU sizes by packet | OBU payloads | Assigned / unassigned OBU bytes |
| --- | ---: | --- | --- | ---: | --- |
| 8-bit syn-output-ci | 118 | 50, 12 | 1, 23, 11, 11 / 1, 9 | 50 | 20 / 36 |
| 10-bit syn-2frame-sameref-compound | 298 | 148, 94 | 1, 22, 122 / 1, 91 | 232 | 213 / 24 |

Read coding leaves individually with Splot at
`f0481eb702e8ad7ceb354927b671687b8f5d3c46`. For each leaf, request block
entropy in pages of 53 operations. Advance by the bypass width or one for
an adaptive read. Sum each operation once. This checks the aggregation with
a different page size and the same decoder. The estimates exclude termination
and non-block syntax. There is no separate byte count for those costs.

| Coded offset | Coding leaves | Operations | Estimated millionths of a bit | Bypass bits |
| ---: | --- | ---: | ---: | ---: |
| 83 | One intra leaf in each of the luma and chroma trees | 14 | 31823100 | 16 |
| 109 | One shared NEARMV leaf | 6 | 5728377 | 0 |
| 70 | Three intra luma leaves at x = 0, 32, 48 and three intra chroma leaves at y = 0, 8, 16 | 820 | 898946006 | 178 |
| 207 | Two shared leaves, NEW_NEWMV at y = 0 and Paeth at y = 16 | 627 | 656608337 | 157 |

Both sequences enable adaptive MVD. Only the inter leaf at byte 207 uses it.
The 8-bit sequence enables BAWP and CfL. Neither tool occurs in the observed
predictions. One unavailable prediction contributes no tool denominator.
For the synthetic continuation, charge a two-bit bypass once, reject its
duplicate, then count the unpriced joint U/V operation at ordinal 2.

For the reset test, keep the 10-bit IVF header, set the packet count to 128
and append 64 copies of bytes 32 through 297. The resulting SHA-256 is
`b10d25036cfdeae7fdcae32f5468fa031943d8933051e72e4c4d494df405d2a3`.
Each of four ranges covers 16 complete sequences. The raw extended-layer
fixture alternates sequences at offsets 14 and 2473. The bridge fixture
has three coded identities but only two outputs. Its middle coded frame
has no block evidence, so the aggregate has partial coverage.

For the combined synthetic test, use the two coded identities of the 8-bit
file. Supply two adjacent 4 × 4 coding leaves in a truncated frame. Only
the leaf at x = 0 has a prediction (intra block copy). Leave the second
frame unavailable. Feed the bypass, duplicate and joint operation above
to the first frame. Expect partial coverage, two leaves, one known
prediction and two operations with only one estimate. For the input
limit test, leave 84 bytes in the aggregate replay budget. The first
coded header starts at 83. No complete entropy page fits.

## c08-query

Use the I420 files, hashes, decoder and 53-operation recipe in
**c08-accounting**. Reset the cost sum for each coding leaf. The table
lists tile 0 in capture order. All dimensions use coded luma samples.
The last column is the estimate in millionths of a bit for the entire leaf.

| Offset | Tree | Origin | Size | Prediction | Qindex | Estimate |
| ---: | --- | --- | --- | --- | ---: | ---: |
| 83 | Luma | 0,0 | 64 × 64 | DC | 21 | 29210735 |
| 83 | Chroma | 0,0 | 64 × 64 | DC | 21 | 2612365 |
| 109 | Shared | 0,0 | 64 × 64 | NEARMV | 80 | 5728377 |
| 70 | Luma | 0,0 | 32 × 32 | DC | 198 | 315734093 |
| 70 | Luma | 32,0 | 16 × 32 | Paeth | 198 | 114091688 |
| 70 | Luma | 48,0 | 16 × 32 | Paeth | 198 | 98433568 |
| 70 | Chroma | 0,0 | 64 × 8 | DC | 198 | 228768749 |
| 70 | Chroma | 0,8 | 64 × 8 | Paeth | 198 | 67856376 |
| 70 | Chroma | 0,16 | 64 × 16 | Vertical | 198 | 74061532 |
| 207 | Shared | 0,0 | 64 × 16 | NEW_NEWMV | 198 | 443821527 |
| 207 | Shared | 0,16 | 64 × 16 | Paeth | 198 | 212786810 |

For width at least 64 and cost at least 220 bits, expect two 10-bit hits.
The first chroma leaf at 70 and the inter leaf at 207 match. Only the
latter uses adaptive MVD. The 8-bit stream has no matches. With entropy
disabled, the cost is unknown for five width candidates at 10 bits and
three at 8 bits. The synthetic 16 × 8 leaf at (8, 0) in tile 1 tests
unknown prediction and cost independently at an inclusive threshold.

For the raw 10-bit extended-layer fixture above, default selection gives
157, 231, 61, 77, 80 and 104 leaves. Zero-based matches 156 and 157
belong to layers 3 and 7 respectively. The index retains the first
512 locators. The count still includes all 710 leaves.

The first luma and chroma leaves in both streams have recorded transform
owners on Y and U respectively. Replay each observed transform by its full
ID. In the extended-layer test, hits 255 and 256 are separate chroma leaves
at (16, 24) and (24, 24) in the frame at byte 2505. Reading 37 entries at
a time must preserve the order of the larger pages.

## c09-stage-tiles

The [tile tests](../stages/tiles.rs) reuse the project-owned IVF files in
[Block records](#block-records) and [Native sample viewer](../../preview/fixtures/README.md#native-sample-viewer).
The licence is PolyForm Noncommercial 1.0.0. The rectangles below use native
plane coordinates. The first pair gives the origin.

| IVF and SHA-256 | Coded OBU byte | Plane and region | Grid per stage |
| --- | ---: | --- | --- |
| `syn-2tile-zone1-edge-128x64-q192.ivf` · `c9fd016f591250511b12d9a28ce2608b28be98035794042b4f04468ab3507475` | 60 | 8-bit I420 Y, (33, 9), 95 × 55 | 3 × 2 |
| `syn-3frame-padded-filters-422-134x69-10bit-q150.ivf` · `81b16691fe5feef6ac15bf3e7bd20c0586df974ec4af11e354cc515440d4f7ad` | 7835 | 10-bit I422 U, (0, 0), 67 × 69 | 3 × 3 |
| Same 10-bit input | 7835 | 10-bit I422 Y, (63, 27), 71 × 42 | 3 × 2 |
| `syn-gdf-xtile-lr-512x256-q190.ivf` · `5dd6f512faa08c00a8594e33a94f7484082c99445fdeee484011af7c987e54aa` | 74 | 8-bit I420 Y, (0, 0), 512 × 256 | 16 × 8 |

The [Splot corpus][c09-source] contains the deterministic two-column AVM
intra fixture at QP 192. The [generator][c09-generator] specifies the three
134 × 69 frames and AVM settings at QP 150. Neither test uses a random seed.

The reference for stitching is a separate full-plane observation with
`splot-decode` v0.4.0, one thread and grain disabled. It uses no Studio
worker or tile logic. The test compares each sample at all nine boundaries.
It checks each position exactly once. Residuals retain their sign. The wire
uses little-endian i32 values in native units. The following SHA-256 values
cover the reference regions in row order, without headers or padding.

| Region | Residual | Final reference |
| --- | --- | --- |
| 8-bit Y | `1946fe9ea5ede4f440eaa00624d15eecb666eb679685b518a378b27848d1c9f2` | `94b82d749580804451cd6c345cc6553c6892b7057f3d8186edc8b05ffab60519` |
| 10-bit U | `20c02c6fd621d97db6fdc01627960fe5b1b693dce0d60119f64dc81fe2452503` | `046dad4a0e50868da29745f4bda9853c95e32fbb940a38dc766b689c443d5555` |
| 10-bit Y | `ff6f2fb94daac41c881cabc906e2ba2aa537b979f3fcaee4e6bab474357a64b5` | `68aefa8afabe52229a7eab683d79b9efd31f3fbc5a0fd5e684915a96a300f333` |

For independent checks, the test uses the [AVM raw output hashes][c09-avm]
from revision `457cd58681a747465661baccb1f32095bc5b7774`. It compares all
outputs with capture off and with full-plane, first-tile and short-edge
capture. It checks fixed region hashes for all nine stages and [upstream stage samples][c09-stages]. At 10-bit
Y (127, 50), prediction is 375 and residual is 622. Reconstruction,
deblock, CDEF, CCSO, restoration and reference give 997, 935, 916, 895,
901 and 901. The decoder skips GDF on this plane. At byte 74 in
`syn-gdf-xtile-lr-512x256-q190.ivf`, GDF gives 249 at Y (503, 42).
Studio does not run AVM or independently validate every intermediate.

For the grain check, use byte 2412 of the 10-bit I420 file
`syn-3frame-filmgrain-inter-64x64-10bit.ivf` (SHA-256
`a89ec4e25ef1f4c86c86fe8892c8356e24f81d043e3fa51bf568e41697832a51`).
Four tiles cover the 64 × 64 plane. At Y (3, 5), the reference sample is
120 and the presentation sample is 110. A grain request on the 8-bit intra input returns skipped
with no samples.

The [export reader](../stages/tiles/export.rs) opens the published file
independently. The test compares each status with the matching inspect tile
and each sample with the full-plane observation. On the 512 × 256 input,
prediction and residual have incomplete coverage. The worker must refuse
both exports. The other seven stages have complete coverage. GDF and
reference samples have SHA-256
`e2d684f9cb06270b0c54ee7371e46464927a75733212402b02effda22dced4e9`.
For grain, compare all 4,096 luma samples of output two against the
[raw decode with and without grain](../../preview/fixtures/README.md).

[c09-source]: https://github.com/splotlabs/splot/blob/f0481eb702e8ad7ceb354927b671687b8f5d3c46/tests/conformance/manifest.toml
[c09-generator]: https://github.com/splotlabs/splot/blob/f0481eb702e8ad7ceb354927b671687b8f5d3c46/tools/decoder-fixtures/generate.py
[c09-avm]: https://github.com/splotlabs/splot/blob/f0481eb702e8ad7ceb354927b671687b8f5d3c46/tests/conformance/decoder-oracle.toml
[c09-stages]: https://github.com/splotlabs/splot/blob/f0481eb702e8ad7ceb354927b671687b8f5d3c46/crates/splot-decode/tests/block_evidence.rs

## Prediction operands

`c10-prediction-derivation` uses project-owned synthetic IVF streams from
[Splot v0.6.0][c10-source] under PolyForm Noncommercial 1.0.0. Copy the
named files from `tests/conformance/vectors/valid` at that revision.
The [AVM manifest][c10-avm] pins the raw output hashes for AVM
`457cd58681a747465661baccb1f32095bc5b7774`. Read native planar Y, U, V
in display order. Ten-bit samples use little-endian 16-bit words.
All offsets are absolute file bytes. All positions start at zero.

| IVF and SHA-256 | Coded byte | Observation |
| --- | ---: | --- |
| `syn-2sb-intra-128x64-q80.ivf` · `867b2640febf24415f587cf0536199ddf572465bdda4a3b564eb100b2033c4c9` | 60 | 8-bit I420 Y (64, 0), left column 63, 64 × 80 |
| `syn-2sb-intra-128x64-10bit-q80.ivf` · `d8e097994c2706fc943627aa988da02d41073614dc1c14017a805fc4a7fff5aa` | 60 | 10-bit I420 Y (64, 0), 64 × 400. U (32, 0), 32 × 472 |
| `syn-2sbcol-intra-64x128-q80.ivf` · `763dd3a52884b80d39d3c6cdfe06504aecd32c4e59ca1302ce7f269e7081927f` | 60 | 8-bit I420 Y (9, 67), upper row 63, 64 × 80 |
| `syn-2frame-subpel-inter-64x64.ivf` · `4bb2504e5c47e3431cdb705e588dbd6325af1f95a9cb2021e5a5343031091d40` | 101 | 8-bit I420 Y (1, 1) and (16, 0) |
| `syn-3frame-padded-filters-422-134x69-10bit-q150.ivf` · `81b16691fe5feef6ac15bf3e7bd20c0586df974ec4af11e354cc515440d4f7ad` | 7835 | 10-bit I422 U (0, 64), shared with the native sample viewer |

The first three streams use two flat superblocks and QP 80. The fourth
uses horizontal half-cosine luma, flat chroma, QP 180 and a 64 × 64
partition. The [generator][c10-generator] specifies the last stream at
QP 150. These cases use no random seed.

For the intra checks, read the adjacent reconstructed edge in the first
picture. AV2 §7.13.2.10 rounds the sum by six bits for 64 samples or
five bits for 32 samples. Each constant edge gives its original value.

For inter, read the first picture to check prediction in the second.
AV2 §7.13.3.18 gives H = (weighted sum + 4) >> 3. Clip
(128 × H + 1024) >> 11 to the native sample range. Both filters use
phase 8/16. The [upstream tests][c10-checks] also compare the decoder
output with capture on and off at one and four threads.

- Y (1, 1) uses row 1 and columns 0, 0, 0, 0, 1, 2, 3, 4.
  The first seven values are 167. The last is 166. The sharp weights
  −4, 12, −24, 80, 80, −24, 12, −4 give 21380 → 2673 → 167.
- Y (16, 0) uses row 0 and columns 12 through 19. The same weights
  with 159, 159, 157, 157, 154, 154, 151, 151 give 19896 → 2487 → 155.
- U (0, 64) uses row 64 and columns 0 through 5. Smooth weights
  −2, 14, 52, 52, 14, −2 with 425, 438, 439, 465, 484, 399
  give 58268 → 7284 → 455.
- Remove the access frame from the two-frame stream. Join bytes
  [44, 69) and [100, 111) into one 36-byte IVF packet. The decoder
  has no reference and cannot supply a prediction.

[c10-source]: https://github.com/splotlabs/splot/blob/5d43bb2aa65c514f6d0a546ff5afc1ef3c217641/tests/conformance/manifest.toml
[c10-avm]: https://github.com/splotlabs/splot/blob/5d43bb2aa65c514f6d0a546ff5afc1ef3c217641/tests/conformance/decoder-oracle.toml
[c10-generator]: https://github.com/splotlabs/splot/blob/5d43bb2aa65c514f6d0a546ff5afc1ef3c217641/tools/decoder-fixtures/generate.py
[c10-checks]: https://github.com/splotlabs/splot/blob/5d43bb2aa65c514f6d0a546ff5afc1ef3c217641/crates/splot-decode/tests/block_evidence/prediction.rs

## c10-transform-derivation

The four synthetic streams use the project licence above. The
[Splot manifest](https://github.com/splotlabs/splot/blob/v0.7.0/tests/conformance/manifest.toml)
records the source recipes and encoder options. The
[decoder oracle](https://github.com/splotlabs/splot/blob/v0.7.0/tests/conformance/decoder-oracle.toml)
pins the AVM raw output hashes that the tests check with observation off and on.
The monochrome stream uses the instrumented AVM producer at
`457cd58681a747465661baccb1f32095bc5b7774`. Its two intra frames use Q index 255.
The other streams are in [preview fixtures](../../preview/fixtures/README.md).
The offsets below identify coded OBUs, in bytes from the start of the IVF file.

| IVF stem and input SHA-256 | Native layout | Coded byte and Y sample | Expected signed residual |
| --- | --- | --- | --- |
| `syn-2frame-intra-only-mono-16x16-q255` · `74acd49de73519e0d80a4508e5dcaf7548f22669e0aafe2fa62c9f9610289776` | 8-bit monochrome | 66 (1, 2) | Skipped, 0 |
| `syn-4frame-dct-adst-tools-off-200x104` · `cd633dec894cf0c14ea2e32112208894b3b069dddb17f464cdd10166b74dda81` | 8-bit I420 | 11269 (193, 98) and (193, 2), 15762 (193, 98) | 1, 12, 12 |
| `syn-mrl-padded-444-67x67-10bit-q120` · `53ff44b12489cfc3e8209df5ab176598163ad553f77063f5d4e3879ff1734e42` | 10-bit I444 | 62 (65, 34) and (65, 58) | −14, 3 |
| `syn-3frame-padded-filters-422-134x69-10bit-q150` · `81b16691fe5feef6ac15bf3e7bd20c0586df974ec4af11e354cc515440d4f7ad` | 10-bit I422 | 7835 (133, 2) | Skipped, 0 |

AVM verifies completed pictures. The intermediate checks use the integer
definitions in AV2 §§5.20.7.30, 7.14.4, 7.15.2.1, 7.15.4.1 and 9.6.
All three DCT shapes use a first shift of 7. The dequantizer denominator is 1.

- At (193, 98), the 8 × 8 scan starts 0, 8, 1, 16, 9, 2. Levels 1, −1, 1
  at raster positions 0, 1, 2 give 156, −156, 156 at Q3 scale 1248.
  The horizontal sum is 156 × (64 − 75 + 35) = 3744. The row gives 29.
  Round2(29 × 64, 11) gives 1. In the later DC case, level 5 gives
  780, then 390. Round2(390 × 64, 11) gives 12.
- At (193, 2), the 8 × 16 block has levels 6 and 1 in column 0.
  Rectangular scaling gives 662 and 110 from 936 and 156.
  Round2(331 × 64 + 55 × 80, 11) gives 12.
- At (65, 58), the 4 × 8 scan starts 0, 4. Q3 scale 4992 yields 624
  and −624 in column 0. Scaling gives 441 and −441. The row results are
  221 and −220. Round2(221 × 64 − 220 × 50, 10) gives 3.
  The DC case at (65, 34) uses only −220 × 64. The result is −14.

## c10-filter-derivation

The project licence above covers these synthetic IVF files. The
[Splot v0.7.0 manifest](https://github.com/splotlabs/splot/blob/v0.7.0/tests/conformance/manifest.toml)
gives the AVM encoder inputs and parameters. The
[oracle](https://github.com/splotlabs/splot/blob/v0.7.0/tests/conformance/decoder-oracle.toml)
pins the input and raw output hashes for AVM revision
`457cd58681a747465661baccb1f32095bc5b7774`. The DCT and padded I422 streams
use the hashes in c10-transform-derivation. The GDF and film grain streams
use the hashes in the stage fixtures above.

| Additional IVF stem | Layout | Input SHA-256 |
| --- | --- | --- |
| `syn-bru-444-256x128-q220` | 8-bit I444 | `66a78d2841c9e1e1d1af24f89c350bfc74c87e6e28cf704fda2a36e21e0893ba` |
| `syn-bru-multitile-256x128-q220` | 8-bit I420 | `cb175cf114226aac8011d28159bbca0e2f2ecc24898530416fc39eb36bb3c7d6` |
| `syn-d45-mono-intra-64x64-10bit-q128` | 10-bit monochrome | `23e7f12ca671b3d7e491e67ab6e4bcb73622c54656619b45382c81edbaaaea17` |
| `syn-bru-inactive-frame-128x64-q220` | 8-bit I420 | `48bb63a41d08b97eb96771f7ac5f166264c4ab2fe8927fed944c0d956f27e1cc` |

AVM checks the final pictures. The intermediate values use the
[upstream observations](https://github.com/splotlabs/splot/blob/v0.7.0/crates/splot-decode/tests/block_evidence/filtering.rs)
and integer checks from AV2 §§7.14.3 and 7.19.1. Each offset identifies
a coded OBU in the IVF file. Coordinates start at zero.

| Stream and byte | Y coordinates in order | Prediction + residual before clipping | Results |
| --- | --- | --- | --- |
| DCT 11269 | (95,22), (113,51), (103,7) | 48 − 49, 44 − 44, 100 − 99 | 0, 0, 1 |
| Multitile 2763 and I444 3099 | (17,31), (27,31), (29,24) | 232 + 22, 233 + 22, 224 + 32 | 254, 255, 255 |
| I422 10422, 10422, 7835 | (63,50), (106,22), (65,56) | 439 − 440, 682 − 682, 659 − 658 | 0, 0, 1 |
| D45 59 | (30,0), (62,2), (28,0) | 511 + 511, 511 + 512, 511 + 513 | 1022, 1023, 1023 |

At I422 byte 7835, Y (133,2) has a skipped residual. The full prediction plane gives 157.
For CCSO, subtract the deblocked Y center from each tap. Below the negative
threshold, the class is 0. In three-class mode, above the positive threshold,
the class is 2. All other differences give 1. The index is
`(first × classes + second) × bands + band`.

- I422 byte 7835, Y (127,50) reads 935, 827 and 939. At threshold 48,
  classes 0 and 1 with band 935 >> 9 = 1 give index 3. The sample after
  CDEF gives 916 − 21 = 895 before restoration.
- At U (0,0), the extended tap repeats 215. The other tap gives 179.
  Threshold 48 and two classes give 1 and 1. Band 215 >> 7 = 1 gives
  index 25. The output is 333 − 3 = 330.
- I422 byte 73, U (16,16) reads Y (32,16) and vertical neighbors.
  Values 749, 731 and 779 give classes 1 and 1, band 5 and index 37.
  The applied offset is zero. The result stays 709.
- GDF byte 74, U (0,0) uses 104, 106 and 104 with threshold 40.
  Classes 1 and 1 with one band give index 4. The result stays 117.
  Plane Y is off at (0,0) with value 104. The V unit at (128,0) is off
  with value 130 on an active plane.
- Film grain byte 193, U (17,0) gives 961 at both the disabled CCSO
  boundary and the reference. Presentation grain gives 940.
- Inactive frame fixture byte 770, Y (100,0) lacks the required reads.
  No calculation is available. Interrupted capture also returns no operation.

## c11-state-trace

Use the project-owned synthetic IVF streams from [Splot v0.8.0][c11-manifest]
under PolyForm Noncommercial 1.0.0. Keep the 10-bit fixture in the preview
fixtures directory. The [generator][c11-generator] specifies the inputs
and encoder options. The [oracle manifest][c11-oracle] gives the decoded
output hashes.

| File | Layout | SHA-256 |
| --- | --- | --- |
| `syn-2tile-zone1-edge-128x64-q192.ivf` | 8-bit I420 | `c9fd016f591250511b12d9a28ce2608b28be98035794042b4f04468ab3507475` |
| `syn-3frame-padded-filters-422-134x69-10bit-q150.ivf` | 10-bit I422 | `81b16691fe5feef6ac15bf3e7bd20c0586df974ec4af11e354cc515440d4f7ad` |
| `syn-segment-cdf-inheritance-96x96-q140.ivf` | 8-bit I420 | `03a99188da3b2d911b7b21f803a06e0c917c58f6dd7857ca7dcea6013d228cb9` |

For the last file, use the five-frame variance-AQ recipe with QP 140
and AVM `1cfda4fa4879ef2da411b02fe2f51597daab3451`. Its decoded I420
SHA-256 is `7a15bb376f0277797ce267a49391486de1bdbde5e3e06a57387ddb57a8556090`.

[Upstream qualification][c11-checks] used AVM 1.0.0-638-ga1ec4594d9.
At each read boundary, record the range, the upper 16 bits of the
difference register and the signed number of bits left in the tile
(`8 × tile bytes − 14 − avm_od_ec_dec_tell`). Read the selected CDF row
before the operation and after the update decision. Convert inverse
cutoffs to ascending Q15. The [short sequence][c11-short] checks
normalization, unary and literal reads through padding and tile reset.

- At byte 60 in the two-tile stream, the first Y `all_zero` read starts
  at (59488, 48833, 18) on the left and (52432, 16693, 56) on the right.
  In the left transform, unary ordinal 10 reads 2 in three bypass bits.
  The input cursor stays at 40 while the signed count goes from 0 to −3.
- At byte 73 in the 10-bit stream, the first Y `all_zero` read changes
  (45888, 45016, 61102) to (55808, 2, 61096). The cutoff stays at 604.
- At byte 83 in the variance-AQ stream, select the 8 × 8 luma block at
  (0, 0) in tile 0. Block ordinal 6 is the first Y `all_zero` read.
  The cutoff changes from 31530 to 31684 and the count from 0 to 1.
  The input cursor stays at bit 36. Stop after six operations and request
  ordinal 6 to check the same operation across a page boundary.

[c11-manifest]: https://github.com/splotlabs/splot/blob/2bd9496395670fa52c22cb78d733eb122f689627/tests/conformance/manifest.toml
[c11-generator]: https://github.com/splotlabs/splot/blob/2bd9496395670fa52c22cb78d733eb122f689627/tools/decoder-fixtures/generate.py
[c11-oracle]: https://github.com/splotlabs/splot/blob/2bd9496395670fa52c22cb78d733eb122f689627/tests/conformance/decoder-oracle.toml
[c11-checks]: https://github.com/splotlabs/splot/pull/2423
[c11-short]: https://github.com/splotlabs/splot/blob/2bd9496395670fa52c22cb78d733eb122f689627/crates/splot-core/src/symbol_observation.rs

## c11-divergence

Use the [c11-state-trace](#c11-state-trace) sources and oracle above.
Save the indicated page with **Save Trace**. Keep the original file and
make the following changes only in a separate copy. These deliberate
changes test comparison. They do not describe AVM output.

- At byte 83, save the first page for the top-left 8 × 8 luma block.
  Change `page.symbols[6].cdf_after.q15[0]` from 31684 to 31685. Compare
  the copy with the captured page. Six operations match. The first
  difference is the Q15 cutoff after ordinal 6 (`all_zero`).
- At byte 73, save the first Y transform at (0, 0) in the 10-bit stream.
  Change cutoff 604 to 605 in both `cdf` and `cdf_after` at index 0.
  The first difference is the Q15 cutoff before ordinal 0. The capture
  remains partial.
- Delete or duplicate the fourth operation. Studio must refuse the
  discontinuous trace. A changed syntax key stops alignment at that
  operation. A truncated prefix with the original observed end and
  `coverage` set to `truncated` establishes only a partial match.

## c12-buffer-events

These original I420 vectors use the licence at the top of this file.
Generate three 64 × 64 frames, numbered 0 to 2. At (x, y) in frame i,
set Y to `16 + (x + y + 3*i) % 200` and both chroma samples to 128.
For 10-bit, multiply each sample by four and add one. Store each sample
as a little-endian 16-bit word. Use the Y4M header
`YUV4MPEG2 W64 H64 F25:1 Ip A1:1 C420jpeg` or change the last token to
`C420p10`. Use a line feed after the header and each `FRAME` marker.
Run [Splot v0.8.0](https://github.com/splotlabs/splot/releases/tag/v0.8.0).

```sh
splot encode in.y4m -o out.obu --output-format annexb --timing-info --decoder-model --level 2.0 --rc cbr --bitrate 200 --initial-buffer 500 --preset 9 --threads 1 --low-delay
```

[Upstream checks](https://github.com/splotlabs/splot/pull/2427) compared
the raw output of both original streams against AVM 1.0.0-638-ga1ec4594d9.
The timing oracle is the following hand calculation for AV2 v1.0.0,
Annexes A.2, A.4, B.2, E.2–5 and E.7.3–4. Include each OBU length prefix.
Exclude IVF headers and timestamps. Use the in-band extended layer 0.
The encoder option selects immediate output. The original model has
`low_delay_mode_flag = 0`.

| File | SHA-256 |
| --- | --- |
| c12-8bit.obu | `1d7574234de1a77cf6c8d08b59405797778aad7b5949718dca2b304bec6fe3d5` |
| c12-10bit.obu | `298078d79fda933cd3141477487e15ca2a9d54c15eb5fd8724f2d47fd2abe0cc` |
| c12-underflow.obu | `f1b92a10aa359bf03ef9de65d707c3d8bd3301cd4eaa0d1d160cf421903ccc10` |
| c12-overflow.obu | `f0b21105ae2d1337f1053bf21723564f8389e39443029c8aed44a5614d9a685c` |
| c12-reset.obu | `71e6934caf671d0103b70406e367066352aa191c6e073e094a9a54592b75c5ff` |
| c12-missing.obu | `abd1de319b04e892a00bf04990e083c313d39a4b2ef78707b35533eeb4c3a03d` |

The rate R is 1,500,000 bits/s. The capacity is 1,500,000 bits.
For groups A, B and C, the total byte counts are 156, 32, 23 at 8 bits
and 269, 21, 21 at 10 bits. Let a, b and c be these counts times eight.
The prefix bytes are 5, 3, 3 and 6, 3, 3. Let S = a + b + c.
The initial removal delay is 45,000 / 90,000 seconds.
The decode time D is 4,096 / 5,529,600 = 1/1,350 seconds.

| Group and event | Seconds | Bits before | Bits after |
| --- | --- | --- | --- |
| A first bit | 0 | 0 | 0 |
| A last bit | a/R | a | a |
| B first bit | a/R | a | a |
| B last bit | (a+b)/R | a+b | a+b |
| C first bit | (a+b)/R | a+b | a+b |
| C last bit | S/R | S | S |
| A removal | 0.50 | S | b+c |
| A output | 0.50+D | b+c | b+c |
| B removal | 0.54 | b+c | c |
| B output | 0.54+D | c | c |
| C removal | 0.58 | c | 0 |
| C output | 0.58+D | 0 | 0 |

For the variants, start with the first 156 bytes at 8 bits. Use the
[upstream fixture generator](https://github.com/splotlabs/splot/blob/2327025d20d57f11e28f4db987600d40e952940c/crates/splot-validate/src/buffer/tests.rs)
to replace the decoder delay and set the encoder delay to 90,000 minus
the decoder delay. Keep the low-delay flag clear except for overflow.

- Underflow uses a decoder delay of 1. The group has 152 bytes. Arrival
  starts empty at zero. At 1/90,000 s only 50/3 bits have arrived.
  Removal fails and the buffer retains these bits. The schedule stops.
- Overflow uses 45,000 and the low-delay flag. Insert the 187,500-byte
  padding OBU and its three-byte prefix at offset 52. The group has
  187,659 bytes. Arrival starts empty at zero. At 0.50 s the decoder
  defers removal with 750,000 bits. At 1,501,272/R s the last bit arrives.
  Fullness is 1,501,272 bits until removal at 1.04 s. Removal empties
  the buffer. Output at 1.04+D s leaves it empty.
- Reset appends a first group with delay 30,000 to the complete 8-bit
  stream. Its sequence header starts at byte 214. Its clock restarts at
  zero with an empty buffer. All 155 bytes arrive by 1,240/R s. Removal
  at 1/3 s empties the buffer. Output at 1/3+D s leaves it empty.
- Missing timing removes bytes 49 through 51 from the complete 8-bit
  stream. No schedule is available.

For `c12-dense.obu`, use the 8-bit recipe above with 24 frames and
Splot v0.9.0. SHA-256 is
`abe0fc86ea68891ae4a1ad9fb3dbd46845f02aaf3ecfb63d027cc344cf778cce`.
AVM and Splot produced the same raw output with SHA-256
`755d3561e3bd4a500d89caff54b23a6352fe79861dc6cff1f0d14ac65a74c910`.
All 649 bytes arrive before the first removal. The last arrival starts
at 0.42 s and takes 160/R s. Event 47 has the peak of 5,192 bits.
Event 64 removes group 8 at 0.82 s. Its timing header starts at byte
324. The buffer drops from 328 to 307 bytes. Event 95 ends empty.

For the group limit, concatenate 1,025 copies of `c12-reset.obu`. The
4,100 groups exceed the 4,096-group limit. Expect no numeric schedule.

## c12-batch

Use the [c12-buffer-events](#c12-buffer-events) files and the existing
`tests/preview/fixtures/syn-mlayer2-crossref-10bit.obu` cross-layer vector.
Run `cargo test -p studio-engine --test inspect -- buffer::`. The process
tests compare each interactive page with the batch JSON and CLI evidence.
The expected times and occupancy are the hand calculations above.

| Input | Ordered events | Coverage and expected CLI result |
| --- | --- | --- |
| 8-bit and 10-bit | Six arrivals, then removal and output for A, B and C | 12 events each, complete, exit 0 |
| Underflow | First bit, failed removal at 1/90,000 s | Partial, policy failure at event 1, exit 4 |
| Overflow | First bit, deferral, last bit, removal, output | Complete, first overflow at event 2, exit 3 |
| Reset | 8-bit schedule, then first bit, last bit, removal and output on the new clock | 12 + 4 events, complete, exit 0 |
| Dense | 48 arrivals, then 24 removal and output pairs | 64 + 32 events across two pages, complete, exit 0 |
| First 210 bytes of the 8-bit file | The final frame lacks one byte | Malformed input, no events, partial, exit 4 |
| Missing timing | No supported schedule | Missing timing, partial, exit 4 |
| Cross-layer | No whole-layer schedule for the default selection | Unsupported layer, partial, exit 4 |

In Validate Files, select the buffer check. Verify the same coverage in Jobs.
Export the reset report as text. Event 12 starts empty at zero. A missing
page or a swap across the reset must invalidate the evidence. Replacing the
source must prevent a new page read. Cancellation must keep previous jobs.

## c15-composition-facts

These synthetic streams come from the Splot v0.9.0 conformance corpus
(`4ef84379cfdfb2388ad42973e0adfdd86470f740`, PolyForm Noncommercial 1.0.0).
Use the files under `tests/conformance/vectors/valid` and
`needs-external-hls`. The latter contains the two global/local cases.

| File | SHA-256 |
| --- | --- |
| syn-atlas-multistream-side-by-side-8bit.obu | `5af76bd7879d3b48009fecc06b589629ee76a38c86d622f4ead4404911f8368d` |
| syn-atlas-multistream-side-by-side-10bit.obu | `67c565161b94bd4bcd76a3de40d0ec784ddf438838b89d310809e1b7dafa82db` |
| syn-atlas-global-local-id-scope-8bit.obu | `49ba47fc519fcec631acd85461d37ad0cc3e1f1a043b39b008a7e2daa3f69870` |
| syn-atlas-global-local-id-scope-10bit.obu | `65a6464fcd10909db9a00f2215a39d48cd79c2d554bb1e055dffd796d131019b` |
| syn-atlas-mode-0.obu | `bb9f795c8e61232d26271efff8d2083902bb3a48bf7af4bcc923fd5f9101c66a` |

Splot's `tools/decoder-fixtures/atlas.py` and `atlas_composition.py` use the
fixed `syn-msdo-two-streams-{8,10}bit.obu` inputs. No random seed is needed.
The AVM encoder revision is `a1ec4594d97028ebc34083ec8346616d697c2fc9`.
The AVM decoder at `457cd58681a747465661baccb1f32095bc5b7774` supplied
the native pictures for the independent Python composition oracle.
See Splot's `tests/conformance/manifest.toml` for hashes of each layer
and the composites. The composition facts test checks bindings and
availability. The canvas test below compares the native planes.

Open the side-by-side file in Analyze. Go to the first atlas header byte.
Select Inspect and Layers. The engine automatically checks the selected
temporal unit with Splot. It uses nearest neighbor and limited-range
BT.709 with grain disabled. Select a source link to inspect its OBU.

| Native I420 | Extended layers in label order | First atlas byte | Next key atlas byte |
| --- | --- | --- | --- |
| 8-bit, four pictures per layer | 3, 7 | 37 | 1876 |
| 10-bit in little-endian words, ten pictures per layer | 2, 9 | 38 | 5262 |

Global atlas 5 has a 144 × 64 canvas. Label 41 marks the 64 × 64 input.
Label 77 marks the 80 × 64 input. Their first rectangles start at (0, 0)
and (64, 0) at native size. The next key replaces both rectangles with
88 × 64 at (4, 2) and 68 × 64 at (82, 8). The LCR is 25 bytes before
each atlas. With the first two 8-bit units in separate IVF packets, output
2 at byte 1353 still uses the layout at 81, LCR at 56 and sequence at 102.

In the global/local files the second key declares global mode 4 at bytes
1899 and 5285 respectively. Local ID 5 also exists at 1932 and 5318.
It describes a single nominal 64 × 64 region. Start at byte 1862 or 5247
to omit earlier local context. Expect an unavailable check and inspectable
declarations. Studio does not fetch missing data. Mode 0 declares a
two-column grid with one row. Studio cannot render this grid.

### c15-canvas

Use the two side-by-side streams above. Select **Show Canvas** in Layers.
Select a sample with the pointer or enter X and Y in Summary and select
**Source**. The first layout changes from label 41 to 77 at luma X = 64.
Use **Back** to return to the same plane, zoom, position and sample.

At the second key, luma (3, 2) is background. Luma (81, 63) maps to
(56, 61) in the first texture. The second texture covers (82, 8) and
starts there at (0, 0). Its right edge is clipped. Luma (143, 63) maps
to (71, 55) and V (71, 31) maps to (35, 27).

The independent nearest-neighbor oracle above gives these SHA-256 values
for all 144 × 64 canvases in display order, packed Y, U, V, with no film grain.
For each five-unit group at 10 bits, the second unit displays after the
fourth. At byte 2491, expect decoder ordinals 5 and 7 (zero-based).
The decoder can need later units to resolve the selected display.

| I420 | Frames | SHA-256 |
| --- | --- | --- |
| 8-bit | 4 | `85b9b854163552e0c00ee6d0acc5b5ce36356da01f4e3b4d0357a303626cc249` |
| 10-bit little-endian words | 10 | `748bcce6e28d05c5bd9348e5dc37a159dd324eeeaca674c45f2d9d88a599c313` |

The [process tests](../layers/atlas.rs) derive these cases. E is the
8-bit side-by-side file. O is `tests/preview/fixtures/syn-msdo-ops-random-access.obu`.
Ranges exclude the end byte.

| Input | Expected result | SHA-256 |
| --- | --- | --- |
| O[0..12] + E[36..57] + O[12..345] | Default verifies. Global set 0 point 1 lacks layer 7. | `89d4698335d663330386ec18bf669042cbea21dd63e79d1280ca7d7c55d56878` |
| E[0..36] + E[57..1293] | Missing global layout | `500301c32da32c63e29b22a39795843dddf6d7a732c36fc3d3bb1fc365924087` |
| E[0..36] + byte 3 + E[37..40] + E[57..1293] | Invalid atlas | `cde7f6af9d62190bbfb4979011b724958cbe164c6861a16718117fcab072d92a` |
| Replace E[36..57] in the first unit with mode 3 from atlas.py with the first width set to zero | Invalid geometry | `73e8402614407b4e37d858b41169cb2348971ffac9c2b5c8030cb0075df4b5fc` |
| E[0..1292] | Incomplete temporal unit | `b136c7445a0511e36b25002ac5ac4f53f58120d74923bc2a84267ec2f2330d7f` |

The canvas check stops at 256 units or 128 MiB of input. Each unit is
limited to 64 MiB. The engine retains at most 32 selected pictures with
128 MiB of plane data in total. The codec also limits each decoded frame
and the canvas allocation to 128 MiB. Selection changes cancel the old
request. Source changes invalidate the pages.

Run these checks from the Studio root.

```sh
cargo test --locked -p studio-engine --lib inspect::layers::
cargo test --locked -p studio-engine --test inspect layers::atlas
cargo test --locked -p studio-engine --test preview samples::blend_inputs
cargo build --locked -p studio-engine
cargo test --locked -p studio-app --test analyze --test shell
```

### c15-alpha-lifetime

Copy the two `syn-atlas-alpha-paired` streams from the
[Splot v0.10.0 corpus](https://github.com/splotlabs/splot/tree/v0.10.0/tests/conformance/vectors/valid).
They use the same project licence, seeds, AVM revisions and generator as
`c15-canvas`. Select the `alpha-paired` layout. The Python oracle uses
the native AVM samples and the nearest-neighbor policy.

| Native I420 | File SHA-256 | Packed canvas SHA-256 in presentation order |
| --- | --- | --- |
| 8-bit | `4e2ad0f22db22a557db1d058a3c44da6384ab84fce4dd03d849fa80867175af8` | `20a8e51779232b000421884c4b7e4b8f8fa74780d7c1fa93f9f1259dfe159d2d` |
| 10-bit little-endian | `d78175fbf6ad90435a9d1d24077c0062433619e99cc6ae2291aa25688e5ab7cb` | `2286b9dc5c613cf1da66d598a6a67bc2da6ad37095006fd3a19ce4124f49adb4` |

Studio verifies a global mode 4 pair in one document. Both inputs must
use I420 at the same depth. Splot must accept the texture for limited-range
BT.709 composition. The mask uses Y only. The engine keeps these two
pictures with the selected canvas within the group limit above. It does
not accept an external mask or texture. Other alpha configurations remain
available for metadata inspection.

| Depth and units in file order | Mask and texture layers | Configuration byte | Layout byte | Sequence bytes |
| --- | --- | --- | --- | --- |
| 8-bit, 0–1 | 3, 7 | 12 | 37 | 59, 621 |
| 8-bit, 2–3 | 3, 7 | 1852 | 1877 | 1899, 2576 |
| 10-bit, 0–4 | 2, 9 | 13 | 38 | 60, 1191 |
| 10-bit, 5–9 | 2, 9 | 5238 | 5263 | 5285, 6416 |

Select **Show Canvas** for atlas 5. At the first key the 64 × 48 mask
starts at (20, 8). The 100 × 64 texture starts at (12, 2).
At Y (20, 8), expect 47 or 265 at 8 or 10 bits, respectively.
At V (41, 19), expect 202 or 789. **Show Mask** goes to Y (62, 40)
with value 227 or 912. Use **Back** and select **Show Texture**.
Expect V (28, 18) with value 212 or 823.

The mask is zero at Y (26, 33) for 8 bits and Y (45, 55) for 10 bits.
Expect background 16 or 64. The denominator is 256 or 1024, so maximum
coded alpha still leaves some background weight. At Y (12, 2) the
texture lies outside the mask. Expect full weight and value 83 or 404.
The second key replaces both sequences and the layout. The 48 × 50 mask
starts at (66, 14) and the 108 × 68 texture at (48, 0). Y (20, 8) becomes
background. Expect 66 or 77 at Y (66, 14).

The tests derive three failures from the 8-bit file A and 10-bit file B.
Offsets start at zero. Ranges exclude the end byte.

| Input | Expected result | SHA-256 |
| --- | --- | --- |
| A[0..620] | Missing texture 7 | `46a256d2542df4c1257eed6551402734ef666e925cf5867ed0bfb1f1e3f6efb1` |
| Replace A[36..58] in the first unit with mode 4 from `atlas.py` with mask width zero | Invalid geometry | `af033c6fb857084454854cba526ce568ff455c7298656789d28809482a02f4f9` |
| B[0..59] + A[58..620] + B[1190..2491] with layer 3 changed to 2 at output offsets 61 and 88 | Unsupported depths | `453c356c7b4df130c80513bf847ecb13933f8ba0ac7be60238e35b61698890b0` |

For two global layouts, use O and E from `c15-canvas`. Build
O[0..12] + E[36..57] + the framed mode 4 layout for streams 3 and 9 with
atlas ID 6 + O[12..345] + bytes 1, 8, 127, 0. Use the default rectangles
from `atlas.py`. SHA-256 is
`973d5fa5a9e19dc1f7202d6212cbe7b2de3b89b87cb0f2b6228f9456d5341f99`.
Atlas 5 renders at byte 13. Atlas 6 lacks stream 9. A malformed later
unit interrupts the search for that stream.

### c15-canvas comparison

Run the compiled Analyze and Compare window test above. Use the same
two alpha streams and the AVM plus Python oracle from `c15-alpha-lifetime`.
Select the V plane at (41, 19). Use **Set A** on the first layout and
**Compare as B** on the replacement layout. Compare native values before
display conversion. Both sides use nearest sampling with film grain off.

| I420 | Layout A | Layout B | A | B | B − A |
| --- | --- | --- | --- | --- | --- |
| 8-bit | 37 | 1877 | 202 | 72 | −130 |
| 10-bit | 38 | 5263 | 789 | 871 | +82 |

Add a bookmark, save the investigation and open it again. The saved
comparison contains both SHA-256 digests, the Splot revision, decoder
selections, global atlas IDs, selected OBU and layout offsets and the
native coordinate. **Go to** checks both streams and recomputes both
samples. **Mask A** reaches Y (62, 40). **Back** restores the V sample
at the original layout. A missing texture, a different bit depth, a
replaced file and a stale layout must each prevent comparison.

Use the O + E operating-point fixture from `c15-canvas` at file byte 229.
Global set 0, point 0 supplies both pictures. Hold the comparison response.
Changing the row filter leaves it valid. Select point 1 before delivering
the response. Stream 7 is missing. The late result must remain hidden.

```sh
cargo test --locked -p studio-engine --test preview canvas_pair_requires
cargo build --locked -p studio-engine
cargo test --locked -p studio-app --test analyze
```

### c16-closure

Use the project-owned synthetic streams from the
[Splot corpus](https://github.com/splotlabs/splot/tree/db764ce519d630de1f2e0ed07eb4e9f147ffb51c/tests/conformance/vectors/valid)
under PolyForm Noncommercial 1.0.0. The corpus manifest describes the
encodes. Use `syn-3frame-compound-average-64x64.ivf` for 8 bits and
`syn-3frame-deblock-subpu-chroma-64x32-10bit-q90.ivf` for 10 bits.
Insert bytes 70 through 81 of `syn-output-ci-2frame-64x64.ivf` before
byte 69. Add 12 to the little-endian 32-bit packet size at byte 32.
All offsets and indices start at zero. This recipe uses no random seed.

| File | Native I420 | File SHA-256 |
| --- | --- | --- |
| `c16-closure-8.ivf` | 64 × 64 | `096f9fec03898438fb40453b72f84d969d90dc022ec8b111ed3a4b93fc0bb34b` |
| `c16-closure-10.ivf` | 64 × 32 | `6ec876c9e0968f49517ca4116d1d46108ee946de70357ee8d031886d8e689f52` |

Select output 2. Keep units 0, 1 and 2 in order. Units 0 and 1 supply
references. Unit 0 also supplies the sequence header at byte 47 and
content interpretation at byte 70. All three units use layer 0. Each
IVF packet contains one temporal unit with one coded and displayed frame.
The timestamps are 0, 1 and 2 at 1/30 second per tick.

| Bits | Packet headers | Payload starts | Coded and display OBU headers |
| --- | --- | --- | --- |
| 8 | 32, 205, 341 | 44, 217, 353 | 82, 220, 356 |
| 10 | 32, 552, 722 | 44, 564, 734 | 83, 568, 737 |

Use AVM `a1ec4594d97028ebc34083ec8346616d697c2fc9`. Decode each packet
with `AV2_SET_INSPECTION_CALLBACK`. In the callback, use `ifd_inspect`
and collect `ref_frame_order_hint` where `ref_frame_is_inter` is set.
Expect no inter references, then 0, then both 0 and 1. The active content
interpretation for layer 0 gives a time scale of 30 and one unit per
display tick on each frame. Without the insertion, the native samples
match but this timing information is absent.

Run `avmdec --rawvideo --i420 --skip-film-grain -o - INPUT`. Take the
last 6144 bytes. The 10-bit samples use little-endian 16-bit words.

| Bits | Output 2 SHA-256 |
| --- | --- |
| 8 | `c00f8963a73155a6c970e8a025332b0865a728c2b5915ab1ad75051f47a35d9e` |
| 10 | `168b08202651f98ff9ef1095ad1dce5b160edf6ae271f46b8e619bdbb7c067d6` |

For a reset, append all three packets again. Set the packet count at byte
24 to six. Set the last three timestamps to 3, 4 and 5. Output 5 needs
units 3, 4 and 5 and maps to output 2 in that range. The target digest
stays the same.

Repeat the reset with packets from the original stream before the
insertion for units 3 through 5. All sample hashes stay the same.
AVM clears `ci_timing_info_present_flag` at unit 3. The old numeric
fields still contain 30 and 1. Treat the content interpretation timing
as absent. The IVF timestamps still apply.

| Bits | Reset without a second timing declaration, file SHA-256 |
| --- | --- |
| 8 | `2e8983c0bfe3a3b825ac16c97cf5765d68ae67ea2ccb138ea9a4c1b03f9d71a8` |
| 10 | `132348ce86572a45ccfa13acae540117251856fae883e927ae82980ac82a2601` |

For a missing reference, remove packet 1, set the count
to two and set the last timestamp to 1. Both AVM and Splot fail to decode
the target, although strict validation reports no errors. For malformed
input, keep only the first four payload bytes of packet 2 and set its
size to four. Both decoders reject the target.

Use `syn-lcr-64x64.ivf` without its external global parent. Both decoders
produce samples, but validation reports `lcr/global-lcr-unavailable`.
Use `syn-xlayer3-7-global-lcr-10bit.obu` for multiple extended layers
and `syn-bridge-celu-64x64.ivf` for a bridge frame. None of these cases
establishes an independent single-layer extraction boundary.

### c16-extract

Use the six-packet reset above with both timing declarations.
For Annex B, concatenate the payloads without the 32-byte IVF header
and the 12-byte packet headers. Request output 5. Retain units 3 through
5 and map the requested output to 2. Keep the IVF timestamps 3, 4 and 5
and set the IVF packet count to three.

| Bits | IVF extract SHA-256 | Annex B extract SHA-256 |
| --- | --- | --- |
| 8 | `f47bf412e15a5aa7e003ddd45aee8746eb94f3e793c34443e4b5a7f0b6a5c416` | `f256c50649a4c33dfa232f46cfda7ff47020192be1c5ad13cb28afcc9e18f44a` |
| 10 | `1bac45c699d0d6a3ba162277877f496a1ecc54ba6fc24ea237140e7674e81f17` | `7b621a03272707340bf4fc3b36027fcb4c685d89f92de27a7d3014cf9dff86f2` |

For the AVM check, put the unchanged Annex B payloads back in the
three-packet IVF wrapper. Use the same AVM revision, command and
native layouts as for c16-closure. All three pictures must match the
original three. The target hashes are in the output 2 table above.

### c16-minimize

Use the two c16-closure vectors above with the same licence, layout and AVM revision.
There is no random seed. Insert a temporal unit with payload `02 08 00` after unit 0.
For IVF, set the count to 4 and timestamps to 0 through 3. For Annex B,
concatenate the four payloads. Validate with Splot v0.14.0 at
`772b6d3a8352d9b34ec1ab169cfbf0b358689efc`. Keep units 0 and 1 and set the
IVF count to 2. Expect `trailing-bits/missing-one-bit` at bit 0 of the byte
below on both passes. Also expect `obu-order/temporal-unit-without-coded-layer`
in the case. A trailing byte of `80` removes the selected failure. The byte
`c0` changes the error.

| Bits | Framing | Byte | Source SHA-256 | Case SHA-256 |
| --- | --- | --- | --- | --- |
| 8 | Annex B | 163 | `510d531d52567589a609dce2905149b7246864be12764d8facf8f3a0702da2df` | `5354a4f52d323dbef23bdb6a20ef473094b56bb1b3b2fc8d2a2a2948bad1f48e` |
| 8 | IVF | 219 | `f94a87960732e21af81e3458f570ca6cc6bed2385ec2ada10a84b132e6616d1f` | `bb8f03078bb8a84267314b84c77bb167f63d1303297c5a07e59a4ad5a7d9f631` |
| 10 | Annex B | 510 | `e2a224454f4ce75796d7008cf03754bae9ee3fd0c631bb224f032abde9e1034a` | `2316df7084b13abfd841beb15f06c765c8698daf27a72aff52a478515412df01` |
| 10 | IVF | 566 | `fb2f51d697912125b0b41f63e44718f458b34382cfd270ecfcc59bd10f60c402` | `308e641977053302349cd54e09ce90b9157ea4674eb30738172d5fa3c8fc9fc0` |

For a case that needs two attempts, use the synthetic Annex B bytes
`01 08 02 3c 80 01 08 01 08` (same licence, no pictures or seed).
The source SHA-256 is `855a0693d835fbc392007748826193c0df2c12f8ad34199bc16764d5c336341d`.
Select the error `frame-unit/missing-coded-frame` at byte 3. Splot reports
a warning at that location for the five-byte prefix. Reject it. Keep the
next delimiter to restore the error. The seven-byte case SHA-256 is
`a14df9eb2ed72c641b770f36b9e2c42dc0a941968adfca6e9a405da3763d1027`.

For the mismatch, compare two copies of each original IVF with an assumed
offset of +1 and no grain. Reduce B. Keep output 0 for the reference that
output 1 needs. Remove the third packet and set the count to 2. AVM
`avmdec --rawvideo --i420 --skip-film-grain` gives these first Y samples
at (0, 0). Both decoded case pictures match the first two source pictures.

| Bits | A output 0 | B output 1 | Case SHA-256 |
| --- | --- | --- | --- |
| 8 | 136 | 128 | `8336df3aea80e037c36c3122dea4eee5fb08ed320e859996898d010db0401d72` |
| 10 | 497 | 411 | `01e586e49586ff522cce0cd4fc034eec8a4f199cef6d2035265fc6a6fae5237e` |

### c17-decode-baseline

Use the two [prediction operands](#prediction-operands) intra streams and
the two [c16-closure](#c16-closure) inter streams. Those sections give the
input hashes and generation steps. The same project licence applies.
No random seed is necessary. Use the default operating point. Skip film grain.

For each input, run AVM `a1ec4594d97028ebc34083ec8346616d697c2fc9` twice
with `avmdec --rawvideo --i420 --skip-film-grain -o - INPUT`. Compare the
bytes from both runs. Hash all visible Y, U and V samples in display order,
without headers or padding. Use one byte per 8-bit sample and a little-endian
16-bit word per 10-bit sample.

| Input | Native I420 | Outputs | Bytes | SHA-256 of all outputs |
| --- | --- | ---: | ---: | --- |
| `syn-2sb-intra-128x64-q80.ivf` | 128 × 64, 8-bit | 1 | 12288 | `18ba32ffb8d818689cbded3dbd5c44602bb091c1f9750c1bb062e6f80498540f` |
| `syn-2sb-intra-128x64-10bit-q80.ivf` | 128 × 64, 10-bit | 1 | 24576 | `ceff974fde25c8d05c9010d2a7f414845dc3a626ab3c45a9dabb08634c29dd66` |
| `c16-closure-8.ivf` | 64 × 64, 8-bit | 3 | 18432 | `2b4f716243d9f5c30a244ecc6f7fdcb5bef804d2ba353a21d670d686cfe63ff4` |
| `c16-closure-10.ivf` | 64 × 32, 10-bit | 3 | 18432 | `7b63416de76f67af781247f878bebc9ad42bc5eabb043eda15a0fdde7eca5a9f` |

These short clips check sample identity and timing boundaries.
Decoder setup can dominate these runs. Use longer clips for speed comparisons.

### c17-profile-observation

Use the four [decode baseline](#c17-decode-baseline) streams, hashes and
policies above. Test both sinks with 1, 4 and 10 threads. Repeat with
**Measure decoder stages** on. Also select output 3 alone on the inter
streams. Compare the native sample hashes. Check all three off/on pairs.
Record the median, P95 and MAD of full pass times, the signed median
difference, event storage and process peak resident memory. Keep the
workload, hardware and build identifiers with each result. The application
does not request access to hardware counters.

The clock fixture uses half-open intervals in nanoseconds. Worker A runs
a walk from 2 to 12 with a parse from 3 to 6 inside it. Worker B runs
a walk from 8 to 15. A second unit runs a walk from 20 to 22. The
first unit's walks take 17 inclusive ns and cover 13 ns. All four
calls take 22 inclusive ns and cover 15 ns. The gap contributes nothing.

The worker test checks the source, engine version and codec revision,
cancellation, interruption and destination protection. The decoder
budget test and Studio aggregation tests distinguish missing calls,
omitted rows and unavailable data from a measured zero.

### c17-benchmark-results

Run the decode baseline and stage measurement cases above. Open **Results…**
in Jobs and compare two jobs with the same settings. Check the ordered run
times, median, P95 and MAD against the saved JSON. Check the observer
difference against the three full passes for each recording mode.
In **Tasks**, check the totals against the first capture. The task list
contains the ten largest inclusive groups at most. It can omit groups.

For the third output alone, the c16-closure vectors locate the coded frame
at byte 356 (8-bit) and byte 737 (10-bit) in the original IVF files.
The capture covers prerequisites and has partial status. Select **Analyze**
on the row for temporal unit 2. Verify the OBU header offset. Replace the
source or report and check that Studio refuses the same link.

### c19-hdr-metadata

`c19-hdr-metadata.obu` is a deliberately inconsistent 10-bit 64 × 64 I420
stream. It uses two copies of `syn-mlayer2-crossref-10bit.obu` from the
[preview fixtures](../../preview/fixtures/README.md) at Studio `267bc4f`.
The same source and PolyForm Noncommercial terms apply. No random seed is
necessary. Insert these bytes before original byte 33 of the first copy.
Insert the last line before original byte 774 of that copy.

```text
03 60 60 44
08 20 21 01 03 e8 01 90 80
1c 20 21 02 33 c2 86 c4 1d 4c 0b b8 84 d0 3e 80 3d 13 40 42 00 98 96 80 00 00 00 32 80
08 20 21 01 03 84 01 90 80
```

The SHA-256 of the result is
`176915163ee7f9473c872a8de9daf0ff91b2c11a41be524cdeb7dcb05d42772a`.
The independent expectations below use the inserted bytes and AV2 v1.0.0
§§ 5.15, 5.17, 6.14, 6.16 and 7.3.8.11. Spans start at the header and
exclude the length prefix. The end is exclusive.

| Selected OBU | Expected interpretation for embedded layer 1 |
| --- | --- |
| 800 | Inherit from layer 0. Bytes [34, 37) specify primaries 9, PQ 16, matrix 9 and limited range. Bytes [38, 46) declare MaxCLL 1000 and MaxFALL 400 cd/m². |
| 800 and 1421 | Bytes [47, 75) declare mastering display primaries (13250, 34500), (7500, 3000), (34000, 16000) and white point (15635, 16450). Multiply each coordinate by 0.00002. The luminance codes 10000000 and 50 specify 1000 and 0.005 cd/m². |
| 1421 | Bytes [817, 825) change MaxCLL to 900. Validation reports `metadata/hdr-cll-repeat-content-differs` at 817. The mastering declaration persists. |
| 2843 | The new sequence resets both layers at byte 2120. Color is unspecified. Neither HDR declaration applies. |

The tests in `../layers/hdr.rs` vary the second declaration and check
the validator locations. They also replace the color code of the existing
10-bit PQ fixture with HLG or BT.709, and add BT.709 to the first 8-bit
picture of `syn-frame-sef-families-64x64.ivf`. Both source identities are in
the preview manifest. The HLG case declares two zero light codes, which
specify no bounds. No case measures brightness or tests HDR rendering.
