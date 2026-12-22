// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! `splot-studio [FILE]...`: opens the Splot Studio window with its list of
//! files from last time. An AV2 stream (`.ivf` or `.obu`) opens in Analyze.
//! Each other FILE is added to Encode exactly as if it had been picked in
//! the Open dialog. Only one instance runs per user; a second one says so
//! and quits.
//!
//! `splot-studio --version` prints the build identity, protocol version and
//! processor floor without opening a window.
//!
//! On a processor below the packaged engine's floor ([`studio_app::cpu`])
//! the app shows why and exits before it reads its data folder or starts
//! anything.
//!
//! `SPLOT_STUDIO_DATA_DIR` replaces the per-user data folder (tests and
//! development only).

// Keep a console window from opening next to the GUI on Windows release builds.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

#[cfg(studio_installed_update_test)]
mod installed_update_test;

use std::io::Write as _;
use std::process::ExitCode;

use studio_app::APP_NAME;

fn main() -> ExitCode {
    // First, before any other code can load a DLL (#29).
    if let Err(error) = studio_app::dll_search::restrict() {
        eprintln!("{APP_NAME}: cannot limit the DLL search to System32: {error}");
        return ExitCode::FAILURE;
    }
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if studio_app::update_install::run_hook(&args) {
        return ExitCode::SUCCESS;
    }
    if args.first().is_some_and(|arg| arg == "--version") {
        return match std::io::stdout().write_all(studio_app::version_text().as_bytes()) {
            Ok(()) => ExitCode::SUCCESS,
            Err(_) => ExitCode::FAILURE,
        };
    }
    let missing = studio_app::cpu::missing();
    if !missing.is_empty() {
        let (heading, message) = studio_app::cpu::notice(&missing);
        eprintln!("{APP_NAME}: {heading}. {message}");
        if let Err(error) =
            select_renderer(false).and_then(|()| studio_app::show_notice(&heading, &message))
        {
            eprintln!("{APP_NAME}: {error}");
        }
        return ExitCode::from(4);
    }
    #[cfg(studio_installed_update_test)]
    {
        installed_update_test::run(&args)
    }
    #[cfg(not(studio_installed_update_test))]
    {
        run_app(args)
    }
}

#[cfg(not(studio_installed_update_test))]
fn run_app(args: Vec<std::ffi::OsString>) -> ExitCode {
    use std::path::PathBuf;

    use studio_app::Opening;
    use studio_app::instance::{self, DATA_DIR_VAR};

    studio_app::update_install::bootstrap(&args);
    let restarted = studio_app::graphics::restarted(&args);
    let args = if restarted.is_some() {
        Vec::new()
    } else {
        args
    };
    // Absolute, so the default destinations and the display name the same
    // files the user meant; no filesystem access is involved.
    let files: Result<Vec<PathBuf>, _> = args
        .into_iter()
        .map(|arg| std::path::absolute(PathBuf::from(arg)))
        .collect();
    let files = match files {
        Ok(files) => files,
        Err(e) => {
            eprintln!("{APP_NAME}: {e}");
            return ExitCode::from(2);
        }
    };
    let dir = instance::data_dir(std::env::var_os(DATA_DIR_VAR));
    let mut prepared = match studio_app::prepare(dir) {
        Opening::Owner(prepared) => *prepared,
        Opening::AlreadyOpen(dir) => {
            eprintln!(
                "{APP_NAME}: Splot Studio is already open (it owns {}); not opening another",
                dir.display()
            );
            if let Err(error) =
                select_renderer(false).and_then(|()| studio_app::show_already_open())
            {
                eprintln!("{APP_NAME}: {error}");
            }
            return ExitCode::from(3);
        }
    };
    let renderer = if restarted.as_ref().is_some_and(|now| now.processor) {
        slint::BackendSelector::new()
            .renderer_name("software".into())
            .select()
    } else {
        select_renderer(true)
    };
    prepared.startup.graphics = restarted.map(|now| now.notice);
    match renderer
        .and_then(|()| studio_app::build(prepared, files))
        .and_then(studio_app::Studio::run)
    {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{APP_NAME}: {error}");
            ExitCode::FAILURE
        }
    }
}

// These Slint 1.19 winit renderers do not request a wgpu device. A bare
// backend name such as "winit" still lets Slint choose its default renderer.
fn explicit_non_wgpu(backend: &str) -> bool {
    matches!(
        backend.to_ascii_lowercase().as_str(),
        "femtovg"
            | "software"
            | "sw"
            | "winit-femtovg"
            | "winit-gl"
            | "winit-software"
            | "winit-sw"
    )
}

/// Keep native DirectX diagnostics in the standalone GPU test. The adapter
/// probe and the window must both use the same instance settings.
fn configure_windows_graphics(settings: &mut slint::wgpu_30::WGPUSettings) -> bool {
    use slint::wgpu_30::wgpu::{Backends, InstanceFlags};
    let layers = InstanceFlags::VALIDATION | InstanceFlags::GPU_BASED_VALIDATION;
    if settings.backends.contains(Backends::DX12) && settings.instance_flags.intersects(layers) {
        settings.instance_flags.remove(layers);
        return true;
    }
    false
}

/// Prefer the faster adapter for video. Keep the default settings for
/// notices and explicit renderer choices unless DirectX needs a restriction.
fn select_renderer(video: bool) -> Result<(), slint::PlatformError> {
    use slint::wgpu_30::{WGPUConfiguration, WGPUSettings, wgpu};

    let backend = std::env::var_os("SLINT_BACKEND");
    let prefer_gpu = video && backend.is_none();
    if (!cfg!(windows) && !prefer_gpu)
        || backend
            .as_ref()
            .and_then(|b| b.to_str())
            .is_some_and(explicit_non_wgpu)
    {
        return Ok(());
    }
    let mut settings = WGPUSettings::default();
    let restricted = cfg!(windows) && configure_windows_graphics(&mut settings);
    if prefer_gpu {
        settings.power_preference =
            wgpu::PowerPreference::from_env().unwrap_or(wgpu::PowerPreference::HighPerformance);
        // Slint's WebGL2 defaults disable the compute pass used by planar playback.
        settings.device_required_limits = wgpu::Limits::downlevel_defaults();
        settings.device_memory_hints = wgpu::MemoryHints::Performance;
    } else if !restricted {
        return Ok(());
    }
    if let Err(error) = slint::BackendSelector::new()
        .require_wgpu_30(WGPUConfiguration::Automatic(settings))
        .select()
    {
        if restricted {
            // A default probe would restore the original instance flags.
            eprintln!("{APP_NAME}: using software rendering after GPU selection failed: {error}");
            return slint::BackendSelector::new()
                .renderer_name("software".into())
                .select();
        }
        eprintln!("{APP_NAME}: using default renderer after GPU selection failed: {error}");
    }
    Ok(())
}

#[test]
fn explicit_renderers_bypass_the_wgpu_probe_only_when_they_select_another_api() {
    for name in [
        "femtovg",
        "winit-gl",
        "Winit-FemtoVG",
        "software",
        "sw",
        "winit-sw",
        "winit-software",
    ] {
        assert!(explicit_non_wgpu(name), "{name}");
    }
    for name in ["", "winit", "winit-femtovg-wgpu", "unknown"] {
        assert!(!explicit_non_wgpu(name), "{name}");
    }
}

#[test]
fn windows_graphics_preserves_the_adapter_and_indirect_checks() {
    use slint::wgpu_30::{
        WGPUSettings,
        wgpu::{Backends, InstanceFlags},
    };
    let keep = InstanceFlags::DEBUG | InstanceFlags::VALIDATION_INDIRECT_CALL;
    let native = InstanceFlags::VALIDATION;
    let gpu = InstanceFlags::GPU_BASED_VALIDATION;
    for (backends, extra, restricted) in [
        (Backends::DX12, native, true),
        (Backends::DX12, gpu, true),
        (Backends::DX12 | Backends::VULKAN, native | gpu, true),
        (Backends::DX12, InstanceFlags::empty(), false),
        (Backends::VULKAN, native | gpu, false),
    ] {
        let mut settings = WGPUSettings::default();
        settings.backends = backends;
        settings.instance_flags = keep | extra;
        assert_eq!(configure_windows_graphics(&mut settings), restricted);
        assert_eq!(settings.backends, backends);
        assert_eq!(
            settings.instance_flags,
            if restricted { keep } else { keep | extra }
        );
    }
}
