# Pair encoder traces

**Capture encoder decisions** writes a schema 2 `.splot-trace` file next to the
encoded output. The option is off by default. A capture requires a SHA-256
digest of the full input file. This adds one source read. A final pass reuses
the digest it already verified. Tracing does not change the encoded bytes.
On Windows, a program with write or delete access can prevent a verified
capture. If the file still permits ordinary reading, Studio finishes the
encode without a trace and reports the sharing conflict.

Older versions of Studio that read only schema 1 cannot open a schema 2
trace. Studio still opens schema 1 files for single-trace inspection.
The single-trace source check uses size and modification time when available.
Verified pairing requires native Y4M. This reader decodes the same open file
that Studio hashes. FFmpeg opens a path independently. Its captures remain
available for individual inspection.

To compare runs, capture both with the same build. A digest calculated later
cannot establish the contents of the original source at encode time.

A search can select a mode without comparing several candidates. For
natural content, presets 6 to 10 record no mode trials. The trace contains
only the trials that the encoder recorded. Check the event counts before you
compare costs.

## Compare two jobs or trials

1. Enable **Capture encoder decisions** for a native Y4M input.
2. Encode twice or queue two trials in **Experiment**. Wait for both results.
3. In **Jobs** or **Experiment**, select **Set trace A** for the first run.
4. Select **Compare as B** for the second run.
5. Select a frame, a superblock and an event. Use **Previous** or **Next**
   to inspect other matches at the same node.

The inspector checks both captures before it shows the comparison.
**Swap** changes the side you browse and the direction of the differences.
If a filter hides the selected event, restore the filter to see that event
and its match again. The event index belongs to the original capture.

For a block match, **Final A** and **Final B** identify the committed leaves
at the top left sample of the common area in the selected tree. Each leaf
has its own position and size. An absent leaf provides no evidence of a
final decision. A trial can win a local search and still have a different
final block.

Select **Analyze A** or **Analyze B** to inspect the bytes of that output
frame. The byte position identifies the frame. The trace gives the block
position within that frame. Select **Back to A/B** to check the files
again and return to the same decision. **Compare** opens the two outputs.

The report includes the capture limits, source and output digests, requested
settings and available measurements for the same source and output.
The quantities from the search are estimates. A decision difference alone
cannot explain a change in measured quality.

## Keep a comparison

Studio keeps one pair with the investigation. A new verified selection
replaces the previous one. Close the inspector and save the investigation.
The file includes local paths, the requested settings, the file identities
and your position in the comparison. Keep the sources, outputs and adjacent
trace files. The investigation contains no copy of their bytes.

Open the investigation and select **Verify and open A/B**. Studio checks
the files and the build before it reads the selected event and match again.
If verification fails, the notes stay available. **Remove pair** removes
the link and keeps the files.

An investigation with a pair uses format 16. The corresponding queue journal
uses format 30. Older versions of Studio cannot read these formats. Saving
without a pair retains the earlier format required by the other data.

## Inspection protocol

Send `TracePair` to the inspect process with two job associations and the
ordered `record_digest` values from their job reports. Keep these records
separate from the files under test. Each digest covers the sidecar header,
manifest, tables and events. This checks consistency with the job record.
It cannot authenticate a replacement of both the job record and its files.

The engine verifies each output digest and each source digest. It checks the
job settings, stream, effective preprocessing, engine name and version,
codec revision, option schema, trace schema and cost schema. The source format,
clock, reader and output frame count must agree. Pairing requires
two complete captures with overlapping frame and luma regions. Resized
encodes lack a direct mapping to source samples and are excluded. Both runs
must use the current engine and codec. Cost schema 1 records estimated rates
in units of 1/256 bit and a Q16 multiplier. Distortion can include a luma
energy penalty.

Use the returned pair ID and side with `TracePairRead`. Browse a single side
with an existing trace query. For a match, specify a local event index, a
zero-based first result and a count from 1 to 8. The reply includes the total.
Each side retains at most 131,072 events. The output index holds only packets
named by the capture. Closing the inspect input stops the work. A new
association clears the old one even on failure. A change to a source, output
or sidecar invalidates the pair. Windows prevents writes to the open files.

- Match committed frames by source display index, presentation timestamp and
  sample depth. Keep the attempt number, packet and byte range on each side.
  A replaced coding has no output bytes or corresponding winner.
- Match superblocks, partition searches and committed split nodes within
  their own event kind by tree and complete coded luma rectangle. Mode trials
  also require the same stage and plane set. Multiple candidates at a node
  are separate observations. Event numbers and tile numbers are local.
- Match committed leaves by tree and positive overlap on the source grid.
  Keep both coded rectangles. Clip the intersection to the picture and both capture regions.
- A missing observation within scope is unmatched. A frame, kind or region
  outside capture coverage is unavailable. Neither result identifies the
  reason for an encoder decision.

## Read differences

Each match gives the change from the selected side to the other side.
Select A for B minus A. The window always shows B minus A. The sign and decimal magnitude preserve the full
range of the recorded values. Each hit retains the original event and its
local index. A block match includes the overlap with the selection.
A frame match has no spatial rectangle and returns `overlap` as `None`.

- Compare the recorded fields of the candidate or partition. A mode
  trial decides only the fields for its plane set. A selected trial won
  one comparison. Only a committed node identifies a final choice.
- A stopped partition or a discarded ranked mode was pruned. An explicit
  margin, early exit or breakout record means the shape was not tried.
  Keep the original outcome for the reason. A missing outcome is unknown.
- Read the estimated rate in 1/256 bit, distortion in squared sample units,
  lambda in Q16 squared sample units per bit and total cost in Q24 squared
  sample units. A deadzone estimate is approximate. The count of incompatible
  modes excludes other stages and plane sets from the matches.
  Different or uncertain `preset.psy_rd` percentages prevent cost and
  lambda comparisons. If a cost is absent, its change is unavailable.
  Studio uses the recorded totals. It does not recompute a winner.
- Read the measured bits, most bits allowed, base quantizer and recode count
  changes for the two committed codings. A change of the limit requires a
  value on both sides. Use `History` for one side and display index, with a
  zero-based first attempt and a count from 1 to 8. The coding page gives
  the total attempts for that frame. Zero means no capture. Each row has
  its own frame event index. A replaced attempt has no output byte range.

## c14-trace-pair

Build the engine with `cargo build --locked -p studio-engine`. Run
`cargo test --locked -p studio-app --test decisions` with the same profile
to check the inspector and the links to the outputs.

Run `cargo test --locked -p studio-engine --test inspect trace::pair` and
`cargo test --locked -p studio-engine --lib inspect::trace`. The real inspect
process reads two IVF encodes. With Splot v0.17.0
(`9fc0bb127c3c8840ee2779c77d1b93afef2e6b31`), use preset 9 and the
[still frame settings](../crates/studio-engine/tests/inspect/fixtures/c14-trace-still.json).
These settings make the search compare and record several candidates.
Only CRF changes from 22 to 44. Capture every kind on frame 0, with a
131,072-event limit and a 64 MiB event budget.

The Studio test generator in `crates/studio-engine/tests/common/mod.rs` uses
the repository licence. It needs no external media or random seed. Generate
one progressive 64×64 Y4M frame at 30000/1001 fps, square pixels, 4:2:0,
planar Y, U, V. For plane index p from 0 to 2, the sample at (x, y) is
`(37*x + 11*y + 101*p) mod 2^depth`. Store 10-bit samples in little-endian
16-bit words.

| Y4M tag | Bytes | Source SHA-256 |
| --- | ---: | --- |
| 420 | 6193 | `b0b26bd730ea742d5006c24213ad05fe15b2549bd0a079fec7f14205f592a963` |
| 420p10 | 12340 | `537a95849383bd81445cf32f4a70951249044121a180215e9a2e5a8c08155204` |

Expected luma winners come from the individual Splot captures. The tests
locate each side independently. The indices below identify the observed
events for this revision. They are never keys across runs.

| Depth | Luma region | CRF 22 → 44 | Expected decision |
| --- | --- | --- | --- |
| 8 | (0, 0) 32×32 | 879 → 920 | D67 → DC |
| 8 | (0, 32) 32×32 | 882 → 923 | Same candidate |
| 10 | (56, 0) 8×8 | 1569 → 1237 | Vertical → DC |
| 10 | (48, 0) 8×8 | 1566 → 1236 | Same candidate |
| 10 | (0, 0) 16×32 | 1548 and 1555 → 1229 | 16×16 at y = 0 and y = 16 → 16×32 |

The individual traces also give these luma deadzone observations.
The D67 trial changes from selected to rejected. The columns give the
differences from CRF 22 to CRF 44. Both energy penalties are zero.

| Depth | Region | Events | Rate | Distortion | Lambda Q16 | Total Q24 | Measured frame bits |
| --- | --- | --- | ---: | ---: | ---: | ---: | ---: |
| 8 | (24, 32) 8×8 | 404 → 423 | −55866 | +41274 | +72247607 | +1877859697079 | −23808 |
| 10 | (0, 8) 8×8 | 39 → 40 | −536 | +19839 | +1155961710 | +3959819642614 | −7240 |

Both searches reject D67 at (48, 16) 8×16 for 8-bit input (298 → 312)
and vertical prediction at (0, 8) 16×8 for 10-bit input (35 → 36).
For a vertical partition of the 16×64 node at (48, 0) in 8-bit (847 → 888)
and the 16×32 node at (16, 0) in 10-bit (236 → 195), the first search stops at
the bound. The second skips the shape because of early exit.

The `clip` generator in `crates/studio-engine/src/inspect/trace/tests.rs`
uses the repository licence and seed `0x2545f491`. It generates six
64×64 progressive Y4M frames at 30 fps with the same plane layout.
Use preset 8 with the [motion settings](../crates/studio-engine/tests/inspect/fixtures/c14-trace-motion.json)
for both encodes. Compare CRF 30 with a constant rate of 16 kbit/s, 100 ms of
buffer and 50 ms of initial fill. Read display frame 5 in the rate-controlled
capture. Only the last attempt has output bytes.

| Depth | Source SHA-256 | Quantizer index and measured bits in attempt order |
| --- | --- | --- |
| 8 | `a8094d58617867c9856fe02de3d205bec3f06ec03891c1bc121c30a1a6ded1c6` | (167, 3032), (190, 552) |
| 10 | `4b93a245fef8d49ee869e8e40db2957210ce03de3653e14dd085af2fc619aef6` | (217, 2896), (238, 560) |

With one frame from this generator, change only `preset.psy_rd` from
0 to 37. The matching modes retain their outcomes and report incompatible
costs. The single-trace tests also check committed nodes against decoded
blocks and compare traced and untraced output bytes.
