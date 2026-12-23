# Compare, measure and check AV2 streams

Use two local AV2 IVF or Annex B OBU files. The engine aligns decoded outputs by
exact timestamps. If the files have no usable timestamps, supply `--offset N`.
This declares that reference output `n` matches candidate output `n + N`.
The commands use the default decoder operating point. Use `--grain skip` to
compare reconstructed samples before film grain. The default is `--grain apply`.

```sh
splot-studio-engine compare reference.ivf candidate.ivf --json
splot-studio-engine measure reference.ivf candidate.ivf --json
splot-studio-engine measure reference.ivf candidate.ivf --write-baseline baseline.json --max-mse-increase 0
splot-studio-engine regress reference.ivf candidate.ivf --baseline baseline.json --json --report regression.json
```

`compare` reports compatible sample domains and counts matched and unmatched
outputs. `measure` reports the sum of squared errors (SSE), mean squared error
(MSE) and peak signal-to-noise ratio (PSNR). The aggregate gives equal weight to
each native sample. It uses `2^bit_depth - 1` as the peak. The engine applies no
crop, scale, depth change or colour conversion. JSON reports use a tagged
`infinite` PSNR for identical samples.

Use `--metric ssim` or `--metric ms-ssim` with `measure` to include a
structural score, or `--metric vmaf`, `vmaf-neg`, `vmaf-4k`, or `vmaf-4k-neg`
(or exact model IDs `vmaf_v0.6.1`, `vmaf_v0.6.1neg`, `vmaf_4k_v0.6.1`,
`vmaf_4k_v0.6.1neg`) to include a pinned local VMAF score. Include the same
option with `regress` when the baseline includes that metric. The regression
threshold applies to MSE, PSNR, or (with a VMAF metric) pooled mean VMAF via
`--max-vmaf-loss N`.

```sh
splot-studio-engine measure reference.ivf candidate.ivf --metric ssim --json --report ssim.json
splot-studio-engine measure reference.ivf candidate.ivf --metric ms-ssim --json
splot-studio-engine measure reference.ivf candidate.ivf --metric vmaf --json --report vmaf.json
splot-studio-engine measure reference.ivf candidate.ivf --metric vmaf-neg --write-baseline vmaf-baseline.json --max-vmaf-loss 0.5
```

VMAF evaluates native 8-bit or 10-bit SDR visible luma (`Y`) through static
`libvmaf` with local SHA-256-verified JSON models. It requires at least 34 × 34
visible luma samples and refuses HDR (PQ/HLG), linear, log, and SMPTE 428
transfers without tone mapping or resampling. The engine never downloads models.
JSON reports include the exact model identifier, verified model SHA-256,
`libvmaf` build version, execution policy (`cpumask`, `threads`), per-frame
scores, and temporal pools (`mean`, `harmonic_mean`, `min`, `max`).

The structural variants use 11 × 11 Gaussian windows with σ = 1.5. They
include only windows that fit inside the plane. They measure native code
values with a peak of `2^bit_depth - 1`. Each plane needs at least 11 × 11
samples for SSIM or 176 × 176 samples for MS-SSIM. MS-SSIM uses five scales.
An input below the size limit returns `unsupported` with the minimum plane
size. The JSON includes the exact variant, its full policy, both native sample
domains, the measured coverage and the per-plane and combined scores. The combined score weights each plane by its
native sample count. The aggregate gives each measured pair the same weight.

`--range FIRST:LAST` selects inclusive, zero-based alignment rows for `measure`
and `regress`. A baseline uses complete coverage of both streams by default.
Select `--coverage matched-pairs` during baseline creation to accept complete
measurement of only the matched pairs in the selected range. A measurement
still reports partial coverage if it covers fewer than all outputs.

A baseline records the ordered SHA-256 digests, the codec and metric versions,
the format, alignment, grain, frame range and the threshold. `regress` requires
these identities to agree. Use the same options for the two commands. Copies
of the same file retain their content identity. If the candidate file changes,
create a baseline for the new pair.

Supply exactly one threshold when you create a baseline. `--max-mse-increase N`
uses squared code values. `--max-psnr-loss N` uses decibels. `--max-vmaf-loss N`
uses pooled mean VMAF points (with a VMAF `--metric`). All accept finite,
nonnegative numbers. The MSE check uses the exact ratio of error increase to
sample count. Displayed MSE is rounded. Equality at an exact MSE threshold
or a multiple of 10 dB passes. For other dB limits, the engine adds a relative
margin of eight binary64 epsilons to the computed loss. Then it rounds the
result up by one representable value. A loss within that margin of the limit
fails.
By default the baseline uses the measured SSE. To supply an independently
expected SSE for the same pair and range, use `--expected-sse N` with
`--write-baseline`.

```sh
splot-studio-engine measure reference.ivf candidate.ivf --write-baseline expected.json --expected-sse 0 --max-mse-increase 0
splot-studio-engine regress reference.ivf candidate.ivf --baseline expected.json --json
```

The second command exits with status 3 if any measured sample differs and the
pair has complete coverage. A baseline is versioned JSON. The engine reads it
locally and does not execute expressions or fetch media or models.

`--json` writes one versioned result to stdout. Diagnostics go to stderr.
`--report FILE` creates the same JSON without replacing an existing file.
Use either `--report` or `--write-baseline` in one measurement command.
`--json` can accompany either option. A published file remains if stdout
fails after publication.
If publication fails, the JSON result retains its measurement and reports
`infrastructure_failure`. A `publication_failure` of `directory_sync_failed`
means the engine installed the file and could not sync the directory. A value
of `installation_unconfirmed` means the file can already exist. Check the
destination before you retry.
Metric reports contain each measured pair's output ordinals and native-plane
scores. Reports omit paths. The engine writes a report of any size. Studio opens
reports of at most 16 MiB, so the engine prints a warning on stderr for a larger one.
Use a smaller range for a report that Studio can open. `--cancel-stdin` cancels on one byte
or end of input. On Unix,
SIGINT interrupts the CLI and closes the worker connection.

| Exit | JSON status | Result |
| --- | --- | --- |
| 0 | `complete` | Full comparison or measurement, or an accepted regression policy. |
| 1 | `infrastructure_failure` | A file, report publication, worker or baseline read failed. |
| 2 | | Invalid command-line arguments. |
| 3 | `policy_failed` | The metric exceeds the baseline threshold. |
| 4 | `partial` | The requested work lacked full coverage. |
| 5 | `incomparable`, `unsupported` | The baseline or inputs are incompatible, or the engine cannot process the input. |
| 6 | `missing_baseline` | The imported baseline file does not exist. |
| 130 | `cancelled` | The user stopped the task. Unix process interrupts can terminate before JSON output. |
