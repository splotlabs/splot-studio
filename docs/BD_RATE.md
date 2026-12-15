# Compare two rate-distortion curves

The domain method `studio-bd-rate-psnr-all-pchip-4-v1` compares a test
series with an anchor on one source. A result of −20% means that the
test uses 20% fewer bits on geometric average over the shared PSNR range.
Reversing that comparison gives +25%. The result can hide differences
where curves cross. It measures neither visual preference nor encoder speed.

## What qualifies

Use four distinct rate factors per series. Keep the preset, requested
overrides and encoder revision fixed within each series. The two series
can use different presets or revisions. The result retains both selections
in their original order, including requested and effective options.

- Use the same source, track, full frame range, picture format, grain
  policy and measuring codec. Require source and output digests and the
  default layer selection. The native Y4M reader supplies a source digest.
  A file fingerprint alone cannot establish equal content.
- Match all pictures by encode provenance. Reject stopped or incomplete
  measurements. Count the entire published file, including its framing.
  Compare IVF with IVF or Annex B with Annex B.
- Use bits per second. New experiments store the source frame rate as
  an exact fraction `num/den`. For `N` frames, use duration `N × den/num`
  seconds and rate `8 × bytes × num / (N × den)`. Require equal frame rates.
  Older experiments without timing still open. Run a new experiment to
  calculate BD-rate. Never substitute encode time for media duration.
- Use the [native PSNR policy](../crates/studio-domain/src/compare/metrics.rs).
  Pool squared error across every visible sample of all planes and frames.
  Divide by the total sample count, then convert to dB with peak
  `2^bit_depth − 1`. Larger values mean less error. No conversion, learned
  model or average of per-picture dB values applies. Zero error gives
  infinite PSNR and prevents a comparison.

## Calculation

The primary reference is [ITU-T HSTP-VID-WPOM, July 2020, §7.4](https://www.itu.int/dms_pub/itu-t/opb/tut/T-TUT-ASC-2020-HSTP1-PDF-E.pdf#page=9).
Studio uses its piecewise cubic method and overlap convention with the
Studio byte and PSNR policies above.

1. Sort a copy of each series by increasing PSNR. Require positive finite
   rates and finite PSNR. Reject duplicate coordinates and decreases in rate.
2. Fit a piecewise cubic Hermite interpolant (PCHIP) to log rate versus dB.
   Use the [Fritsch–Butland](https://doi.org/10.1137/0905021) weighted harmonic
   mean of the adjacent secants for each interior slope. Use the one-sided
   quadratic slope at each end. Limit a negative end slope to zero.
3. Use the intersection of the two PSNR intervals. Require at least half
   of each interval to overlap. This threshold is a Studio policy.
   Never extrapolate, remove points or extend a partial series.
4. Integrate each clipped cubic with Simpson's rule. This rule is exact
   for a cubic in real arithmetic. Divide each integral by the common
   interval length. Report `100 × expm1(mean_test − mean_anchor)` for natural
   logarithms. A common rate conversion adds the same constant to both
   means and cancels.

The method returns one percentage per source. It does not combine sources.

## c13-rd-analytic

Run `cargo test --locked -p studio-domain --lib compare::rd::`.
The [tests](../crates/studio-domain/src/compare/rd/tests.rs) use original
synthetic coordinates. They require no media files or random seed.
The absolute tolerance is 10⁻¹⁰ percentage points.

For 30, 32, 34 and 36 dB, use rates 100, 200, 400 and 800. The interval
is [30, 36]. Equal rates give 0%. Multiplication by 0.8 translates the
log curve by a constant and gives −20%. Shifting all qualities by 3 dB
leaves [33, 36]. Shifts of 3.01 and 6 dB fail the overlap checks.

For an independent calculation, use the following points as
`(dB, log₂ rate)`. All secants and slopes are rational numbers.

| Anchor | Test | Interval | Mean difference in log₂ rate | BD-rate |
| --- | --- | --- | --- | --- |
| (30,7) (32,8) (34,9) (36,10) | (30,6) (32,8) (34,9) (36,11) | [30,36] | 0 | 0% |
| (30,7) (31,8) (34,10) (36,14) | (31,7) (33,10) (34,11) (37,13) | [31,36] | 114679/600300 | +14.158331061648756% |
| (30,7) (31,8) (33,13) (38,14) | (31,6) (33,7) (36,10) (37,15) | [31,37] | −410785523/94495500 | −95.08663154391272% |

Use exact fractions to integrate the power basis independently of the
Rust code. For each segment, let `x` start at its left knot. Use width
`h`, secant `s`, endpoint slopes `p` and `q`, and left value `y`.
Evaluate the following primitive at the clipped bounds and subtract.

```text
y x + p x²/2 + (3s − 2p − q) x³/(3h) + (p + q − 2s) x⁴/(4h²)
```

Convert the mean difference `d` to `100 × (2^d − 1)`. The first pair
crosses with equal integrals of 51. The last anchor needs a zero end slope.
The trial tests also use four synthetic 64×64 YUV 4:2:0 pictures at
8 and 10 bits. Each aggregate covers 24,576 samples. The four mean squared
errors are 64, 32, 16 and 8. Placeholder digests identify test records only.
