# Compare two rate-distortion curves

The domain method `studio-bd-rate-psnr-all-pchip-4-v1` compares a test
series with an anchor on one source. A result of −20% means that the
test uses 20% fewer bits on geometric average over the shared PSNR range.
Reversing that comparison gives +25%. The result can hide differences
where curves cross. It measures neither visual preference nor encoder speed.

## Use Experiment

1. Select a verified Y4M source. Open **Experiment** and choose **MSE and PSNR**.
2. Enter four rate factors and two speed presets. Queue the trials.
3. Open **BD-rate**. Check the anchor and test presets. Selecting the
   opposite preset exchanges the two series. The trial records stay the same.
4. Read the percentage over the shaded PSNR interval. The circles and
   squares show measurements. The lines show interpolated values.
5. Select a marker or table row. Use the arrow keys, Home or End in the
   table. Select **Open in Compare** or **Open in Analyze** to inspect the
   recorded output. Studio checks the file again before it uses the result.

The table keeps incomplete and excluded trials. Read the reason below
each affected row. A failed trial or incompatible series prevents a score.
Check the source and settings before you start another experiment.

**Open in Analyze** from either Experiment tab checks the SHA-256 digest
of the entire output. A byte-identical copy at the recorded path qualifies
even if the modification time or file ID changed. The rule is the same
after removal of the job from Jobs.

When Jobs opens a published result in a new tab, the engine also checks
the recorded file metadata and file ID, if available. Jobs can reuse an
open file at the same path if its full digest matches the published
digest. It does not repeat the publication checks in that case.

If a Compare link requests different content at the same path, Analyze
starts a new read. This cancels any pending display of a batch report for
the previous content. The report stays in Jobs. To see it again, close
the document and open the report from Jobs with the original file in place.

### Compare separate experiments

1. Select the anchor preset in **BD-rate**. Select **Keep anchor**.
2. In **Trials**, queue the next experiment on the same source.
3. Return to **BD-rate**. Studio selects the reference as the anchor and
   the first new preset as the test. Check both encoder revisions.
4. Save the investigation to keep both series, the selected point and the method.

Studio keeps one preset with up to four completed native PSNR measurements.
A shorter series remains available for inspection. Each series needs four
points for a percentage. The encoder builds can differ. The measurements
must use the same decoder revision. Studio never measures a saved trial again
to make it qualify.

The reference stays available for subsequent runs. **Clear reference**
removes it from the comparison. The original jobs and output files stay
intact. Opening an investigation with an experiment restores its own
selection and reference. Save the current investigation before replacing it.

### Save a selection

The original view uses the first two presets in trial order and the
first anchor point. Studio can restore this view from the trials alone.
If you keep a reference or change the pair, direction or point, Studio saves the selection
and method in investigation format 15 and journal format 29. Earlier
builds cannot read those formats.

To share the trials with the preceding build, save your investigation
first. Clear any reference. Select the original pair and the first anchor point. Save a copy
under a new name. The copy keeps the trials and omits the BD-rate
selection. Open the first file again to restore your selection.

## Export and reopen a comparison

1. Select the anchor and test in **BD-rate**. Check their order.
2. Select **Export JSON** to save the evidence or **Export CSV** for a
   spreadsheet. Use a new file name. The report keeps the trials as they
   were when you opened the dialog.
3. Open the JSON file in **Investigation** to inspect the read-only result.
   Use the [CLI](CLI.md#check-saved-bd-rate-comparisons) to check one or
   more files or to produce a CSV file. Save an investigation separately
   to resume work on the original experiment.

The JSON task envelope has schema 1 and command `bd-rate`. The result has
schema 1 and records the method and policy. Each pair keeps the anchor
and test in their original trial order. Use the encoder identities in the
series and the decoder identity in each measurement for the comparison.
The envelope identifies the build that wrote this report.

Each measured trial supplies the requested and effective settings, full
file byte count, frame count, frame rate, sample format, coverage, grain
policy, error sum and sample count. The last two integers use decimal
strings. Use the [calculation](#calculation) below to reproduce the rates,
PSNR, shared interval and percentage. A rejected trial keeps its outcome,
reason and available identities. Blank coordinates mean no eligible
measurement. An excluded trial prevents a score for that pair.

A complete pair has a score. A partial pair has fewer than four trials in
a series or at least one excluded trial. An incomparable pair has two full
series but fails a comparison check. The report is partial when only some
pairs have scores or any pair is partial. CSV contains one row per trial.
The final quoted field holds the trial as JSON. Use the JSON report to reopen
the comparison. CSV is for external use.

The report replaces paths with roles. It omits queue IDs, local file IDs,
job timing and free-form error messages. Review the settings and file digests
before you share the file. Studio checks the stored figures against the
measurements with tolerance `1e-10 + 1e-13 × abs(recalculated value)` in
the units of each field. This allows for platform differences in logarithms
and exponentials. The check cannot authenticate the original measurements.
Use **Relink** to check local files against their SHA-256 digests.

On Unix, Studio requests owner-only read and write permissions when it
creates the temporary file. The published file uses the same permissions.
Save reports in a folder that you control. If CLI delivery fails or stops
after verification, the JSON on standard output can still contain the
checked comparisons. Investigation shows the delivery status separately.
Check the destination before you try again.

### Compare a group of sources

Give the CLI one JSON report per source. Studio keeps the pairs in input
order. It lists each exclusion with its reason. Only scored pairs enter
a group. The JSON `groups` array lists the one-based source numbers for
each group. CSV shows the group number, source count and corpus percentage
on each contributing row. Count each source once, regardless of row count.

The anchor encoder build, preset, output format and requested overrides
must match across sources. The same rule applies separately to the test.
The measuring decoder build, film grain policy, bit depth and chroma layout
must also match. Studio separates groups when any of these fields differ.
Source dimensions, durations, frame rates and sampled CRFs can differ.
Each pair uses its own common PSNR interval. Studio refuses repeated
source content in a group. It checks the SHA-256 digest and byte count.
Remove duplicate inputs and try again.

A group needs two distinct sources for a corpus percentage. Each source
has equal weight. For each source, take the mean difference in natural
log rate over its interval. Average those differences and compute
`100 × (exp(mean) − 1)`. This gives the geometric mean of the rate ratios
as a percentage change. Studio uses the log differences before conversion
to percentages. The result describes only the contributing sources.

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

## c13-experiment-ui

Run `cargo test --locked -p studio-app --lib render::experiment::curves`.
The trial fixture uses the four errors above in reverse order. At 25 fps,
four frames in an 8,000-byte file give 400,000 bit/s. Halve the bytes at
each subsequent point. The test uses equal sizes for 0% and 80% of each
size for −20%. Exchanging the latter two series gives +25%.

Build `studio-engine` and run `cargo test --locked -p studio-app --test workflow`.
The [workflow](../crates/studio-app/tests/workflow.rs) generates original
test media with `clip(depth, 1, 3)` under the project licence. Use three
progressive 64 × 36 Y4M frames, 4:2:0 at 25 fps. The 8-bit file uses
C420jpeg. The 10-bit file uses C420p10 with little-endian samples.

| Depth | SHA-256 of the entire Y4M file |
| --- | --- |
| 8 | `107c0f646f793b563c6c5249c9662f88b43fb2d774ca3326a9ddc77920707a2c` |
| 10 | `9d9cb77fa5683c4785f27c6a9038d70e8714ff971cd8225176b49faa1f85ec93` |

Use the default IVF settings with CRFs 22, 30, 38 and 46. These observations
use Splot v0.9.0 (`4ef84379cfdfb2388ad42973e0adfdd86470f740`) on macOS ARM64.
They apply only to these files and this build.

| Depth | Preset 10 anchor bytes | Preset 9 test bytes | Shared dB | BD-rate |
| --- | --- | --- | --- | --- |
| 8 | 1732, 1173, 693, 300 | 1623, 1135, 688, 292 | 24.36–35.20 | −0.84% |
| 10 | 1735, 1197, 679, 305 | 1677, 1136, 717, 296 | 24.31–35.23 | −2.74% |

For an independent check, use the full measured dB values, the natural
logarithm of `bytes × 200/3` and the power basis above. Convert the
mean difference with `100 × (exp(d) − 1)`. The results are −0.83922168%
and −2.73852394%, respectively.

## c13-rd-report

Run `cargo test --locked -p studio-domain --lib compare::rd`. The synthetic
test uses three source identities with the 8-bit geometry, errors and sample
counts from **c13-rd-analytic**. Use 30,000/1,001 fps and 100, 200, 400 and
800 bytes for each anchor. The first test series repeats those sizes.
The second uses 80, 160, 320 and 640 bytes. Equal PSNR and constant rate
ratios give exactly 0% and −20%. The third test multiplies each mean squared
error by 16. The downward shift of 10 log₁₀(16) dB exceeds the original
10 log₁₀(8) dB span. This pair has no overlap. Keep all 24 rows.
The first two sources give `100 × (√(1 × 0.8) − 1)`, or
−10.55728090000841%. The CLI test applies the same ratios to three-frame
trials at 25 fps and halves the second frame rate. The second source then
lasts twice as long. Its weight stays at one half. Check the combined JSON,
Investigation text, CLI text and CSV to 10⁻¹⁰ percentage points.

Run the real workflow above for both bit depths. It checks the comparison
after a second experiment, the JSON read in Investigation, the engine JSON
and every CSV percentage. Use the full precision for calculations. The
Experiment view rounds the result to two decimal places.
