# `c02-cli-regression` vector

`metric_vector.rs` generates the source bytes. `cli_metrics.rs` checks the source
SHA-256 and encodes each clip with the engine from this checkout. The command
uses IVF, preset 10 and `rate_control` set to `{"mode":"constant_qp","qp":0}`.
The Splot encoder and decoder revisions come from `Cargo.lock`.
The source recipe is original Studio material under PolyForm Noncommercial 1.0.0.
It uses no random seed or external media.

The source is 64 × 64 4:2:0 at 30/1 fps. Each 8-bit picture contains Y = 64,
U = 96 and V = 128. Multiply these values by four for the 10-bit source. The
changed clip adds 1 to luma coordinate (0,0) in output 1. The short clip
contains only output 0. Output ordinals start at zero.

| Depth | Clip | SHA-256 of the generated Y4M |
| --- | --- | --- |
| 8 | Reference | `07b25c4ed864d4b961b313c542258f5de7f43eeb3a6822efff628e76e5da0b16` |
| 8 | Changed | `23262d4ad406d674055e1cff62fcfc3fcfca1aa69c91a842c881a42c10144f1a` |
| 8 | Short | `0ea5b5d7aa9f4cb6ed8f0921af1a5fe5482133057a878e058bf7460786abbf02` |
| 10 | Reference | `d958a644e16cb5a291a22a7033fd57b8162d0beaa3dbc34282b4666689afbe9b` |
| 10 | Changed | `7f67daf400b1e63b41ad06fa03e2ff0a36febffa41dd88e590be269c5e1c512a` |
| 10 | Short | `19f8ff0d1cb33a40d3db3b2af9b94a5a641aaaa9fcc2f0b789cb6b19f837d282` |

The expected metric values come from the sample recipe. One picture has 4,096
Y samples and 1,024 samples in each chroma plane. Two matched pairs therefore
have 12,288 samples. Identical clips have SSE and MSE of zero and infinite PSNR.
The changed clip has SSE of 1 in luma and zero in both chroma planes. Its
aggregate MSE is `1 / 12,288` and PSNR is `10 log10((2^depth - 1)^2 * 12,288)`.
This gives 89.0256 dB at 8 bits and 101.0923 dB at 10 bits. The short clip has
one matched pair, one unmatched reference output, 6,144 samples and SSE zero.

Use a baseline with independent expected SSE 1 and threshold 0 to pass at the
threshold boundary for the changed clip. Use expected SSE 0 and threshold 0 to
fail. A changed ordered input digest, grain policy, metric version or frame
range makes that baseline incomparable. The short clip can pass only the
explicit matched-pairs policy and still reports partial measurement coverage.

## Structural scores in the CLI

The structural fixture uses one 352 × 352 4:2:0 picture. The reference has the
same plane values as the smaller fixture. The candidate uses luma 48 at 8 bits
or 192 at 10 bits. Both chroma planes are identical. The generator and encoder
settings are the same as above.

| Depth | Clip | SHA-256 of the generated Y4M |
| --- | --- | --- |
| 8 | Reference | `82ce334b87b48bf4dbad0d9a2a503409e2f4d0d5fc895637593f301d4faabff0` |
| 8 | Changed | `e864393d3866d50f5f7a332aab17fccd1296c5358411401cc29508fafc19597b` |
| 10 | Reference | `5d3b00b67bff6840e74357d76bf18d61c42ccbe9addff1d87772416ede304c2c` |
| 10 | Changed | `305f0b7bd6a16bcf458e4a34e9e3a99b6e0ba377c6d76902dd2c00869f57f44e` |

For constant luma values `a` and `b`, variance and covariance are zero.
The SSIM luma score is `(2ab + C1) / (a² + b² + C1)`, where
`C1 = (0.01 × (2^depth - 1))²`. Downsampling preserves the constant values.
Only the luminance term at scale 5 differs from 1. The MS-SSIM luma score is
the SSIM score to the power 0.1333. Both chroma scores equal 1. The combined
score is `(2 × luma_score + 1) / 3`.

| Depth | Luma SSIM | Luma MS-SSIM |
| --- | --- | --- |
| 8 | 0.9600405993754002 | 0.9945788133610757 |
| 10 | 0.9600408383022777 | 0.9945788463558159 |

The oracle evaluates these formulas with Python Decimal at 45 digits.
The test uses an absolute tolerance of 10⁻¹⁰.
The 64 × 64 vector fails the five-scale minimum size check.
A baseline that records SSIM is incomparable with a request for MS-SSIM or a
request with no structural metric.
