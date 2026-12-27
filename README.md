<p align="center">
  <img src="./docs/assets/hero.svg" alt="splot studio — AV2. Encode it. Inspect it. Compare it." width="100%">
</p>

<p align="center">
  <b>The AV2 desktop workbench.</b><br>
  Encode, inspect and compare next-generation video in one native app.<br>
  Windows, macOS and Linux. Safe Rust and Slint. 100% local.
</p>

<p align="center">
  <a href="#encode-simply-or-deeply">Encode</a> ·
  <a href="#analyze-down-to-the-bit">Analyze</a> ·
  <a href="#compare-sample-for-sample">Compare</a> ·
  <a href="#experiment-and-keep-notes">Experiment</a> ·
  <a href="#automate-from-the-terminal">CLI</a> ·
  <a href="#build-from-source">Build</a> ·
  <a href="#where-it-stands">Status</a>
</p>

<p align="center">
  <a href="https://github.com/splotlabs/splot-studio/actions/workflows/ci.yml"><img alt="CI" src="https://github.com/splotlabs/splot-studio/actions/workflows/ci.yml/badge.svg"></a>
  <a href="https://av2.aomedia.org/v1.0.0/index.html"><img alt="AV2 spec v1.0.0" src="https://img.shields.io/badge/AV2%20spec-v1.0.0-blueviolet"></a>
  <a href="./LICENSE.md"><img alt="License: PolyForm Noncommercial 1.0.0" src="https://img.shields.io/badge/license-PolyForm%20Noncommercial-blue"></a>
</p>

---

## Three workspaces. One loop.

Built on the [Splot](https://github.com/splotlabs/splot) codec, Studio brings **Encode**, **Analyze** and **Compare** together in a single native desktop window with a shared **Jobs** queue. Heavy media and codec work runs in isolated worker processes so the interface stays responsive. Source files are never modified, and every output is verified before appearing on disk without ever overwriting an existing file.

## Encode. Simply or deeply.

Convert local video (`MP4`, `MOV`, `MKV`, `WebM`, `MPEG-TS`, `AVI`) and `Y4M` into video-only AV2 as `.ivf` or Annex B `.obu`, in 8-bit and 10-bit SDR. Pick **Quality** and **Priority**, press **Convert**, watch the live encoded preview (press and hold to compare with the original), or queue a batch that survives restarts.

| You want | Use |
| --- | --- |
| Control over every encoder knob | **Advanced** — change the common settings in place; open **All encoder options** to search every option by name or key, inspect effective values and origins, and edit per-frame contexts |
| Reusable configurations | **Custom presets** — save portable presets pinned to the codec revision and schema; import one in a single step and undo it |
| Reduce output dimensions | Set **Output size** in Advanced |
| Target bitrate with two passes | **Generate first pass** in Advanced, then **Encode with pass** on the completed analysis in Jobs |
| Visibility into encoder search | **Capture encoder decisions** in **All encoder options** — writes a [schema 2 `.splot-trace` sidecar](docs/TRACE_PAIR.md) of partition/mode trials and RDO costs without changing a single output byte |
| Fast A/B iteration | **Change Settings…** on any completed job — adjust them and convert the same source again; previous files stay untouched |

Non-video tracks (audio, subtitles, chapters) are inventoried upfront for explicit confirmation rather than dropped silently.

### Check a sample format

In **Encode**, open **Advanced** and then **Source details**. The format result
applies to the selected video track. Studio checks timing, dimensions and
encoder settings separately. In **Analyze**, open **Summary → Technical
details** for the displayed output. In **Compare**, read the sample
compatibility details for the pair.

| Operation | 8-bit and 10-bit monochrome, 4:2:0, 4:2:2 and 4:4:4 |
| --- | --- |
| Inspect and decode | Open AV2 in IVF or Annex B. Inspect syntax even if picture decoding fails. Read native samples on decoded outputs. Monochrome has only Y. |
| Preview | Select a native plane for an 8-bit diagnostic view. RGB preview needs a supported matrix and limited range. For AV2 with no color description, the viewer labels its assumption. An external reference needs an explicit range for RGB. |
| Export | Raw export preserves native planes and records the layout. Use raw for full range, declared color codes or chroma positions that the Y4M writer cannot retain. Y4M also requires compatible timing and picture metadata. |
| Compare | Pair two AV2 streams, a result and its source, or a reference and an AV2 stream. Match the geometry, depth, chroma and grain policy. Conflicting color or range declarations prevent subtraction. Studio lists missing declarations. |
| Measure | MSE and PSNR use aligned native samples. The peak is 255 or 1023, including for full range. Structural metrics require sufficient plane sizes. SDR VMAF models exclude PQ and HLG. |
| Encode | Use progressive SDR with square pixels and a constant frame rate. The range can be limited or unspecified. Full range, HDR, RGB input and extra alpha channels are unavailable. |

Before you import a raw reference, verify the packing and byte order
against the source. Use one byte per 8-bit sample. Store each 10-bit
sample in the low bits of a 16-bit little-endian word. Studio rejects
unsupported layout declarations and 10-bit sample values above 1023.
An incorrect declaration can still give valid but wrong values. For
example, Studio reads the bytes `00 01` as 256 in little-endian order.

The FFmpeg input reader can repack NV12 and P010LE to planar 4:2:0 at
the original depth.

[AV2 1.0, Table 6.3](https://av2.aomedia.org/v1.0.0/index.html) defines
only 8-bit and 10-bit samples. Studio refuses 12-bit input without
reducing the precision. An identity matrix declaration describes decoded
components. It does not enable RGB file input. HDR output and tone
mapping stay off. See the [native sample checks](tests/fixtures/c21-capabilities.md).

## Analyze. Down to the bit.

Open any AV2 `.ivf` or Annex B `.obu` stream read-only — directly from a finished encode or via **File > Open to Analyze** — and start inspecting while Studio indexes the rest of the file in the background.

| Inspect | What you see |
| --- | --- |
| **Structure & Syntax** | IVF records, OBUs, unparsed regions, exact byte/bit spans, layer declarations and decoder operating points |
| **Validation** | Native Splot conformance checks (when you open **Findings**, or batch `File > Validate Files…`), with rule IDs, byte offsets, field evidence and JSON/text reports |
| **Coding Tools** | Query observed block decisions, inspect matching pictures and symbols, and save file bytes and estimated costs with their coverage in [JSON](docs/CLI.md#query-coding-decisions) |
| **Frame Timeline** | Coded-order and output-order byte graphs, bitrates, quantizer origins, and one-click navigation linking frames, pictures and bytes |
| **Extraction preview** | [Check the complete range](#preview-and-export-a-range-for-one-output) for one direct output, including reference candidates and inherited timing |
| **Coded Buffer** | [Arrival, removal and output events](#inspect-the-coded-data-buffer) with exact times, bit counts and links to the source |
| **Pictures & Overlays** | RGB or native `Y`/`U`/`V` planes, integer zoom with exact sample readout, film-grain toggle, plus block, transform, motion-vector and reference-slot overlays |
| **Stages, Coefficients & Entropy** | Inspect and export [native stage samples](#export-native-stage-samples), compare stages in a linked view, read transform tables and replay entropy symbols with CDF cutoffs |
| **Encoder Decisions** | Explore a verified `.splot-trace` across frame codings, superblocks and block trials, linked directly to the coded bytes |
| **Decoded Export** | Export a stream, range or frame to Y4M or raw planes (with JSON layout metadata), or write `splot-dfh-sha256-v1` frame hashes |
| **Decode Benchmark** | Time repeated decoding in memory and save a local JSON report without media or file paths |

### Browse frames without seeking

In **Analyze → Inspect**, drag the filmstrip slider or scroll over the thumbnails
to browse other frames. Click a thumbnail to show that frame, or choose **Current**
to return the strip to the frame on screen.

Studio reuses thumbnails from indexing and playback during the current session.
It stores them in a temporary directory and removes it on normal shutdown.
After a crash, temporary files may remain. The next launch starts with a fresh cache.

### Zoom into a picture

In **Analyze → Inspect** or a **Compare** view with a shared sample grid, choose **Select**.
Click to inspect a sample or block. Drag a rectangle to see its size in source samples,
then release to zoom in. Press **Esc** while dragging to cancel.

A ring marks the selected pixel. **Summary → Pixel** shows its position, its RGB
values on screen and its decoded YUV codes. To select another pixel, enter X and Y
and press **Enter**. The copy button copies the position and all values.

Double-click the picture to switch between **Fit** and **1:1**. Hold **Ctrl** and
scroll to zoom at the pointer. When zoomed in, hold **Ctrl** and drag to pan.
The inspector also offers **Zoom to Pixel** or **Zoom to Block** for a selection.

### Inspect HDR metadata

1. Select an OBU in **Analyze**. Open **Inspect → Layers**.
2. Check the color primaries, transfer (including PQ or HLG), matrix and range.
   For the selected temporal layer, check content light and mastering display
   separately. Each record shows the state at the end of the temporal unit.
3. Select **Show OBU at byte …** to inspect a declaration in Syntax. Check its
   layer, lifetime and inheritance. An **Unresolved** declaration does not
   establish an effective value. An unspecified bound has no numeric value.
4. Select **Show Metadata Findings** to see validator results for the whole
   stream. Check the reported coverage. Select a finding to go to its source.

These values come from the bitstream. Studio does not measure screen brightness,
render calibrated HDR or accept HDR input for Encode.

### Measure native codes

1. Pause on an output in **Analyze → Inspect**. Select **Y**, **U** or **V**.
   For PQ or HLG, select **Y luma** when RGB is unavailable. The picture
   label identifies the diagnostic view. The gray image has 8-bit precision.
   HDR output and tone mapping are off. The readout and Scopes retain the
   native depth. For streams with an RGB preview, Scopes measures Y in RGB view.
2. Open the **Scopes** tab of the inspector. Check the output number. The
   displayed picture and the selected OBU can belong to different temporal
   units.
3. Studio measures the part of the picture in view. To measure a smaller area,
   zoom in or drag a box on the picture. Select **Whole Picture** to measure
   all of the plane at each zoom.
4. Check the output and measured rectangle. The top left sample is (0, 0).
   Open **About these values** to check the layer, transfer and grain setting.
   To stop a measurement, select **Stop** in the top bar or **Cancel** in
   **Jobs**. Select **Measure Again** to start it again.
5. Point to the first plot for the exact count of a code. Point to the second
   plot for the lowest and highest code of a picture column. The arrow keys
   move through the plots too. The plots group adjacent codes or columns.

Each measurement covers every sample in one region of one decoded output.
It does not establish coverage of the stream. Studio uses one bin per native
code. It counts values strictly below and above the inclusive nominal range.
For example, limited-range 10-bit Y uses 64–940. An unknown range has no
range counts. Values outside the range alone do not prove clipping.
Transfer codes identify declarations only. Scopes do not calculate luminance.

Below the plots, check the HDR declarations for the displayed layer at
the end of its showing temporal unit. The **Layers** tab has the OBU that
requested display. If Studio cannot verify the metadata,
the declarations are unavailable. This includes a repeated picture whose
temporal layer differs from the display OBU. You can still measure its
native codes. An absent declaration means that Studio checked the unit
and found no applicable value.

### Measure decoder time

1. Open a stream in **Analyze → Inspect → Summary**. Select **Benchmark…**.
2. Check the sample depth and chroma layout. Select a whole stream or an inclusive output range. The form counts from 1. The JSON indices start at 0.
3. Set 1–64 decoder threads and 3–31 timed runs. Select the film grain policy. To include SHA-256 work in each run, select **Hash samples during timed runs**.
4. To record task times, select **Measure decoder stages**. This adds six hash passes.
5. Choose a new JSON destination. For multiple inputs, choose a folder. Check **Jobs** for the selected interval's median, 95th percentile and median absolute deviation (MAD). Stop a running job in **Jobs**.

Studio reads and verifies up to 64 MiB per stream once. It uses the default operating point, all output layers and a frame delay of one. Each pass starts a new decoder. The warmup and final verification passes hash the selected native samples. A null run releases pictures and checks the output count. A hash run also checks the digest. The report includes CPU and build details when available. It contains no media.

Each run records nanoseconds. The selected interval starts after decoder setup or after release of the last prerequisite picture. It ends after release of the last selected picture. It includes memory input handling, decoder calls and output work. The report gives the time inside decoder calls and the time spent hashing and releasing pictures separately. The pass total also includes setup, earlier outputs, hash finalization and teardown. Reading the source, writing the report and updating the display are outside the timed passes.

Parallel work can cross output boundaries. A short interval can show a large timing variation. Compare runs with the same input hash, range, sample hash, settings, hardware and build policy. Record concurrent activity and thermal conditions separately. The benchmark does not change affinity or priority. A five-minute cooperative limit applies per job. A stopped or incomplete job gives no complete timing summary.

**Stage measurements** use the same memory input, output range, decoder policy and build. Studio runs three pairs with recording off/on, on/off and off/on. Each pass must match the warmup sample hash. The version 2 JSON report gives the median difference (on minus off), P95 and MAD for whole passes with SHA-256. These times include decoder setup and teardown. They exclude report retrieval and aggregation. A negative difference can result from run variation. The original timed runs keep their selected sink and have recording off.

A stage row identifies the temporal unit and the coded OBU byte offset within that unit. The recording includes prerequisite frames and can include work beyond the final selected output. Studio marks range attribution as partial even if the decoder drains. A serial walk groups parsing and reconstruction. Split tasks follow the decoder scheduler. Inclusive nanoseconds include waits and can overlap. Covered nanoseconds count overlapping intervals once within each group. Do not add group totals to estimate elapsed time. Studio does not request hardware counters or assign time to individual blocks.

Each capture retains up to 131,072 calls and 4,096 detail rows. Check the capture status, drain flag, dropped calls and calls without rows. Stage totals include retained calls without rows. A complete benchmark can have partial stage data. The event capacity in bytes covers recorder storage only.

**Review a benchmark in Jobs**

1. Select **Results…** on a completed benchmark. Studio checks the JSON file against the byte count and SHA-256 saved with the job. Keep the report at its original location. Use **Show in Folder** to find the file.
2. In **Runs**, select another completed benchmark to compare selected wall times. The change is the second median minus the first. Studio checks the source, native output, range, decoder policy, sink, run count, stage settings, host, backend and engine build. Studio refuses a comparison when the CPU or engine identity is unknown. Use **Setup** to inspect the policy.
3. In **Tasks**, check the coverage. Studio lists up to ten groups from the first recorded pass in order of inclusive time. Totals include all retained calls in that pass. Select **Analyze** to verify the report and source again and select the coded OBU. A task can serve more than one output.
4. Use **Back to Jobs** or press Escape to return to the list. Stopping a report check leaves the job and files intact.

Benchmark jobs require queue version 34. Stage measurements require version 35. A completed benchmark with a report digest requires version 36. A saved view or comparison of one embedded layer requires version 37. Older jobs retain their summary and folder link. Repeat those jobs to enable **Results…**. Before you return to an older build, finish or cancel unsupported jobs. Clear their temporary files and remove their rows. Wait for a successful queue save. Older builds cannot restore a queue with a newer version.

### Preview and export a range for one output

1. Select a picture in **Analyze**. Open **Inspect → Refs → Save as a small clip** and select **Preview extraction**.
2. Check the picture number and the source and range indices. Picture numbers start at 1. Indices and byte offsets start at 0.
3. Use **Previous** and **Next** to inspect the retained units. The last unit contains the requested output.

Studio keeps all units from the verified independent start for reference state and metadata. A reference candidate can supply samples to a block. This list cannot prove which samples the block uses.

The preview supports direct outputs on layer 0 with the default operating point and no film grain. It requires a complete source hash. The limits are 64 MiB per file, 4,096 units per replay and 128 units per retained range. The preview writes no file.

4. Select **Export clip…**. Check the source hash prefix, format and range.
5. The clip can contain earlier pictures and confidential metadata. To include them, select **Include Media…**. Choose a new file in a private folder.
6. Check **Jobs** for the result. Studio saves both files locally. It never uploads them or replaces an existing file.

Use a folder that only you control. Other users with access can read temporary files even if you cancel. Studio requests mode `0600` on Unix. It does not remove inherited permissions. If Studio cannot save the recovery record, it stops before writing the clip.

Studio keeps the source format (IVF or Annex B) and the original IVF timestamps. It checks the source hash and range again, validates both streams and compares the native target samples and output context. Validation errors stop the export. Studio does not repair malformed input.

For `clip.ivf`, the file `clip.ivf.mapping.json` contains the source and clip hashes, codec revision, decode settings, timing, validation results and unit locations. The `requested` flag identifies the target. Other units supply context. Studio writes the mapping first. If the clip cannot be published, **Jobs** identifies the partial export.

**Completed** means that Studio verified the contents before publication and published both files in sequence. Another process can change or remove either file. Before you use the pair, compare the clip's SHA-256 with `extract.sha256` in the trusted mapping.

Finish clip exports before you update Studio. If the codec changes, preview the range again. Clip jobs require queue journal version 32. Before you switch to an earlier build, finish or cancel these jobs, clear their temporary files and remove their rows in **Jobs**. Let Studio save the queue.

### Save a smaller failing case

1. Open **Analyze → Findings**. The validation starts by itself. Select an error with a file offset. Use complete validation without external context.
2. For a sample mismatch instead, scan for the first difference in **Compare** without film grain. Open the differing AV2 picture in **Analyze**. Open **Inspect → Refs → Save as a small clip** and select **Preview extraction**.
3. Select **Find smaller case**. Check the retained unit indices, size and result. **Stop search** discards the preview.
4. Select **Save case…**. Check the failure and range. Select **Include Media…** only if you can disclose earlier pictures and metadata. Choose a new name in a private folder.
5. Check **Jobs**. Compare the saved stream's SHA-256 with `mapping.digest.sha256` in the trusted `.mapping.json` file.

The preview writes no files. Jobs repeats the search before writing. The clip protections above also apply to these files. Each search checks up to 16 candidates per pass, twice, with a 60-second limit. The source limit is 64 MiB. The mapping limit is 1 MiB. The search stops at the first repeatable match. A smaller case can exist.

**Malformed case** retains every unit through the error and can retain later units. Only the IVF packet count can change in this prefix. The same validator error must recur at the same location. Additional errors can occur. Keep the malformed label when you use the file.

**Mismatch case** uses one independent range. Studio checks the original comparison again and verifies the mapped native sample against the unchanged other input. Keep that input for replay. The case does not identify a root cause.

The mapping records the source and result hashes, codec, predicate, range, checks and limits. Unit indices start at zero. Subtract `mapping.first` from each retained source index to get the case index. The local queue stores the input paths.

Any case row requires journal version 33 or later for the **whole Jobs queue**. A build that cannot read the journal version cannot restore jobs or clean up their temporary files. It leaves the journal intact and disables saving.

Before you switch to a build without case support, finish or cancel all case jobs. Use **Jobs** to clear their temporary files and remove all case rows, including interrupted jobs. Wait for Studio to save the queue successfully. If saving fails, keep using a compatible build until you can save the queue without case rows.

### Inspect the coded-data buffer

1. Open **Analyze → Statistics → Coded Buffer**. The check starts by itself. Select **Inputs** to check the clock, delays and model assumptions.
2. Select the graph. Use Left and Right to select events. Use Page Up and Page Down to change pages.
3. Select **Peak** to find the first maximum in the current clock epoch. Check the table for overflow or underflow.
4. Select **Timing** to inspect `br_time`. The button gives the OBU header byte. Studio selects the field when the syntax trace includes its location.
5. Select **Back** to return to the event. **Picture** uses the verified frame timeline.

Each bar shows the bits before an event. The line shows the bits after it. The horizontal axis follows event order. Events at the same time have separate rows. A new clock epoch starts at zero.

The AV2 v1.0.0 Annex E model uses signaled stream timing for one whole extended layer with immediate output and a constant picture interval. Group sizes include Annex B length prefixes and exclude IVF headers. A strict underflow stops the epoch. Missing timing and unsupported operating points have no graph. The schedule alone cannot establish conformance.

For a batch, select **File → Validate Files… → Check the coded-data buffer**.
Choose the files. In **Jobs**, check each file for the first underflow or
overflow and any missing coverage. Export the JSON or text report for the
ordered events, source offsets and clock inputs. The [terminal check](docs/CLI.md#check-the-coded-data-buffer)
uses the same model.

### Compare entropy traces

1. In **Analyze**, pause the picture. Select a coding block or a transform in the picture overlay.
2. Open **Entropy**. Studio lists every symbol of the block. For one transform of it, select **Read Selected Transform**.
3. Select **Save Trace**. Choose a new local JSON file. Studio checks the source and saves all captured symbols, including rows hidden by filters.
4. To check a second observation, select **Compare Trace** and choose its JSON file. Use **Show Difference** to return to the first differing operation after you inspect other rows.
5. Use **Copy Capture** or **Investigation → Report** to share the result. Keep the trace file to repeat the comparison.

The trace holds up to 65,536 operations and 64 MiB. It includes a whole-source
SHA-256 digest and no media path. Studio checks the source again before it
accepts a comparison. The digest cannot establish who recorded the trace.
Use the same codec, schema, operating point, coded frame, tile, owner and
capture boundary. If a scope has more symbols than one trace holds, use
**Read Next Symbols** to reach the same starting ordinal and state. Traces of
earlier versions hold up to 96 operations. A trace that starts at a later
symbol of its block does not match the capture of the whole block.

Studio pairs operations in order by ordinal, transform, coding kind, syntax,
context, bypass width and CDF size. It stops at a different path. The first
observed difference applies only to the common part of the two captures.
It does not establish a cause. The comparison excludes implementation
registers and estimated costs. The tile cursor cannot identify the bytes of
an individual operation.

### Explain this pixel

1. Pause the picture in **Analyze**. Select a pixel. You can also open a first difference or a selected comparison region in Analyze.
2. Select **Explain This Pixel**. Studio starts at luma reconstruction or chroma CCSO for the coded frame. The reference stage precedes display grain.
3. Choose a recorded read or another stage at the same coordinate. Select **Follow**. An input link checks the observed value against the parent operation. A reference read ends at the recorded list, slot and coordinates.
4. Use **Back** and **Forward** to visit up to 16 previous steps. Select **Back to Samples** to change the two stages. Studio shows B − A only for compatible samples.

**Investigation** can bookmark the operation or export the displayed values and arithmetic. A transform report includes the selected coefficient row. The HTML report can reopen the operation. Relink the source and select **Operation**. Studio checks the source, version, build marker, protocol and codec before it requests a fresh observation. If neither development build records a commit, Studio cannot verify build identity. The report retains the original text if a check fails. If only the Studio build or protocol differs, use **Element** to visit the verified byte.

An operation bookmark requires journal format 28 and investigation format 14. Older versions of Studio leave the newer journal untouched and disable automatic saving for the session.

A complete operation can be part of a partial chain. A first difference does not identify its cause.

### Explain a prediction

1. In **Analyze**, select a picture and open **Inspect → Stages**. Studio reads the area around the selected block. For another plane or the whole plane, open **Choose another area** and select **View Plane**.
2. Select **Prediction** in A. Click the image or enter native X and Y coordinates and select **Read**.
3. Select **Explain Prediction**. Use **Back to Samples** to return to the same location.

The inspector shows the recorded prediction before residual addition. A single-edge DC prediction uses the left or upper edge with equal weights. Horizontal subpixel motion uses one unscaled reference. The list index and slot identify the reference at the selected coded frame. Motion uses eighths of a luma sample. Tap positions use the selected plane. Repeated coordinates show edge extension.

Each operation ID gives the coded byte, plane, column, row and branch within the selected source, codec and operating point. The reference can include padding outside the visible picture. To scroll through the reads, press Tab to focus the details. Use Page Up, Page Down, Home or End.

The formulas give the AV2 integer precision and rounding. Splot supplies the result. Studio verifies it against the selected stage sample. Other prediction families and missing operands have no derivation. **Stop** cancels the observation.

### Explain a decoded residual

1. In **Analyze**, select a picture and open **Inspect → Stages**. Studio reads the Y plane around the selected block. For the whole plane, open **Choose another area** and select **View Plane**.
2. Select **Decoded residual** in A. Click a sample or enter its native X and Y coordinates and select **Read**.
3. Select **Explain Residual**. For a DCT, select a coefficient row to inspect its horizontal inputs. Use **Back to Samples** to return.

The button uses the first available operation in A, then B. The residual is the signed decoder output before prediction addition. It cannot tell you the original source error. A skipped residual shows zero and the skipped region.

For a primary luma DCT, each entry gives the zero-based scan position, local (column, row), decoded level, dequantized value D and horizontal weight H. EOB counts positions in scan order, including zeros. The second list shows the clipped horizontal results and the vertical weights V for the selected sample. The formulas show the order of scaling, rounding and clipping. The decoder supplies both passes.

Capture supports lossy DCT × DCT blocks with each side from 4 to 32. Chroma, cross-component and secondary transforms, quantization matrices, DPCM and upsampling have no residual derivation. **Stop** discards unfinished work.

### Explain reconstruction and cross-component sample offset (CCSO)

1. In **Analyze**, select a picture and open **Inspect → Stages**. Studio reads the area around the selected block. For another plane or the whole plane, open **Choose another area** and select **View Plane**.
2. Select **Pre-filter reconstruction** for Y or **CCSO** for Y, U or V in A.
3. Select a sample. Select **Explain Sum** or **Explain CCSO**.

**Explain Sum** shows the prediction and signed residual before loop filters. A skipped residual leaves the prediction unchanged. For an addition, the inspector shows the sum and the recorded result after clipping to the native range.

**Explain CCSO** shows the local decision before restoration. An active plane can contain a disabled unit. An applied filter can leave the sample unchanged. The edge classifier reads deblocked Y before CDEF, even for chroma. The destination input comes from the CDEF boundary. Each lookup shows the two classes, band, table index and scaled offset. The addition uses native integers without rounding.

These stages precede the final reference and presentation grain. Select those stages separately to compare their samples. Studio cannot explain chroma reconstruction, band-only CCSO or other filter families. Missing inputs leave the operation unavailable. Select **Stop** to cancel or **Back to Samples** to return.

### Export native stage samples

1. In **Analyze**, select a picture and open **Inspect → Stages → Choose another area**. Select a plane.
2. Select **View Plane** for the full plane. For a smaller region, enter X, Y, width and height in plane samples and select **View Region**.
3. Choose a stage for A or B. Select **Export A…** or **Export B…** and choose a new file in a private folder.

Studio writes the source digest and native samples to a temporary file in that folder. Other users with access can read the data before verification, even if you cancel the export. Studio requests mode `0600` on Unix. It does not change the folder's access rules or remove inherited permissions on macOS or Windows.

The export includes the entire selected region of one plane. Zoom, gain, pan and difference mode affect only the view. Each tile requires a new decode of the frame and its dependencies. Use **Jobs** to follow or cancel the export. Studio verifies the complete source and all tiles before it publishes the file. It refuses missing samples and existing destinations. The limits are 65,536 tiles and 8 GiB of cumulative decoder input per export, including read-ahead. For a late frame, select a smaller region if the repeated decodes exceed this limit.

The first line of a `.stage` file is a UTF-8 JSON object with schema `splot-stage-v1`, followed by one LF byte. It identifies the source by length and SHA-256, the codec revision, coded frame, layers, operating point, stage, grain policy, plane extent and requested region. No source path is included.

Read the binary records from left to right, then top to bottom, starting at the region origin. Tiles are 32 × 32 samples. The last column and row stop at the region edge. Each record starts with one status byte (`0` for skipped, `1` for applied). The actual samples follow in row order without padding. Each sample is a little-endian 32-bit signed integer in native units. Residuals can be negative. Other samples retain their unsigned 8-bit or 10-bit range. Check the tile and sample counts and require exactly `payload_bytes` after the LF.

Finish stage exports before you update Studio. Each queued stage job requires its original codec revision. If the codec changes, capture the stage again in **Analyze** and start a new export. Retrying the saved job keeps its original revision.

Each stage job requires queue journal version 26. Earlier versions of Studio leave the entire newer journal untouched. Before you switch back, finish or cancel all stage jobs, clear their temporary files and remove their rows in **Jobs**. Let Studio save the queue.

## Compare. Sample for sample.

Pair a converted file with its verified source (**Compare with Source**), or open any two AV2 streams side by side at a chosen operating point. Studio verifies sample-domain compatibility, frame alignment and recorded setting differences without hidden scaling, cropping, bit-depth changes or color conversion.

- **Independent reference** — choose **Import Reference…** on side A and an AV2 stream on side B. Select Y4M or raw planes and declare whether the reference contains film grain. For raw planes, paste the layout supplied by the producer. These examples show the [8-bit layout](tests/fixtures/c01-reference-layout/layout-8bit.json) and the [10-bit little-endian layout](tests/fixtures/c01-reference-layout/layout-10bit.json). Y4M provides exact timestamps when its stream header declares a positive frame rate. A missing `F` tag or `F0:0` leaves timestamps unavailable. Studio accepts metadata tags such as `XNOTE` in stream headers and frame headers in progressive Y4M files. Each frame must use the timing and sample layout declared in the stream header. For raw planes without timing, set `frame_rate` to `null` in the layout. Choose **Assumed index offset** when you know how the outputs correspond.
- **Synchronized views** — play or step through aligned outputs as A or B, side by side, with a wipe or as native-plane differences. All views share the same position, zoom and sample selection. A difference is always B − A. In the signed view, a pixel lighter than mid grey means that B is larger. Picture and frame numbers start at 1. A value named index starts at 0, in files and in the command line output.
- **PQ and HLG** — select **Y plane** or **Difference**. The picture is an 8-bit diagnostic view. HDR output and tone mapping are off. **Read Sample** keeps the original codes. The [comparison checks](./docs/HDR_DISPLAY.md#compare-native-samples) explain which scores apply and how to repeat the test.
- **Verified scan in the engine** — scan two AV2 streams, an AV2 stream and an imported YUV or Y4M reference, or an encode and its native Y4M source. Compare and measure also work with container encode sources. Import a YUV or Y4M reference to use the verified scan with an encode from a container source.
- **Exact PSNR & MSE** — **Measure** computes per-plane and combined MSE and PSNR from summed squared error across matched frames (peak `255` for 8-bit, `1023` for 10-bit), plotted per frame and exportable to JSON or CSV.
- **SSIM and MS-SSIM** measure structural similarity on native 8-bit or 10-bit planes. Select a metric before you measure. The graph links each point to the aligned outputs. JSON and CSV reports include the metric policy, coverage and per-plane scores. Each plane needs at least 11 × 11 samples for SSIM or 176 × 176 for five-scale MS-SSIM.
- **AV2 evidence** — pause on a comparison row. Choose a sequence, coded or showing header and select **Inspect**. Use **Previous** and **Next** to read the observed fields. A moved field has the same value and provenance at a different location. Partial evidence cannot establish equality.
- **Blocks and transforms** — choose a sample in the picture and select **Blocks** or **Transforms**. Inspect up to 64 × 64 luma samples from that point. Select **Sample only** if the record limit stops the capture. The picture outlines the selected overlap. **Locate** selects its first sample. **Cells** reads a compatible pair of transforms on demand. A reference slot belongs to its own frame.
- **Follow evidence** — select **Syntax A** or **Syntax B** to open the field byte or OBU header. Use **Picture A** or **Picture B** to open the actual output. **Back to Compare** keeps the selected row. Save an investigation to repeat the inspection after Studio verifies both streams. A report from Compare includes the selected observation and links to the byte on A, or B for an output on B only. Export from Analyze to include a selected finding or sample and its optional crop.
- **First difference** — select **Find First Difference** to scan the matched outputs. Studio shows the first differing native sample and the coverage. Select **Open B in Analyze** to inspect the owning block when block evidence is available. Use **Back to Compare** to return to the same view. Save the verified result with an investigation or export it in the investigation report.
- **One-click handoff** — jump from either side of any frame straight to **Open Output N in Analyze** or **Change Settings…**.

For raw planes exported by Studio, copy the `compare_layout` object from the end of the JSON report into **Raw layout (JSON)**. Select the film grain variant recorded in the report's `grain` field. Studio includes the object when one layout can describe all exported outputs. If the object has no clock, use **Assumed index offset** when you know how the outputs correspond.

Select **Play** or press **P** with the picture in focus. Press **P** again to pause and inspect exact samples.
Use Left or Right to step. Use the scrubber to seek. In A or B view, **Space** switches sides.
In the other views, **Space** plays or pauses.

Studio waits for both mapped outputs. If a pair is late, Studio can skip both outputs together.
With an unmatched output, the side views show only the available picture. Difference stops before the gap.
Studio shows when it assumes 30 fps for missing timing. This affects playback only.
Playback skips do not change native measurements or indicate decoder throughput.

## Experiment. And keep notes.

- **Experiment** (`Ctrl+E`) — run a bounded matrix of up to 4 rate factors × 3 speed presets (up to 12 trials) on one verified source. Choose PSNR, SSIM or MS-SSIM before you queue the trials. Studio checks free space, encodes one trial at a time, and plots size against quality for complete, comparable results.
- **[BD-rate](docs/BD_RATE.md)** compares two series of four PSNR measurements. Open an output in Compare or Analyze. Export both series to JSON or CSV. Reopen the JSON report in Investigation or check it with the CLI.
- **Investigation** — bookmark exact stream elements (verified by file SHA-256, byte offset, frame and block), keep notes, and save your open documents, timeline and comparison state in a reference file. The file contains no media.

### Share evidence offline

1. Select **Investigation → Report**. Check file names, hashes, notes and evidence in the preview. Studio omits media paths. In notes, a slash or backslash can hide the rest of the line. Check for other private text.
2. Select **Save Text** or **Save HTML**. Both omit pictures by default. To include one picture region, pause a picture in Analyze and read a sample before you open Report. Select the crop for this HTML export only. The crop shows up to 32 × 32 rendered RGB8 pixels. The report lists the native value, display policy and crop hash separately.
3. To return to evidence, select **Investigation → Open** and choose the HTML file. Select **Relink** to choose a local stream if necessary. For a finding, run **Validate** in Analyze. Select **Element**, **Finding** or **Sample** in Investigation. Studio checks the source length, SHA-256 and codec revision before navigation. It reads samples again. Report notes stay separate from your notes.

To save a measurement, keep the measured picture and plane selected.
After a complete source scan, the report lists the HDR declarations,
region, policy, counts and extrema. HTML reports with measurements use
schema 3. They store checksums in place of the graph data. Select
**Repeat Scopes** after opening the report. Studio verifies the stream
and codec, measures the region again and checks the HDR record, all
histogram bins and each column's extrema. The graphs require the source.

Only the selected Analyze stream can supply navigation links. A checksum detects accidental changes. It cannot prove who made the report. Open untrusted reports in Studio. Studio does not display HTML or fetch media from a report.

## Automate. From the terminal.

`splot-studio-engine` runs the exact same preflighted, verified job pipeline from the command line. It accepts `--crf`, `--preset`, `--output`, `--stream`, `--acknowledge-omissions`, and repeated typed `--option KEY JSON` overrides:

```sh
splot-studio-engine encode input.y4m output.ivf
splot-studio-engine encode clip.mp4 clip.obu --output obu --crf 28 --preset 8 --acknowledge-omissions
splot-studio-engine encode input.y4m half.ivf --option resize_denominator 16 --option preset.rdoq false
```

For terminal workflows, see the [analysis and validation guide](docs/CLI.md)
and the [comparison, measurement and regression guide](docs/cli-metrics.md).
Use the [CI example](./examples/cli/README.md) to save validation and regression
reports and open them in Studio.

## Software updates

Source builds and unsigned test archives do not use managed updates.
Stable Windows Setup files have no Authenticode signature. Stable macOS installers have no
Developer ID signature or notarization. The installed Mac app has an ad-hoc signature.
Verify the download against the published SHA-256 checksums before opening it.
Windows or macOS can show a security warning. Studio verifies Ed25519-signed update metadata
and the update package digest before handing an in-app update to the installer.

In a supported, writable managed installation, open **Help → Software Updates…**.
The panel shows the installed version, update status and download progress.
On macOS, compare the package SHA-256 with the value in the release's `SHA256SUMS.txt`.
Open the verified package in Installer. If Gatekeeper blocks it, open **System Settings →
Privacy & Security** and select **Open Anyway** for that package. Installer puts Studio in
`~/Applications`. Open that copy for in-app updates. If an administrator
used `sudo installer` with an explicit `-target /` to install a system-wide copy,
install the verified package in Installer for your account. Keep your per-user
Studio data folder to retain your settings and queue.
On Linux, Studio must identify the running AppImage before it can update it.
If Studio cannot identify it in FUSE mode, launch it with
`APPIMAGE_EXTRACT_AND_RUN=1 ./splot-studio-linux-x86_64.AppImage`.
You can still process media when updates are unavailable.

- Automatic checks and downloads are on by default. Studio checks after startup when a check is due.
  It waits for active media work to finish before it starts a download.
- Clear **Check for and download updates automatically** to stop automatic checks and downloads.
  This also prevents automatic installation on exit. Select **Check for Updates** to check manually
  and prepare a verified update. The preference persists across restarts.
- Select **Defer** to stay on the installed version. A manual check can select the same release
  again. Automatic checks can select a newer release.
- Select **Restart to Update** when Studio shows that the update is ready. Close open dialogs and
  finish active work first. With automatic updates on, a normal exit can install a ready update
  if Studio is idle. Studio does not restart on a timer or apply an update at startup.
  Before it starts the installer, Studio saves its session and stops idle workers.
  Pending jobs stay in the queue and wait for you to continue them.

Media processing is local. The updater uses HTTPS to check the Studio release on GitHub and
fetch signed update information and a verified package from GitHub release assets.
The updater sends no telemetry, media, filenames or local file paths.
If a check fails or the network is unavailable, you can still use the installed version.
See the [0.1.0 release notes](./docs/release/RELEASE-NOTES-0.1.0.md#managed-installation)
for migration, repair and removal.

## Build. From source.

You need [rustup](https://rustup.rs) (`rust-toolchain.toml` pins Rust `1.100.0`), `ffmpeg` and `ffprobe` on `PATH` during development for non-Y4M containers and tests (packages ship an audited LGPL build; see [`native/ffmpeg/README.md`](./native/ffmpeg/README.md)), and on Linux `pkg-config` plus Fontconfig development headers (`libfontconfig-dev` on Debian/Ubuntu).

```sh
git clone https://github.com/splotlabs/splot-studio && cd splot-studio
cargo xtask doctor          # check toolchain and native prerequisites
cargo xtask run --release   # build app and matching engine, then launch
```

Use Python 3.11 or later for the checks.

```sh
cargo xtask ci --fast       # fmt, SPDX & crate-boundary checks, clippy, unit tests
cargo xtask ci              # full CI gate
cargo xtask package --smoke # unsigned test archive in target/package/
```

Use the [display probe](./docs/HDR_DISPLAY.md) to check a monitor and the
Slint texture import path. The probe does not enable HDR output.

Pull requests run the fast Studio gate and the CLI investigation example in
parallel on Linux. Changes to Cargo dependencies, the Rust toolchain, or Cargo
configuration also run the Linux archive smoke test. The gate
jobs have a 30-minute limit, and the archive smoke test has a 20-minute limit.
After a merge to `main` and before publication, CI runs the full Studio gate,
package checks, and installed-update tests on Linux, Windows, and macOS.

Use `cargo xtask run` rather than `cargo run -p studio-app` so the GUI and worker engine stay on the same build and protocol. The workspace comprises `studio-app` (Slint desktop UI), `studio-ui` (the compiled `.slint` files), `studio-engine` (process-isolated worker, preview, inspect and CLI), and `studio-domain` (shared types and job policy). Contributor and agent rules live in [`AGENTS.md`](./AGENTS.md).

> **System and CPU requirements.** The engine needs an **x86-64-v3** processor with AVX2 on 64-bit Linux and Windows 10 or 11. The macOS package needs macOS 15 or later and Apple silicon. See [system requirements](./docs/release/RELEASE-NOTES-0.1.0.md#system-requirements) for details.

## Where it stands.

Version `0.1.0` is pre-alpha. The stable release workflow publishes installers and
updates after the prepublication checks pass. Find any published installers on
[GitHub Releases](https://github.com/splotlabs/splot-studio/releases). See the
[0.1.0 release notes](./docs/release/RELEASE-NOTES-0.1.0.md) for install instructions and
limitations, [#30](https://github.com/splotlabs/splot-studio/issues/30) for release evidence,
and [#33](https://github.com/splotlabs/splot-studio/issues/33) for the workbench roadmap.

- **Speed:** Encoding is slow today — the codec is young and moves fast.
- **Encode inputs:** Progressive, constant-frame-rate, limited-range 8-bit and 10-bit SDR with square pixels. Studio refuses VFR, interlaced video, HDR (PQ, HLG, Dolby Vision), full-range, RGB/alpha, rotation/crop metadata, encrypted streams and network/playlist URLs.
- **Current gaps:** Container output with audio ([#12](https://github.com/splotlabs/splot-studio/issues/12)), VMAF, target file size, mid-encode pause, and background conversion after closing the window.

The [stable release procedure](./docs/release/PUBLISHING.md) covers managed
installers and updates. Studio processes local media offline. Managed builds
can contact GitHub to check for and download updates.

## License.

Source-available, not open source. Original project material is licensed under the [PolyForm Noncommercial License 1.0.0](./LICENSE.md). Uses outside that license, which includes typical commercial deployments, need a separate written license from Bartosz Tomczyk (bartekplus@gmail.com). SplotLabs and splot are project names he uses, not a separate company. Third-party components keep their own licenses; see [`THIRD-PARTY-NOTICES.md`](./THIRD-PARTY-NOTICES.md) (a commercial license for Splot Studio does not cover them). Splot Studio uses Slint under the Slint Royalty-free License 2.0. How contributions to Splot Studio are licensed does not change that, or the license of FFmpeg or any other dependency.

## Contributing.

Read the [contribution policy](https://github.com/splotlabs/.github/blob/main/CONTRIBUTING.md) first. Other people's contributions are licensed by their authors under the unmodified MIT No Attribution License (MIT-0), through the [SplotLabs Contribution Terms](https://github.com/splotlabs/.github/blob/main/CLA.md). You keep your copyright. MIT-0 lets everyone who receives your contribution reuse it, including commercially. It covers only your own original material. The rest of Splot Studio, including the file you edit, keeps its license.

A contribution is merged only after each rights holder's acceptance of the approved terms is recorded. This link, a ticked box in a pull request and a green CI run are not that acceptance.
