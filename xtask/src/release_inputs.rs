// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Record product inputs outside the Cargo packages that release-plz compares.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use serde_json::{Value, json};

use crate::run::{capture, capture_cargo, cargo_metadata, python, root};
use crate::{package, sha256};

const MANIFEST: &str = "crates/studio-app/release-inputs.json";
const PACKAGE_PATH: &str = "release-inputs.json";
#[path = "../../crates/studio-engine/splot_source.rs"]
mod splot_source;

// Include the inputs that build or supply the managed package and update feed.
const FILES: &[&str] = &[
    ".github/scripts/build-vmaf.cmd",
    "LICENSE.md",
    "THIRD-PARTY-NOTICES.md",
    "global.json",
    "native/ffmpeg/README.md",
    "native/ffmpeg/build.sh",
    "native/ffmpeg/versions.env",
    "native/vmaf/README.md",
    "native/vmaf/build.sh",
    "native/vmaf/msvc/leading_zeros.h",
    "native/vmaf/msvc/model_path.h",
    "native/vmaf/msvc/prepare.py",
    "native/vmaf/msvc/pthread.h",
    "native/vmaf/versions.env",
    "packaging/icons/splot-studio.png",
    "packaging/macos/AppIcon.icns",
    "packaging/macos/Info.plist",
    "packaging/macos/Welcome.txt",
    "packaging/release_contract.rs",
    "packaging/velopack/LICENSE.txt",
    "packaging/velopack/README-payload.txt",
    "packaging/velopack/ZSTANDARD-LICENSE.txt",
    "packaging/velopack/sign.py",
    "packaging/velopack/unsigned-test.entitlements",
    "packaging/windows/splot-studio.ico",
    "rust-toolchain.toml",
    "xtask/src/inspect.rs",
    "xtask/src/managed_package.rs",
    "xtask/src/notices.rs",
    "xtask/src/package.rs",
];
const LICENCE_DIRS: &[&str] = &["packaging/velopack/appimage", "packaging/velopack/ring"];

pub fn generate() -> Result<(), String> {
    let root = root();
    let expected = manifest(&root, &cargo_metadata()?)?;
    let path = root.join(MANIFEST);
    if fs::read(&path).as_deref().ok() != Some(expected.as_bytes()) {
        fs::write(&path, expected).map_err(|error| format!("Cannot write {MANIFEST}. {error}"))?;
        println!("Updated {MANIFEST}.");
    }
    Ok(())
}

pub fn check(metadata: &Value) -> Result<(), String> {
    let root = root();
    let expected = manifest(&root, metadata)?;
    match fs::read(root.join(MANIFEST)) {
        Ok(actual) if actual == expected.as_bytes() => {}
        Ok(_) => return Err(stale("is stale")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(stale("is missing"));
        }
        Err(error) => return Err(format!("Cannot read {MANIFEST}. {error}")),
    }
    let files = capture_cargo(&[
        "package",
        "--list",
        "--locked",
        "--allow-dirty",
        "-p",
        "studio-app",
    ])?;
    if !files.lines().any(|path| path == PACKAGE_PATH) {
        return Err(format!(
            "Include {MANIFEST} in the studio-app Cargo package."
        ));
    }
    println!("{MANIFEST} is current and included in the studio-app Cargo package.");
    Ok(())
}

fn stale(reason: &str) -> String {
    format!(
        "{MANIFEST} {reason}. Run `cargo xtask release-inputs`. Commit the updated manifest with the input changes."
    )
}

fn manifest(root: &Path, metadata: &Value) -> Result<String, String> {
    let splot = splot_revision(metadata)?;
    let mut files = BTreeMap::new();
    for &file in FILES {
        let hash = sha256::file(&root.join(file))?;
        files.insert(file.to_owned(), hash);
    }
    for &dir in LICENCE_DIRS {
        for (file, hash) in package::hashes(&root.join(dir))? {
            files.insert(format!("{dir}/{file}"), hash);
        }
    }
    let profiles = capture(python(), &["-B", ".github/scripts/release_profiles.py"])?;
    let profiles: Value = serde_json::from_str(&profiles)
        .map_err(|error| format!("Cannot read Cargo profiles. {error}"))?;
    let manifest =
        json!({"cargo_release_profiles": profiles, "files": files, "splot_revision": splot});
    let mut text = serde_json::to_string_pretty(&manifest).map_err(|error| error.to_string())?;
    text.push('\n');
    Ok(text)
}

fn splot_revision(metadata: &Value) -> Result<&str, String> {
    // release-plz compares locked package names and versions. Cargo metadata
    // supplies the Git source revision that can change without a version bump.
    let packages = metadata["packages"]
        .as_array()
        .ok_or("Cargo metadata has no packages.")?;
    let mut release = None;
    for package in packages {
        let name = package["name"]
            .as_str()
            .ok_or("Cargo metadata has a package without a name.")?;
        let source = package["source"].as_str().unwrap_or_default();
        if !name.starts_with("splot-") && !source.starts_with(splot_source::TAGGED_SOURCE) {
            continue;
        }
        let current = splot_source::release(source)
            .ok_or_else(|| format!("Use a locked Splot release tag for {name}."))?;
        if let Some(expected) = release
            && current != expected
        {
            return Err(format!(
                "Use the same Splot release tag and commit for {name} as for the other Splot packages."
            ));
        }
        release = Some(current);
    }
    release
        .map(|(_, commit)| commit)
        .ok_or_else(|| "Cargo metadata has no locked Splot packages.".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SPLOT_SOURCE: &str = "git+https://github.com/splotlabs/splot?tag=v0.2.0#";
    const A: &str = "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const B: &str = "bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";

    #[test]
    fn splot_revision_requires_one_canonical_git_commit() {
        let mut metadata = json!({"packages": [
            {"name": "studio-engine", "source": null},
            {"name": "splot-core", "source": format!("{SPLOT_SOURCE}{A}")},
            {"name": "splot-decode", "source": format!("{SPLOT_SOURCE}{A}")},
        ]});
        assert_eq!(splot_revision(&metadata), Ok(A));
        metadata["packages"][2]["source"] = json!(format!("{SPLOT_SOURCE}{B}"));
        assert!(splot_revision(&metadata).is_err());
        for source in [
            Value::Null,
            json!("registry+https://github.com/rust-lang/crates.io-index"),
            json!(format!("git+https://example.com/splot?tag=v0.2.0#{A}")),
            json!(format!(
                "git+https://github.com/splotlabs/splot?branch=main#{A}"
            )),
            json!(format!(
                "git+https://github.com/splotlabs/splot?tag=v0.1.0#{A}"
            )),
            json!(format!("{SPLOT_SOURCE}abcd")),
        ] {
            metadata["packages"][2]["source"] = source;
            assert!(splot_revision(&metadata).is_err());
        }
        assert!(splot_revision(&json!({"packages": []})).is_err());
    }

    #[test]
    fn manifest_tracks_the_commit_and_ignores_workspace_versions() -> Result<(), String> {
        let mut metadata = json!({"packages": [
            {"name": "studio-app", "source": null, "version": "0.1.0"},
            {"name": "splot-core", "source": format!("{SPLOT_SOURCE}{A}")},
        ]});
        let root = root();
        let before = manifest(&root, &metadata)?;
        metadata["packages"][0]["version"] = json!("0.2.0");
        assert_eq!(manifest(&root, &metadata)?, before);
        metadata["packages"][1]["source"] = json!(format!("{SPLOT_SOURCE}{B}"));
        assert_ne!(manifest(&root, &metadata)?, before);
        Ok(())
    }
}
