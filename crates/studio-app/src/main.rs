// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! `splot-studio [FILE]...`: opens the Splot Studio window with its list of
//! files from last time, adding each FILE exactly as if it had been picked
//! in the Open dialog. Only one instance runs per user; a second one says
//! so and quits.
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
    let prepared = match studio_app::prepare(dir) {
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
    match select_renderer(true)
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

/// Prefer the faster adapter for video. Keep the default settings for
/// notices and explicit renderer choices unless DirectX needs a restriction.
fn select_renderer(video: bool) -> Result<(), slint::PlatformError> {
    use slint::wgpu_30::{WGPUConfiguration, WGPUSettings, wgpu};

    let prefer_gpu = video && std::env::var_os("SLINT_BACKEND").is_none();
    if !cfg!(windows) && !prefer_gpu {
        return Ok(());
    }
    let mut settings = WGPUSettings::default();
    #[cfg(windows)]
    let missing_tools = {
        let diagnostics =
            wgpu::InstanceFlags::VALIDATION | wgpu::InstanceFlags::GPU_BASED_VALIDATION;
        if settings.backends.contains(wgpu::Backends::DX12)
            && settings.instance_flags.intersects(diagnostics)
            && let Err(error) = studio_app::dll_search::load_graphics_diagnostics()
        {
            eprintln!("{APP_NAME}: DirectX validation is unavailable in System32: {error}");
            settings.instance_flags.remove(diagnostics);
            true
        } else {
            false
        }
    };
    #[cfg(not(windows))]
    let missing_tools = false;
    if prefer_gpu {
        settings.power_preference =
            wgpu::PowerPreference::from_env().unwrap_or(wgpu::PowerPreference::HighPerformance);
        // Slint's WebGL2 defaults disable the compute pass used by planar playback.
        settings.device_required_limits = wgpu::Limits::downlevel_defaults();
        settings.device_memory_hints = wgpu::MemoryHints::Performance;
    } else if !missing_tools {
        return Ok(());
    }
    if let Err(error) = slint::BackendSelector::new()
        .require_wgpu_30(WGPUConfiguration::Automatic(settings))
        .select()
    {
        if missing_tools {
            // A default probe would request the unavailable debug layers again.
            eprintln!("{APP_NAME}: using software rendering after GPU selection failed: {error}");
            return slint::BackendSelector::new()
                .renderer_name("software".into())
                .select();
        }
        eprintln!("{APP_NAME}: using default renderer after GPU selection failed: {error}");
    }
    Ok(())
}
