# Open CI check results in Splot Studio

The example checks one AV2 stream and evaluates a saved metric baseline.
It writes two JSON reports for Studio's Investigation panel.

1. Build the engine with `cargo build --locked -p studio-engine`.
2. Run the example from the repository root. Supply the AV2 paths, baseline
   path and a new report directory.

   ```bash
   examples/cli/check.sh target/debug/splot-studio-engine input.ivf \
     reference.ivf candidate.ivf baseline.json results
   ```

3. Upload `results/validation.json` and `results/regression.json` as CI artifacts.
4. Open either JSON file with **Investigation → Open** in Studio.
   Studio opens a report of at most 16 MiB. The script shows a warning on stderr
   if the regression report is larger. For a smaller report, compare fewer pictures.
5. Use **Relink** to check the SHA-256 identity of a local media file.

Studio shows any notes from the report under **Notes from the saved report**.
Use **Notes** for your own observations. Opening a report preserves your edits.

| Script exit | Meaning |
| --- | --- |
| 0 | Both checks passed. |
| 1 | At least one check reported a policy failure, incomplete coverage, or unsupported or incomparable input. |
| 2 | A check could not run, or its report is missing. Check stderr. |

Use a baseline for the same ordered IVF pair and the default comparison policy.
To create a baseline from that pair, use `measure --write-baseline`. Use the
engine's `--help` for the supported baseline options. The script runs both
checks. If a check cannot run, the script returns 2 even if the other check
reports a failure.

Upload only the two JSON reports. The reports contain source names and content
identities. Share them only with people who can see that information.

The Linux CI lane runs this example with a truncated IVF and a two-picture
comparison. One luma sample in the second picture differs by one. The example
expects both checks to fail and both reports to open in the compiled Slint
window. Full CI tests the handoff on Linux, Windows and macOS.

## CI inputs and expected results

- The engine fixture `syn-hrect-intra-64x64-q120.ivf` is an 8-bit 4:2:0
  stream. The test removes its last byte. The resulting SHA-256 is
  `400bc3ac2f5533f7e07bd0698771c82ba2bcdff22e70443192f183098944439a`.
  Validation reports `ivf/truncated-frame-payload` at file byte 72 and checks
  zero OBUs. The engine exits with code 4.
- The [metric vector](../../crates/studio-engine/tests/common/metric_vector.rs)
  creates two 64 × 64 8-bit 4:2:0 sources. The test encodes them with preset
  10 and constant QP 0. The expected SSE is 1 over 12,288 samples. All the
  error is in luma at output ordinal 1. The baseline requires SSE 0 and
  permits no increase in MSE. The engine exits with code 3.
