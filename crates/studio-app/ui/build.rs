// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Compiles the `.slint` interface into Rust.

const WINDOW_ICON_PNG: &str = "../../../packaging/icons/splot-studio.png";

fn main() -> Result<(), slint_build::CompileError> {
    println!("cargo:rerun-if-changed={WINDOW_ICON_PNG}");
    // "native" resolves per target without Qt: cupertino on macOS, fluent on
    // Windows and Linux. `SLINT_STYLE` and `SLINT_EMBED_RESOURCES` are
    // overridden so builds stay reproducible and always embed the window icon.
    let config = slint_build::CompilerConfiguration::new()
        .with_style("native".into())
        .embed_resources(slint_build::EmbedResourcesKind::EmbedFiles);
    slint_build::compile_with_config("app-window.slint", config)
}
