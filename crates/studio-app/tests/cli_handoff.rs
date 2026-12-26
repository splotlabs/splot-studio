// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! CLI results in the compiled Investigation panel.

use std::cell::RefCell;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use std::rc::Rc;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::Value;
use slint::language::ColorScheme;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Key, Platform, WindowAdapter, WindowEvent};
use slint::{
    ComponentHandle, LogicalPosition, LogicalSize, Model, PhysicalSize, PlatformError, Rgb8Pixel,
    SharedString,
};
use studio_app::engine::ENGINE_NAME;
use studio_app::investigation::{self, Input, read_open};
use studio_app::session::{Session, UiEffect};
use studio_app::state::{AppState, Startup};
use studio_app::{AppWindow, Investigation, Palette};
use studio_domain::compare::baseline::{CoveragePolicy, Regression, Threshold};
use studio_domain::compare::metrics::{Coverage, MetricRange};
use studio_domain::compare::task::MetricResult;
use studio_domain::protocol::BuildIdentity;
use studio_domain::task::{
    PublicationFailure, TaskReport, TaskStatus, ValidateOutcome, ValidateResult,
};
use studio_domain::validation::ValidationCompletion;

#[path = "../../studio-engine/tests/common/metric_vector.rs"]
mod metric_vector;

const IVF: &[u8] =
    include_bytes!("../../studio-engine/tests/inspect/fixtures/syn-hrect-intra-64x64-q120.ivf");
const USER_NOTE: &str = "My observation.";
const NOTE: &str = "<img src=outside.ivf> $(touch outside.ivf)";

struct Scratch(PathBuf);

impl Scratch {
    fn new() -> Self {
        // Tests of one process can read the same clock value.
        static NEXT: AtomicU32 = AtomicU32::new(0);
        let time = ok(SystemTime::now().duration_since(UNIX_EPOCH)).as_nanos();
        let path = std::env::temp_dir().join(format!(
            "studio-cli-handoff-{}-{}-{time}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        ok(fs::create_dir(&path));
        Self(path)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

struct Headless(Rc<MinimalSoftwareWindow>);

impl Platform for Headless {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, PlatformError> {
        Ok(self.0.clone())
    }
}

/// The value of `result`. An error panics at the line of the caller; a
/// closure in this body would report its own line.
#[track_caller]
fn ok<T, E: std::fmt::Display>(result: Result<T, E>) -> T {
    match result {
        Ok(value) => value,
        Err(error) => unreachable!("{error}"),
    }
}

fn run(command: &mut Command, code: i32) -> Output {
    let output = ok(command.output());
    assert_eq!(
        output.status.code(),
        Some(code),
        "{command:?}: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    output
}

fn json(path: &Path) -> Value {
    ok(serde_json::from_slice(&ok(fs::read(path))))
}

fn write_json(path: &Path, value: &Value) {
    ok(fs::write(path, ok(serde_json::to_vec(value))));
}

fn open(session: &mut Session, window: &AppWindow, path: &Path) {
    match read_open(path) {
        Ok(file) => {
            let outcome = session.investigation_file_opened(file, Instant::now());
            assert_eq!(outcome.ui, [] as [UiEffect; 0]);
            assert!(session.analysis().shown().is_none());
            assert!(!session.inspecting());
        }
        Err(error) => session.investigation_said(error.to_string(), true),
    }
    studio_app::render_investigation(window, session);
}

fn relink(session: &mut Session, window: &AppWindow, index: usize, path: &Path) {
    let reference = session
        .investigation_reference(index)
        .unwrap_or_else(|| unreachable!("source {index}"));
    let result = investigation::verify_source(path, &reference, &|| false);
    session.investigation_relinked(index, result);
    studio_app::render_investigation(window, session);
}

fn session(engine: PathBuf) -> Session {
    let (tx, rx) = mpsc::channel();
    let post = Arc::new(move |route, delivery| {
        let _ = tx.send((route, delivery));
    });
    let mut session = Session::new(AppState::new(Startup::default()), Ok(engine), post, None);
    session.start_hello(
        BuildIdentity {
            name: "test".into(),
            version: "0".into(),
        },
        Instant::now(),
    );
    let deadline = Instant::now() + Duration::from_secs(30);
    while session.state().capabilities().is_none() {
        let (route, delivery) =
            ok(rx.recv_timeout(deadline.saturating_duration_since(Instant::now())));
        session.deliver(route, delivery, Instant::now());
    }
    session
}

fn assert_source(window: &AppWindow, index: usize, expected: &str) {
    let sources = window.global::<Investigation>().get_result_sources();
    let row = sources
        .row_data(index)
        .unwrap_or_else(|| unreachable!("source {index}"));
    assert!(row.state.contains(expected), "{:?}", row.state);
}

fn check_relink(session: &mut Session, window: &AppWindow, input: &Path) {
    relink(session, window, 0, input);
    assert_source(window, 0, "Verified at relink");
    let moved = input.with_extension("moved");
    ok(fs::rename(input, &moved));
    relink(session, window, 0, input);
    assert_source(window, 0, "The file is missing.");
    relink(session, window, 0, &moved);
    assert_source(window, 0, "Verified at relink");

    let mut changed = ok(fs::read(&moved));
    let last = changed
        .last_mut()
        .unwrap_or_else(|| unreachable!("empty input"));
    *last ^= 1;
    ok(fs::write(input, changed));
    let modified = ok(ok(fs::metadata(&moved)).modified());
    ok(ok(fs::File::options().write(true).open(input)).set_modified(modified));
    relink(session, window, 0, input);
    assert_source(
        window,
        0,
        "The file does not match the saved length and SHA-256.",
    );
}

fn buffer_results(session: &mut Session, window: &AppWindow, work: &Path, engine: &Path) {
    let source = work.join("buffer.obu");
    let report = work.join("buffer.json");
    ok(fs::write(
        &source,
        include_bytes!("../../studio-engine/tests/inspect/fixtures/c12-reset.obu"),
    ));
    run(
        Command::new(engine)
            .arg("validate")
            .arg(&source)
            .args(["--buffer", "--json", "--report"])
            .arg(&report),
        0,
    );
    open(session, window, &report);
    let summary = window.global::<Investigation>().get_result_summary();
    assert!(summary.contains("16 events in 2 clock epochs"), "{summary}");
    let saved = json(&report);
    let mut broken = saved.clone();
    broken["result"]["buffer_pages"][1]["epoch"] = 0.into();
    write_json(&report, &broken);
    assert!(read_open(&report).is_err());
    let mut partial = saved;
    partial["result"]["buffer_pages"][1]["events"] = serde_json::json!([]);
    write_json(&report, &partial);
    assert!(read_open(&report).is_err());
}

fn validation_panel(
    session: &mut Session,
    window: &AppWindow,
    platform: &MinimalSoftwareWindow,
    work: &Path,
    input: &Path,
    report: &Path,
) {
    let panel = window.global::<Investigation>();
    window
        .global::<Palette>()
        .set_color_scheme(ColorScheme::Light);
    open(session, window, report);
    snapshot(
        window,
        "cli-validation-on-open.ppm",
        &pixels(window, platform),
    );
    assert_source(window, 0, "Choose a file");
    assert_eq!(panel.get_result_verdict(), "Validate · Partial");
    assert_eq!(panel.get_result_position(), "1 of 1");
    let selection = panel.get_result_record();
    assert!(
        selection.contains("ivf/truncated-frame-payload"),
        "{selection}"
    );
    assert!(panel.get_result_detail().contains("File byte 72."));
    let coverage = panel.get_result_summary();
    assert!(
        coverage.contains("Strict. Warnings fail validation."),
        "{coverage}"
    );
    assert!(
        coverage.contains("Malformed input. Checked 0 OBUs."),
        "{coverage}"
    );
    assert!(coverage.contains("Finalized no."), "{coverage}");

    let saved = json(report);
    let evidence: TaskReport<ValidateResult> = ok(serde_json::from_value(saved.clone()));
    assert_eq!(evidence.status, TaskStatus::Partial);
    let ValidateOutcome::Validated {
        digest, validation, ..
    } = evidence.result.outcome
    else {
        unreachable!("validation evidence");
    };
    assert_eq!(session.investigation_reference(0), Some(digest));
    assert_eq!(validation.completion, ValidationCompletion::MalformedInput);
    assert!(validation.strict);
    assert!(!validation.finalized);
    assert_eq!(validation.checked_obus, 0);
    let finding = &evidence.result.findings[0];
    assert_eq!(finding.rule_id, "ivf/truncated-frame-payload");
    assert_eq!(finding.file_offset, Some(72));
    assert_eq!(finding.bit_offset, None);

    let annotated = work.join("annotated.json");
    let mut saved = saved;
    saved["notes"] = NOTE.into();
    saved["studio_build_commit"] = format!("{}-dirty", "f".repeat(40)).into();
    write_json(&annotated, &saved);
    session.investigation_input(Input::Notes("First observation.".into()), Instant::now());
    open(session, window, &annotated);
    assert_eq!(panel.get_result_notes(), NOTE);
    assert_eq!(panel.get_notes(), "First observation.");

    session.investigation_input(Input::Notes(USER_NOTE.into()), Instant::now());
    open(session, window, &annotated);
    assert_eq!(panel.get_result_notes(), NOTE);
    assert_eq!(session.investigation().record().notes, USER_NOTE);

    check_relink(session, window, input);
    let trust = panel.get_result_trust();
    assert!(trust.contains("could not match the build listed in the report"));
    assert!(trust.contains("The report's origin is unverified."));
    assert_eq!(panel.get_result_notes(), NOTE);
    assert_eq!(panel.get_notes(), USER_NOTE);

    let invalid = work.join("invalid.json");
    let mut unknown = saved.clone();
    unknown["schema"] = 9_999.into();
    write_json(&invalid, &unknown);
    open(session, window, &invalid);
    assert!(panel.get_status_problem());
    assert_eq!(panel.get_notes(), USER_NOTE);

    saved["result"]["source"] = "../outside.ivf".into();
    write_json(&invalid, &saved);
    open(session, window, &invalid);
    assert!(panel.get_status_problem());
    assert_eq!(panel.get_notes(), USER_NOTE);
}

/// The file limit of a report is lower than the size of a full list.
#[test]
fn a_full_finding_list_fits_a_report_that_studio_opens() {
    let scratch = Scratch::new();
    let engine = PathBuf::from(env!("CARGO_BIN_EXE_splot-studio"))
        .with_file_name(format!("{ENGINE_NAME}{}", std::env::consts::EXE_SUFFIX));
    // A temporal delimiter must use the global layer. This one signals layer 5.
    let input = scratch.0.join("findings.obu");
    ok(fs::write(&input, [0x02, 0x88, 0x05].repeat(70_000)));
    let path = scratch.0.join("findings.json");
    run(
        Command::new(engine)
            .arg("validate")
            .arg(&input)
            .arg("--report")
            .arg(&path),
        3,
    );
    let evidence: TaskReport<ValidateResult> = ok(serde_json::from_value(json(&path)));
    let ValidateOutcome::Validated {
        validation,
        retained,
        ..
    } = evidence.result.outcome
    else {
        unreachable!("validation evidence");
    };
    assert_eq!(retained, evidence.result.findings.len() as u64);
    assert!((32_768..u64::from(validation.finding_limit)).contains(&retained));
    let all = validation.errors + validation.warnings + validation.info;
    assert_eq!(validation.omitted, all - retained);
    let limit = studio_domain::task::MAX_TASK_REPORT_BYTES as u64;
    let bytes = ok(fs::metadata(&path)).len();
    assert!((limit - 65_536..=limit).contains(&bytes), "{bytes}");
    assert!(read_open(&path).is_ok());
}

#[test]
fn cli_results_open_in_the_compiled_investigation_panel() {
    let scratch = Scratch::new();
    let work = &scratch.0;
    let engine = PathBuf::from(env!("CARGO_BIN_EXE_splot-studio"))
        .with_file_name(format!("{ENGINE_NAME}{}", std::env::consts::EXE_SUFFIX));
    let truncated = work.join("truncaté.ivf");
    assert_eq!(IVF.len(), 73);
    ok(fs::write(&truncated, &IVF[..72]));
    let (a, b, baseline) = regression_fixture(work, &engine);
    let redirected = publication_failures(work, &engine, &a, &b, &baseline);
    let reports = if let Some(path) = std::env::var_os("SPLOT_STUDIO_CLI_ARTIFACTS") {
        let reports = PathBuf::from(path);
        let example = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples/cli/check.sh");
        let output = run(
            Command::new("bash")
                .arg(&example)
                .args([&engine, &truncated, &a, &b, &baseline, &reports]),
            1,
        );
        let log = String::from_utf8_lossy(&output.stderr);
        assert!(log.contains("Check failed (engine exit 4)"), "{log}");
        assert!(log.contains("Check failed (engine exit 3)"), "{log}");

        let missing = run(
            Command::new("bash")
                .arg(example)
                .args([&engine, &truncated, &a, &b])
                .arg(work.join("missing.json"))
                .arg(work.join("missing-baseline")),
            2,
        );
        let log = String::from_utf8_lossy(&missing.stderr);
        assert!(
            log.contains("Check could not finish (engine exit 6)"),
            "{log}"
        );
        reports
    } else {
        run(
            Command::new(&engine)
                .arg("validate")
                .arg(&truncated)
                .args(["--strict", "--json", "--report"])
                .arg(work.join("validation.json")),
            4,
        );
        run(
            Command::new(&engine)
                .arg("regress")
                .args([&a, &b])
                .arg("--baseline")
                .arg(&baseline)
                .args(["--json", "--report"])
                .arg(work.join("regression.json")),
            3,
        );
        work.clone()
    };
    let platform = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    ok(slint::platform::set_platform(Box::new(Headless(
        platform.clone(),
    ))));
    let window = ok(studio_app::new_window());
    let size = PhysicalSize::new(960, 680);
    window.window().set_size(size);
    ok(window.show());
    let mut session = session(engine.clone());
    window.invoke_show_investigation();
    validation_panel(
        &mut session,
        &window,
        &platform,
        work,
        &truncated,
        &reports.join("validation.json"),
    );
    buffer_results(&mut session, &window, work, &engine);
    structural_panels(&mut session, &window, &platform, work, &engine);
    check_publication_failures(&mut session, &window, &redirected);
    regression_panel(
        &mut session,
        &window,
        &platform,
        &a,
        &b,
        &reports.join("regression.json"),
    );
    exercise_controls(&mut session, &window, &platform);
}

fn flat_structural_pair(work: &Path, engine: &Path) -> [PathBuf; 2] {
    [("flat-reference.ivf", 64), ("flat-candidate.ivf", 48)].map(|(name, luma)| {
        let path = work.join(name);
        let source = path.with_extension("y4m");
        ok(metric_vector::write_flat_structural_source(
            &source, 8, luma,
        ));
        run(
            Command::new(engine)
                .arg("encode")
                .arg(source)
                .arg(&path)
                .args([
                    "--preset",
                    "10",
                    "--option",
                    "rate_control",
                    r#"{"mode":"constant_qp","qp":0}"#,
                ]),
            0,
        );
        path
    })
}

fn structural_panels(
    session: &mut Session,
    window: &AppWindow,
    platform: &MinimalSoftwareWindow,
    work: &Path,
    engine: &Path,
) {
    let pair = flat_structural_pair(work, engine);
    let baseline = work.join("ssim-baseline.json");
    let panel = window.global::<Investigation>();
    for (flag, label, name, y, all) in [
        (
            "ssim",
            "SSIM",
            "ssim_wang2004_gaussian11_v1",
            "0.960041",
            "0.973360",
        ),
        (
            "ms-ssim",
            "MS-SSIM",
            "ms_ssim_wang2003_gaussian11_v1",
            "0.994579",
            "0.996386",
        ),
    ] {
        let mut command = Command::new(engine);
        command
            .arg("measure")
            .args(&pair)
            .args(["--metric", flag, "--grain", "skip", "--json"]);
        if flag == "ssim" {
            command
                .arg("--write-baseline")
                .arg(&baseline)
                .args(["--max-mse-increase", "0"]);
        }
        let path = work.join(format!("{flag}.json"));
        ok(fs::write(&path, run(&mut command, 0).stdout));
        open(session, window, &path);
        assert!(!panel.get_status_problem());
        let summary = panel.get_result_summary();
        let detail = panel.get_result_detail();
        let policy = panel.get_result_policy();
        assert!(
            summary.contains("aggregate") && summary.contains("Skip film grain."),
            "{summary}"
        );
        assert!(
            !summary.contains("SSE") && !summary.contains("Gaussian window:"),
            "{summary}"
        );
        assert!(
            policy.contains(name)
                && policy.contains("schema 2")
                && policy.contains("Gaussian window: 11 × 11"),
            "{policy}"
        );
        assert!(
            policy.contains("Native sample domains")
                && policy.contains("Side B")
                && policy.contains("Primaries ")
                && policy.contains(" · transfer ")
                && policy.contains(" · matrix ")
                && policy.contains("The stream does not signal film grain."),
            "{policy}"
        );
        assert!(
            panel
                .get_result_record()
                .contains("Output A 1 · Output B 1")
        );
        assert!(!panel.get_result_policy_open());
        for (plane, score) in [("Y", y), ("U", "1.000000"), ("V", "1.000000"), ("All", all)] {
            let score = format!("{plane} · {label} {score}");
            assert!(
                summary.contains(&score) && detail.contains(&score),
                "{score}"
            );
        }

        if flag == "ms-ssim" {
            exercise_structural_policy(session, window, platform, &path);
        }

        let mut invalid = json(&path);
        invalid["result"]["measurement"]["identity"]["structural_policy"]["window_side"] = 9.into();
        let invalid_path = work.join("incorrect-structural-policy.json");
        write_json(&invalid_path, &invalid);
        open(session, window, &invalid_path);
        assert!(panel.get_status_problem());
        assert_eq!(panel.get_result_detail(), detail);
        open(session, window, &path);
        assert!(!panel.get_status_problem());
        assert!(!panel.get_result_policy_open());
        assert_eq!(panel.get_result_policy(), policy);
        assert_eq!(panel.get_result_summary(), summary);
        assert_eq!(panel.get_result_detail(), detail);
    }
    structural_regression_and_refusals(session, window, work, engine, &pair, &baseline);
}

fn exercise_structural_policy(
    session: &mut Session,
    window: &AppWindow,
    platform: &MinimalSoftwareWindow,
    path: &Path,
) {
    let panel = window.global::<Investigation>();
    let palette = window.global::<Palette>();
    let native = window.window();

    snapshot(window, "cli-ms-ssim-summary.ppm", &pixels(window, platform));
    check_policy_accessibility(window, false);
    press(window, Key::Escape);
    window.invoke_show_investigation();
    // Two source controls and the disclosure precede Notes.
    for _ in 0..3 {
        press(window, Key::Backtab);
    }
    press(window, Key::Space);
    assert!(panel.get_result_policy_open());
    snapshot(window, "cli-ms-ssim-policy.ppm", &pixels(window, platform));
    check_policy_accessibility(window, true);
    press(window, Key::Space);
    assert!(!panel.get_result_policy_open());
    let _ = pixels(window, platform);
    check_policy_accessibility(window, false);

    palette.set_color_scheme(ColorScheme::Dark);
    native.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 2.0 });
    native.set_size(LogicalSize::new(460.0, 540.0));
    assert_eq!(native.size(), PhysicalSize::new(920, 1080));
    press(window, Key::Escape);
    let closed = pixels(window, platform);
    window.invoke_show_investigation();
    open(session, window, path);
    assert!(!panel.get_result_policy_open());
    let opened = pixels(window, platform);
    assert_ne!(opened, closed, "the compact report viewer did not open");
    snapshot(window, "cli-ms-ssim-dark-2x.ppm", &opened);
    native.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 1.0 });
    native.set_size(PhysicalSize::new(960, 680));
    palette.set_color_scheme(ColorScheme::Light);
}

fn check_policy_accessibility(window: &AppWindow, expanded: bool) {
    use slint::private_unstable_api::re_exports::{
        AccessibleRole, AccessibleStringProperty as Property, ItemRc, WindowInner,
    };

    fn find(item: &ItemRc, label: &str) -> Option<ItemRc> {
        if item.is_visible()
            && item
                .accessible_string_property(Property::Label)
                .is_some_and(|value| value == label)
        {
            return Some(item.clone());
        }
        let mut child = item.first_child();
        while let Some(item) = child {
            if let Some(found) = find(&item, label) {
                return Some(found);
            }
            child = item.next_sibling();
        }
        None
    }

    let inner = WindowInner::from_pub(window.window());
    let popups = inner.active_popups();
    let roots = popups
        .iter()
        .map(|popup| ItemRc::new_root(popup.component.clone()));
    let find_label = |label| roots.clone().find_map(|root| find(&root, label));
    let button = find_label(if expanded {
        "Hide metric details"
    } else {
        "Show metric details"
    })
    .unwrap_or_else(|| unreachable!("accessible metric details button"));
    assert_eq!(button.accessible_role(), AccessibleRole::Button);
    assert_eq!(
        button
            .accessible_string_property(Property::Expandable)
            .as_deref(),
        Some("true")
    );
    let state = button.accessible_string_property(Property::Expanded);
    assert_eq!(
        state.as_deref(),
        Some(if expanded { "true" } else { "false" })
    );

    let policy = window.global::<Investigation>().get_result_policy();
    let accessible_policy = find_label(policy.as_str());
    assert_eq!(accessible_policy.is_some(), expanded);
    if let Some(item) = accessible_policy {
        assert_eq!(item.accessible_role(), AccessibleRole::Text);
    }
}

fn structural_regression_and_refusals(
    session: &mut Session,
    window: &AppWindow,
    work: &Path,
    engine: &Path,
    pair: &[PathBuf; 2],
    baseline: &Path,
) {
    let panel = window.global::<Investigation>();
    let path = work.join("ssim-regression.json");
    let output = run(
        Command::new(engine)
            .arg("regress")
            .args(pair)
            .args(["--metric", "ssim", "--grain", "skip", "--baseline"])
            .arg(baseline)
            .arg("--json"),
        0,
    );
    ok(fs::write(&path, output.stdout));
    open(session, window, &path);
    let summary = panel.get_result_summary();
    assert!(
        summary.contains("Baseline: Pass.") && summary.contains("All · SSIM 0.973360"),
        "{summary}"
    );

    let path = work.join("structural-refusal.json");
    let output = run(
        Command::new(engine)
            .arg("regress")
            .args(pair)
            .args(["--metric", "ms-ssim", "--baseline"])
            .arg(baseline)
            .arg("--json"),
        5,
    );
    ok(fs::write(&path, output.stdout));
    open(session, window, &path);
    let summary = panel.get_result_summary();
    assert!(
        summary.contains("The baseline requires SSIM. The command requested MS-SSIM."),
        "{summary}"
    );
    assert!(panel.get_result_detail().is_empty());

    let tiny = work.join("small-structural-plane.ivf");
    ok(fs::write(&tiny, IVF));
    let output = run(
        Command::new(engine)
            .arg("measure")
            .args([&tiny, &tiny])
            .args(["--metric", "ms-ssim", "--json"]),
        5,
    );
    ok(fs::write(&path, output.stdout));
    open(session, window, &path);
    let summary = panel.get_result_summary();
    assert!(
        summary.contains("at least 176 × 176 samples in each native plane"),
        "{summary}"
    );
    assert!(panel.get_result_detail().is_empty());
}

fn publication_failures(
    work: &Path,
    engine: &Path,
    a: &Path,
    b: &Path,
    baseline: &Path,
) -> (PathBuf, PathBuf) {
    let source = work.join("complete.ivf");
    ok(fs::write(&source, IVF));
    let validation = capture_failed_report(
        work,
        Command::new(engine).arg("validate").arg(source),
        "redirected-validation.json",
    );
    let regression = capture_failed_report(
        work,
        Command::new(engine)
            .arg("regress")
            .args([a, b])
            .arg("--baseline")
            .arg(baseline),
        "redirected-regression.json",
    );
    (validation, regression)
}

fn capture_failed_report(work: &Path, command: &mut Command, name: &str) -> PathBuf {
    let collision = work.join("occupied.json");
    ok(fs::write(&collision, b"existing report"));
    let output = run(command.args(["--json", "--report"]).arg(&collision), 1);
    assert_eq!(ok(fs::read(collision)), b"existing report");
    let redirected = work.join(name);
    ok(fs::write(&redirected, output.stdout));
    redirected
}

fn check_publication_failures(
    session: &mut Session,
    window: &AppWindow,
    redirected: &(PathBuf, PathBuf),
) {
    let (validation, regression) = redirected;
    let report: TaskReport<ValidateResult> = ok(serde_json::from_slice(&ok(fs::read(validation))));
    assert_eq!(report.status, TaskStatus::InfrastructureFailure);
    assert_eq!(
        report.publication_failure,
        Some(PublicationFailure::InstallationUnconfirmed)
    );
    assert_eq!(report.result.status(), TaskStatus::Complete);

    open(session, window, validation);
    let panel = window.global::<Investigation>();
    assert!(!panel.get_status_problem());
    let summary = panel.get_result_summary();
    assert_eq!(
        panel.get_result_verdict(),
        "Validate · Infrastructure failure"
    );
    assert!(
        summary.contains("The CLI could not confirm that it installed the file."),
        "{summary}"
    );
    assert!(
        summary.contains("Reached end of input. Checked 3 OBUs."),
        "{summary}"
    );

    let report: TaskReport<MetricResult> = ok(serde_json::from_slice(&ok(fs::read(regression))));
    assert_eq!(report.status, TaskStatus::InfrastructureFailure);
    assert_eq!(
        report.publication_failure,
        Some(PublicationFailure::InstallationUnconfirmed)
    );
    assert_eq!(report.result.status(), TaskStatus::PolicyFailed);
    open(session, window, regression);
    assert!(!panel.get_status_problem());
    let summary = panel.get_result_summary();
    assert_eq!(
        panel.get_result_verdict(),
        "Regress · Infrastructure failure"
    );
    for text in [
        "The CLI could not confirm that it installed the file.",
        "Recorded baseline decision: Metric regression.",
        "All · SSE 1 · 12288 samples",
    ] {
        assert!(summary.contains(text), "{summary}");
    }
    assert!(
        panel
            .get_result_record()
            .contains("Output A 2 · Output B 2")
    );
    assert_eq!(panel.get_result_notes().as_str(), "");
    assert_eq!(panel.get_notes(), USER_NOTE);
}

fn regression_fixture(work: &Path, engine: &Path) -> (PathBuf, PathBuf, PathBuf) {
    let a = work.join("a.ivf");
    let b = work.join("b.ivf");
    for (delta, dest) in [(false, &a), (true, &b)] {
        let source = dest.with_extension("y4m");
        ok(metric_vector::write_source(&source, 8, 2, delta));
        run(
            Command::new(engine)
                .arg("encode")
                .arg(source)
                .arg(dest)
                .args([
                    "--preset",
                    "10",
                    "--option",
                    "rate_control",
                    r#"{"mode":"constant_qp","qp":0}"#,
                ]),
            0,
        );
    }
    let baseline = work.join("baseline.json");
    run(
        Command::new(engine)
            .arg("measure")
            .args([&a, &b])
            .args(["--json", "--write-baseline"])
            .arg(&baseline)
            .args(["--max-mse-increase", "0", "--expected-sse", "0"]),
        0,
    );
    (a, b, baseline)
}

fn regression_panel(
    session: &mut Session,
    window: &AppWindow,
    platform: &MinimalSoftwareWindow,
    a: &Path,
    b: &Path,
    report: &Path,
) {
    let panel = window.global::<Investigation>();
    window
        .global::<Palette>()
        .set_color_scheme(ColorScheme::Light);
    open(session, window, report);
    snapshot(
        window,
        "cli-regression-on-open.ppm",
        &pixels(window, platform),
    );
    assert_source(window, 0, "Choose a file");
    assert_source(window, 1, "Choose a file");
    let policy = panel.get_result_summary();
    assert_eq!(panel.get_result_verdict(), "Regress · Policy failed");
    for text in [
        "All rows. Whole streams. 2 measured. 2 rows, 2 pairs, 0 only A, 0 only B, 0 outside range.",
        "All · SSE 1 · 12288 samples",
        "PSNR 89.03 dB",
        "Baseline: Metric regression. Whole streams required. Reference SSE 0. Maximum MSE increase 0 squared code values.",
    ] {
        assert!(policy.contains(text), "{policy}");
    }
    let row = panel.get_result_detail();
    assert_eq!(panel.get_result_record(), "Output A 2 · Output B 2");
    assert_eq!(panel.get_result_position(), "2 of 2");
    assert!(row.contains("Y · SSE 1 · 4096 samples"), "{row}");

    let evidence: TaskReport<MetricResult> = ok(serde_json::from_slice(&ok(fs::read(report))));
    assert_eq!(evidence.status, TaskStatus::PolicyFailed);
    let MetricResult::Regression {
        measurement,
        rows,
        baseline,
        regression,
    } = evidence.result
    else {
        unreachable!("regression evidence");
    };
    assert_eq!(regression, Regression::MetricRegression);
    assert_eq!(measurement.identity.range, MetricRange::All);
    assert_eq!(
        measurement.coverage,
        Coverage {
            rows: 2,
            pairs: 2,
            only_a: 0,
            only_b: 0,
            outside: 0
        }
    );
    assert_eq!(measurement.measured, 2);
    assert_eq!(rows.len(), 2);
    assert_eq!((rows[0].a, rows[0].b, rows[0].sse), (0, 0, [0, 0, 0]));
    assert_eq!((rows[1].a, rows[1].b, rows[1].sse), (1, 1, [1, 0, 0]));
    assert_eq!(measurement.scores.all.sse, 1);
    assert_eq!(measurement.scores.all.samples, 12_288);
    assert_eq!(baseline.reference_sse(), 0);
    assert_eq!(baseline.coverage_policy(), CoveragePolicy::WholeStreams);
    assert_eq!(
        baseline.threshold(),
        Threshold::MaxMseIncrease {
            squared_code_values: 0.0
        }
    );
    let comparison = measurement.identity.comparison;
    assert_eq!(
        session.investigation_reference(0),
        Some(comparison.a.digest)
    );
    assert_eq!(
        session.investigation_reference(1),
        Some(comparison.b.digest)
    );

    check_relink(session, window, a);
    relink(session, window, 1, b);
    assert_source(window, 1, "Verified at relink");
    assert_eq!(panel.get_result_detail(), row);
}

fn press(window: &AppWindow, key: impl Into<SharedString>) {
    let text = key.into();
    window
        .window()
        .dispatch_event(WindowEvent::KeyPressed { text: text.clone() });
    window
        .window()
        .dispatch_event(WindowEvent::KeyReleased { text });
}

fn pixels(window: &AppWindow, platform: &MinimalSoftwareWindow) -> Vec<Rgb8Pixel> {
    let native = window.window();
    let size = native.size();
    native.request_redraw();
    let mut pixels = vec![Rgb8Pixel::default(); (size.width * size.height) as usize];
    assert!(platform.draw_if_needed(|renderer| {
        renderer.render(&mut pixels, size.width as usize);
    }));
    pixels
}

fn snapshot(window: &AppWindow, name: &str, pixels: &[Rgb8Pixel]) {
    use std::io::Write;

    let Some(dir) = std::env::var_os("SPLOT_STUDIO_TEST_SNAPSHOTS").map(PathBuf::from) else {
        return;
    };
    ok(fs::create_dir_all(&dir));
    let size = window.window().size();
    let mut file = ok(fs::File::create(dir.join(name)));
    ok(write!(file, "P6\n{} {}\n255\n", size.width, size.height));
    let bytes: Vec<_> = pixels
        .iter()
        .flat_map(|pixel| [pixel.r, pixel.g, pixel.b])
        .collect();
    ok(file.write_all(&bytes));
}

fn scroll(window: &AppWindow, delta_y: f32) {
    let native = window.window();
    let width = native.size().to_logical(native.scale_factor()).width;
    native.dispatch_event(WindowEvent::PointerScrolled {
        position: LogicalPosition::new(width - 100.0, 250.0),
        delta_x: 0.0,
        delta_y,
    });
}

fn exercise_controls(session: &mut Session, window: &AppWindow, platform: &MinimalSoftwareWindow) {
    let panel = window.global::<Investigation>();
    let palette = window.global::<Palette>();
    let native = window.window();
    let entered = Rc::new(RefCell::new(Vec::new()));
    studio_app::bind_investigation(window, {
        let entered = entered.clone();
        move |input| entered.borrow_mut().push(input)
    });
    let requests = Rc::new(RefCell::new(Vec::new()));
    panel.on_relink_result({
        let requests = requests.clone();
        move |index| requests.borrow_mut().push(index)
    });

    palette.set_color_scheme(ColorScheme::Light);
    let light = pixels(window, platform);
    snapshot(window, "cli-regression-light.ppm", &light);
    palette.set_color_scheme(ColorScheme::Dark);
    assert_ne!(
        pixels(window, platform),
        light,
        "dark theme did not repaint"
    );
    press(window, Key::Escape);

    native.dispatch_event(WindowEvent::ScaleFactorChanged { scale_factor: 2.0 });
    native.set_size(LogicalSize::new(460.0, 540.0));
    assert_eq!(native.size(), PhysicalSize::new(920, 1080));
    let closed = pixels(window, platform);
    window.invoke_show_investigation();
    let opened = pixels(window, platform);
    snapshot(window, "cli-regression-small-dark-2x.ppm", &opened);
    assert_ne!(opened, closed, "the panel did not open at the minimum size");
    scroll(window, -500.0);
    assert_ne!(pixels(window, platform), opened, "the panel did not scroll");

    for (forward, expected) in [
        (false, "Output A 1 · Output B 1"),
        (true, "Output A 2 · Output B 2"),
    ] {
        // Reopening puts keyboard focus in Notes. The two Relink buttons
        // and the enabled result step precede Notes in the tab order.
        press(window, Key::Escape);
        window.invoke_show_investigation();
        for index in [1, 0] {
            press(window, Key::Backtab);
            press(window, Key::Return);
            assert_eq!(requests.borrow_mut().pop(), Some(index));
        }
        press(window, Key::Backtab);
        press(window, Key::Space);
        let input = entered.borrow_mut().pop();
        assert_eq!(input, Some(Input::StepResult(forward)));
        if let Some(input) = input {
            session.investigation_input(input, Instant::now());
        }
        studio_app::render_investigation(window, session);
        assert_eq!(panel.get_result_record(), expected);
    }

    // Escape closes the popup from a result control. On reopen, typing
    // addresses Notes without moving the result selection.
    press(window, Key::Escape);
    let after_escape = pixels(window, platform);
    let width = native.size().width as usize;
    let mut edge_pixels = (280..500).map(|row| row * width + width - 34);
    assert!(
        edge_pixels.clone().any(|at| opened[at] != closed[at]),
        "the test region did not include the popup"
    );
    assert!(
        edge_pixels.all(|at| after_escape[at] == closed[at]),
        "Escape left the popup visible"
    );
    window.invoke_show_investigation();
    press(window, "x");
    let edit = entered.borrow_mut().pop();
    assert!(
        matches!(&edit, Some(Input::Notes(note))
            if note.len() == USER_NOTE.len() + 1 && note.replace('x', "") == USER_NOTE),
        "{edit:?}"
    );
}
