// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Entry points compiled only into isolated installed-update fixtures.

use std::ffi::OsString;
use std::fs;
use std::io::{self, Read as _, Seek as _, Write as _};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::mpsc;
use std::time::{Duration, Instant};

use studio_app::analysis::{Origin, Saved};
use studio_app::instance::{self, DATA_DIR_VAR};
use studio_app::journal;
use studio_app::queue::Item;
use studio_app::update_service::{Service, Stage};
use studio_app::workspace::Workspace;
use studio_app::{Opening, Prepared};
use studio_domain::settings::{Crf, EncoderSettings, OutputKind, SpeedPreset};

pub fn run(args: &[OsString]) -> ExitCode {
    let Some(command) = args
        .first()
        .and_then(|arg| arg.to_str())
        .filter(|arg| arg.starts_with("--installed-test-"))
    else {
        return ExitCode::SUCCESS;
    };
    match run_command(command, args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(error) => {
            eprintln!("{error}");
            ExitCode::FAILURE
        }
    }
}

fn fixture_folder(folder: OsString) -> Result<PathBuf, String> {
    let keys_path = Path::new(env!("SPLOT_STUDIO_TEST_UPDATE_KEYS"));
    let folder = PathBuf::from(folder);
    let rejected = "Use a marked installed-update fixture folder.";
    if !folder.is_absolute() {
        return Err(rejected.into());
    }
    let root = keys_path
        .parent()
        .and_then(|parent| parent.canonicalize().ok())
        .ok_or(rejected)?;
    let folder = folder.canonicalize().map_err(|_| rejected)?;
    let normal = instance::data_dir(None)
        .ok()
        .and_then(|path| path.canonicalize().ok());
    if folder == root
        || !folder.starts_with(root)
        || normal.is_some_and(|path| folder.starts_with(path))
    {
        return Err(rejected.into());
    }
    let marker = folder.join(".installed-update-fixture");
    let keys = include_str!(env!("SPLOT_STUDIO_TEST_UPDATE_KEYS")).as_bytes();
    if !marker
        .symlink_metadata()
        .is_ok_and(|info| info.is_file() && info.len() == keys.len() as u64)
        || !fs::read(marker).is_ok_and(|bytes| bytes == keys)
    {
        return Err(rejected.into());
    }
    Ok(folder)
}

fn run_command(command: &str, args: &[OsString]) -> Result<(), String> {
    let folder = match (command, args) {
        ("--installed-test-restarted", [_, data]) => Some(data.clone()),
        _ => std::env::var_os(DATA_DIR_VAR),
    }
    .ok_or("Set an isolated Studio data folder.")?;
    let folder = fixture_folder(folder)?;
    studio_app::update_install::bootstrap(args);
    let prepared = match studio_app::prepare(Ok(folder)) {
        Opening::AlreadyOpen(_) => return Err("The test instance owns the data folder.".into()),
        Opening::Owner(prepared) => prepared,
    };
    let dir = prepared
        .instance
        .as_ref()
        .ok_or("Cannot acquire the test instance lock.")?
        .dir();
    if let Some(problem) = &prepared.startup.problem {
        return Err(format!("Cannot restore the test journal. {problem:?}"));
    }
    match (command, args) {
        ("--installed-test-seed", [_, source, output]) => {
            seed(dir, PathBuf::from(source), PathBuf::from(output))
        }
        ("--installed-test-probe", [_]) => {
            println!("{}", state(&prepared)?);
            Ok(())
        }
        ("--installed-test-service", [_, wanted]) => {
            service(dir, wanted.to_str().ok_or("Supply an update result.")?)
        }
        ("--installed-test-restarted", [_, _]) => {
            studio_app::installed_media_fixture::verify_recovery(dir)?;
            let contents = format!("{}\n{}\n", studio_app::version_text(), state(&prepared)?);
            let expected = dir.join("restart-result");
            drop(prepared);
            fs::File::create_new(expected)
                .and_then(|mut file| file.write_all(contents.as_bytes()))
                .map_err(|error| error.to_string())
        }
        _ => Err("Invalid installed-update test command.".into()),
    }
}

fn seed(dir: &Path, source: PathBuf, output: PathBuf) -> Result<(), String> {
    let item = Item::new(1, source, output.clone());
    let saved = Saved {
        path: output,
        origin: Origin::File,
        restore: None,
    };
    let mut snapshot = journal::snapshot(
        2,
        EncoderSettings {
            output: OutputKind::Av2AnnexB,
            preset: SpeedPreset::new(10).map_err(|error| error.to_string())?,
            crf: Crf::new(40).map_err(|error| error.to_string())?,
        }
        .into(),
        &[item],
        journal::view(Workspace::Analyze, &[saved], 0),
    );
    // Version 20 predates the optional workbench preference block.
    snapshot.version = 20;
    let bytes = serde_json::to_vec(&snapshot).map_err(|error| error.to_string())?;
    journal::write_atomically(&dir.join(journal::FILE_NAME), &bytes)
        .map_err(|error| error.to_string())
}

fn state(prepared: &Prepared) -> Result<String, String> {
    let recovered = prepared
        .startup
        .recovered
        .as_ref()
        .ok_or("The test journal is missing.")?;
    if recovered.dropped != 0 || recovered.view.dropped != 0 {
        return Err("Studio did not restore all the test data.".into());
    }
    let snapshot = journal::snapshot(
        recovered.next_id,
        recovered.settings.clone(),
        &recovered.items,
        journal::view(
            recovered.view.workspace,
            &recovered.view.documents,
            recovered.view.shown,
        ),
    );
    serde_json::to_string(&snapshot).map_err(|error| error.to_string())
}

fn service(dir: &Path, wanted: &str) -> Result<(), String> {
    let (send, receive) = mpsc::channel();
    let service = Service::start(Some(dir), false, move |status| {
        let _ = send.send(status.stage);
    });

    let keep_length = wanted == "apply-corrupt-same-length";
    let corrupt = keep_length || wanted == "apply-corrupt";
    let deadline = Instant::now() + Duration::from_secs(85);
    while let Ok(stage) = receive.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
        println!("{stage:?}");
        io::stdout().flush().map_err(|error| error.to_string())?;
        match stage {
            Stage::Idle => {
                let _ = service.check(false);
            }
            Stage::Ready { .. } if wanted == "MediaBusy" => {
                studio_app::installed_media_fixture::verify(dir, &service)?;
                println!("Real Encode and Analyze work blocked handoff and completed safely.");
                return Ok(());
            }
            Stage::Ready { .. } if corrupt || matches!(wanted, "apply" | "apply-exit") => {
                if corrupt {
                    damage_test_package(dir, keep_length)?;
                }
                // Ready can arrive just before the download releases admission.
                while !service.handoff(true) {
                    if Instant::now() >= deadline {
                        return Err("Cannot request the verified update handoff.".into());
                    }
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
            Stage::Ready { .. } if wanted == "ready" => return Ok(()),
            Stage::ApplyLaunched if wanted == "apply" => return Ok(()),
            Stage::ApplyLaunched if wanted == "apply-exit" => {
                // Leave the native updater waiting for process exit. The OS
                // releases resources while Studio skips graceful shutdown.
                std::process::exit(97);
            }
            Stage::Current if wanted == "Current" => return Ok(()),
            Stage::ApplyLaunched => return Err("The service accepted a changed package.".into()),
            Stage::ApplyFailed {
                failure: studio_app::update_service::Failure::Verification,
                ..
            } if corrupt => return Ok(()),
            Stage::Unavailable(reason) if wanted == format!("{reason:?}") => return Ok(()),
            Stage::Failed(reason) if wanted == format!("{reason:?}") => return Ok(()),
            Stage::ApplyFailed { failure, .. } if wanted == format!("{failure:?}") => return Ok(()),
            Stage::Failed(_)
            | Stage::ApplyFailed { .. }
            | Stage::Unavailable(_)
            | Stage::Current => {
                return Err(format!("Expected {wanted}. Received {stage:?}."));
            }
            _ => {}
        }
    }
    Err(format!("Waited too long for {wanted}."))
}

fn damage_test_package(dir: &Path, keep_length: bool) -> Result<(), String> {
    let cache =
        fs::read_dir(dir.join("verified-update-packages")).map_err(|error| error.to_string())?;
    let packages = cache
        .map(|entry| entry.map(|entry| entry.path()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(|error| error.to_string())?;
    let matches: Vec<_> = packages
        .iter()
        .filter(|path| path.extension().is_some_and(|ext| ext == "nupkg"))
        .collect();
    let [path] = matches.as_slice() else {
        return Err("Require one verified test update package.".into());
    };
    fs::OpenOptions::new()
        .read(keep_length)
        .write(true)
        .open(path)
        .and_then(|mut file| {
            if keep_length {
                // Change only the local ZIP header's DOS time. Leave the
                // archive layout, file contents and overall length intact.
                const TIME_OFFSET: u64 = 10;
                let mut header = [0; 11];
                file.read_exact(&mut header)?;
                if !header.starts_with(b"PK\x03\x04") {
                    return Err(io::Error::other("Require a fixture ZIP local header."));
                }
                file.seek(io::SeekFrom::Start(TIME_OFFSET))?;
                file.write_all(&[header[10] ^ 1])?;
            } else {
                file.set_len(0)?;
            }
            file.sync_all()
        })
        .map_err(|error| error.to_string())
}
