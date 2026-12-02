// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Studio release identities and native package lanes.

/// The Velopack package ID for all release lanes.
pub const PACKAGE_ID: &str = "SplotLabs.SplotStudio";
/// The macOS application bundle identifier.
pub const MACOS_BUNDLE_ID: &str = "io.github.splotlabs.studio";

/// The operating system of a package target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Os {
    /// Linux, glibc.
    Linux,
    /// macOS.
    Macos,
    /// Windows, MSVC.
    Windows,
}

/// A target a package can be made for.
#[derive(Debug)]
pub struct Target {
    /// The Rust target triple.
    pub triple: &'static str,
    /// The name used by `native/ffmpeg/build.sh` and in archive names.
    pub name: &'static str,
    /// The stable Velopack channel.
    pub channel: &'static str,
    /// The stable download alias for the signed installer.
    pub download_alias: &'static str,
    /// Its operating system.
    pub os: Os,
    /// The engine's `-C target-cpu`, `None` for the target's default.
    pub engine_cpu: Option<&'static str>,
}

/// The three release lanes. x86-64 engines require x86-64-v3 (owner
/// decision, 2026-11-21); the app checks it before starting one.
pub const TARGETS: [Target; 3] = [
    Target {
        triple: "x86_64-unknown-linux-gnu",
        name: "linux-x86_64",
        channel: "linux-x64-stable",
        download_alias: "splot-studio-linux-x86_64.AppImage",
        os: Os::Linux,
        engine_cpu: Some("x86-64-v3"),
    },
    Target {
        triple: "x86_64-pc-windows-msvc",
        name: "windows-x86_64",
        channel: "win-x64-stable",
        download_alias: "splot-studio-windows-x86_64-setup.exe",
        os: Os::Windows,
        engine_cpu: Some("x86-64-v3"),
    },
    Target {
        triple: "aarch64-apple-darwin",
        name: "macos-arm64",
        channel: "osx-arm64-stable",
        download_alias: "splot-studio-macos-arm64.pkg",
        os: Os::Macos,
        engine_cpu: None,
    },
];
