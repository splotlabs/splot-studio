// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! The stable release contract. Managed release tooling can consume its JSON.

use std::path::Path;

use serde_json::{Value, json};

use crate::package::{self, TARGETS, Target};
use crate::run::{capture, capture_cargo};

pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// The Velopack package ID for all release lanes.
pub const PACKAGE_ID: &str = "SplotLabs.SplotStudio";
/// The macOS application bundle identifier.
pub const MACOS_BUNDLE_ID: &str = "io.github.splotlabs.studio";

/// Confirm the workspace versions and require Cargo.lock to resolve as written.
pub fn check_workspace() -> Result<(), String> {
    stable_version(VERSION)?;
    let metadata = capture_cargo(&["metadata", "--format-version", "1", "--locked"])?;
    let metadata: Value = serde_json::from_str(&metadata).map_err(|error| error.to_string())?;
    check_versions(&metadata, VERSION)
}

fn check_versions(metadata: &Value, version: &str) -> Result<(), String> {
    let members = metadata["workspace_members"]
        .as_array()
        .filter(|members| !members.is_empty())
        .ok_or("Cargo metadata has no workspace members.")?;
    let packages = metadata["packages"]
        .as_array()
        .ok_or("Cargo metadata has no packages.")?;
    for id in members {
        let package = packages
            .iter()
            .find(|package| &package["id"] == id)
            .ok_or_else(|| format!("Cargo metadata has no package for {id}."))?;
        let actual = &package["version"];
        if actual.as_str() != Some(version) {
            let name = &package["name"];
            return Err(format!(
                "Workspace package {name} has version {actual}. Use workspace version {version}."
            ));
        }
    }
    Ok(())
}

fn stable_version(version: &str) -> Result<[u64; 3], String> {
    let error = || format!("Use a stable SemVer version (X.Y.Z). Got {version:?}.");
    let mut parts = version.split('.');
    let mut numbers = [0; 3];
    for number in &mut numbers {
        let part = parts.next().ok_or_else(error)?;
        if !part.bytes().all(|byte| byte.is_ascii_digit())
            || (part.len() > 1 && part.starts_with('0'))
        {
            return Err(error());
        }
        *number = part.parse().map_err(|_| error())?;
    }
    if parts.next().is_some() {
        return Err(error());
    }
    Ok(numbers)
}

fn check_tags(version: &str, tag: Option<&str>, previous: Option<&str>) -> Result<(), String> {
    if let Some(tag) = tag
        && tag.strip_prefix('v') != Some(version)
    {
        return Err(format!("Use release tag v{version}. Got {tag:?}."));
    }
    if let Some(previous) = previous {
        if tag.is_none() {
            return Err("Supply --tag with --previous-stable.".into());
        }
        let previous_version = previous
            .strip_prefix('v')
            .ok_or_else(|| format!("Use vX.Y.Z for the previous stable tag. Got {previous:?}."))?;
        if stable_version(version)? <= stable_version(previous_version)? {
            return Err(format!(
                "Increase the workspace version {version} above stable release {previous}."
            ));
        }
    }
    Ok(())
}

/// Confirm the binary version before staging or signing.
pub fn executable_version(path: &Path, name: &str) -> Result<String, String> {
    let text = capture(path.as_os_str(), &["--version"])?;
    check_executable_version(&text, name, VERSION)?;
    Ok(text)
}

fn check_executable_version(text: &str, name: &str, version: &str) -> Result<(), String> {
    let expected = format!("{name} {version}");
    let first = text.lines().next();
    if first != Some(&expected) {
        return Err(format!(
            "Expected {expected:?} from --version. Got {first:?}."
        ));
    }
    Ok(())
}

pub fn run(args: &[&str]) -> Result<(), String> {
    let (mut lane, mut triple, mut tag, mut previous) = (None, None, None, None);
    let mut all_targets = false;
    let mut args = args.iter().copied();
    while let Some(option) = args.next() {
        let slot = match option {
            "--all-targets" if !all_targets && lane.is_none() && triple.is_none() => {
                all_targets = true;
                continue;
            }
            "--lane" if !all_targets && triple.is_none() => &mut lane,
            "--target" if !all_targets && lane.is_none() => &mut triple,
            "--tag" => &mut tag,
            "--previous-stable" => &mut previous,
            _ => return Err(format!("Invalid release-contract option {option:?}.")),
        };
        let value = args
            .next()
            .ok_or_else(|| format!("Supply a value for {option:?}."))?;
        if slot.replace(value).is_some() {
            return Err(format!("Supply {option} once."));
        }
    }
    check_tags(VERSION, tag, previous)?;
    if all_targets {
        check_workspace()?;
        let contracts = TARGETS.iter().map(contract).collect::<Vec<_>>();
        println!("{}", json!(contracts));
        return Ok(());
    }
    let target = if let Some(triple) = triple {
        TARGETS
            .iter()
            .find(|target| target.triple == triple)
            .ok_or_else(|| format!("No release lane uses target {triple:?}."))?
    } else {
        let host = package::host()?;
        if let Some(lane) = lane
            && host.name != lane
        {
            return Err(format!(
                "Lane {lane:?} does not match host {}.",
                host.triple
            ));
        }
        host
    };

    check_workspace()?;
    println!("{}", contract(target));
    Ok(())
}

fn contract(target: &Target) -> Value {
    json!({
        "version": VERSION,
        "package_id": PACKAGE_ID,
        "bundle_id": MACOS_BUNDLE_ID,
        "tag": format!("v{VERSION}"),
        "package_target": target.name,
        "target": target.triple,
        "channel": target.channel,
        "download_alias": target.download_alias,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stable_tags_match_the_workspace_and_increase_numerically() {
        assert!(check_tags("1.10.0", Some("v1.10.0"), Some("v1.9.9")).is_ok());
        assert!(check_tags("1.9.9", Some("v1.9.9"), Some("v1.10.0")).is_err());
        assert!(check_tags("1.10.0", Some("v1.10.0"), Some("v1.10.0")).is_err());
        assert!(check_tags("1.10.0", Some("v1.10.1"), None).is_err());
        assert!(check_tags("1.10.0", Some("1.10.0"), None).is_err());
        assert!(check_tags("1.10.0", None, Some("v1.9.9")).is_err());
    }

    #[test]
    fn prerelease_build_metadata_and_noncanonical_versions_are_rejected() {
        for version in [
            "1.0.0-rc.1",
            "1.0.0+build",
            "01.0.0",
            "+1.0.0",
            "1.0",
            "1.0.0.0",
        ] {
            assert!(stable_version(version).is_err(), "{version}");
        }
    }

    #[test]
    fn workspace_package_and_executable_versions_must_match() {
        let mut metadata = json!({
            "workspace_members": ["app", "engine"],
            "packages": [
                {"id": "app", "name": "studio-app", "version": "0.1.0"},
                {"id": "engine", "name": "studio-engine", "version": "0.1.0"},
            ],
        });
        assert!(check_versions(&metadata, "0.1.0").is_ok());
        metadata["packages"][1]["version"] = json!("0.2.0");
        assert!(check_versions(&metadata, "0.1.0").is_err());
        assert!(
            check_executable_version("splot-studio 0.1.0\ncommit: test", "splot-studio", "0.1.0")
                .is_ok()
        );
        assert!(
            check_executable_version("splot-studio 0.1.0-rc.1", "splot-studio", "0.1.0").is_err()
        );
    }
}
