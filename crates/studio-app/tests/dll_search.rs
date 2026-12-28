// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Windows only (#29): the app and the engine load no DLL from the folder
//! of the executable or from the working directory.
//!
//! Each test starts a copy of a real executable in a new folder and lists
//! the full path of each module of the running process with PowerShell.
//! Then it puts a copy of each of those modules that came from System32
//! next to a second copy of the executable, starts that one with the same
//! folder as its working directory, and lists its modules again. None may
//! come from that folder. The planted DLLs are real copies, so a process
//! that loads one still runs, and the module list is the evidence.
//!
//! The engine is looked up next to the app binary Cargo builds for this test
//! (`target/<profile>/splot-studio-engine`); build it first with
//! `cargo build -p studio-engine`. These tests fail, never skip, without it.

#![cfg(windows)]

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};

use studio_app::engine::ENGINE_NAME;
use studio_app::instance::DATA_DIR_VAR;
use studio_domain::protocol::{
    BuildIdentity, Command as Request, Envelope, Event, read_event, write_message,
};
use studio_ipc::Memory;

/// The longest wait for the main window of the app.
const WINDOW_TIMEOUT_SECS: u32 = 120;

/// A new folder with a copy of an executable. It is the working directory
/// of the copy when the copy runs.
struct Scratch {
    dir: PathBuf,
    exe: PathBuf,
}

impl Scratch {
    fn new(name: &str, exe: &Path) -> Self {
        let dir = std::env::temp_dir().join(format!(
            "studio-app-dll-search-{}-{name}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap_or_else(|e| unreachable!("{}: {e}", dir.display()));
        let copy = dir.join(exe.file_name().unwrap_or_default());
        copy_file(exe, &copy);
        Self {
            dir: canonical(&dir),
            exe: canonical(&copy),
        }
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.dir);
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

/// Starts the engine worker of `scratch`, waits for its answer to `Hello`
/// and returns its modules.
fn engine_modules(scratch: &Scratch) -> Vec<PathBuf> {
    let memory = Memory::create().unwrap_or_else(|e| unreachable!("no shared memory: {e}"));
    let mut child = memory
        .share_with(&mut Command::new(&scratch.exe))
        .arg("worker")
        .current_dir(&scratch.dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap_or_else(|e| unreachable!("cannot start {}: {e}", scratch.exe.display()));
    let (Some(mut stdin), Some(stdout)) = (child.stdin.take(), child.stdout.take()) else {
        unreachable!("no pipes to the engine")
    };
    let mut stdout = memory.receiver(stdout);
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
    modules
}

const DIAGNOSTICS: [&str; 2] = ["dxgidebug.dll", "d3d12sdklayers.dll"];

/// Starts the app of `scratch` with its own data folder, waits for its
/// main window and returns its modules.
fn app_modules(scratch: &Scratch) -> Vec<PathBuf> {
    let mut child = Command::new(&scratch.exe)
        .current_dir(&scratch.dir)
        .env(DATA_DIR_VAR, scratch.dir.join("data"))
        .env_remove("SLINT_BACKEND")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::inherit())
        .spawn()
        .unwrap_or_else(|e| unreachable!("cannot start {}: {e}", scratch.exe.display()));
    // The window is shown after the renderer starts.
    let modules = modules(&mut child, true);
    let _ = child.kill();
    let _ = child.wait();

    for name in DIAGNOSTICS {
        assert!(
            !modules.iter().any(|path| path
                .file_name()
                .is_some_and(|file| file.eq_ignore_ascii_case(std::ffi::OsStr::new(name)))),
            "The application window loaded {name}"
        );
    }
    modules
}

/// Plants a copy of each System32 module that `exe` loads next to a copy
/// of `exe`, and checks that the copy loads none of them.
fn assert_loads_no_planted_dll(
    name: &str,
    exe: &Path,
    start: fn(&Scratch) -> Vec<PathBuf>,
    extra: &[&str],
) {
    let system = system32();
    let clean = Scratch::new(&format!("{name}-clean"), exe);
    let mut from_system: Vec<PathBuf> = start(&clean)
        .into_iter()
        .filter(|module| module.parent() == Some(system.as_path()))
        .collect();
    drop(clean);
    assert!(
        !from_system.is_empty(),
        "{name} loaded nothing from System32"
    );
    // Include installed diagnostics even when the clean window never requested them.
    from_system.extend(
        extra
            .iter()
            .map(|name| system.join(name))
            .filter(|p| p.is_file()),
    );
    let planted = Scratch::new(&format!("{name}-planted"), exe);
    for module in &from_system {
        copy_file(
            module,
            &planted.dir.join(module.file_name().unwrap_or_default()),
        );
    }
    let taken: Vec<PathBuf> = start(&planted)
        .into_iter()
        .filter(|module| *module != planted.exe && module.parent() == Some(planted.dir.as_path()))
        .collect();
    assert!(
        taken.is_empty(),
        "{name} loaded planted DLLs {taken:#?}; planted {} copies of {from_system:#?}",
        from_system.len()
    );
}

#[test]
fn engine_loads_no_dll_from_its_folder_or_working_directory() {
    assert_loads_no_planted_dll("engine", &engine(), engine_modules, &[]);
}

#[test]
fn app_loads_no_dll_from_its_folder_or_working_directory() {
    assert_loads_no_planted_dll(
        "app",
        Path::new(env!("CARGO_BIN_EXE_splot-studio")),
        app_modules,
        &DIAGNOSTICS,
    );
}
