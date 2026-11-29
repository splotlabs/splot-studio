// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Compiles the `.slint` interface into Rust, and limits where Windows
//! looks for the DLLs that the executable imports.

fn main() -> Result<(), slint_build::CompileError> {
    // The imports resolve from System32 only, not from the folder of the
    // executable or the working directory (#29). `src/dll_search.rs` does
    // the same for DLLs loaded while the app runs.
    if std::env::var("CARGO_CFG_TARGET_ENV").is_ok_and(|env| env == "msvc") {
        println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
        // The flag does not reach the imports of an imported DLL:
        // opengl32.dll imports GLU32.dll with the standard search order.
        // Loaded on first use, after `dll_search::restrict`, opengl32.dll
        // and its imports come from System32.
        println!("cargo:rustc-link-arg-bins=/DELAYLOAD:opengl32.dll");
        println!("cargo:rustc-link-arg-bins=delayimp.lib");
    }
    // "native" resolves per target without Qt: cupertino on macOS, fluent on
    // Windows and Linux. `SLINT_STYLE` is ignored so builds stay reproducible.
    let config = slint_build::CompilerConfiguration::new().with_style("native".into());
    slint_build::compile_with_config("ui/app-window.slint", config)
}
