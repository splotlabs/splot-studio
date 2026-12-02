// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Executable-level checks for startup paths that must never open the journal.

use std::io;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use std::time::{Duration, Instant};

use studio_app::instance::DATA_DIR_VAR;

fn run(args: &[&str], data_dir: &Path) -> io::Result<Output> {
    let mut child = Command::new(env!("CARGO_BIN_EXE_splot-studio"))
        .args(args)
        .env(DATA_DIR_VAR, data_dir)
        .env_remove("VELOPACK_DEBUG")
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let deadline = Instant::now() + Duration::from_secs(15);
    while child.try_wait()?.is_none() {
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(io::Error::new(
                io::ErrorKind::TimedOut,
                "Studio did not finish its headless startup command.",
            ));
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    child.wait_with_output()
}

#[test]
fn version_and_install_hooks_are_headless_with_an_unopened_data_folder() {
    let dir = std::env::temp_dir().join(format!("studio-update-startup-{}", std::process::id()));
    let output = run(&["--version"], &dir);
    assert!(output.as_ref().is_ok_and(|output| {
        output.status.success() && output.stdout == studio_app::version_text().as_bytes()
    }));
    assert!(!dir.exists());

    for args in [
        &["--veloapp-install", "0.1.0"][..],
        &["--veloapp-updated", "0.1.0"],
        &["--veloapp-obsolete", "0.1.0"],
        &["--veloapp-uninstall", "0.1.0"],
        &["--VELOAPP-INSTALL"],
    ] {
        let output = run(args, &dir);
        assert!(
            output.as_ref().is_ok_and(|output| output.status.success()),
            "{args:?}: {output:?}"
        );
        assert!(!dir.exists());
    }
}
