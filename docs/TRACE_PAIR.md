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
energy penalty. Pairing does not subtract costs.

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

## c14-trace-pair

Run `cargo test --locked -p studio-engine --test inspect trace::pair` and
`cargo test --locked -p studio-engine --lib inspect::trace`. The real inspect
process reads two IVF encodes made with Splot v0.9.0
(`4ef84379cfdfb2388ad42973e0adfdd86470f740`). Only CRF changes from 22 to 44.
Both use preset 9 and capture every kind on frame 0, with a 131,072-event
limit and a 64 MiB event budget.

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
| 8 | (0, 0) 32×32 | 1065 → 1157 | D67 → DC |
| 8 | (0, 32) 32×32 | 1068 → 1160 | Same candidate |
| 10 | (16, 0) 8×16 | 2270 → 2070 | Smooth vertical → D45 |
| 10 | (48, 0) 8×8 | 2286 → 2078 | Same candidate |
| 10 | (32, 0) 16×16 | 2283 → 2076 and 2081 | 16×8 at y = 0 and y = 8 |

A separate six-frame test uses a 16 kbit/s constant rate and 100 ms of
buffer to exercise recoding. The single-trace tests also check committed
nodes against decoded blocks and compare traced and untraced output bytes.
