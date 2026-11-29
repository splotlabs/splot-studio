<p align="center">
  <img src="./docs/assets/hero.svg" alt="splot studio — The AV2 encoder workbench." width="100%">
</p>

<p align="center">
  <b>Native Rust AV2 encoder workbench.</b><br>
  Slint UI. Local processing.
</p>

A native desktop workbench for encoding video to AV2, built on the
[Splot](https://github.com/splotlabs/splot) codec. Rust and [Slint](https://slint.dev), for
Windows, macOS and Linux. Processing is local; there is no web or browser target.

## Status

Version 0.1.0, unsigned test builds only; nothing is released yet. Encoding is slow: the
codec is young.

**What it does**

- Converts ordinary local video files (MP4, MOV, MKV, WebM, MPEG-TS, AVI) and Y4M to
  video-only AV2, as IVF or an Annex B `.obu` stream. 8-bit and 10-bit SDR.
- One compact window, the Encode workspace: pick Quality and Priority, press Convert, watch
  real progress, cancel. Several files queue up, and the list survives restarts and crashes.
- Advanced lets you search encoder settings by name or option key. It shows each
  effective value and its origin. You can edit individual frame contexts, preview
  a base preset change, undo edits, and return to Simple with your overrides intact.
- Save a custom preset from Advanced. Import shows the changes before you apply them.
  A preset records the codec revision, schema, and portable settings. Source paths,
  crop coordinates, explicit tile dimensions, and first-pass statistics stay local.
- For two-pass variable bitrate (VBR), select a source, set the bitrate in Advanced,
  and choose Generate first pass. In Jobs, choose Encode with pass on the completed
  analysis. The engine checks the source content, stream, encoder settings, and frame
  costs before it opens the output.
- In Jobs, Clone settings checks the source of a job and restores its captured request
  to the editable draft. The source then waits in the list as a new file, so you can
  change a setting and press Convert. Studio checks the settings again for that source
  before it encodes. Re-encode checks the source and current encoder policy, shows
  changes for review, and writes to a new destination. Both actions leave the old job
  and its file as they are. A completed conversion in Jobs also has **Open in Analyze**
  and **Compare with Source**. The converted file in Encode has the same four actions.
- Preview: the real encoded picture while converting, press and hold to compare with the
  original, scrubbing and playback of source and result.
- Every result is verified, then published without ever replacing an existing file. Source
  files are never modified.
- The Analyze workspace (File > Open to Analyze, or Open in Analyze on a converted file)
  reads AV2 IVF and Annex B files without changing them: a navigator of IVF records, OBUs and
  regions that did not parse, the selected element's envelope and header properties with
  their exact offsets, and its bytes. The Syntax view shows fields and bit spans that
  Splot can observe. In Findings, Validate runs the native checks on the current stream.
  Select a finding to inspect its location and field evidence where available. The report
  shows the scope of the checks and indicates partial coverage or a truncated report. Use the type and
  layer filters, Back and Forward, go to offset, and copy to navigate. A cancelled read
  keeps what it read. The open documents, their selection
  and filters, and the workspace are restored at the next start, after each file is checked
  again: a file that changed or is missing is said so, and nothing about it is shown until
  you read it again or locate it.
- The Compare workspace pairs two inputs. On a converted file, **Compare with Source**
  pairs the result with the source that its job read. Studio checks the size and
  modification time of the source, and the SHA-256 and picture count of the result. It
  does not hash the source. For a conversion of an older version of Studio, which
  recorded only the size of its file, Studio checks the size and says so. You can also choose two AV2 files. Studio decodes each stream once.
  Compare and Jobs show how much of the stream Studio has read, and **Close Comparison**
  or Cancel in Jobs stops the read. When a stream declares more than one decoder operating
  point, its side offers them. Another operating point reads that side again. Measurements
  and the saved row of the old operating point do not apply to the new one. A result keeps
  its encode job at each operating point: Studio checks its picture count only at the stream
  default, and the frame order of the job aligns its pictures only when the count is that of
  the job. A result of an older version of Studio keeps its job only at the stream default,
  because only the size and that picture count identify its file. At another operating point
  it is an independent stream with no settings, and its pair with the source cannot be made.
  **Compare with Source** on the shown result checks the pair at its operating
  point. While Studio checks or reads the files, you cannot choose an operating point. A saved
  operating point that the stream does not declare can always go back to the stream default. After the read, Studio
  shows whether sample values can be compared without a conversion, how the pictures of
  the two sides align, and which recorded encoder settings differ. Studio does not crop,
  scale, change bit depth or convert colour. Pictures align by the frame order of the
  encode job or by exact timestamps. When neither is available, you enter an index
  offset, and Studio shows it as your assumption. Settings come from the encode jobs
  in the list. Studio does not infer settings or a source from a stream. The pair and
  its policy are restored at the next start, after Studio reads both files again.
- **Measure** in Compare decodes both sides and measures each matched pair of pictures:
  the squared error of the code values, the mean squared error (MSE) and PSNR, for each
  plane and for all planes. The peak is 255 for 8-bit and 1023 for 10-bit samples. The
  value for more than one picture comes from the summed error. It is not a mean of PSNR
  values. Studio shows the pairs in a graph and a table, and says what the values cover:
  pictures without a match are not measured, and a stopped measurement is a partial
  result. A row of the table or a point of the graph shows its pair in the picture views.
  **Export JSON** and **Export CSV** save the policy, the coverage and all values.
  A report names files, not folders. A changed file, film grain policy or alignment
  drops the measurement. A stop also checks the digest of each stream, so the values
  before the stop are values of the compared files. Studio reads the rest of each file
  for this check, and the metrics section and Jobs say so while it reads. When the
  engine process ends during a measurement, Studio cannot check the files. Then it
  keeps no value of that measurement and says so. Studio does not measure SSIM or VMAF. Studio keeps the identity, the coverage and the summed error of the last ended
  measurement, not its rows. When you pair another result, Studio keeps the ended
  measurement of the pair before, at most 8 pairs, and shows it again when you return
  to that pair. After a restart or an open of an investigation, Compare shows saved
  values only while the files, the codec, the film grain policy and the alignment are
  the same. When the picture views find that a file changed, the measurement and the
  pictures do not apply until Studio reads the files again: a new pair, or a check with
  **Compare with Source** that finds the files as Studio read them.
- Compare shows the pictures of the pair. One selected row of the alignment gives the
  picture of each side: side A or side B, both side by side, a wipe, or the exact sample
  differences of one plane. All views share the row, the zoom and the position. A row
  that has a picture of one side only shows that side and says so. Studio computes a
  difference only when the sample values can be compared, from the decoded samples at
  their own bit depth. The display amplification of a difference changes the picture,
  not the values. A selected sample shows the exact value of each side and the
  difference. When the two sides have different picture sizes or chroma layouts, Studio
  scales each picture to fit and offers no wipe, zoom, sample or difference. Compare
  steps through the rows. It does not play them. The next start and an investigation
  file keep the selected row. Studio selects it again only when both files read again
  with the same identity. They also keep the picture view: the view, the shown side,
  the wipe position, the difference display, the surface, the zoom and the position.
  When the sample values of the pair cannot be compared now, a saved difference view
  opens as side A or B and Compare says so. A step in the picture views selects the row
  of the same pair in the metrics table.
- Each side of a comparison has **Open Output N in Analyze**, **Clone settings** and
  **Re-encode**. Open in Analyze shows that stream in Analyze and selects output N of
  the selected row. Studio uses an open document of the file and its timeline. When the
  document has no timeline, Studio builds it first. A document that was read from other
  bytes than Compare read is read again first. Studio selects nothing when the file
  changed after Compare read it. Compare keeps its pair, row and measurement, so the
  Compare workspace shows them again when you return. Clone settings and Re-encode use
  the encode job that published the file. An action that is not available is disabled,
  and the side says why: for example, side A is the source, an encode runs, or the job
  is not in the list. **Compare with Source** on a result that Compare already shows
  reads both files again to check them. When they did not change, the pair keeps its
  policy, row and measurement. When a file changed, the comparison fails and says which
  side changed. Cancel of the check in Jobs stops only the check. The pair keeps its row
  and measurement, and Compare says that Studio did not check the files again.
- **Open in Analyze** in Jobs uses the open document of the file, also a document that
  you opened as a file, when Studio read all of that file and its content is the
  result's. Open in Analyze shows a file as the converted result only when it is the
  file that the conversion wrote: the engine checks its size, modification time and file
  identity before it reads the file, and Studio checks its SHA-256 after the read. A file
  that was changed or replaced, also by a file of the same size, is refused with the
  reason.
- In Advanced, with **Expert** on, **Capture encoder decisions** asks the next
  conversions for a decision trace. It is off by default. You select the frames, an
  optional region, the kinds of events and two limits. The encoder then records what its
  search tried and selected for those frames: partition trials, mode trials with their
  estimated rate, distortion and cost, the blocks that the output codes, and each coding
  of a frame with its measured size. The output file has the same bytes with and without
  a trace. Studio writes the trace to `<output>.splot-trace` next to the output and does
  not replace a file there. The first event that does not fit a limit stops the capture,
  and the summary says that the trace is partial. If Studio cannot write the trace, the
  conversion still completes and the result says that there is no trace file. The result
  of a converted file shows the scope, status, event counts, size and identity of its
  trace. **Verify Trace** reads the trace file, the output and the source again. It
  attaches the trace only when the file names this output (by its SHA-256 digest), these
  settings and this codec revision, and the source has the recorded size and modification
  time. Studio does not compare the content of the source.
- **Explore Decisions** opens the Encoder Decisions inspector of a verified trace. It
  lists the frame codings with their quantizer, measured bits and recodes, the
  superblock searches of the selected coding, and the block events of the selected
  superblock: partition trials, mode trials and committed nodes. Each list says how
  many rows it has. A filter hides rows and changes no recorded value. Rates and costs
  are estimates of the search. A deadzone-stage cost is not compared with a full-stage
  cost. A value that the encoder did not record shows as not recorded. In Analyze,
  **Encoder Decisions** under the decoder overlay shows the recorded decisions of the
  selected block. Studio links the block to the trace only through the bytes of its
  frame and its exact block identity. **Show Bytes in Analyze** selects the bytes of a
  coding. **Bookmark** adds the decision to the investigation. **Copy** (or Ctrl+C in a
  list) copies a text explanation of the selection with its provenance, and **Export…**
  writes it to a new file. The text names files by name only.
- **Investigation** in the toolbar (or File > Investigation…) keeps notes and bookmarks.
  A bookmark names an element of a stream by the SHA-256 of the file and a byte offset.
  It also names the output picture when the timeline selected one, and the decoder
  block or transform that you selected in the picture. **Go to** selects that block again
  only when the codec revision is the same. Otherwise it selects the frame that holds
  the block and says why. **Save…** writes a new investigation file with the open
  documents and their selection, details tab, operating point, film grain policy,
  surface and zoom, the timeline panel and its table, the comparison with its policy,
  selected row and picture view, the notes, the bookmarks, the last quality
  measurement and the experiment. The file names your media
  files. It does not contain them. **Open…** reads
  an investigation file. It replaces the documents, the comparison, the notes and the
  bookmarks. The queue and its jobs do not change. Studio reads each media file again
  before it shows the file. A saved selection and a
  bookmark apply only to a file with the same content. A file name is not proof. Studio
  looks for a moved file only in the folder of the investigation file. For a missing
  file, use **Locate…**. When a file changed, your notes stay and its bookmarks cannot
  be used. **Report…** writes a text report. The report names each file by its file
  name only and includes no media. It says what Studio verified in this session, which
  files are missing or changed, and which analysis was not computed. For the quality
  measurement it gives the range, the coverage, the scope and the aggregate, and says if
  the measurement is complete, partial, in progress, interrupted or no longer applies.
- **Experiment** in the toolbar (or File > Experiment…, `Ctrl+E`) encodes the selected
  checked source with a small matrix: up to 4 rate factors and up to 3 speed presets,
  so at most 12 trials. Before you queue it, the panel shows the number of trials, the
  output names and an upper storage estimate with its basis. It also shows the free
  space of the output folder, as Studio reads it on another thread when the panel
  opens or the folder changes. When the estimate is larger than the free space, the
  panel shows a warning. When Studio cannot read the free space, the panel says so.
  Neither blocks Queue, because the estimate is an upper bound and the free space can
  change. Each trial is an ordinary
  job in the list: it has the preflight, the verification and the safe publication of
  every encode, and its output gets a name that no file uses. Studio runs one trial at
  a time. When no encode runs, Studio measures each completed output against the
  source, as Compare does. The table shows the status, size, PSNR, coverage and timing
  of each trial. Failed, cancelled, lost and interrupted trials stay with their status.
  Studio ranks a trial only when its measurement is complete and comparable with the
  other ranked trials, and says why for the others. You can order the ranked trials by
  size or PSNR. The plot shows only the ranked trials. Times are one run on your
  computer. Studio does not rank trials by time. **Stop Experiment** stops the running
  trial and removes the trials that wait. The completed trials stay. **Open in
  Compare** pairs the selected output with its source at its pair with the largest
  error, **Open in Analyze** shows that output, and **Clone Settings** copies the
  settings of the trial into Encode. The experiment does not change. The journal and
  an investigation file keep the experiment with its results. Open asks first when no
  file holds an ended experiment. When the source file changes, the panel says that the
  results and the ranking are about the old source.
- You can inspect indexed rows, syntax, and bytes while Studio reads the rest of the
  file. Jobs shows the scan and lets you cancel it. If a seek reaches the end of
  the verified prefix, wait for more data and repeat the seek.
- Studio can reuse a complete structural index after it checks the source content.
  Use **Clear Index Cache** in Analyze to remove saved indexes. Opening the file again
  builds a new index when no valid copy exists. If an open document uses a saved
  index, close that document before you clear the cache.
- Select an OBU and open **Layers** to inspect the layer declarations and metadata for
  its position. Studio distinguishes global scope from numbered layers. When native
  effective metadata is available, Studio shows its origin and inheritance. Use
  **Show OBU** to open the source syntax. Declared profile, tier, and level describe
  the stream. Use **Findings** to see what the validator checked.
- The layer filter controls which navigator rows are visible. Use **Request Point**
  on an operating-point declaration to change the playback request. Studio reports
  whether a picture arrived for that request or why playback refused it. Use
  **Use Stream Default** to return to the default playback policy. Build the timeline
  again after a policy change. It uses the new operating-point request.
- Use **File > Validate Files…** to validate several local IVF or Annex B files. The default
  policy treats errors as failures. Strict policy also treats warnings as failures and
  preserves their warning severity. You can supply local Annex B sequence headers and
  operating point sets for streams that require external context.
- Jobs lists conversions, stream reads, validations, decoded exports, and the read of a
  comparison. Stop Validation
  Batch stops the current file and cancels files still waiting. Completed reports stay available until you
  remove them or close Studio. The session holds at most 32 validation jobs.
- In Analyze, play a supported AV2 document, step through decoded pictures, or seek to
  an output number. The picture links to the bytes that coded or displayed it. A backward
  seek can require decoding from the start of the stream. You can cancel the seek.
  When timing is unavailable, playback uses a labeled 30 fps assumption.
  A decode error leaves the navigator, syntax, and bytes available.
- In Analyze, select **Show Frame Timeline** and then **Build Timeline**. You can
  inspect the indexed rows during the scan. The timeline shows the available
  range and its verification status.
  Use **Coded order** to include frames with no output. Use **Output order** to
  inspect displayed pictures. A cancelled scan shows the retained rows with
  partial coverage.
- Use **Zoom In**, **Zoom Out**, **Previous Range**, and **Next Range** to change
  the view. A bar covers one row or a range of rows. Select a range bar to inspect
  that range. Bars show the largest byte count. Marks show the mean and minimum.
  Use **Show Table** to read the exact values and select a row with the keyboard.
  With focus on the graph, use Left and Right to step between rows. Enter a
  zero-based coded or output index in **Go**. When the output clock is valid,
  you can also enter an exact time in seconds, such as `1/30`.
- Selecting a row opens the linked OBU and its bytes. A row with an output also
  selects its picture. Use **Syntax** to inspect the selected OBU or **Findings**
  to inspect linked validation findings. **Back** and **Forward** restore the
  linked selection. The row shows available native base quantizer values and
  identifies them as signaled, derived, or inherited. These values apply to the
  frame header or its references. Block quantizer averages require block evidence.
- To inspect a coded frame, select it in the timeline or OBU list. Open **Blocks**
  and select **Inspect**. Studio decodes the frame and any earlier frames it needs.
  The table shows the tile, partition tree, coded and visible rectangles, prediction
  mode, segment ID, and block quantizer index where available. The capture status
  shows whether a limit stopped collection.
- Open **Stages** for a coded frame. Choose a plane and enter a zero-based
  column and row. Select **Capture** to read up to 32 × 32 samples from that
  region. Studio may decode earlier frames. **Use Block Origin** copies the
  selected block's visible origin to the luma fields. Select **Capture Film
  Grain** before capture to include grain on a direct display output.
- Choose two captured stages. Read the exact values at a coordinate or select
  a sample in either picture. Use **Signed B − A** or **Absolute |B − A|**
  when the samples share their units and geometry. Display gain, zoom and pan
  change the pictures only. A stage can be skipped, unsupported or uncaptured.
  The decoder rounds residuals before it adds them with clipping. Grain
  presentation uses a direct display output and has its own sample values.
  Grain can leave individual planes unchanged. Filter status applies to the
  intersecting stripes and can include bypassed samples.
- Coded byte counts include the frame OBU and its continuation OBUs. Output byte
  counts assign each display OBU once. File accounting separates OBU bytes,
  framing, and unclassified bytes. The output bitrate uses the range's timestamp
  window, which ends at the next output timestamp. If the clock or end timestamp
  is unavailable, Studio gives the reason. Use **Copy Statistics** or **Save
  Statistics…** for exact values in the displayed range.

- Select a coded frame and open **References** to inspect its input and refreshed buffer
  slots. Use **Follow** on an available frame-level reference candidate. **Back** and
  **Forward** restore the inspection. Studio replays the source to obtain this state.
  The first indexed output appears when a verified timeline supplies that link.
- Inspect a decoded picture in RGB or select an available Y, U, or V plane. Fit shows the whole
  picture. Use integer zoom to inspect individual samples. Select a sample with the pointer
  or enter its coordinates to read and copy its exact integer value. The viewer shows
  plane dimensions, bit depth, and available color and chroma information. The grain control
  selects which decoded samples the viewer shows. Native planes remain available for
  sample inspection when the viewer cannot display the signaled colors in RGB.
- Pause on a decoded picture and choose a decoder overlay. Select a region in
  the picture or the list to inspect its geometry and decoder facts. Use the
  overlay plane control to distinguish overlapping luma and chroma trees.
  If a capture reaches its limit, zoom in or select a point to read more.
- Choose the **Transforms** overlay and select a transform. Select **Read
  Coefficients** to capture the selected plane and transform. The table shows
  signed quantized levels and dequantized values before inverse transforms.
  Use the arrow keys to inspect values, or use **Copy Coefficients** and
  **Save Coefficients…** for an exact, versioned JSON report. The report
  identifies the coded frame, block, component basis, grid and scan order.
- Select a coding block to inspect its prediction and motion. Studio shows
  signaled vector differences and resolved base vectors in eighths of a luma
  sample. **Show motion** displays available vectors and outlines.
  **Read references** locates coded pictures in the input slots. **Preview**
  uses the indexed output when available. **Follow** opens the coded
  reference, and **Back** restores the selected block and viewer position.
- Select a coding block or transform in the picture overlay. Open **Entropy**.
  Select **Read Symbols** or **Read Selected Transform** to start a bounded decoder replay.
  Search the captured table or filter by coding operation. Select a row to see available
  syntax, context and pre-read CDF cutoffs. Use **Read Owning Transform** when the
  symbol has an exact owner. **Read Parent Block** returns to the coding block.
  One replay shows at most 96 symbols. When a scope has more, **Read Next Symbols**
  replaces them with the next part, and **Read Symbols** reads from the start again.
  The cost summary shows estimated bits, separates joint U/V reads from transform costs,
  and lists the exact tile payload size in bytes. **Copy Capture** includes the source
  identity, codec revision and capture coverage.
- In Analyze, use **Export Decoded Video** for a stream or range, **Export Frame** for
  the displayed output, or **Frame Hashes** for a report. A frame export keeps the
  displayed layer and grain policy. Jobs writes only the selected outputs, even
  when the decoder must read earlier pictures first.
- Y4M stores native samples with a constant frame rate. For a source with unknown
  timing, enter a rate to use for the export. Use raw planes for variable timing
  or picture metadata that Y4M cannot represent. The companion JSON file describes
  the plane layout and timing. Ten-bit raw samples
  occupy little-endian 16-bit words. Frame Hashes uses Splot's pre-grain
  `splot-dfh-sha256-v1` contract to compare decoded sample bytes.
- Jobs reports each published file. If part of a batch fails, the completed files
  stay on disk. Choose an unused destination before retrying a collision.
- Open a validation result in Analyze to inspect its findings without running validation
  again. From Jobs, export the complete retained report as JSON or plain text. The report
  records scope, interruptions, and omitted findings. When validation runs, the report
  includes the SHA-256 digest and the number of source bytes the validator read. A stopped
  validation may hash only a prefix. Studio attaches findings in Analyze only when both
  workers can verify the full source. Reports omit absolute paths. Completed checks cannot
  certify AV2 conformance.

**Inputs that Encode refuses**

Variable frame rate, interlaced, HDR (PQ, HLG, Dolby Vision), full range, non-square pixels,
rotation or cropping, RGB or alpha, encrypted streams, network and playlist inputs.

**What it does not do yet**

- Playback in Compare, and more of
  Analyze. The approved direction is one AV2 workbench with three workspaces (Encode,
  Analyze and Compare) and shared Jobs; see the
  [roadmap](https://github.com/splotlabs/splot-studio/issues/33).
- Audio, subtitles and chapters are not carried over; the app lists what a file would lose
  and asks before converting. Container output with audio is planned in
  [#12](https://github.com/splotlabs/splot-studio/issues/12).
- Closing the window stops the current file. Target file size, pause and background
  conversion remain unavailable.
- Packages are unsigned and need an x86-64-v3 processor (AVX2) on Windows and Linux.

Known defects are in the [issues](https://github.com/splotlabs/splot-studio/issues); what
stands between the test builds and a real release is tracked in
[#30](https://github.com/splotlabs/splot-studio/issues/30).

**Crates**

- `studio-app` (`splot-studio`): the Slint desktop app.
- `studio-engine` (`splot-studio-engine`): the headless engine. `worker` runs one job per
  process over a versioned, length-prefixed control protocol, `preview` serves pictures,
  `inspect` serves stream structure, syntax observations and validation findings from
  read-only IVF and Annex B files, and `encode` runs the same job from the command line.
- `studio-domain`: shared settings, job and protocol values (no GUI, codec or native types).

The engine accepts typed overrides with repeated `--option KEY JSON` arguments.
For example, this command requests the codec's half-size output and disables
rate-distortion optimized quantization. The engine checks the source and settings
before it opens the output file.

```sh
splot-studio-engine encode input.y4m output.ivf --option resize_denominator 16 --option preset.rdoq false
```

## Development

Rust is pinned by `rust-toolchain.toml` (1.100.0); rustup installs it on first use. On Linux the
GUI build needs `pkg-config` and the fontconfig development files (`libfontconfig-dev` on
Debian/Ubuntu). Reading files other than Y4M, and the test suite, need `ffmpeg` and `ffprobe`
on `PATH` during development; packages ship their own LGPL build instead (see
`native/ffmpeg/README.md`).

```sh
cargo xtask doctor                 # toolchain and native prerequisites; read-only
cargo xtask ci --fast              # fmt, repo checks, clippy, unit tests
cargo xtask ci                     # full gate, as CI runs it
cargo xtask run --release          # the desktop app, with its engine built to match
cargo run -p studio-engine -- --help
cargo run --release -p studio-engine -- encode in.y4m out.ivf
cargo xtask package --smoke        # unsigned test package for this OS in target/package/
```

`cargo xtask package` needs the FFmpeg pair from `native/ffmpeg/build.sh <target>`; it builds
the app for plain x86-64 and the engine for x86-64-v3 (the app refuses older processors
before starting it), writes `BUILD.json` and the notices, and archives a `.tar.gz` (Linux) or
`.zip` (Windows, and macOS with a `.app` bundle). `cargo xtask smoke` unpacks it and runs it
with an emptied environment. Packages are unsigned test builds; see `docs/release/`.

`cargo run -p studio-app` rebuilds only the app, not the engine it starts; use `cargo xtask run`.

The independent AVM check needs an AVM `avmdec` build, so CI does not run it. It encodes a
fixed set of generated clips through the job path. AVM checks each picture against the
encoder's decoded frame hash, and its output must equal Splot's decode byte for byte:

```sh
SPLOT_STUDIO_AVMDEC=/path/to/avmdec cargo test -p studio-engine --test avm -- --ignored --nocapture
```

Rules for contributors and coding agents are in [`AGENTS.md`](AGENTS.md).

## Licence

Source-available, not open source. Original project material is licensed under the
[PolyForm Noncommercial License 1.0.0](LICENSE.md). Uses outside that licence, which includes
typical commercial deployments, need a separate written licence from Bartosz Tomczyk
(bartekplus@gmail.com). SplotLabs and splot are project names he uses, not a separate company.
Third-party components keep their own licences, see
[`THIRD-PARTY-NOTICES.md`](THIRD-PARTY-NOTICES.md); a commercial licence for Splot Studio does
not cover them. Splot Studio uses Slint under the Slint Royalty-free License 2.0. How
contributions to Splot Studio are licensed does not change that, or the licence of FFmpeg or any
other dependency.

## Contributing

Read the [contribution policy](https://github.com/splotlabs/.github/blob/main/CONTRIBUTING.md)
first. Other people's contributions are licensed by their authors under the unmodified MIT No
Attribution License (MIT-0), through the
[SplotLabs Contribution Terms](https://github.com/splotlabs/.github/blob/main/CLA.md). You keep
your copyright. MIT-0 lets everyone who receives your contribution reuse it, including
commercially. It covers only your own original material. The rest of Splot Studio, including the
file you edit, keeps its licence.

A contribution is merged only after each rights holder's acceptance of the approved terms is
recorded. This link, a ticked box in a pull request and a green CI run are not that acceptance.
