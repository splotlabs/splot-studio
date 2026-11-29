// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Windows only (#29): the app and the engine load no DLL from the folder
//! of the executable or from the working directory.
//!
//! Each test copies a real executable into a new folder, puts copies of
//! System32 DLLs there under their own names, starts the copy with that
//! folder as its working directory and lists the full path of each module
//! in the running process with PowerShell. The planted DLLs are real
//! copies, so a process that loads one still runs, and the module list is
//! the evidence. The control does the same with this test executable,
//! which has neither protection, and finds a planted copy loaded.
//!
//! The engine is looked up next to the app binary Cargo builds for this test
//! (`target/<profile>/splot-studio-engine`); build it first with
//! `cargo build -p studio-engine`. These tests fail, never skip, without it.

#![cfg(windows)]

use std::fs;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use studio_app::engine::ENGINE_NAME;
use studio_app::instance::DATA_DIR_VAR;
use studio_domain::protocol::{
    BuildIdentity, Command as Request, Envelope, Event, read_event, write_message,
};

/// DLLs that the executables load by name and that are not Known DLLs, so
/// the standard search order looks in the folder of the executable first.
const PLANTED: [&str; 3] = ["bcryptprimitives.dll", "opengl32.dll", "uxtheme.dll"];

/// The longest wait for the main window of the app.
const WINDOW_TIMEOUT_SECS: u32 = 120;

/// The name of the helper test that the control starts.
const CONTROL_HELPER: &str = "control_helper";

struct Scratch(PathBuf);

impl Scratch {
    /// A new folder with a copy of `exe` and of each System32 DLL in
    /// [`PLANTED`]. Returns the folder and the copy of `exe`.
    fn planted(name: &str, exe: &Path) -> (Self, PathBuf) {
        let dir = std::env::temp_dir().join(format!(
            "studio-app-dll-search-{}-{name}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{}: {e}", dir.display()));
        let scratch = Self(dir);
        let copy = scratch.0.join(exe.file_name().unwrap_or_default());
        copy_file(exe, &copy);
        for dll in PLANTED {
            copy_file(&system32().join(dll), &scratch.0.join(dll));
        }
        (scratch, copy)
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn copy_file(from: &Path, to: &Path) {
    if let Err(e) = fs::copy(from, to) {
        unreachable!("cannot copy {} to {}: {e}", from.display(), to.display());
    }
}

fn canonical(path: &Path) -> PathBuf {
    fs::canonicalize(path).unwrap_or_else(|e| unreachable!("{}: {e}", path.display()))
}

fn system32() -> PathBuf {
    let root = std::env::var_os("SystemRoot").unwrap_or_else(|| unreachable!("no SystemRoot"));
    canonical(&Path::new(&root).join("System32"))
}

fn engine() -> PathBuf {
    let path = Path::new(env!("CARGO_BIN_EXE_splot-studio"))
        .with_file_name(format!("{ENGINE_NAME}{}", std::env::consts::EXE_SUFFIX));
    assert!(
        path.is_file(),
        "build studio-engine first (`cargo build -p studio-engine`, same profile): no engine \
         at {}",
        path.display()
    );
    path
}

/// The canonical paths of the modules of the running `child`. With
/// `window`, PowerShell first waits until the child shows its main window.
fn modules(child: &mut Child, window: bool) -> Vec<PathBuf> {
    let script = format!(
        "$p = Get-Process -Id {pid}; $end = (Get-Date).AddSeconds({WINDOW_TIMEOUT_SECS}); \
         while (${window} -and $p.MainWindowHandle -eq 0) {{ \
           if ($p.HasExited -or (Get-Date) -gt $end) {{ exit 3 }}; \
           Start-Sleep -Milliseconds 200; $p.Refresh() }}; \
         $p.Modules.FileName",
        pid = child.id(),
        window = if window { "true" } else { "false" }
    );
    let output = Command::new("powershell")
        .args(["-NoProfile", "-NonInteractive", "-Command", &script])
        .output()
        .unwrap_or_else(|e| unreachable!("cannot run PowerShell: {e}"));
    assert!(
        output.status.success(),
        "PowerShell could not list the modules ({}): {}; the process status is {:?}",
        output.status,
        String::from_utf8_lossy(&output.stderr).trim(),
        child.try_wait()
    );
    let modules: Vec<PathBuf> = String::from_utf8_lossy(&output.stdout)
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .map(|line| canonical(Path::new(line)))
        .collect();
    assert!(!modules.is_empty(), "PowerShell listed no module");
    modules
}

fn is_named(module: &Path, dll: &str) -> bool {
    module
        .file_name()
        .is_some_and(|name| name.eq_ignore_ascii_case(dll))
}

/// No module except `exe` comes from `folder`, and each of `loaded` comes
/// from System32.
fn assert_system_only(folder: &Path, exe: &Path, modules: &[PathBuf], loaded: &[&str]) {
    let (folder, exe, system) = (canonical(folder), canonical(exe), system32());
    for module in modules {
        assert!(
            *module == exe || module.parent() != Some(folder.as_path()),
            "{} loaded the planted {}",
            exe.display(),
            module.display()
        );
    }
    for dll in loaded {
        assert!(
            modules
                .iter()
                .any(|m| m.parent() == Some(system.as_path()) && is_named(m, dll)),
            "{} did not load {dll} from System32; it loaded {modules:#?}",
            exe.display()
        );
    }
}

#[test]
fn engine_loads_no_dll_from_its_folder_or_working_directory() {
    let (scratch, exe) = Scratch::planted("engine", &engine());
    let mut child = Command::new(&exe)
        .arg("worker")
        .current_dir(&scratch.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap_or_else(|e| unreachable!("cannot start {}: {e}", exe.display()));
    let (Some(mut stdin), Some(mut stdout)) = (child.stdin.take(), child.stdout.take()) else {
        unreachable!("no pipes to the engine")
    };
    let hello = Request::Hello {
        client: BuildIdentity {
            name: "studio-app-dll-search".into(),
            version: "0".into(),
        },
    };
    assert!(write_message(&mut stdin, &Envelope::new(1, hello)).is_ok());
    // `main` answers, so the loader has resolved every import by now.
    let answer = read_event(&mut stdout);
    assert!(
        matches!(&answer, Ok(Some((envelope, None))) if matches!(envelope.body, Event::Hello { .. })),
        "the engine did not answer Hello: {answer:?}"
    );
    let modules = modules(&mut child, false);
    drop(stdin);
    let _ = stdout.read_to_end(&mut Vec::new());
    let status = child.wait();
    assert!(
        status.as_ref().is_ok_and(std::process::ExitStatus::success),
        "{status:?}"
    );
    assert_system_only(&scratch.0, &exe, &modules, &["bcryptprimitives.dll"]);
}

#[test]
fn app_loads_no_dll_from_its_folder_or_working_directory() {
    let (scratch, exe) = Scratch::planted("app", Path::new(env!("CARGO_BIN_EXE_splot-studio")));
    let mut child = Command::new(&exe)
        .current_dir(&scratch.0)
        .env(DATA_DIR_VAR, scratch.0.join("data"))
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap_or_else(|e| unreachable!("cannot start {}: {e}", exe.display()));
    // The window is shown after the renderer has loaded OpenGL.
    let modules = modules(&mut child, true);
    let _ = child.kill();
    let _ = child.wait();
    assert_system_only(&scratch.0, &exe, &modules, &PLANTED);
}

/// Shows that the planted DLLs would be found: this test executable has
/// neither the linker flag nor the start-up call, and loads the copy.
#[test]
fn control_without_protection_loads_the_planted_dll() {
    let this = std::env::current_exe().unwrap_or_else(|e| unreachable!("{e}"));
    let (scratch, exe) = Scratch::planted("control", &this);
    let mut child = Command::new(&exe)
        .args([
            "--ignored",
            "--exact",
            CONTROL_HELPER,
            "--nocapture",
            "--test-threads=1",
        ])
        .current_dir(&scratch.0)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap_or_else(|e| unreachable!("cannot start {}: {e}", exe.display()));
    let (Some(stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        unreachable!("no pipes to the helper")
    };
    let mut lines = BufReader::new(stdout).lines();
    assert!(
        lines.any(|line| line.is_ok_and(|line| line == "ready")),
        "the helper did not start: {:?}",
        child.try_wait()
    );
    let modules = modules(&mut child, false);
    drop(stdin);
    lines.for_each(drop);
    let _ = child.wait();
    let folder = canonical(&scratch.0);
    assert!(
        modules
            .iter()
            .any(|m| m.parent() == Some(folder.as_path()) && is_named(m, PLANTED[0])),
        "the unprotected copy did not load the planted {}; it loaded {modules:#?}",
        PLANTED[0]
    );
}

/// The child process of the control: it runs until its input closes.
#[test]
#[ignore = "the child process of control_without_protection_loads_the_planted_dll"]
fn control_helper() {
    println!("ready");
    let _ = std::io::stdin().read_line(&mut String::new());
}
