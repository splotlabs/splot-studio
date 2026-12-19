# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.0.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]

## [0.3.0](https://github.com/splotlabs/splot-studio/compare/v0.2.0...v0.3.0) - 2026-12-19

### Added

- *(analyze)* measure decoder stages and recording overhead ([#484](https://github.com/splotlabs/splot-studio/pull/484))
- *(studio)* measure repeated decode workloads in Jobs ([#483](https://github.com/splotlabs/splot-studio/pull/483))
- *(studio)* preview and recheck smaller AV2 failure cases ([#481](https://github.com/splotlabs/splot-studio/pull/481))
- *(analyze)* export a verified AV2 clip and its source mapping ([#480](https://github.com/splotlabs/splot-studio/pull/480))
- *(analyze)* preview the independent range for a selected output ([#479](https://github.com/splotlabs/splot-studio/pull/479))
- *(compare)* verify and bookmark native atlas samples ([#476](https://github.com/splotlabs/splot-studio/pull/476))
- *(analyze)* follow the texture and mask of a verified canvas sample ([#474](https://github.com/splotlabs/splot-studio/pull/474))
- *(analyze)* show a verified atlas canvas and follow native samples ([#473](https://github.com/splotlabs/splot-studio/pull/473))
- *(analyze)* check AV2 atlas composition in Layers ([#471](https://github.com/splotlabs/splot-studio/pull/471))
- *(trace)* inspect and reopen verified decision pairs ([#470](https://github.com/splotlabs/splot-studio/pull/470))
- *(trace)* compare recorded decisions and recode attempts ([#469](https://github.com/splotlabs/splot-studio/pull/469))
- *(trace)* pair verified captures by source region and search stage ([#468](https://github.com/splotlabs/splot-studio/pull/468))
- *(experiments)* export and verify saved BD-rate comparisons ([#467](https://github.com/splotlabs/splot-studio/pull/467))
- *(experiments)* compare immutable trial series in the BD-rate view ([#466](https://github.com/splotlabs/splot-studio/pull/466))
- *(experiments)* compare four-point PSNR curves with verified timing ([#465](https://github.com/splotlabs/splot-studio/pull/465))
- *(validation)* check the coded-data buffer in batch and CLI reports ([#464](https://github.com/splotlabs/splot-studio/pull/464))
- *(shell)* fit the Full HD workbench to the available desktop ([#463](https://github.com/splotlabs/splot-studio/pull/463))
- *(analyze)* link coded buffer events to syntax and pictures ([#462](https://github.com/splotlabs/splot-studio/pull/462))
- *(analyze)* expose bounded AV2 buffer events and exact occupancy ([#458](https://github.com/splotlabs/splot-studio/pull/458))
- *(analyze)* compare verified entropy pages at operation boundaries ([#456](https://github.com/splotlabs/splot-studio/pull/456))
- *(analyze)* show entropy state before and after each operation ([#455](https://github.com/splotlabs/splot-studio/pull/455))
- *(inspect)* carry entropy decoder state across bounded pages ([#454](https://github.com/splotlabs/splot-studio/pull/454))
- *(analyze)* follow and reopen observed sample operations ([#452](https://github.com/splotlabs/splot-studio/pull/452))
- *(guardrails)* harden ui_guard, migrate ScrollView to ScrollContainer, assert manifest bytes, and expand Linux baselines ([#449](https://github.com/splotlabs/splot-studio/pull/449))
- *(analyze)* explain luma reconstruction and local CCSO decisions ([#450](https://github.com/splotlabs/splot-studio/pull/450))
- *(ui)* compare drag-and-drop, OS reduce motion, unified modal/sheet headers, and toolbar tooltips ([#446](https://github.com/splotlabs/splot-studio/pull/446))
- *(analyze)* explain a selected luma residual with Splot 0.7 ([#447](https://github.com/splotlabs/splot-studio/pull/447))
- *(analyze)* explain a native prediction sample with Splot 0.6 ([#441](https://github.com/splotlabs/splot-studio/pull/441))
- *(ui)* add restrained eased motion respecting Motion.freeze and determinism tests ([#445](https://github.com/splotlabs/splot-studio/pull/445))
- *(ui)* de-clutter Analyze and Compare pro toolbars with joined controls and tabular numerals ([#443](https://github.com/splotlabs/splot-studio/pull/443))
- *(ui)* redesign Encode first-run hero, anchored drawers, and desktop shortcuts ([#442](https://github.com/splotlabs/splot-studio/pull/442))
- *(ui)* ship Design System v2 primitives and replace raw std-widgets ([#440](https://github.com/splotlabs/splot-studio/pull/440))
- *(analyze)* export exact stage regions through Jobs ([#439](https://github.com/splotlabs/splot-studio/pull/439))
- *(analyze)* browse native stage tiles with linked sample navigation ([#436](https://github.com/splotlabs/splot-studio/pull/436))
- *(analyze)* link bounded coding statistics to exact block evidence ([#419](https://github.com/splotlabs/splot-studio/pull/419))
- *(inspect)* query coding leaves and page verified block locators ([#418](https://github.com/splotlabs/splot-studio/pull/418))
- *(inspect)* aggregate bounded tool usage and coding costs ([#416](https://github.com/splotlabs/splot-studio/pull/416))
- *(compare)* inspect and revisit AV2 header and region differences ([#414](https://github.com/splotlabs/splot-studio/pull/414))
- *(compare)* match AV2 headers through verified output identities ([#412](https://github.com/splotlabs/splot-studio/pull/412))
- *(investigation)* preview and reopen offline reports with optional crops ([#408](https://github.com/splotlabs/splot-studio/pull/408))
- *(investigation)* render offline reports with verified evidence locators ([#407](https://github.com/splotlabs/splot-studio/pull/407))
- *(compare)* play synchronized outputs and inspect paused samples ([#403](https://github.com/splotlabs/splot-studio/pull/403))
- *(compare)* schedule paired playback with one clock and bounded backpressure ([#293](https://github.com/splotlabs/splot-studio/pull/293)) ([#402](https://github.com/splotlabs/splot-studio/pull/402))
- *(vmaf)* ship Compare/Experiment UI, CLI baselines, and offline packaging ([#292](https://github.com/splotlabs/splot-studio/pull/292)) ([#401](https://github.com/splotlabs/splot-studio/pull/401))
- *(metrics)* run bounded VMAF jobs through the native metric pipeline ([#291](https://github.com/splotlabs/splot-studio/pull/291)) ([#400](https://github.com/splotlabs/splot-studio/pull/400))
- *(ui)* consolidate Slint controls and add dev-only component gallery ([#372](https://github.com/splotlabs/splot-studio/pull/372)) ([#393](https://github.com/splotlabs/splot-studio/pull/393))
- *(ui)* define DESIGN.md contract and reference exemplars ([#371](https://github.com/splotlabs/splot-studio/pull/371)) ([#392](https://github.com/splotlabs/splot-studio/pull/392))
- *(compare)* open a first difference in Analyze and save its evidence ([#361](https://github.com/splotlabs/splot-studio/pull/361))
- *(compare)* find the first differing native sample ([#357](https://github.com/splotlabs/splot-studio/pull/357))
- *(compare)* import explicit YUV and Y4M references ([#355](https://github.com/splotlabs/splot-studio/pull/355))
- *(compare)* select and compare structural quality metrics ([#366](https://github.com/splotlabs/splot-studio/pull/366))
- *(compare)* measure native-plane Gaussian SSIM ([#362](https://github.com/splotlabs/splot-studio/pull/362))
- *(analyze)* stream bounded tiles of native decoder stages ([#434](https://github.com/splotlabs/splot-studio/pull/434))
- *(compare)* match AV2 block regions and compare compatible coefficient grids ([#413](https://github.com/splotlabs/splot-studio/pull/413))
- *(compare)* measure native-plane five-scale MS-SSIM ([#363](https://github.com/splotlabs/splot-studio/pull/363))

### Fixed

- *(ui)* keep text fields in the tab order at scroll boundaries ([#444](https://github.com/splotlabs/splot-studio/pull/444))
- *(compare)* prevent winit FlexboxLayout text-wrap recursion ([#435](https://github.com/splotlabs/splot-studio/pull/435))
- *(compare)* preserve the seek target for a slow playback writer ([#430](https://github.com/splotlabs/splot-studio/pull/430))
- *(ui)* avoid unused mut on DirBuilder for Windows clippy ([#373](https://github.com/splotlabs/splot-studio/pull/373)) ([#425](https://github.com/splotlabs/splot-studio/pull/425))
- *(vmaf)* build and qualify native Windows packages with MSVC ([#406](https://github.com/splotlabs/splot-studio/pull/406))
- *(analysis)* drop the block of a jump pick when its output is left ([#395](https://github.com/splotlabs/splot-studio/pull/395)) ([#396](https://github.com/splotlabs/splot-studio/pull/396))
- *(compare)* key changed files by the canonical path ([#387](https://github.com/splotlabs/splot-studio/pull/387)) ([#390](https://github.com/splotlabs/splot-studio/pull/390))
- *(test)* import the job values that every platform uses ([#383](https://github.com/splotlabs/splot-studio/pull/383)) ([#388](https://github.com/splotlabs/splot-studio/pull/388))
- close the deferred evidence and handoff items ([#386](https://github.com/splotlabs/splot-studio/pull/386))
- *(compare)* keep one record of changed files for all evidence ([#385](https://github.com/splotlabs/splot-studio/pull/385))
- *(analyze)* receive decoder errors after block capture finishes ([#460](https://github.com/splotlabs/splot-studio/pull/460))

### Other

- Keep Analyze and Compare sessions off the snapshot renderer stack ([#488](https://github.com/splotlabs/splot-studio/pull/488))
- Test benchmark source replacement after the Windows reader exits ([#486](https://github.com/splotlabs/splot-studio/pull/486))
- Compare local decode benchmarks and open measured frames from Jobs ([#485](https://github.com/splotlabs/splot-studio/pull/485))
- *(studio)* run independent workflow cases in parallel and reduce idle work ([#482](https://github.com/splotlabs/splot-studio/pull/482))
- *(engine)* take stream structure from splot-parser ([#478](https://github.com/splotlabs/splot-studio/pull/478))
- *(analyze)* verify the Windows source lock during trace comparison ([#457](https://github.com/splotlabs/splot-studio/pull/457))
- *(ui)* track the validation checkbox outside the scroll viewport ([#451](https://github.com/splotlabs/splot-studio/pull/451))
- *(compare)* verify side B buffering with controlled deadlines ([#438](https://github.com/splotlabs/splot-studio/pull/438))
- Repair post-freeze compact layout overflow, button descriptions, and pointer focus-ring parity ([#432](https://github.com/splotlabs/splot-studio/pull/432)) ([#433](https://github.com/splotlabs/splot-studio/pull/433))
- Repair Compare from choosing A/B through alignment, inspection and report export ([#379](https://github.com/splotlabs/splot-studio/pull/379)) ([#431](https://github.com/splotlabs/splot-studio/pull/431))
- Repair Analyze from frame selection through visual inspection to evidence and back ([#378](https://github.com/splotlabs/splot-studio/pull/378)) ([#428](https://github.com/splotlabs/splot-studio/pull/428))
- Repair the Encode → Advanced → Jobs journey without complicating the easy setup ([#377](https://github.com/splotlabs/splot-studio/pull/377)) ([#427](https://github.com/splotlabs/splot-studio/pull/427))
- Repair workbench shell modal gating and unify transient surfaces ([#376](https://github.com/splotlabs/splot-studio/pull/376)) ([#426](https://github.com/splotlabs/splot-studio/pull/426))
- Add deterministic headless visual regression harness and Linux baselines ([#420](https://github.com/splotlabs/splot-studio/pull/420))
- Add off-system styling guard and keyboard/accessibility behavioral tests ([#394](https://github.com/splotlabs/splot-studio/pull/394))
- *(compare)* isolate replacement streams across semantic cases ([#415](https://github.com/splotlabs/splot-studio/pull/415))
- *(compare)* interrupt the preview worker on the first playback pair ([#411](https://github.com/splotlabs/splot-studio/pull/411))
- *(analyze)* isolate report relink documents from earlier fixtures ([#410](https://github.com/splotlabs/splot-studio/pull/410))
- *(analyze)* respect Windows source locks when relinking reports ([#409](https://github.com/splotlabs/splot-studio/pull/409))
- *(deps)* update Splot to v0.4.0 and refresh locked crates ([#397](https://github.com/splotlabs/splot-studio/pull/397))
- *(app)* add missing snapshot scenarios for DS01 baseline ([#370](https://github.com/splotlabs/splot-studio/pull/370)) ([#391](https://github.com/splotlabs/splot-studio/pull/391))
- *(app)* expect a refused write to a held stream on Windows ([#383](https://github.com/splotlabs/splot-studio/pull/383)) ([#389](https://github.com/splotlabs/splot-studio/pull/389))
- *(deps)* update Slint to 1.19.1 ([#381](https://github.com/splotlabs/splot-studio/pull/381))
- Open saved CLI results in Studio and publish CI evidence ([#360](https://github.com/splotlabs/splot-studio/pull/360))
- *(preview)* use Studio file keys for canvas comparisons on Windows ([#477](https://github.com/splotlabs/splot-studio/pull/477))
- *(engine)* verify the Windows reader lock in atlas inspection ([#472](https://github.com/splotlabs/splot-studio/pull/472))
- *(inspect)* resolve the statistics fixture before opening it ([#417](https://github.com/splotlabs/splot-studio/pull/417))
- *(metrics)* qualify C04.1 VMAF runtime/model contract and reference vector ([#290](https://github.com/splotlabs/splot-studio/pull/290)) ([#399](https://github.com/splotlabs/splot-studio/pull/399))
- Add native measure, compare and regression commands ([#358](https://github.com/splotlabs/splot-studio/pull/358))

## [0.2.0](https://github.com/splotlabs/splot-studio/compare/v0.1.0...v0.2.0) - 2026-12-03

### Added

- *(release)* prepare Studio releases with release-plz ([#241](https://github.com/splotlabs/splot-studio/pull/241)) ([#249](https://github.com/splotlabs/splot-studio/pull/249))
- *(engine)* add analyze and validate CLI commands ([#356](https://github.com/splotlabs/splot-studio/pull/356))

### Fixed

- *(test)* wait for the journal file before blocking writes ([#359](https://github.com/splotlabs/splot-studio/pull/359))
- *(release)* track shipped build notes and Cargo release profiles ([#243](https://github.com/splotlabs/splot-studio/pull/243)) ([#250](https://github.com/splotlabs/splot-studio/pull/250))

### Other

- *(engine)* use the Splot v0.2.0 release tag ([#253](https://github.com/splotlabs/splot-studio/pull/253))

## [0.1.0](https://github.com/splotlabs/splot-studio/releases/tag/v0.1.0) - 2026-12-03

See the [Studio 0.1.0 release notes](https://github.com/splotlabs/splot-studio/blob/v0.1.0/docs/release/RELEASE-NOTES-0.1.0.md).
