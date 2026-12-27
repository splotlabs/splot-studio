// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Analyze scenarios: the app's real session and the real inspect engine
//! (`splot-studio-engine`, built in the same profile beside `examples/`)
//! on the hand-built fixtures of the engine tests, written to a temporary
//! folder.
//!
//! `analyze-empty`, `analyze-opening`, `analyze-ivf` (the extended tile
//! group selected), `analyze-filtered` (temporal delimiters only: the
//! selection is hidden), `analyze-damaged` (a truncated Annex B stream, its
//! unparsed region selected), `analyze-failed` (not an AV2 stream),
//! `analyze-jobs` (two files read, one reading and one queued behind it,
//! the first shown, for the Jobs list), and documents restored from a last session:
//! `analyze-restoring` (locating the saved frame), `analyze-restored` (Inspect after visiting Statistics),
//! `analyze-changed` (the file was replaced since) and `analyze-missing`
//! (nothing is at its path any more). `analyze-playback` decodes an AV2 file
//! from `STUDIO_PLAYBACK_FIXTURE` (or the built-in 8-bit preview fixture when
//! unset) with the real preview engine. `analyze-playing` shows it immediately
//! after Play, before the next output arrives. `analyze-compact` renders that live
//! picture workflow at `460×540` (and with `long` exercises a long invalid
//! byte-offset notice and scrolls a longer filmstrip). `analyze-fit` fits a wide 512×256 frame to the viewer.
//! `analyze-zoom` shows the same frame at eight physical pixels per sample.
//! `analyze-zoom-pending` captures the moment before the new pixels arrive.
//! `analyze-activity` shows long work in the top bar, and the last inspector view
//! in a panel too narrow for all its tabs.
//! `analyze-surface-menu` and `analyze-overlay-menu` hover the final viewer menu option.
//! `analyze-native` shows the decoded frame at one sample per physical pixel.
//! `analyze-region` shows the sample count while dragging a zoom rectangle.
//! `analyze-pan` shows Ctrl held after a burst of pointer moves.
//! `analyze-sample` shows a decoded Y plane at 4× and an
//! exact sample value.
//! `analyze-results` opens a local report from two real benchmark jobs.
//! `analyze-benchmark` shows the hash sink and optional decoder stage timing controls.
//! `analyze-export-setup` shows the export dialog for a real decoded frame.
//! `analyze-atlas` shows the verified canvas for the first 8-bit mosaic.
//! `analyze-canvas-pair` compares the same coordinate across an atlas reset.
//! `analyze-alpha` offers both native inputs to a blended luma sample.
//! `analyze-case` and `analyze-case-consent` show a reduced validator failure.
//! `analyze-extraction` shows output 2 with its two earlier references.
//! `analyze-extract-consent` shows the media confirmation for that range.
//! `analyze-scopes` measures a native region beside the picture.
//! `analyze-pq-rgb` shows why RGB is unavailable for PQ.
//! `analyze-pq-y` shows diagnostic luma and the format restrictions.
//! `analyze-hdr-scopes` measures a region after a content light update.
//! `analyze-hdr` shows inherited content light and mastering display declarations.
//! `analyze-layers` shows the layer inspector on an AV2 content-interpretation fixture.
//! `analyze-blocks-8bit` and `analyze-blocks-10bit` inspect the first coded frame.
//! `analyze-tab-summary`, `-block`, `-transform`, `-layers`, `-refs`, `-blocks`,
//! `-stages` and `-entropy` show one Inspect tab on the second picture of a
//! small stream, or of the file in `STUDIO_PLAYBACK_FIXTURE`.
//! `analyze-overlay`, `analyze-transforms` and `analyze-quantizer` show a selected
//! region on the decoded picture from `STUDIO_PLAYBACK_FIXTURE`.
//! `analyze-entropy` reads the selected coding block. Add `long` to show the last symbol.
//! `analyze-entropy-state` selects the first adaptive Y coefficient read.
//! Add `long` to compare a trace with one altered Q15 cutoff.
//! `analyze-stage-region` shows a signed residual at a chroma tile seam.
//! `analyze-reconstruction` and `analyze-ccso` show native sample calculations.
//! `analyze-residual` shows a signed luma DCT sample at a padded edge.
//! `analyze-read` follows the first horizontal reference operand.
//! `analyze-prediction` shows the horizontal filter reads for a 10-bit U sample.
//! `analyze-buffer` shows the first removal in the coded-data buffer.
//! `analyze-coding-tools` shows the 10-bit adaptive MVD match and its costs
//! (and with `long` a stopped read and long wrapping match rows).
//! `analyze-long-timeline` shows a bar for each of 300 pictures
//! (and with `long` the coding tools of the stream while Studio reads them).

use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver};
use std::time::{Duration, Instant};

use crate::headless::{TempDirGuard, create_private_temp_dir};

use slint::{ComponentHandle, Model};
use studio_app::analysis::{BlockOverlayInput, EntropyInput, Input, Origin, Phase, Restore, Saved};
use studio_app::engine::{Delivery, ENGINE_NAME};
use studio_app::preview::{self, StageState};
use studio_app::recovery::{Recovered, RestoredView};
use studio_app::session::{Route, Session};
use studio_app::state::{AppState, INITIAL_SETTINGS, Intent, Startup};
use studio_app::workspace::Workspace;
use studio_domain::analysis::{KindFilter, RowFilter};
use studio_domain::job::SourceFingerprint;
use studio_domain::preview::{PictureBox, PictureSurface, PictureView};

/// The engine tests' `ivf()`: three records (TD and sequence header, an
/// empty payload, TD and a tile group with the extension), 82 bytes.
fn ivf() -> Vec<u8> {
    let mut bytes = b"DKIF".to_vec();
    bytes.extend(0_u16.to_le_bytes());
    bytes.extend(32_u16.to_le_bytes());
    bytes.extend(b"AV02");
    bytes.extend(16_u16.to_le_bytes());
    bytes.extend(16_u16.to_le_bytes());
    bytes.extend(30_u32.to_le_bytes());
    bytes.extend(1_u32.to_le_bytes());
    bytes.extend(3_u32.to_le_bytes());
    bytes.extend(0_u32.to_le_bytes());
    for (pts, payload) in [
        (0_u64, &[0x01, 0x08, 0x04, 0x04, 0xAA, 0xBB, 0xCC][..]),
        (1, &[]),
        (2, &[0x01, 0x08, 0x04, 0x9D, 0x45, 0x11, 0x22]),
    ] {
        bytes.extend(u32::try_from(payload.len()).unwrap_or(0).to_le_bytes());
        bytes.extend(pts.to_le_bytes());
        bytes.extend(payload);
    }
    bytes
}

const WIDE: &[u8] = include_bytes!(
    "../../../studio-engine/tests/inspect/fixtures/syn-gdf-xtile-lr-512x256-q190.ivf"
);

/// TD, sequence header, then a padding OBU that declares 131 bytes and has
/// two. 11 bytes.
const TRUNCATED: [u8; 11] = [
    0x01, 0x08, 0x04, 0x04, 0xAA, 0xBB, 0xCC, 0x83, 0x01, 0x64, 0x5A,
];

/// The Inspect tab of the `analyze-tab-*` scenarios.
fn inspect_tab(name: &str) -> Option<i32> {
    match name.strip_prefix("analyze-tab-")? {
        "summary" | "block" | "transform" => Some(0),
        "layers" => Some(3),
        "refs" => Some(4),
        "blocks" => Some(5),
        "stages" => Some(6),
        "entropy" => Some(7),
        _ => None,
    }
}

fn overlay_mode(name: &str) -> Option<i32> {
    match name {
        "analyze-overlay"
        | "analyze-entropy"
        | "analyze-entropy-state"
        | "analyze-tab-block"
        | "analyze-tab-entropy" => Some(1),
        "analyze-transforms" | "analyze-tab-transform" => Some(2),
        "analyze-quantizer" => Some(3),
        _ => None,
    }
}

/// A session over the real inspect engine, and the folder of its files.
pub struct Scenario {
    // Keep the large session out of the nested snapshot renderer stack frames.
    pub session: Box<Session>,
    rx: Receiver<(Route, Delivery)>,
    folder: TempDirGuard,
    /// What the lists of the window report about the rows in view.
    views: std::rc::Rc<std::cell::RefCell<Vec<Input>>>,
}

impl Scenario {
    fn file(&self, name: &str, bytes: &[u8]) -> Result<PathBuf, String> {
        let path = self.folder.path().join(name);
        std::fs::write(&path, bytes).map_err(|e| e.to_string())?;
        Ok(path)
    }

    pub fn bind(&self, window: &studio_app::AppWindow) {
        let views = self.views.clone();
        studio_app::bind_analysis(window, move |input| {
            if matches!(
                input,
                Input::ByteView { .. } | Input::NavigatorView { .. } | Input::EvidenceRows { .. }
            ) {
                views.borrow_mut().push(input);
            }
        });
    }

    /// Fills the lists for the views of the last frame, as the app does.
    pub fn fill_views(&mut self, window: &studio_app::AppWindow, name: &str) -> Result<(), String> {
        let views = self.views.take();
        if !views.is_empty() {
            for input in views {
                self.input(input);
            }
            self.settle()?;
            studio_app::render_analysis(window, self.session.analysis());
        }
        if name == "analyze-pq-y" {
            show_inspector(window);
            let native = window.window();
            let width = native.size().to_logical(native.scale_factor()).width;
            scroll_inspector(window, width - 130., 300., 1000.);
        }
        Ok(())
    }

    fn input(&mut self, input: Input) {
        self.session.analysis_input(input);
    }

    /// Delivers the engine's answers until nothing is asked for.
    fn settle(&mut self) -> Result<(), String> {
        self.wait_until(|session| !session.analysis().waiting())
    }

    fn wait_until(&mut self, ready: impl Fn(&Session) -> bool) -> Result<(), String> {
        let deadline = Instant::now() + Duration::from_secs(30);
        while !ready(&self.session) {
            let left = deadline.saturating_duration_since(Instant::now());
            let (route, delivery) = self
                .rx
                .recv_timeout(left)
                .map_err(|e| format!("The engine did not answer ({e})."))?;
            self.session.deliver(route, delivery, Instant::now());
        }
        Ok(())
    }

    pub fn apply_post_render(window: &studio_app::AppWindow, name: &str, long: bool) {
        if name == "analyze-pq-y" {
            let facts = window.global::<studio_app::PictureFacts>();
            facts.set_file_open(false);
            facts.set_details_open(true);
        }
        if matches!(
            name,
            "analyze-atlas"
                | "analyze-alpha"
                | "analyze-extraction"
                | "analyze-extract-consent"
                | "analyze-scopes"
                | "analyze-hdr-scopes"
                | "analyze-hdr"
                | "analyze-layers"
                | "analyze-blocks-8bit"
        ) {
            show_inspector(window);
        }
        if name == "analyze-activity" {
            let activity = window.global::<studio_app::Activity>();
            activity.set_text("Decoding to output 42".into());
            activity.set_can_stop(true);
            let analysis = window.global::<studio_app::Analysis>();
            analysis.set_inspector_width(300);
            analysis.set_inspect_detail(7);
        }
        if name == "analyze-trace-return" {
            window
                .global::<studio_app::EncoderDecisions>()
                .set_back_to_pair(true);
        }
        if name == "analyze-long-timeline" && long {
            let ui = window.global::<studio_app::StatisticsUi>();
            ui.set_shown(true);
            ui.set_busy(true);
            ui.set_can_cancel(true);
            ui.set_costs_choice(1);
            ui.set_progress(0.25);
            ui.set_status("Read 150 of 600 coded frames".into());
        }
        if name == "analyze-coding-tools" && long {
            let ui = window.global::<studio_app::StatisticsUi>();
            ui.set_can_resume(true);
            ui.set_result(
                "Stopped after 1,250 of 5,000 coded frames. Select Continue to read the rest."
                    .into(),
            );
            ui.set_retained(2);
            ui.set_selected(0);
            ui.set_bytes(slint::SharedString::new());
            ui.set_usage(slint::SharedString::new());
            ui.set_costs(slint::SharedString::new());
            ui.set_hits(
                std::rc::Rc::new(slint::VecModel::from(vec![
                    studio_app::HitRow {
                        index: 0,
                        label: "Hit 1".into(),
                        detail: "Coded 1 · output 1 · byte 207 · Shared 64×16 at 0, 0 · Q 198 · about 444 bits across extended coding-tool replay".into(),
                    },
                    studio_app::HitRow {
                        index: 1,
                        label: "Hit 2".into(),
                        detail: format!(
                            "Coded 1 · output 1 · identifier_{}",
                            "0123456789abcdef".repeat(4)
                        )
                        .into(),
                    },
                ]))
                .into(),
            );
        }
    }

    fn render_evidence(
        &mut self,
        window: &studio_app::AppWindow,
        name: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        if matches!(name, "analyze-case" | "analyze-case-consent") {
            studio_app::export_setup::render_reduction(window, &self.session);
            if name == "analyze-case-consent" {
                let (request, preview) = self.session.reduction_preview().ok_or("Missing case")?;
                window.invoke_show_extract(
                    studio_app::export_setup::case_summary(request, preview)
                        .2
                        .into(),
                );
            }
        }
        if name == "analyze-coding-tools" {
            self.bind(window);
            studio_app::render_analysis(window, self.session.analysis());
            let ui = window.global::<studio_app::StatisticsUi>();
            if ui.get_retained() != 1 || !ui.get_frame().contains("byte 207") {
                return Err(format!("Missing adaptive MVD match. {}", ui.get_status()).into());
            }
        }
        if name == "analyze-long-timeline" {
            studio_app::bind_analysis(window, |_| {});
            // No event loop runs here, so the graph cannot report its room.
            let room = window.window().size().width.saturating_sub(64) / 4;
            self.input(Input::TimelineBars(i32::try_from(room)?));
            self.settle()?;
        }
        Ok(())
    }

    pub fn render_picture(
        &mut self,
        window: &studio_app::AppWindow,
        name: &str,
        long: bool,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.render_evidence(window, name)?;
        let mode = overlay_mode(name);
        let stages = stage_scenario(name);
        if mode.is_some() || stages || playback_scenario(name) {
            window.show()?;
            self.playback(window, name)?;
            if inspect_tab(name).is_some() {
                self.session.preview_input(preview::Input::Step(1));
                self.settle()?;
                self.wait_until(|session| {
                    session
                        .preview()
                        .view()
                        .picture
                        .is_some_and(|picture| picture.header.frame == 1)
                        && !session.analysis().waiting()
                })?;
            }
            if name == "analyze-canvas-pair" {
                return self.render_canvas_pair(window);
            }
            if matches!(name, "analyze-atlas" | "analyze-alpha") {
                studio_app::render_analysis(window, self.session.analysis());
                studio_app::render_canvases(window, &self.session);
            }
            if matches!(name, "analyze-extraction" | "analyze-extract-consent") {
                self.extraction(window)?;
                if name == "analyze-extract-consent" {
                    let (_, plan) = self.session.extraction().ok_or("Missing verified range")?;
                    let summary =
                        studio_app::export_setup::extract_summary(plan).ok_or("Missing target")?;
                    window.invoke_show_extract(summary.into());
                }
            }
            if stages {
                stage_region(self, window, name)?;
            }
            if name == "analyze-playback" {
                // Exercise the same existing model that receives playback updates.
                studio_app::render_filmstrip(window, self.session.preview());
            }
            if long && matches!(name, "analyze-playback" | "analyze-compact") {
                let strip = self.session.preview().filmstrip();
                if strip.total > 8 {
                    self.session
                        .filmstrip_input(preview::FilmstripInput::ScrollBy(
                            i64::try_from((strip.total - 8) / 2).unwrap_or_default(),
                        ));
                    self.wait_until(|session| thumbnails_ready(session.preview()))?;
                }
                self.input(Input::GoTo(format!("0x{}", "F".repeat(200))));
            }
            if let Some(mode) = mode {
                self.pick_block(window, name, mode)?;
            }
            if let Some(tab) = inspect_tab(name) {
                self.input(Input::ChooseInspectDetail(tab));
                self.settle()?;
            }
            if matches!(name, "analyze-entropy" | "analyze-entropy-state") {
                self.entropy(window, name == "analyze-entropy-state", long)?;
            }
            if name == "analyze-focus-viewer" {
                self.input(Input::SetFocusViewer(true));
            }
            if name == "analyze-statistics" {
                self.input(Input::ChooseTask(2));
                self.settle()?;
            }
            if matches!(name, "analyze-export-setup" | "analyze-benchmark") {
                self.session
                    .export_draft(if name == "analyze-benchmark" {
                        studio_app::ExportPurpose::Benchmark
                    } else {
                        studio_app::ExportPurpose::Frame
                    })?
                    .render(window);
            }
            if name == "analyze-playing" {
                // The panel keeps the values of the picture before playback.
                self.paint_preview(window);
                self.session.preview_input(preview::Input::PlayPause);
                if !self.session.preview().view().playing {
                    return Err("The playback fixture could not start.".into());
                }
            }
            self.paint_preview(window);
            if matches!(name, "analyze-scopes" | "analyze-hdr-scopes") {
                let ui = window.global::<studio_app::Scopes>();
                if !ui.get_measured() {
                    return Err(format!("Missing measurement. {}", ui.get_error()).into());
                }
                studio_app::render_analysis(window, self.session.analysis());
            }
            studio_app::render_filmstrip(window, self.session.preview());
        }
        Ok(())
    }

    fn pick_block(
        &mut self,
        window: &studio_app::AppWindow,
        name: &str,
        mode: i32,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.session
            .block_overlay_input(BlockOverlayInput::Mode(mode));
        self.settle()?;
        let point = if name == "analyze-entropy-state" {
            2
        } else {
            33
        };
        self.session.block_overlay_input(BlockOverlayInput::Pick {
            x: point,
            y: point,
            width: 100,
            height: 100,
        });
        self.settle()?;
        studio_app::render_analysis(window, self.session.analysis());
        let overlay = window.global::<studio_app::BlockOverlay>();
        if overlay.get_rows().row_count() == 0 {
            return Err("The decoder did not return overlay records for this fixture.".into());
        }
        Ok(())
    }

    fn paint_preview(&self, window: &studio_app::AppWindow) {
        studio_app::render_picture(window, self.session.analysis(), self.session.preview());
        studio_app::render_preview(
            window,
            self.session.state(),
            self.session.preview(),
            preview::Dirty {
                picture: true,
                view: true,
                thumbs: false,
            },
        );
    }

    /// Zoom after laying out the open document, when Slint knows the physical stage size.
    pub fn zoom_viewer(
        &mut self,
        window: &studio_app::AppWindow,
        name: &str,
    ) -> Result<(), String> {
        slint::platform::update_timers_and_animations();
        self.session.preview_input(preview::Input::Resized {
            stage: stage_size(window),
            thumb: PictureBox::clamped(64, 36),
        });
        if matches!(name, "analyze-surface-menu" | "analyze-overlay-menu") {
            use slint::platform::{PointerEventButton, WindowEvent};
            let (x, offset) = if name == "analyze-surface-menu" {
                (64., 124.)
            } else {
                (164., 184.)
            };
            let y = match window.window().size().width {
                460 => 252.,
                760 => 156.,
                _ => 186.,
            };
            let position = slint::LogicalPosition::new(x, y);
            let button = PointerEventButton::Left;
            window
                .window()
                .dispatch_event(WindowEvent::PointerMoved { position });
            window
                .window()
                .dispatch_event(WindowEvent::PointerPressed { position, button });
            window
                .window()
                .dispatch_event(WindowEvent::PointerReleased { position, button });
            window.window().dispatch_event(WindowEvent::PointerMoved {
                position: slint::LogicalPosition::new(x, y + offset),
            });
            return Ok(());
        }
        if name == "analyze-region" {
            use slint::platform::{PointerEventButton, WindowEvent};
            self.wait_until(|session| !session.preview().waiting())?;
            self.paint_preview(window);
            window.window().dispatch_event(WindowEvent::PointerPressed {
                position: slint::LogicalPosition::new(108., 256.),
                button: PointerEventButton::Left,
            });
            window.window().dispatch_event(WindowEvent::PointerMoved {
                position: slint::LogicalPosition::new(298., 342.),
            });
            return Ok(());
        }
        let zoom = if name == "analyze-native" { 1 } else { 8 };
        self.session.preview_input(preview::Input::Zoom(zoom));
        if name == "analyze-zoom-pending" {
            self.paint_preview(window);
            return Ok(());
        }
        self.wait_until(|session| !session.preview().waiting())?;
        if name == "analyze-pan" {
            window.global::<studio_app::ViewerKeys>().set_pan_held(true);
            for _ in 0..32 {
                self.session
                    .preview_input(preview::Input::Pan { dx: 8, dy: -8 });
            }
            self.wait_until(|session| !session.preview().waiting())?;
        }
        if self.session.preview().view().viewer.magnification != i32::from(zoom) {
            return Err(format!("The viewer did not reach {zoom}:1."));
        }
        self.paint_preview(window);
        Ok(())
    }

    fn extraction(&mut self, window: &studio_app::AppWindow) -> Result<(), String> {
        self.session.preview_input(preview::Input::Seek(2));
        self.wait_until(|s| {
            s.preview()
                .view()
                .picture
                .is_some_and(|p| p.header.frame == 2)
        })?;
        self.settle()?;
        self.input(Input::EvidenceView(4));
        self.settle()?;
        self.input(Input::PreviewExtraction);
        self.settle()?;
        studio_app::render_analysis(window, self.session.analysis());
        let refs = window.global::<studio_app::References>();
        if !refs.get_range().contains("Keep unit indices 0–2") {
            return Err(format!("Missing output 2. {}", refs.get_status()));
        }
        Ok(())
    }

    fn entropy(
        &mut self,
        window: &studio_app::AppWindow,
        adaptive: bool,
        long: bool,
    ) -> Result<(), Box<dyn std::error::Error>> {
        let compare = adaptive && long;
        self.input(Input::EvidenceView(7));
        self.input(Input::Entropy(EntropyInput::Read));
        self.settle()?;
        if compare {
            self.divergence()?;
        } else if adaptive {
            self.input(Input::Entropy(EntropyInput::Pick(6)));
        } else if long {
            self.input(Input::Entropy(EntropyInput::Move(i32::MAX)));
        }
        studio_app::render_analysis(window, self.session.analysis());
        let entropy = window.global::<studio_app::EntropyView>();
        if compare && !entropy.get_comparison().contains("ordinal 6 (all_zero)") {
            return Err("Missing entropy difference at ordinal 6.".into());
        }
        if adaptive && !entropy.get_copied_symbol().contains("[31530]\t[31684]") {
            return Err(format!(
                "Missing CDF update. {} {}",
                entropy.get_status(),
                entropy.get_detail()
            )
            .into());
        }
        if slint::Model::row_count(&entropy.get_rows()) == 0 {
            return Err(format!("No captured entropy symbols. {}", entropy.get_status()).into());
        }
        if long
            && !adaptive
            && usize::try_from(entropy.get_selected()).ok()
                != slint::Model::row_count(&entropy.get_rows()).checked_sub(1)
        {
            return Err("The last symbol is not selected.".into());
        }
        if long && !adaptive {
            show_inspector(window);
            match window.window().size().width {
                460 => scroll_inspector(window, 220., 300., 220.),
                760 => scroll_inspector(window, 650., 210., 220.),
                _ => scroll_inspector(window, 1180., 300., 220.),
            }
        } else if adaptive {
            show_inspector(window);
            match window.window().size().width {
                460 if compare => scroll_inspector(window, 220., 300., 101.),
                760 if compare => scroll_inspector(window, 650., 210., 158.),
                _ if compare => scroll_inspector(window, 1180., 300., 104.),
                460 => scroll_inspector(window, 220., 300., 289.),
                760 => scroll_inspector(window, 650., 210., 357.),
                _ => scroll_inspector(window, 1180., 300., 322.),
            }
        }
        Ok(())
    }

    fn divergence(&mut self) -> Result<(), Box<dyn std::error::Error>> {
        use studio_app::session::UiEffect;
        use studio_domain::blocks::EntropyTrace;
        let path = self.folder.path().join("evidence.json");
        for input in [EntropyInput::SaveTrace, EntropyInput::CompareTrace] {
            let outcome = self.session.analysis_input(Input::Entropy(input));
            let [UiEffect::ShowEntropyDialog { id, save }] = outcome.ui.as_slice() else {
                return Err("Missing entropy file request.".into());
            };
            let task = self
                .session
                .analysis()
                .entropy_file(*id)
                .ok_or("Missing entropy page.")?;
            let reply = task.run(&path, None);
            self.session.entropy_file_finished(reply);
            if *save {
                let mut trace: EntropyTrace = serde_json::from_slice(&std::fs::read(&path)?)?;
                trace.page.symbols[6]
                    .cdf_after
                    .as_mut()
                    .ok_or("Missing CDF.")?
                    .cutoffs_q15[0] = 31685;
                std::fs::write(&path, serde_json::to_vec(&trace)?)?;
            }
        }
        Ok(())
    }

    fn render_canvas_pair(
        &mut self,
        window: &studio_app::AppWindow,
    ) -> Result<(), Box<dyn std::error::Error>> {
        self.session.set_canvas(false, Instant::now());
        self.input(Input::GoTo("1877".into()));
        self.input(Input::EvidenceView(3));
        self.settle()?;
        self.choose_canvas(window)?;
        self.wait_until(|s| !s.preview().waiting())?;
        self.session.set_canvas(true, Instant::now());
        self.wait_until(|s| !s.canvas_pending())?;
        self.session
            .canvas_result()
            .ok_or("Missing canvas comparison.")?;
        studio_app::render(window, self.session.state(), Instant::now());
        studio_app::render_compare(window, self.session.compare());
        studio_app::render_canvases(window, &self.session);
        Ok(())
    }

    /// Shows the canvas of the first layer row that has one.
    fn choose_canvas(&mut self, window: &studio_app::AppWindow) -> Result<(), String> {
        studio_app::render_analysis(window, self.session.analysis());
        let row = window
            .global::<studio_app::Layers>()
            .get_rows()
            .iter()
            .position(|row| row.can_show_canvas)
            .and_then(|row| i32::try_from(row).ok())
            .ok_or("No layer row has a canvas.")?;
        self.input(Input::Layer(studio_app::analysis::LayerInput::Canvas(row)));
        Ok(())
    }

    fn show_canvas(&mut self, window: &studio_app::AppWindow, name: &str) -> Result<(), String> {
        let stage = stage_size(window);
        self.session.preview_input(preview::Input::Resized {
            stage,
            thumb: PictureBox::clamped(64, 36),
        });
        self.choose_canvas(window)?;
        self.wait_until(|s| {
            s.preview().view().picture.is_some_and(|p| {
                matches!(
                    p.header.origin,
                    studio_domain::preview::PictureOrigin::Canvas(_)
                )
            })
        })?;
        if name != "analyze-atlas" {
            self.session.preview_input(preview::Input::ReadSample {
                x: Some(20),
                y: Some(8),
            });
            self.wait_until(|s| s.preview().view().viewer.can_choose_input)?;
        }
        Ok(())
    }

    pub fn results(&mut self, window: &studio_app::AppWindow, name: &str) -> Result<(), String> {
        let form = studio_app::ExportForm {
            threads: "1".into(),
            runs: "5".into(),
            measure_stages: true,
            ..Default::default()
        };
        for file in ["baseline.json", "repeat.json"] {
            let plan = self
                .session
                .export_draft(studio_app::ExportPurpose::Benchmark)?
                .plan(&form)?;
            self.session
                .export_start(plan.requests(&self.folder.path().join(file)));
            if let Some(why) = self.session.export_notice() {
                return Err(why.to_owned());
            }
            self.wait_until(|s| !s.export_active())?;
        }
        studio_app::render_jobs(window, &self.session.jobs());
        let index = window
            .get_jobs()
            .iter()
            .position(|row| row.can_benchmark)
            .ok_or("Missing benchmark")?;
        self.session.open_benchmark(index);
        self.wait_until(|s| !s.benchmark_busy())?;
        self.session.render_benchmark(window);
        let view = window.global::<studio_app::BenchmarkResults>();
        if !view.get_ready() || view.get_hot().row_count() == 0 {
            return Err(format!("Missing measurements. {}", view.get_message()));
        }
        if name == "analyze-results-tasks" {
            view.set_page(1);
        } else if name == "analyze-results-setup" {
            view.set_page(2);
        } else if name == "analyze-results-pair" {
            let item = view.get_options().row_data(1).ok_or("Missing repeat")?;
            let id = item
                .split_once(" · ")
                .and_then(|(id, _)| id.parse().ok())
                .ok_or("Missing ID")?;
            self.session.compare_benchmark(id);
            self.wait_until(|s| !s.benchmark_busy())?;
            self.session.render_benchmark(window);
        }
        window.invoke_show_jobs();
        Ok(())
    }

    fn playback_file(&self, name: &str) -> Result<PathBuf, String> {
        let path = if matches!(
            name,
            "analyze-extraction"
                | "analyze-extract-consent"
                | "analyze-results"
                | "analyze-results-tasks"
                | "analyze-results-setup"
                | "analyze-results-pair"
        ) {
            self.file(
                "three outputs.ivf",
                include_bytes!("../../../studio-engine/tests/inspect/fixtures/c16-closure-10.ivf"),
            )?
        } else if name == "analyze-playing" {
            self.file(
                "playback.ivf",
                include_bytes!("../../../studio-engine/tests/preview/fixtures/syn-3frame-filmgrain-inter-64x64-10bit.ivf"),
            )?
        } else if name == "analyze-fit" || zoom_scenario(name) {
            self.file("wide.ivf", WIDE)?
        } else if name == "analyze-entropy-state" {
            self.file("adaptation.ivf", include_bytes!(
                "../../../studio-engine/tests/inspect/fixtures/syn-segment-cdf-inheritance-96x96-q140.ivf"
            ))?
        } else if name == "analyze-residual" {
            self.file("transform.ivf",include_bytes!("../../../studio-engine/tests/preview/fixtures/syn-mrl-padded-444-67x67-10bit-q120.ivf"))?
        } else if matches!(name, "analyze-pq-rgb" | "analyze-pq-y") {
            self.file(
                "PQ.ivf",
                include_bytes!(
                    "../../../studio-engine/tests/preview/fixtures/syn-pq-420-10bit-64x64.ivf"
                ),
            )?
        } else if name == "analyze-hdr-scopes" {
            self.file(
                "HDR metadata.obu",
                include_bytes!(
                    "../../../studio-engine/tests/inspect/fixtures/c19-hdr-metadata.obu"
                ),
            )?
        } else if stage_scenario(name) || name == "analyze-scopes" {
            self.file("stage samples.ivf", include_bytes!(
                "../../../studio-engine/tests/preview/fixtures/syn-3frame-padded-filters-422-134x69-10bit-q150.ivf"
            ))?
        } else if let Some(path) = std::env::var_os("STUDIO_PLAYBACK_FIXTURE") {
            PathBuf::from(path)
        } else if inspect_tab(name).is_some() {
            self.file(
                "four pictures.ivf",
                include_bytes!("../../../studio-engine/tests/preview/fixtures/syn-4frame-dct-adst-tools-off-200x104.ivf"),
            )?
        } else {
            self.file(
                "playback-fixture.ivf",
                include_bytes!(
                    "../../../studio-engine/tests/preview/fixtures/syn-luma-palette2-row-mono-16x16-q0.ivf"
                ),
            )?
        };
        path.canonicalize().map_err(|e| e.to_string())
    }

    fn playback(&mut self, window: &studio_app::AppWindow, name: &str) -> Result<(), String> {
        if canvas_scenario(name) {
            return self.show_canvas(window, name);
        }
        self.session.preview_input(preview::Input::Resized {
            stage: stage_size(window),
            thumb: PictureBox::clamped(64, 36),
        });
        self.session
            .filmstrip_input(preview::FilmstripInput::SetViewport {
                first: 0,
                visible: 8,
            });
        if name != "analyze-restored" {
            let path = self.playback_file(name)?;
            self.input(Input::Open(vec![path]));
        }
        if matches!(name, "analyze-hdr-scopes" | "analyze-pq-y") {
            // Select a native plane after open resets the RGB surface.
            self.settle()?;
            self.session
                .preview_input(preview::Input::Surface(PictureSurface::Y));
        }
        self.wait_until(|session| {
            let preview_done = matches!(
                session.preview().view().state,
                StageState::Picture | StageState::Unavailable
            );
            let timeline_done = session
                .analysis()
                .shown()
                .is_some_and(|doc| doc.timeline().page().is_some_and(|page| page.complete));
            preview_done
                && timeline_done
                && thumbnails_ready(session.preview())
                && !session.analysis().waiting()
        })?;
        if self
            .session
            .analysis()
            .shown()
            .and_then(studio_app::analysis::Document::summary)
            .is_none_or(|summary| summary.digest.is_none())
        {
            return Err("The inspection engine could not verify the file for playback.".into());
        }
        if matches!(name, "analyze-scopes" | "analyze-hdr-scopes") {
            self.input(Input::ChooseInspectDetail(
                studio_app::analysis::InspectDetail::Scopes.as_index(),
            ));
            self.session
                .preview_input(preview::Input::Surface(PictureSurface::Y));
            self.wait_until(|session| !session.preview().waiting())?;
            if name == "analyze-hdr-scopes" {
                self.session.preview_input(preview::Input::SeekOutput(4));
                self.wait_until(|session| !session.preview().waiting())?;
            }
        }
        let view = self.session.preview().view();
        if name == "analyze-pq-rgb" {
            return if view.state == StageState::Unavailable && view.message.contains("PQ") {
                Ok(())
            } else {
                Err("Expected the PQ refusal in RGB view.".into())
            };
        }
        if view.state != StageState::Picture {
            return Err(view.message);
        }
        if name == "analyze-sample" {
            self.session
                .preview_input(preview::Input::Surface(PictureSurface::Y));
            self.session.preview_input(preview::Input::Zoom(4));
            self.wait_until(|session| {
                session.preview().view().picture.is_some_and(|picture| {
                    matches!(picture.header.view, PictureView::Zoom { factor: 4, .. })
                }) || session.preview().view().state == StageState::Unavailable
            })?;
            return self.sample();
        }
        Ok(())
    }
    fn sample(&mut self) -> Result<(), String> {
        let picture = self
            .session
            .preview()
            .view()
            .picture
            .ok_or("The worker did not return a picture.")?;
        let PictureView::Zoom { x, y, .. } = picture.header.view else {
            return Err("The worker did not return the zoomed region.".into());
        };
        self.session.preview_input(preview::Input::ReadSample {
            x: Some(x + u32::from(picture.header.width) / 2),
            y: Some(y + u32::from(picture.header.height) / 2),
        });
        self.wait_until(|session| {
            let view = session.preview().view();
            view.viewer.reading.is_some()
                || !view.viewer.sample_text.is_empty()
                || view.state == StageState::Unavailable
        })?;
        let view = self.session.preview().view();
        if view.viewer.reading.is_none() {
            return Err(if view.viewer.sample_text.is_empty() {
                view.message
            } else {
                view.viewer.sample_text
            });
        }
        Ok(())
    }
}

fn stage_size(window: &studio_app::AppWindow) -> PictureBox {
    PictureBox::viewport(
        u32::try_from(window.get_stage_px_width()).unwrap_or(1),
        u32::try_from(window.get_stage_px_height()).unwrap_or(1),
    )
}

/// Restore the default Inspect view after expanding the timeline. For
/// changed and missing files, remember a selection in the previous file.
fn restored(path: PathBuf, read: Option<(SourceFingerprint, u64)>) -> AppState {
    let saved = Saved {
        path,
        origin: Origin::File,
        restore: read.map(|(fingerprint, selected)| Restore {
            fingerprint,
            digest: None,
            selected: Some(selected),
            filter: RowFilter::default(),
            bytes_shown: true,
            tab: 0,
            layer: studio_domain::layers::LayerDecodeSelection::Default,
            grain: studio_domain::preview::GrainPolicy::Apply,
            surface: studio_domain::preview::PictureSurface::Rgb,
            zoom: 0,
        }),
    };
    AppState::new(Startup {
        recovered: Some(Recovered {
            exports: studio_app::export_jobs::ExportJobs::default(),
            workbench: None,
            reduce_motion: None,
            items: Vec::new(),
            next_id: 1,
            settings: INITIAL_SETTINGS.into(),
            cleanups: Vec::new(),
            staged: Vec::new(),
            kept_staged: Vec::new(),
            dropped: 0,
            view: RestoredView {
                experiment: None,
                curves: None,
                workspace: Workspace::Analyze,
                documents: vec![saved],
                shown: 0,
                dropped: 0,
                unreadable: None,
                comparison: None,
                investigation: studio_app::investigation::Record::default(),
                metrics: None,
                earlier_metrics: Vec::new(),
                layout: studio_app::analysis::Layout {
                    timeline: true,
                    timeline_table: true,
                },
            },
        }),
        problem: None,
        graphics: None,
    })
}

/// The Analyze state of `name`, `Ok(None)` when it is no Analyze scenario.
#[allow(clippy::too_many_lines)]
pub fn scenario(name: &str) -> Result<Option<Scenario>, String> {
    if !name.starts_with("analyze-") {
        return Ok(None);
    }
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let engine = exe
        .parent()
        .and_then(|examples| examples.parent())
        .map(|profile| profile.join(format!("{ENGINE_NAME}{}", std::env::consts::EXE_SUFFIX)))
        .filter(|path| path.is_file())
        .ok_or("build the engine first: cargo build -p studio-engine")?;
    let folder = TempDirGuard::new(create_private_temp_dir("studio-snapshot")?);
    let (tx, rx) = mpsc::channel();
    let post = Arc::new(move |route, delivery| {
        let _ = tx.send((route, delivery));
    });
    let previous = Some((
        SourceFingerprint {
            len: 4096,
            modified: Some((1_795_000_000, 0)),
        },
        7,
    ));
    let state = match name {
        "analyze-restoring" | "analyze-restored" => {
            let path = folder.path().join("wide.ivf");
            std::fs::write(&path, WIDE).map_err(|e| e.to_string())?;
            let fingerprint = SourceFingerprint::of(&path.metadata().map_err(|e| e.to_string())?);
            restored(
                path,
                (name == "analyze-restoring").then_some((fingerprint, 1)),
            )
        }
        "analyze-changed" => {
            let changed_path = folder.path().join("park walk.ivf");
            std::fs::write(&changed_path, ivf()).map_err(|e| e.to_string())?;
            restored(changed_path, previous)
        }
        "analyze-missing" => restored(
            PathBuf::from("/home/user/Videos/drone over the jetty.ivf"),
            previous,
        ),
        _ => AppState::default(),
    };
    let journal = if name.starts_with("analyze-results") {
        Some(
            studio_app::journal::Writer::spawn(folder.path().join("jobs.json"), |_| {})
                .map_err(|why| why.to_string())?,
        )
    } else {
        None
    };
    let mut scenario = Scenario {
        session: Box::new(Session::new(state, Ok(engine), post, journal)),
        rx,
        folder,
        views: std::rc::Rc::default(),
    };
    scenario.session.dispatch(
        Intent::WorkspaceRequested(Workspace::Analyze),
        Instant::now(),
    );
    match name {
        "analyze-empty"
        | "analyze-playback"
        | "analyze-playing"
        | "analyze-scopes"
        | "analyze-hdr-scopes"
        | "analyze-pq-rgb"
        | "analyze-pq-y"
        | "analyze-fit"
        | "analyze-zoom"
        | "analyze-zoom-pending"
        | "analyze-pan"
        | "analyze-region"
        | "analyze-native"
        | "analyze-surface-menu"
        | "analyze-overlay-menu"
        | "analyze-extraction"
        | "analyze-extract-consent"
        | "analyze-compact"
        | "analyze-sample"
        | "analyze-export-setup"
        | "analyze-benchmark"
        | "analyze-focus-viewer"
        | "analyze-activity"
        | "analyze-statistics" => {}
        name if overlay_mode(name).is_some()
            || stage_scenario(name)
            || inspect_tab(name).is_some() => {}
        name if canvas_scenario(name) || name.starts_with("analyze-results") => {
            scenario.session.start_hello(
                studio_domain::protocol::BuildIdentity {
                    name: "Studio snapshot".into(),
                    version: env!("CARGO_PKG_VERSION").into(),
                },
                Instant::now(),
            );
            scenario.wait_until(|s| s.state().capabilities().is_some())?;
            if name.starts_with("analyze-results") {
                return Ok(Some(scenario));
            }
            let bytes: &[u8] = if name == "analyze-atlas" {
                include_bytes!(
                    "../../../studio-engine/tests/inspect/fixtures/syn-atlas-multistream-side-by-side-8bit.obu"
                )
            } else {
                include_bytes!(
                    "../../../studio-engine/tests/inspect/fixtures/syn-atlas-alpha-paired-8bit.obu"
                )
            };
            let path = scenario.file("mosaic.obu", bytes)?;
            scenario.input(Input::Open(vec![path]));
            scenario.settle()?;
            scenario.input(Input::GoTo("37".into()));
            scenario.input(Input::EvidenceView(3));
            scenario.settle()?;
        }
        "analyze-layers" | "analyze-hdr" => layer_evidence(&mut scenario, name)?,
        "analyze-buffer" => {
            use studio_app::analysis::BufferInput;
            let bytes =
                include_bytes!("../../../studio-engine/tests/inspect/fixtures/c12-8bit.obu");
            let path = scenario.file("buffer.obu", bytes)?;
            scenario.input(Input::Open(vec![path]));
            scenario.settle()?;
            scenario.input(Input::ChooseTask(2));
            scenario.settle()?;
            scenario.input(Input::Buffer(BufferInput::Read));
            scenario.settle()?;
            scenario.input(Input::Buffer(BufferInput::Select(6)));
        }
        "analyze-coding-tools" => coding_tools(&mut scenario)?,
        "analyze-long-timeline" => long_timeline(&mut scenario)?,
        "analyze-blocks-8bit" | "analyze-blocks-10bit" => block_evidence(&mut scenario, name)?,
        "analyze-opening" => {
            // Asked for, and never answered here.
            let path = scenario.file("park walk.ivf", &ivf())?;
            scenario.input(Input::Open(vec![path]));
        }
        "analyze-ivf" | "analyze-filtered" | "analyze-trace-return" => {
            let path = scenario.file("park walk.ivf", &ivf())?;
            scenario.input(Input::Open(vec![path]));
            scenario.settle()?;
            scenario.input(Input::ChooseTask(1));
            scenario.input(Input::RowClicked(7));
            scenario.settle()?;
            if name == "analyze-trace-return" {
                scenario.input(Input::EvidenceView(1));
                scenario.settle()?;
            }
            if name == "analyze-filtered" {
                let td = scenario
                    .session
                    .analysis()
                    .type_choices()
                    .iter()
                    .position(|k| *k == KindFilter::Obu { obu_type: 2 })
                    .and_then(|i| i32::try_from(i).ok())
                    .ok_or("no temporal delimiters")?;
                scenario.input(Input::TypeFilter(td));
                scenario.settle()?;
            }
        }
        "analyze-case" | "analyze-case-consent" => {
            linked_evidence(&mut scenario, false, &[1, 8, 2, 8, 0, 1, 8])?;
            scenario.session.preview_reduction();
            scenario.wait_until(|s| s.reduction_preview().is_some())?;
        }
        "analyze-syntax" | "analyze-findings" => {
            linked_evidence(&mut scenario, name == "analyze-syntax", &[1, 8, 2, 8, 0])?;
        }
        "analyze-syntax-frame" => {
            let bytes = include_bytes!(
                "../../../studio-engine/tests/inspect/fixtures/syn-gdf-xtile-lr-512x256-q190.ivf"
            );
            let path = scenario.file("park walk.ivf", bytes)?;
            scenario.input(Input::Open(vec![path]));
            scenario.settle()?;
            scenario.input(Input::ChooseTask(1));
            scenario.input(Input::RowClicked(4));
            scenario.settle()?;
        }
        "analyze-damaged" => {
            let path = scenario.file("cut short.obu", &TRUNCATED)?;
            scenario.input(Input::Open(vec![path]));
            scenario.settle()?;
            scenario.input(Input::ChooseTask(1));
            scenario.input(Input::RowClicked(2));
            scenario.settle()?;
        }
        "analyze-jobs" => {
            for (name, bytes) in [("park walk.ivf", &ivf()[..]), ("cut short.obu", &TRUNCATED)] {
                let path = scenario.file(name, bytes)?;
                scenario.input(Input::Open(vec![path]));
                scenario.settle()?;
            }
            // Asked for, and never answered here: reading, then queued.
            for name in ["drone over the jetty.ivf", "harbour at dusk.obu"] {
                let path = scenario.file(name, &ivf())?;
                scenario.input(Input::Open(vec![path]));
            }
            scenario.input(Input::Show(0));
        }
        "analyze-changed" | "analyze-missing" => scenario.settle()?,
        "analyze-restoring" => scenario.wait_until(|s| {
            s.analysis()
                .shown()
                .is_some_and(|doc| doc.timeline().can_cancel())
        })?,
        "analyze-restored" => {
            scenario.settle()?;
            if scenario.session.analysis().workbench().task
                != studio_app::analysis::AnalyzeTask::Inspect
            {
                return Err("The restored timeline displaced Inspect.".into());
            }
        }
        "analyze-failed" => {
            let path = scenario.file("notes.txt", b"not a stream")?;
            scenario.input(Input::Open(vec![path]));
            scenario.settle()?;
            let failed = scenario
                .session
                .analysis()
                .shown()
                .is_some_and(|d| matches!(d.phase(), Phase::Failed { .. }));
            if !failed {
                return Err("the engine opened a text file".into());
            }
        }
        other => return Err(format!("unknown scenario {other:?}")),
    }
    Ok(Some(scenario))
}

/// Scenarios that zoom only once the stage has its physical dimensions.
pub(super) fn zoom_scenario(name: &str) -> bool {
    matches!(
        name,
        "analyze-zoom"
            | "analyze-zoom-pending"
            | "analyze-pan"
            | "analyze-region"
            | "analyze-native"
            | "analyze-surface-menu"
            | "analyze-overlay-menu"
    )
}

fn canvas_scenario(name: &str) -> bool {
    matches!(
        name,
        "analyze-atlas" | "analyze-alpha" | "analyze-canvas-pair"
    )
}

fn thumbnails_ready(preview: &preview::Preview) -> bool {
    let strip = preview.filmstrip();
    !strip.available
        || (!strip.items.is_empty()
            && strip.items.iter().all(|cell| {
                !matches!(
                    cell.state,
                    preview::FilmstripCellState::Queued | preview::FilmstripCellState::Decoding
                )
            }))
}

fn playback_scenario(name: &str) -> bool {
    canvas_scenario(name)
        || inspect_tab(name).is_some()
        || matches!(
            name,
            "analyze-playback"
                | "analyze-playing"
                | "analyze-restored"
                | "analyze-scopes"
                | "analyze-hdr-scopes"
                | "analyze-pq-rgb"
                | "analyze-pq-y"
                | "analyze-fit"
                | "analyze-zoom"
                | "analyze-zoom-pending"
                | "analyze-pan"
                | "analyze-region"
                | "analyze-native"
                | "analyze-surface-menu"
                | "analyze-overlay-menu"
                | "analyze-extraction"
                | "analyze-extract-consent"
                | "analyze-compact"
                | "analyze-sample"
                | "analyze-export-setup"
                | "analyze-results"
                | "analyze-results-tasks"
                | "analyze-results-setup"
                | "analyze-results-pair"
                | "analyze-benchmark"
                | "analyze-focus-viewer"
                | "analyze-activity"
                | "analyze-statistics"
        )
}

fn stage_scenario(name: &str) -> bool {
    matches!(
        name,
        "analyze-stage-region"
            | "analyze-prediction"
            | "analyze-read"
            | "analyze-ccso"
            | "analyze-reconstruction"
            | "analyze-residual"
    )
}

fn stage_region(
    scenario: &mut Scenario,
    window: &studio_app::AppWindow,
    name: &str,
) -> Result<(), String> {
    use studio_app::analysis::StageInput;
    let (plane, stage, x, y, expected) = match name {
        "analyze-residual" => (0, 1, "65", "58", "signed residual = 3"),
        "analyze-reconstruction" => (0, 2, "65", "56", "659 − 658 = 1"),
        "analyze-ccso" => (0, 5, "127", "50", "CCSO = 895"),
        "analyze-read" => (1, 0, "0", "64", "425 × -2"),
        "analyze-prediction" => (1, 0, "0", "64", "prediction = 455"),
        _ => (1, 1, "32", "32", "A -184"),
    };
    let residual = name == "analyze-residual";
    let explain = name != "analyze-stage-region";
    if !residual {
        scenario.session.preview_input(preview::Input::Seek(1));
        scenario.wait_until(|s| {
            s.preview()
                .view()
                .picture
                .is_some_and(|p| p.header.frame == 1)
        })?;
    }
    scenario.input(Input::GoTo(if residual { "62" } else { "7835" }.into()));
    scenario.settle()?;
    scenario.input(Input::EvidenceView(6));
    scenario.input(Input::Stage(StageInput::Capture(
        plane,
        "0".into(),
        "0".into(),
        false,
    )));
    scenario.settle()?;
    scenario.input(Input::Stage(StageInput::Choose(false, stage)));
    scenario.input(Input::Stage(StageInput::Browse(Default::default())));
    scenario.input(Input::Stage(StageInput::Sample(x.into(), y.into())));
    scenario.settle()?;
    if explain {
        scenario.input(Input::Stage(StageInput::Explain));
        scenario.settle()?;
        if name == "analyze-read" {
            scenario.input(Input::Stage(StageInput::Follow(0)));
            scenario.settle()?;
        }
    }
    scenario.bind(window);
    studio_app::render_analysis(window, scenario.session.analysis());
    let ui = window.global::<studio_app::StageInspector>();
    if !ui.get_visual_a()
        || !ui.get_visual_b()
        || !ui.get_can_export_a()
        || !ui.get_can_export_b()
        || !(if explain {
            ui.get_explanation()
        } else {
            ui.get_sample_text()
        })
        .contains(expected)
    {
        return Err(format!(
            "Missing stage observation. {} {}",
            ui.get_status(),
            ui.get_sample_text()
        ));
    }
    show_inspector(window);
    // Reveal the native export controls below the pictures in shorter windows.
    if !explain {
        match window.window().size().width {
            460 => scroll_inspector(window, 220., 300., 195.),
            760 => scroll_inspector(window, 650., 210., 195.),
            _ => {}
        }
    }
    Ok(())
}

fn show_inspector(window: &studio_app::AppWindow) {
    if window.window().size().width == 460 {
        use slint::platform::{PointerEventButton, WindowEvent};
        let position = slint::LogicalPosition::new(175., 197.);
        let button = PointerEventButton::Left;
        window
            .window()
            .dispatch_event(WindowEvent::PointerMoved { position });
        window
            .window()
            .dispatch_event(WindowEvent::PointerPressed { position, button });
        window
            .window()
            .dispatch_event(WindowEvent::PointerReleased { position, button });
    }
}

fn scroll_inspector(window: &studio_app::AppWindow, x: f32, y: f32, distance: f32) {
    let position = slint::LogicalPosition::new(x, y);
    window
        .window()
        .dispatch_event(slint::platform::WindowEvent::PointerScrolled {
            position,
            delta_x: 0.,
            delta_y: -distance,
        });
}

fn coding_tools(scenario: &mut Scenario) -> Result<(), String> {
    use studio_app::analysis::StatisticsInput;
    use studio_domain::statistics::{BlockFilter, CapturePolicy, Tool};

    let bytes = include_bytes!(
        "../../../studio-engine/tests/inspect/fixtures/syn-2frame-sameref-compound-64x32-10bit-q150.ivf"
    );
    let path = scenario.file("coding tools.ivf", bytes)?;
    scenario.input(Input::Open(vec![path]));
    scenario.settle()?;
    scenario.input(Input::ChooseTask(2));
    scenario.settle()?;
    scenario.input(Input::Statistics(StatisticsInput::Read(
        CapturePolicy {
            costs: true,
            ..CapturePolicy::default()
        },
        BlockFilter {
            tool: Some(Tool::AdaptiveMvd),
            ..BlockFilter::default()
        },
    )));
    scenario.settle()
}

fn long_timeline(scenario: &mut Scenario) -> Result<(), String> {
    use studio_domain::timeline::TimelineView;

    let clip = include_bytes!(
        "../../../studio-engine/tests/inspect/fixtures/syn-2frame-sameref-compound-64x32-10bit-q150.ivf"
    );
    let mut bytes = clip[..32].to_vec();
    bytes[24..28].copy_from_slice(&600_u32.to_le_bytes());
    bytes.extend(clip[32..].repeat(300));
    let path = scenario.file("long.ivf", &bytes)?;
    scenario.input(Input::Open(vec![path]));
    scenario.settle()?;
    scenario.input(Input::ChooseTask(2));
    scenario.settle()?;
    scenario.input(Input::TimelineRange {
        view: TimelineView::Coded,
        first: 0,
        limit: 300,
    });
    scenario.settle()
}

fn block_evidence(scenario: &mut Scenario, name: &str) -> Result<(), String> {
    let (bytes, offset): (&[u8], u64) = if name == "analyze-blocks-8bit" {
        (
            include_bytes!(
                "../../../studio-engine/tests/preview/fixtures/syn-luma-palette2-row-mono-16x16-q0.ivf"
            ),
            59,
        )
    } else {
        (
            include_bytes!(
                "../../../studio-engine/tests/preview/fixtures/syn-mrl-padded-444-67x67-10bit-q120.ivf"
            ),
            62,
        )
    };
    let path = scenario.file(&format!("{name}.ivf"), bytes)?;
    scenario.input(Input::Open(vec![path]));
    scenario.settle()?;
    scenario.input(Input::GoTo(offset.to_string()));
    scenario.settle()?;
    scenario.input(Input::EvidenceView(5));
    scenario.input(Input::InspectBlocks);
    scenario.settle()
}

fn layer_evidence(scenario: &mut Scenario, name: &str) -> Result<(), String> {
    let (label, bytes, offset) = if name == "analyze-hdr" {
        (
            "HDR metadata.obu",
            include_bytes!("../../../studio-engine/tests/inspect/fixtures/c19-hdr-metadata.obu")
                .as_slice(),
            "1421",
        )
    } else {
        (
            "content interpretation.ivf",
            include_bytes!(
                "../../../studio-engine/tests/inspect/fixtures/syn-output-ci-2frame-64x64.ivf"
            )
            .as_slice(),
            "83",
        )
    };
    let path = scenario.file(label, bytes)?;
    scenario.input(Input::Open(vec![path]));
    scenario.settle()?;
    scenario.input(Input::GoTo(offset.into()));
    scenario.input(Input::EvidenceView(3));
    scenario.settle()
}

fn linked_evidence(scenario: &mut Scenario, syntax: bool, bytes: &[u8]) -> Result<(), String> {
    let path = scenario.file("bad trailing bit.obu", bytes)?;
    scenario.input(Input::Open(vec![path]));
    scenario.settle()?;
    scenario.input(Input::Validate);
    scenario.settle()?;
    scenario.input(Input::EvidenceRule(
        "trailing-bits/missing-one-bit".to_owned(),
    ));
    scenario.input(Input::EvidencePick(0));
    scenario.settle()?;
    if syntax {
        scenario.input(Input::EvidenceView(1));
        scenario.settle()?;
    } else {
        scenario.input(Input::EvidenceView(2));
        scenario.settle()?;
    }
    Ok(())
}
