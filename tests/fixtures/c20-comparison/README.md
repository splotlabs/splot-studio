# C20 native comparison

Copyright (c) 2026 Bartosz Tomczyk. PolyForm Noncommercial 1.0.0.

In Compare, open A and B of one pair. Select **Side by Side** and **Y plane**.
Enter X and Y in **Sample** and select **Read Sample**. Change the view to
**Difference**. The signed value must stay the same at each display gain.

| Pair | X, Y | A | B | B − A | 8-bit Y copies |
| --- | --- | --- | --- | --- | --- |
| PQ | 31, 31 | 64 | 65 | +1 | 16 and 16 |
| HLG | 367, 367 | 941 | 940 | −1 | 235 and 234 |

The PQ change disappears in the gray image. The HLG pair clips one
highlight to the nominal limit in B. Studio must preserve the code above
the limit in A. Both pairs have squared error sums of 1, 0 and 0 for Y, U
and V. The combined MSE is 1/221184. PSNR with peak 1023 is
111.884137161594 dB for Y and 113.645049752151 dB for all planes.
The SDR VMAF models cannot measure either pair. Pairing PQ A with HLG B
gives equal sample values but incompatible transfers.

## Make the inputs

Each original Studio frame is 384 × 384 with 10-bit 4:2:0 samples.
Set the left half of Y to 64 and the right half to 940. Set U and V to
512. Apply only the changes in the table. Coordinates start at zero.
Use packed planar Y, U, V with little-endian 16-bit words. No random seed
is necessary.

Use [Splot v0.16.0](https://github.com/splotlabs/splot/tree/2f91fe336ddff56ea16734aae9c1445e0fd11baf/crates/splot-encode)
with `Config::new(384, 384)`, bit depth Ten, preset 10, constant QP 0,
30/1 fps and limited range. Set the primaries and matrix to 9 and the
transfer to 16 for PQ or 18 for HLG. Send one frame at PTS 0, flush and
finish the IVF writer. This use of the codec to make test data is separate
from Studio Encode.

AVM `f99503b6fa8041aa1fefe374bd11169e9e0910a0` decoded all four clips
byte for byte to the original 442368-byte frames. To repeat the check,
run `avmdec --rawvideo -o decoded.yuv pq-a.ivf` in a new directory with
a copy of the input. Check each input and output with SHA-256.

| File | IVF | Source and decoded YUV |
| --- | --- | --- |
| pq-a.ivf | `075ddc4fa6ca5febfcb2d9409ea436dedc7b8beefa9bd8c7dc298530c9ca2a43` | `f5f85794c6fa8402294ad7e1c222a999977a45325481d6967bfe066df785c3f1` |
| pq-b.ivf | `2e94ad0cde10a94ef169586055eda4769a59a009464e9b00dc5ae885eec8eeaa` | `439917ac553b6f48681652b669a6a77744f3854e0426902bb8cb17fdc40b0aa3` |
| hlg-a.ivf | `15b2be3ce6edafb941af548c352f966effad830c912af17f18f2ae32fdb92bad` | `8c8aef7032ab5e42199c0b0e04b301d8fe8a6fdcb0ff8ac2aa6ced4992dfd7fd` |
| hlg-b.ivf | `c541ef2cc575c56f577a38f3305b7b3d92c03fecbc3a4e3ce4c5bddd94bada9e` | `f5f85794c6fa8402294ad7e1c222a999977a45325481d6967bfe066df785c3f1` |

## Independent structural scores

The [worker test](../../../crates/studio-engine/tests/inspect/metrics/qualification.rs)
checks the numeric code domain with an absolute tolerance of 10⁻¹².
The calculation used Python Decimal with 44 digits. Each unchanged window
scores 1. Each changed window lies within a uniform half of the frame.

At scale `s` from 0 to 4, the change has magnitude `d = 4^(-s)` at
`floor(X / 2^s), floor(Y / 2^s)`. Use only complete 11 × 11 windows. Let
`w` be the normalized Gaussian weight of the changed sample (sigma 1.5).
Let `m` be the uniform code, 64 or 940. The two means are `m` and
`n = m + w*d`. One variance is zero and the other is `w*(1-w)*d²`.
The covariance is zero.

Use `C1 = (0.01*1023)²` and `C2 = (0.03*1023)²`.
The contrast term is `C2 / (C2 + w*(1-w)*d²)`. For SSIM multiply this
by `(2*m*n + C1) / (m² + n² + C1)`. Average over all valid windows.
For MS-SSIM use mean contrast at the first four scales and mean SSIM at
the last. Raise the means to 0.0448, 0.2856, 0.3001, 0.2363 and 0.1333
respectively and multiply. U and V score 1. The combined score is
`(2*Y + 1)/3`. These checks establish arithmetic on native codes only.
