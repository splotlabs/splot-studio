# Analyze and validate files from the terminal

Use the engine from the same Studio build as the desktop app. These commands read
a local AV2 IVF or Annex B OBU file. They leave the source file unchanged.

- `analyze` reports the file's framing, byte identity, packet and OBU counts,
  and scan coverage.
- `validate` reports native Splot findings and the checks that ran. A complete
  run covers the checks available in this engine. It does not check every rule
  in the AV2 specification or decode the pictures.

Put an IVF file named `clip.ivf` and an OBU file named `clip.obu` in the current
directory. Run these commands.

```sh
splot-studio-engine analyze clip.ivf --json
splot-studio-engine validate clip.obu --strict --json --report validation.json
```

With `--json`, standard output contains one JSON result. Read diagnostics on
standard error. Omit `--json` for text on standard output. Use `--report FILE`
to save a JSON report. Select a new file name for each report. Studio refuses
to replace an existing file or the source. On Unix, Studio gives report files
only owner read and write permissions. The umask can remove these permissions.

If publication fails, standard error gives the reason. With `--json`, standard
output still contains the available evidence with status `infrastructure_failure`.
If `publication_failure` is `directory_sync_failed`, the engine installed the
report and could not sync the directory. If it is `installation_unconfirmed`,
the report can already exist.
Check the report before you retry. Use a new destination if you need to publish again.

Use `--strict` to make warnings fail the validation policy. Each finding keeps
its native severity. Use `--external-hls FILE` to supply up to 8,192 bytes of
Annex B sequence headers and operating point sets. Studio rejects other types
of external objects.

For scripted cancellation, add `--cancel-stdin`. Keep standard input open until
the command finishes. Send one byte or close standard input to request a stop.
If the engine receives the request before it commits delivery, it returns exit
code 130 and skips report publication. Standard output can contain evidence
from the work the engine completed. A request after report publication or
after the first byte on standard output can leave the completed result in
place. If standard output blocks, drain or close the pipe. To end the process
while standard output is blocked, terminate the CLI. A terminal interrupt can
end the process before it writes a result.

## Check saved BD-rate comparisons

Export JSON from **Experiment → BD-rate**. Use one or more reports from
the [BD-rate workflow](BD_RATE.md#export-and-reopen-a-comparison).

```sh
splot-studio-engine bd-rate first.json
splot-studio-engine bd-rate first.json second.json --json --report results.json
splot-studio-engine bd-rate results.json --csv trials.csv
```

The engine checks the saved measurements and recalculates the comparisons
offline. Input order determines the source numbers. One command reads at most
16 MiB across all input files. The number of comparisons has no other limit.
Each [compatible group](BD_RATE.md#compare-a-group-of-sources) with at least
two distinct sources gets an equal-weight geometric mean of the rate ratios.
Use each source only once per comparison.
Use either `--report` or `--csv` with a new file name. Both allow `--json`
on standard output and `--cancel-stdin`. No command opens media from a report.

Exit code 0 means that all comparisons have scores. Code 4 means partial
coverage. Code 5 means that all comparisons are incompatible. These three
outcomes can produce a file. Code 2 indicates invalid arguments or evidence.
Code 1 indicates a read or delivery failure. Code 130 indicates cancellation.

## Check the coded-data buffer

Run `splot-studio-engine validate clip.obu --buffer --json --report buffer.json`.
Use a file with in-band AV2 timing. The default layer selection and timing
assumptions match [Coded Buffer](../README.md#inspect-the-coded-data-buffer).
External context supplies syntax to the validator only. The model includes
Annex B length prefixes and excludes IVF headers.

Read `result.outcome.validation.buffer` for the model schema, specification,
selection, scope, coverage and first violation positions. The source digest
and codec revision apply to all pages. Read `result.buffer_pages` in order.
Each page contains up to 64 events. Start a new clock at each epoch. Divide
`time` by `ticks_per_second` for seconds and `before` and `after` by
`units_per_bit` for bits. Keep the integer strings exact. Use the group
number inside its epoch and the absolute OBU offsets to find the source.

Missing timing, an unsupported layer or an incomplete check gives partial
coverage (exit 4). An underflow stops the epoch. It gives partial coverage
and sets `policy_failed`. Overflow also sets `policy_failed` (exit 3 with
complete coverage). These observations are separate from native syntax
counts. The `--strict` option changes only the policy for warnings. A run
without `--buffer` omits this check. No result certifies full AV2 conformance.

## Query coding decisions

In **Analyze → Statistics**, select **Coding Tools**. Choose a tool, the coded
frames and the block costs. Studio reads all selected frames and shows the
progress. Select **Stop** to keep the frames read so far. After a stop or
a failed read, select **Continue** to read the rest. If the engine refuses to
continue, the earlier results are lost. Select **Run Again** to read all
selected frames again.
Select a hit to see its coded frame, first output and block location.
Use **Timeline** to select the exact coded frame. For a displayed output,
use **Block** to see the picture or **Symbols** to open the entropy inspector.
Start a symbol read there. Use **Back** to return to the selected hit.

To run the same query from a POSIX shell, use the following command.

```sh
splot-studio-engine analyze clip.ivf --statistics --first 0 --frames 100 --cost-pages 256 \
  --filter '{"tool":"adaptive_mvd"}' --json --report coding.json
```

The CLI uses the default operating point. Each query requires a complete
verified timeline. It reads each coded frame from `--first` to the end of the
stream, or as many as `--frames` gives. `--cost-pages` gives the number of
entropy pages to read, or `all`. The default is zero pages. Each page needs
one replay from the start of the file, and a block can need more than one page.
Use a page limit to reduce the work. An incomplete estimate cannot satisfy a cost threshold.

The filter selects matching blocks. All captured leaves contribute to the
totals. Omit the filter to match every captured coding leaf. Supply one
JSON object to combine conditions on the same leaf.

- Use `tool` with `intra`, `inter`, `intra_copy`, `cfl`, `bawp`,
  `adaptive_mvd` or `skip_mode` for actual use.
- Use `tree` with `shared`, `luma` or `chroma`. Use `plane` with `y`, `u` or `v`.
- Use `min_width_luma` and `min_height_luma` in positive luma samples,
  `qindex` for the effective quantizer index or `min_block_microbits` for
  the minimum estimated cost of a complete block.

The query counts all observed matches and retains the first 1,048,576
locations to limit memory. To list later matches, start at a later frame or
use a filter. One JSON report has all the selected frames of a long stream.
Use `--hit N` to select a retained match and its page of up to 16 locations.
Hit indices and coded ordinals start at zero. The text output numbers matches
from 1, so `--hit 0` selects "Hit 1". Check `coverage`, `hit_coverage`
and `cost_coverage` separately. Coverage is that of the frames that `--first`
and `--frames` select. A TIP or bridge frame has no coded blocks, so it is
complete with zero blocks. A partial result gives exit code 4. After a
failure, `end.failed.message` gives the reason, and the report holds the
frames read before it. Never add the whole-file byte counts from different
ranges.

The CLI command field is `statistics`. Its `result` has the same fields as the
desktop **Save JSON** file. Check `statistics.key` for the schema, source
SHA-256, codec revision, operating point, filter and capture limits. The
document, scan and job IDs apply only to that worker. The report omits the
file name. For a refused query, read `result.code` and `result.reason`.
Use these reports in external tools. Investigation cannot import coding
statistics. These reports describe coding decisions for one source. They do not set a
metric regression baseline.

## Exit status

Handle the process exit code in scripts.

| Code | JSON status | Meaning |
| --- | --- | --- |
| 0 | `complete` | The scan completed, or validation finished and met the requested policy. |
| 1 | `infrastructure_failure` | The engine could not read the input, write the output, or complete another required operation. |
| 2 | `usage_error` | The command has invalid arguments or malformed external context. Argument errors can occur before a JSON result is available. |
| 3 | `policy_failed` | Validation finished. Its findings fail the requested policy. |
| 4 | `partial` | Malformed input or a processing limit prevented full coverage. The result can contain findings from the portion the engine checked. |
| 5 | `unsupported` | The engine cannot process this input or external context. |
| 130 | `cancelled` | The engine received a request to stop. |

## Read the result

Check `schema` before you use the JSON fields. The version is currently 1.
The envelope includes the engine version, exact codec revision, command, status,
and result. Packaged engines also include the Studio commit in `studio_build_commit`.
A dirty build adds `-dirty` to that commit. Development builds can omit the field.
Framing and validation results use the source base name. A digest identifies the bytes
the engine read. Check the digest's byte count against the source size when a
scan or validation stopped early.

For analyze, read `result.analysis` for scan evidence. If the engine could
not obtain scan evidence, read `result.failure`. For validate, check the
`kind` in `result.outcome` to distinguish validation evidence from a refusal.
Validation evidence includes the completion reason, coverage and finding counts.
Use `result.findings` for the retained findings. The summary records how many
findings the engine omitted. It keeps at most 65,536 findings, and only as many
as fit a report of 16 MiB. Correct these findings and check the file again to
read the omitted ones.

Studio opens a result of at most 16 MiB. The other commands always write the
complete result. If a result is too large to open in Studio, the engine still
writes it and prints a warning on stderr. `statistics` prints no warning, because
Studio cannot open its results of any size. For a smaller result, use a smaller
range or fewer comparisons.
