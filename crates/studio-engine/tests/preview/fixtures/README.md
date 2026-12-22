# AV2 playback fixtures

Copyright (c) 2026 Bartosz Tomczyk. PolyForm Noncommercial 1.0.0.

The bitstreams are [Splot conformance fixtures][vectors] from commit
`6d5ada491438c6a26c2e792bf733ba18c3fb90a9`. The
[conformance manifest][manifest] records their origin and stream features.
The preview and export tests decode each bitstream directly with
`splot-decode` (`DecodeContext::decode_raw_bytes` with
`EmbeddedLayerSelection::All` and film grain skipped) to verify the
worker-process preview, comparison, and export pipelines against Splot's
reference decode. The pictures are 64 × 64 in I420 layout; 10-bit outputs
store samples in little-endian 16-bit words.

| Bitstream | Input SHA-256 | `splot-decode` raw output SHA-256 |
| --- | --- | --- |
| `syn-frame-sef-families-64x64.ivf` | `5dd105511461c6dc9fab962544196e07a0f0ed78623deb58fa121e8049f77d43` | `074c7ea9e44e30e5017ffcd197a7528acbdd8b45e79f66839bc28e504208aa5d` |
| `syn-tlayer2-dependent-10bit.ivf` | `dec55a496b7d7395aaa38ba52a5c9b1f830bc1df926372f96a478c6034526617` | `2dba95f537ff163df9ff77be59f12418e14dbaa338a86a3e47f57ef8a99cb6ec` |
| `syn-mlayer2-derived-sef-8bit.obu` | `0deddfdf288ede3b467bfabbc456a128a817520b2578a46f8e17d4f6de6a557e` | `bca7d45ad940d920c77414eea6516e243bd0ea98d58441a6de270fa1fb231033` |
| `syn-mlayer2-crossref-10bit.obu` | `5e9110a00ed5c7cba80dc11dbc8af196ce8a0533054745e9b9e21a43539fcc8b` | `22240aff68d5f8bcdd886248862456ebdc731b0a978520badece7509961774a3` |

[vectors]: https://github.com/splotlabs/splot/tree/6d5ada491438c6a26c2e792bf733ba18c3fb90a9/tests/conformance/vectors/valid
[manifest]: https://github.com/splotlabs/splot/blob/6d5ada491438c6a26c2e792bf733ba18c3fb90a9/tests/conformance/manifest.toml

## Native sample viewer

The sample tests also use the vectors below. The source commit is
`7a1ef0978e69b4a0d06a2c3c3af9c97f28d8c793` for the Splot vectors.
The tests check selected sample values from Splot's decoded native planes
(`splot-decode` / `splot-recon`). All hashes match across single-threaded
and multi-threaded Splot decodes.

| Bitstream | `splot-decode` native output SHA-256 |
| --- | --- |
| `syn-luma-palette2-row-mono-16x16-q0.ivf` | `418ecf79e4b2564419678cb25c28cbbf0259bf4602dd54f3e2868529d4df261d` |
| `syn-3frame-padded-filters-422-134x69-10bit-q150.ivf` | `88ed1eec0b69461416d840c759eaf37570b283d3c02ed18c482aa1a75a4f1a9f` |
| `syn-mrl-padded-444-67x67-10bit-q120.ivf` | `1d03e5c85f4542facb672568ae893e8c80194f322f9ccac111e128fccd1882c1` |
| `syn-2seq-crop-intra-64x64.obu` | `215d5e9d52a581a9ada3ba4d153016f2a65012661fc1e67289bd27e3ff74af0e` |
| `syn-3frame-filmgrain-inter-64x64-10bit.ivf` without grain | `5e4da3a2658836d7f15696188ecf895b16992d6fd033d30e4c62f579b81cdf89` |
| The same stream with grain | `e03fa2fe0bd341f21282ede12d527aea2066d00ab9603728a3acb31836f54b5b` |
| `syn-pq-420-10bit-64x64.ivf` | `d28d3ac800fa3af64ccbfba31bf7e38d16d871a3791ec57a8f4ab732723323a2` |

`syn-pq-420-10bit-64x64.ivf` is encoded with `splot-encode` (`ConstantQp { qp: 0 }`
lossless, preset 10, 30/1 fps, 10-bit `PixelFormat::Yuv420`,
`ContentDescription` with `color_primaries: 9`, `transfer_characteristics: 16`,
`matrix_coefficients: 9`, `full_range: false`) from a Studio-owned 64 × 64
10-bit source containing 4,096 Y samples of 433, 1,024 U samples of 520, and
1,024 V samples of 620. Its input SHA-256 is
`b99af71f611f72badb563b47da874b56da8ee18302d0566b30c2c1bfc50fff27`.

`syn-msdo-ops-random-access.obu` is from the Splot conformance corpus. It
carries extended layers 3 and 7 and declares global and local operating points.
Global set 0, point 1 selects six 64 × 64 pictures from extended layer 3. The
last exported picture's SHA-256 (last 6,144 raw bytes from `splot-decode`
selecting `OperatingPointSelection::Global { ops_id: 0, op_index: 1 }` with
film grain skipped) is
`4aaa603600b5c9c73dd0408845e59302b4e18974211eddb2ef3f203f459f1c44`.

## c19-native-scopes

The [scope tests](../../../src/picture/scopes/tests.rs) generate two rows of
monochrome samples without a seed. For depth D, the first row contains the
integers 0 through 2^D − 1. The second row reverses the order. The SHA-256
values for the two packed rows in little-endian 16-bit words are
`9376041edf4334487e46b27d1d827b8f3c154c88f427e000628c8fbce76c4a3c` (8-bit)
and `30a09c86825af0bb945f2f2acd20bcd86985a45374be06ad420960d5532ec9b6` (10-bit).
Each code occurs twice. Column x contains x and 2^D − 1 − x. There are 32 low
and 40 high samples at 8 bits, or 128 low and 166 high at 10 bits.

For 5 × 3 luma at 128, the 4:2:0 chroma rows are [15, 16, 241] and
[16, 240, 16]. Ignore stride padding. Expect one sample below 16 and one
above 240. The last column spans 16–241.

The worker also measures the PQ fixture above. The HLG variant in
[the worker test](../samples.rs) replaces byte 70 with
`64 08 20 21 01 00 00 00 00 80` in hex and updates the IVF frame size.
Its SHA-256 is `56245b5a0523854d02eac9b7e2079086b84b95e15766964c1d5bdee5a3735f31`.
The original source gives the expected Y code of 433 for both transfers.

For the [HDR metadata vector](../../inspect/fixtures/README.md#c19-hdr-metadata),
use the fourth output of the original multilayer stream. The metadata
insertions do not change the coded samples. AVM revision
`f99503b6fa8041aa1fefe374bd11169e9e0910a0` with
`avmdec --all-layers --rawvideo -o - syn-mlayer2-crossref-10bit.obu` gives
73728 bytes of 64 × 64 10-bit I420, SHA-256
`22240aff68d5f8bcdd886248862456ebdc731b0a978520badece7509961774a3`.
Read little-endian 16-bit Y at (38, 4), width 4 and height 5.

```text
932 946  825 801
940 952  811 793
946 954  801 788
951 952  797 785
815 798 1004  16
```

One code is below 64 and seven are above 940. The column extrema are
815–951, 798–954, 797–1004 and 16–801. Pack all 1024 bin counts as
little-endian u32 values, then the four min/max pairs as little-endian
u16 values. The SHA-256 is
`3faee86f77478493dc912532e80fb6c58d0abef2b58e1278a71002d9082f1ccf`.

## c18-coverage-gate

Run the inspection and export vectors from the repository root.

```sh
cargo test --locked -p studio-engine --test inspect --test worker c18_coverage_gate -- --nocapture
```

The [native sample tests](../../worker/export/coverage.rs) read
[the five AVM hash pairs](c18-oracle.json) offline. Each fixture name must
match one record. When refreshing the file, copy both hashes from the same
upstream record and verify the input bytes. Keep the upstream revisions
separate from the codec under test. Never derive the expected output from Studio.

Each result applies only to the named operation. The last hash on each line
identifies the Splot revision in the tested engine. A failed assertion fails
the test. A successful refusal means the operation is unsupported.

- **Native samples** use the project-owned PolyForm Noncommercial 1.0.0
  inputs above. The test compares the input and native output SHA-256 values
  with the same entry in the [Splot v0.15.0 decoder oracle](https://github.com/splotlabs/splot/blob/7812fb0215300689540cbefdada4aeb7bd1214c2/tests/conformance/decoder-oracle.toml).
  Its AVM revision is `457cd58681a747465661baccb1f32095bc5b7774`.
  The worker reopens Y4M outputs for the monochrome palette, two temporal
  layers, padded 4:2:2 filters and 4:4:4 prediction. The raw 8-bit 4:2:0
  case has four output pictures in three IVF records. A changed hash must
  fail. A missing oracle file or record stops this check with
  `supported-unverified`. The control test removes only a temporary copy.
- **Fixture generation** uses the [Splot recipes](https://github.com/splotlabs/splot/blob/7812fb0215300689540cbefdada4aeb7bd1214c2/tools/decoder-fixtures/generate.py).
  The palette recipe uses the AVM revision above. The padded 4:2:2 and
  4:4:4 recipes use `3efe9fa8edadf5d1cbbf92e02b4ac8c3582c1e03`.
  The [reference records](https://github.com/splotlabs/splot/blob/7812fb0215300689540cbefdada4aeb7bd1214c2/docs/LOCAL-REFERENCE-EVIDENCE.toml)
  give the temporal layer generator `a1ec4594d97028ebc34083ec8346616d697c2fc9`
  and the source of `sef-families-input`. The latter record identifies
  the decoder revisions but does not specify the encoder revision.
- **Inspection** checks the advertised framings. A new framing without a
  vector stops the test as `supported-unverified`. The [C02 inputs](../../inspect/fixtures/README.md#c02-cli-validation)
  give the byte limits. Remove the last byte in memory. The IVF record
  declares 29 payload bytes and has 28. The last Annex B length at offset
  1999 declares 34 bytes and has 33. Check the partial result and diagnostic.
  The complete Annex B stream has 11 OBUs. These checks cover structure
  and validation only.
- **Y4M export** must refuse the PQ clip and the two-sequence crop clip
  with `UnsupportedSource`. Neither case can publish a file. The
  reference records identify the two AVM frame units in `crop-input`.
- **Raw PQ export** checks native samples and color metadata against the
  local recipe above. The [fixture commit](https://github.com/splotlabs/splot-studio/commit/f18e507cbdca09801b4fead6dffa15616820ce10)
  pins Splot to `baca5c1b57203b002f78c7c8f7519ead2a5ae783`. The regression
  hash alone leaves independent decode evidence `supported-unverified`.

## c18-load

The full `cargo xtask ci` suite runs the 32 MiB workload by default.
The fast suite skips this test. Set `SPLOT_C18_LOAD=2048` for the
optional 2 GiB workload.

Run each size separately on the native target. Keep the revision, compiler,
OS version, CPU model and power settings with the test log. Use the same
profile for the app and engine. Allow at least 3 GiB of temporary space for
the large case.

```sh
git rev-parse HEAD
rustc -vV
export CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0 RUST_TEST_THREADS=1
cargo build --locked -p studio-engine
SPLOT_C18_LOAD=32 cargo test --locked -p studio-app --test compare_playback -- --nocapture
SPLOT_C18_LOAD=2048 cargo test --locked -p studio-app --test compare_playback -- --nocapture
```

The [compiled Slint test](../../../../studio-app/tests/compare_playback.rs)
uses a headless software window at 1320 × 840. It reopens the queue after
the 8-bit and 10-bit C05 marker tests. The
[generator](../../../../studio-app/tests/common/long_stream.rs) writes a
temporal delimiter and 32 or 2048 Annex B padding OBUs. Each payload has
1 MiB of zeros. The test checks the complete SHA-256 and the last row.
This workload measures structural indexing. The
[block fixtures](../../inspect/fixtures/README.md#block-records) exercise
a dense four-tile picture and a one-byte truncation of the horizontal
partition clip. These inputs and the generated streams use the project
licence, PolyForm Noncommercial 1.0.0.

Keep the `c18-load` JSON line only if the test passes. Times are in microseconds.

- Cold and warm times run from Open to the first draw with OBU counts,
  then from Open to the completed index and pending reads. Cold starts
  with an empty Studio cache. The OS file cache stays active. Warm verifies
  the source and holds the index open. Clearing must fail until close.
- During an encode of 4096 marker frames, the test starts another scan
  and sends 20 bursts of nine seeks each. The scan can finish during
  the bursts. Each time includes the draw of the final requested pair.
  The median and p95 use ranks 10 and 19. A separate scan checks cancellation
  at the first partial result. If the read finishes before cancellation,
  the test verifies the hash and retries once. Only a confirmed cancellation
  supplies a time. The test waits for the inspector to exit after close
  and checks that the cache is empty. The cold scan reopens the stream
  and checks the selection. Both original IVF hashes must stay unchanged.
- The sampler waits 200 ms between samples. Disk counts visible file lengths
  in the test directory, including media. It excludes unnamed files.
  Unix RSS includes the test process and its direct engine children.
  Shared pages can count twice. Samples can miss short peaks. Idle CPU
  covers the app process during one second of paused Compare activity.
  Its resolution depends on `ps`. A null measurement is unverified.
- Repeat on the same host to establish a baseline before setting tolerances.
  There is no elapsed-time pass threshold. Keep desktop GPU, native input
  and other platform runs separate from these software-renderer results.

## Block motion

The motion tests also use [the 8-bit transform fixture][motion-vector] from
Splot `8e08378f2bbb08213f2fc89685fe471c740e3cbf`. Its input SHA-256 is
`cd633dec894cf0c14ea2e32112208894b3b069dddb17f464cdd10166b74dda81`.

Block modes, leaf coordinates, motion vectors, and reference-slot retention
are verified via `splot-decode` (`block-evidence`).

The 8-bit fixture has a `NEWMV` leaf at `(64, 0)` in the coded OBU at byte
11269. Its base vector is column 12, row 4 in eighths of a luma sample.
List index 0 uses slot 0, which retains the picture coded at byte 72.

The existing 10-bit `syn-mlayer2-crossref-10bit.obu` has a `NEARMV` leaf at
`(0, 0)` in the coded OBU at byte 1370. Its two base components are zero.
In embedded layer 1, list index 0 uses slot 1. This slot retains the embedded
layer 0 picture coded at byte 776.

[motion-vector]: https://github.com/splotlabs/splot/blob/8e08378f2bbb08213f2fc89685fe471c740e3cbf/tests/conformance/vectors/valid/syn-4frame-dct-adst-tools-off-200x104.ivf
