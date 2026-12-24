// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Running child commands from the repository root.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::Command;

/// The repository root: `xtask/`'s parent.
pub fn root() -> PathBuf {
    let manifest = Path::new(env!("CARGO_MANIFEST_DIR"));
    manifest.parent().unwrap_or(manifest).to_path_buf()
}

/// A command that starts Cargo in the repository root.
///
/// `cargo xtask` passes the `CARGO_PKG_*` and `CARGO_MANIFEST_*` variables of
/// the xtask package to this process. The build script of `ring` watches them,
/// so a child Cargo that inherits them rebuilds `ring` and `studio-app` after
/// each change between `cargo xtask` and plain `cargo`.
pub fn cargo_command() -> Command {
    let program = std::env::var_os("CARGO").unwrap_or_else(|| "cargo".into());
    let mut command = Command::new(program);
    command.current_dir(root());
    for (name, _) in std::env::vars_os() {
        let package_variable = name.to_str().is_some_and(|name| {
            name.starts_with("CARGO_PKG_") || name.starts_with("CARGO_MANIFEST_")
        });
        if package_variable {
            command.env_remove(name);
        }
    }
    command
}

/// The Python command on the host.
pub const fn python() -> &'static str {
    if cfg!(windows) { "python" } else { "python3" }
}

/// Runs `cargo <args>` with inherited output; a non-zero exit is an error.
pub fn cargo(args: &[&str]) -> Result<(), String> {
    let shown = format!("cargo {}", args.join(" "));
    println!("\n==> {shown}");
    let status = cargo_command()
        .args(args)
        .status()
        .map_err(|e| format!("could not start `{shown}`: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("`{shown}` exited with {status}"))
    }
}

/// Runs `program <args>` and returns its stdout; a non-zero exit is an error.
pub fn capture(program: impl Into<OsString>, args: &[&str]) -> Result<String, String> {
    let mut command = Command::new(program.into());
    command.current_dir(root());
    capture_command(command, args)
}

/// Same as [`capture`] for `cargo`.
pub fn capture_cargo(args: &[&str]) -> Result<String, String> {
    capture_command(cargo_command(), args)
}

fn capture_command(mut command: Command, args: &[&str]) -> Result<String, String> {
    let shown = format!(
        "{} {}",
        command.get_program().to_string_lossy(),
        args.join(" ")
    );
    let output = command
        .args(args)
        .output()
        .map_err(|e| format!("could not start `{shown}`: {e}"))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(format!(
            "`{shown}` exited with {}: {}",
            output.status,
            stderr.trim()
        ));
    }
    String::from_utf8(output.stdout).map_err(|e| format!("`{shown}` printed non-UTF-8: {e}"))
}

/// Reads the workspace resolution without updating Cargo.lock.
pub fn cargo_metadata() -> Result<serde_json::Value, String> {
    let json = capture_cargo(&["metadata", "--format-version", "1", "--locked"])?;
    serde_json::from_str(&json).map_err(|error| format!("Cannot read Cargo metadata. {error}"))
}

#[cfg(test)]
mod tests {
    use std::ffi::OsStr;

    use super::cargo_command;

    /// Cargo starts this test with the variables of the xtask package set.
    #[test]
    fn child_cargo_does_not_get_the_variables_of_the_xtask_package() {
        let command = cargo_command();
        let removed: Vec<_> = command
            .get_envs()
            .filter_map(|(name, value)| value.is_none().then_some(name))
            .collect();
        for name in [
            "CARGO_MANIFEST_DIR",
            "CARGO_PKG_NAME",
            "CARGO_PKG_VERSION_MAJOR",
        ] {
            assert!(std::env::var_os(name).is_some(), "Cargo did not set {name}");
            assert!(removed.contains(&OsStr::new(name)), "{name} is passed on");
        }
    }
}
