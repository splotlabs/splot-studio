# AGENTS.md — Splot Studio

Canonical rules for humans and coding agents. CLAUDE.md and Copilot instructions
point here.

## Behaviour

Understand intent and the real call/data flow before editing. Ask about material
unresolved choices, not decisions already accepted in the current task. For safe,
nonblocking details choose the simplest reasonable default and record it. Flag
uncertainty and use a small runnable experiment when that resolves it.

Work like a lazy senior developer: efficient, not careless. Reuse existing code,
standard library/platform features, and installed dependencies before adding new
code. Prefer deletion, boring implementation, and the smallest correct change.
Do not add speculative abstractions, dependency stacks, boilerplate, empty crates,
or frameworks for hypothetical future formats. Do not fix unrelated issues in a
feature diff. Inspect callers and fix shared root causes once.

Never economize on input validation at trust boundaries, data-loss prevention,
security, accessibility, precision, ownership, or real hardware verification.
Nontrivial logic needs a runnable check. A short diff in the wrong place is not a
better solution. Cleanup must reduce complexity; do not add new budget reports,
ratchets, command names, or documentation to justify a cleanup.

## Product boundaries

Splot Studio is a Rust/Slint desktop AV2 workbench for Windows, macOS, and Linux.
No browser target.

Approved direction (owner, November 2026; roadmap #33): one application with
three task workspaces, Encode, Analyze and Compare, and shared Jobs. Encode
and shared Jobs are available. Read-only Analyze shows envelope and header
facts, bytes, observed syntax and validation findings. Compare pairs a result
with the verified source of its encode job, or two AV2 streams. It shows
sample-domain compatibility, output alignment and recorded setting differences.
It shows the pictures of one aligned row as A or B, side by side, wipe or exact
sample differences, with one shared position, zoom and sample readout.
It measures sample error, PSNR, SSIM and MS-SSIM on matched native planes.
It exports the scores, policy and coverage.
An investigation file saves notes, bookmarks and the view. It holds references
to media and their identities, never media.
An experiment encodes one source with a small matrix of settings as queue jobs.
It ranks only complete, comparable measurements and never ranks timings.
Show deeper Analyze features only when their
workflows are available.
Keep Analyze read-only. Preserve the source bitstream.
Splot owns AV2 parsing, validation, and codec instrumentation.

Encode writes IVF and AV2 Annex B `.obu`.
This is video-only output; nonvideo input tracks are inventoried and explicitly
excluded with acknowledgement. MKV/audio/subtitle output is a later gated phase.
Eight-bit and ten-bit SDR are equal targets. HDR/HLG, unproven VFR, live capture,
network sources, and partial-bitstream resume are not silently implemented.

Keep media processing local. Limit updater network use to Studio release discovery and
downloads. Do not send telemetry, media, filenames or local paths to the update host.
Use managed updates only for supported stable installations. Preserve manual checking
when automatic updates are off. Keep the user data folder separate from the install
location and preserve it on update and removal. Do not claim release support before
the first published packages pass the installation and update gates.

Track planned work in GitHub issues. Use the `release-blocker` label for release blockers.
Keep one issue per change. Fix authorized defects during the session.
For a deferred fix, open or update an issue in the owning repository before handover.
Follow the [shared issue procedure](https://github.com/splotlabs/.github/blob/main/AGENTS.md#defects-found-during-work).
Do not reopen the Slint/toolkit choice.

## Before editing

Run `git status --short`; inspect touched files, callers, and applicable instructions.
Preserve user changes. Confirm this is splot-studio, not the codec checkout. Use a
phase/issue ID for nontrivial changes and Conventional Commit subjects. Do not
change visibility, publish a release, or change organization settings without
explicit permission. Never expose credentials or signing material.
Follow the [stable release procedure](docs/release/PUBLISHING.md). The release
owner starts normal delivery by squash-merging the reviewed release PR.

## Autonomous work

The owner turns autonomous mode on in the task ("autonomous", "take it to
merge") or by handing over a GitHub issue. Without it, a commit, push, PR or
merge needs the task to name it.

In autonomous mode, do the whole path without asking or reporting progress:
branch, implement, commit, run the gate and a code review, push, open the PR
(linked to its issue, if any), address every review comment (fix it, or reply
with the reason it stays), and merge when CI is green. Diagnose failing checks
and conflicts, and continue.

Stop only for a decision that is the owner's:

- The requirement is unclear.
- The best solution is a larger restructure than the task implies, or several
  sound designs exist.
- A rule in this file says to ask or needs explicit permission.
- The action is destructive or cannot be undone.

Ask once, with the options, their pros, cons and effort, and a recommendation.
Continue the work that does not depend on the answer. Never reach the merge
with a hack, workaround, weakened check, skipped test or dismissed comment.

## Crate boundaries

```text
studio-domain   pure job/media/protocol values and policy; no GUI/native/codec/SQL
studio-app      Slint UI and preview presentation -> studio-domain
studio-ui       code generated from crates/studio-app/ui; no handwritten logic; used by studio-app
studio-engine   worker/supervisor/codec orchestration -> studio-domain, splot-* APIs
studio-ipc      shared memory for engine output; its unsafe code is in one module; used by app and engine
studio-media    audited FFmpeg input adapter -> studio-domain; added only when used
xtask           standalone development automation
```

Keep codec integration in the engine. No package depends on the app executable or Splot CLI.
Check the failure against Splot's public API at the revision in Cargo.lock.
Fix incorrect API use, job handling, or presentation in the responsible Studio crate.
If the API fails on valid use or lacks a required capability, fix or track it in Splot.
Never add a local codec implementation or silently suppress a codec error.
Use the upstream Y4M reader and IVF writer when available. Preview may be an app
module; extract a crate only for a real boundary. No raw FFmpeg pointers outside
its adapter and no Slint types in the media/job model.

## Toolchain and dependencies

Use the pinned rust-toolchain.toml, edition 2024, resolver 3, and committed Cargo.lock.
Use one Splot release tag for all `splot-*` Git dependencies. When the tag
changes, update Cargo.lock, run `cargo xtask release-inputs`, and run the full
gate. Cargo.lock records the exact commit for all Splot packages.
Do not use a moving branch dependency, uncommitted path patch,
random prebuilt FFmpeg, or generated latest-version guess.

Add only dependencies that are used. New dependencies or crate-graph changes
require justification and maintainer approval. Candidate
selection includes compatibility/licence review; “approved candidate” does not
mean every feature or future release is approved. Never weaken licence checks to
silence an unfamiliar LicenseRef.

Do not copy upstream .cargo flags globally. No target-cpu=native in distributed
builds. Establish portable startup and an explicit worker CPU policy. Codec SIMD
redesign belongs in a separate Splot change under Splot's own instructions.

## Coding

Thin binaries, typed library errors with thiserror, strong boundary values, public
API and crate docs. Anyhow only at executable/automation reporting boundaries.
No reachable library unwrap/expect/panic/todo/unimplemented. Test-only assertions
and narrow test allowances are permitted. Never return fake success for a stub.

Original .rs and .slint files carry project SPDX ownership/licence headers.
Comments explain non-obvious invariants/decisions, not the line immediately below.
Prefer cohesive small files; 1000 physical Rust lines is a review target and 2500
a ceiling, not a reason to move code mechanically. No miscellaneous grab-bag module.

Forbid unsafe in domain/engine and prohibit it in app-owned logic. Use a
deny-by-default workspace policy where reviewed exceptions must be possible;
crate-level forbid cannot be undone by a module allow. Necessary generated code
or FFI is isolated. A new app-owned unsafe block requires human sign-off, a narrow module
exception, safety invariants, and boundary tests. No workspace-wide unsafe allowance.

## Media and correctness

Use exact Splot public APIs and documented packet framing. Never invent AV2 syntax,
metadata signalling, constants, or AV1 substitutions. Read upstream source-use notices before encoder integration; algorithm/spec work
follows Splot AGENTS and its reference gate in a separate PR. Splot
(`splot-core`, `splot-decode`, `splot-recon`, `splot-encode`,
`splot-parser`, `splot-validate`) is the validated reference codec for Studio; do not add external AV2
reference-decoder dependencies or wrappers in Studio.

Preserve 8/10-bit samples without a preview-RGB round trip. Track range, matrix,
primaries, transfer, chroma siting, timing, and geometry separately. Detect unsupported
HDR/HLG. Explicit unknowns beat guesses. VFR must not become frame_index/average_fps
silently. Compare lossy reconstructions to the appropriate decoder/recon oracle,
not to original samples as though encoding were lossless.

Every source stream is accounted for. IVF/OBU never promise audio/subtitle retention.
Acknowledgements are tied to immutable source/job identity. A metadata report is
not a backup of omitted media. Preserve source files in all cases.

## Reliability

No heavy work on the Slint thread. Process-isolate media work. Use bounded queues,
byte budgets, throttled progress, and typed IPC with preallocation length checks.
Keep pixels out of JSON and full-resolution encoding frames out of the GUI.
No blocking codec calls in the protocol reader. No busy polling/idle repaint loops.

Source/destination identity, exclusive temp creation, write/flush failures,
verification, no-clobber publication, and interruption cleanup are mandatory.
Do not equate SQLite transactions with atomic filesystem publication. Queue recovery
is distinct from midstream resume. Do not advertise pause/background continuation
before their semantics and lifecycle tests exist. Process separation is not a
security sandbox; restrict paths/protocols/access deliberately.

## Design and accessibility

Use the Splot branding and semantic tokens in [DESIGN.md](DESIGN.md). Apple-like means
restraint and behaviour, not copied Apple window chrome or bundled Apple fonts.
Use `.slint`, not a web framework. Keyboard/IME, focus, accessible names/roles,
light/dark/high-DPI, clear errors, and responsive cancellation are part of features.
Use AboutSlint visibly through the top-level About entry. Never hide attribution.

For any user-visible behaviour change—including Rust state, commands, copy, units,
icons, assets, OS integrations, and `.slint`—follow this workflow directly from
repository instructions (no vendor-specific skill is required):

1. Read [DESIGN.md](DESIGN.md) before editing.
2. Inspect the closest production component in `crates/studio-app/ui/controls.slint`
   and the target workspace view; reuse existing `Tokens.*` and shared primitives
   rather than adding raw chrome literals or duplicating controls.
3. Add or extend a `snapshot` scenario (`crates/studio-app/examples/snapshot/`) and
   a compiled-window behavioral test in a target executed by `cargo xtask ci --fast`
   (`gallery`, `sheet`, `shell`, or `visual_regression`), or wire a new fast-gate
   target in `xtask/src/main.rs` and run it in the local loop.
4. Render the affected state in Light and Dark (and compact/narrow viewports when
   layout changes) and visually review the rendered PNGs before opening the PR.
5. Run `CARGO_PROFILE_DEV_DEBUG=0 CARGO_INCREMENTAL=0 cargo xtask ci --fast`
   (including `checks::design_contract`, `ui_guard`, and `visual_regression`).

Changes to approved golden baselines (`crates/studio-app/tests/visual_baselines/**`),
design tokens (`crates/studio-app/ui/tokens.slint`), design rules (`DESIGN.md`,
`AGENTS.md`, `CLAUDE.md`, `.github/copilot-instructions.md`,
`.github/pull_request_template.md`), static/visual checkers (`xtask/src/ui_guard*`,
`xtask/src/checks.rs`, `crates/studio-app/tests/visual_regression.rs`,
`crates/studio-app/examples/snapshot/{headless,png_codec}.rs`), or CI gate workflows
(`.github/workflows/ci.yml`) require explicit owner approval outside the implementing
agent before editing or merging. Never modify committed goldens without explicit
owner approval, and never weaken checkers or exceptions to make a failing check pass.

## Performance

Measure before tuning. Compare both depths, UI latency under encode load, idle
CPU, startup, memory high-water, copies, and wrapper overhead. Lazy-initialize
heavy processing state and release unused resources. Reuse buffers where possible,
not unsafely. No “zero overhead,” “zero-copy,” speed-win, or portability claim
without evidence and configuration details.

The codec's no-scalar-runtime/SIMD kernel-count rules are not GUI rules. Do not
invent SIMD wrappers in Studio or apply stream-specific performance hacks. Keep
output-equivalent paths correct and report each meaningful regression.

## Validation and handover

`cargo xtask ci` is the full gate and `cargo xtask ci --fast` plus touched tests
is the local loop. Compile real Slint; don't mock it away to pass CI. Check supported
feature combinations rather than blindly --all-features when backends conflict.
Pull requests run `linux-x86_64` (fast gate, including `design_contract`, `ui_guard`,
and zero-tolerance `visual_regression` against committed Linux baselines),
`linux-x86_64-cli-example`, and `license/cla` on every PR—including Rust-only UX
and non-UI changes—while `main` and release commits run the full multi-platform
gate (`linux-x86_64`, `windows-x86_64`, `macos-arm64`).

Tests include malformed input, truncation, delayed flush, both depths, protocol
errors, worker death, cancellation, file failures, and actual UI behaviour.
Record host/target/renderer/build. Cross-compile is not runtime testing; configured
CI is not executed CI; missing independent tests are not passes.

Report exact checks and results in the pull request. Track remaining risks in the
appropriate issue. Keep documentation for people: no agent plans, prompts, status reports,
generated matrices or evidence dumps in the repository, and no fake screenshots
or unrun benchmark numbers.

## Licences and approvals

Original project material: PolyForm Noncommercial 1.0.0, Bartosz Tomczyk
<bartekplus@gmail.com>. Third-party components retain their licences. Slint uses
the reviewed attribution-based route; FFmpeg build/licensing is audited separately.
No copied research code/tables/substantial prose by default. No blanket claim that
private visibility, dynamic linking, or source availability resolves licensing.

Ask before new unsafe, unapproved dependencies, codec algorithm changes, ambiguous
AV2 interpretation, licence changes, public publication, or paid services. A blocker
must not be bypassed by disabling tests or silently weakening safety requirements.
