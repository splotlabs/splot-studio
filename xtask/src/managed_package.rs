// SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
// SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

//! Build and verify a local Velopack installer and full update package.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use serde_json::{Value, json};

use crate::package::{self, Layout, MAC_APP, Os, Target};
use crate::release::{MACOS_BUNDLE_ID, PACKAGE_ID, VERSION};
use crate::run::{capture, python, root};
use crate::{sha256, smoke};

// The official, repository-signed NuGet tool package, identical on all lanes.
const VPK_VERSION: &str = "1.2.161";
const VPK_SHA256: &str = "ac9be73846d9a7a76483f8684abd1503cd50703b992727429dcdc045589c5e08";

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Mode {
    Test,
    Release,
    Signed,
}

fn parse_args<'a>(args: &[&'a str]) -> Result<(Option<&'a Path>, Mode), String> {
    let (source, mode) = match args {
        [] => (None, Mode::Test),
        ["--signed"] => (None, Mode::Signed),
        ["--stage", source] => (Some(*source), Mode::Test),
        ["--stage", source, "--release"] | ["--release", "--stage", source] => {
            (Some(*source), Mode::Release)
        }
        ["--stage", source, "--signed"] | ["--signed", "--stage", source] => {
            (Some(*source), Mode::Signed)
        }
        _ => {
            return Err(
                "Use managed-package [--stage DIR] [--signed] or --stage DIR --release.".into(),
            );
        }
    };
    Ok((source.map(Path::new), mode))
}

pub fn run(args: &[&str]) -> Result<(), String> {
    let (source, mode) = parse_args(args)?;
    let signed = mode == Mode::Signed;
    let target = package::host()?;
    let base = root().join("target/managed-package");
    fs::create_dir_all(&base).map_err(|error| error.to_string())?;
    let work = base.join(format!("{}-{}", target.name, std::process::id()));
    fs::create_dir(&work).map_err(|error| format!("Cannot create {}. {error}", work.display()))?;
    println!("Managed package work directory: {}", work.display());

    let input = work.join("input");
    let mut build = if let Some(source) = source {
        use_stage(target, source, &input)?
    } else {
        package::stage_build(target, &input, None)?.1
    };
    let layout = Layout::of(target, &input);
    set_build_identity(&mut build, mode, target, &layout, &work)?;
    let managed_files = root().join("packaging/velopack");
    stage_licences(target.os, &managed_files, &layout.resources)?;
    fs::copy(
        managed_files.join("README-payload.txt"),
        layout.resources.join("README.txt"),
    )
    .map_err(|error| error.to_string())?;
    let pack_dir = if target.os == Os::Macos {
        build["bundle_id"] = json!(MACOS_BUNDLE_ID);
        input.join(MAC_APP)
    } else {
        input
    };
    let vpk = install_vpk(target, &work)?;
    let pending = work.join("pending");
    let signing_log = work.join("signing.log");
    let signing = if signed {
        let options = prepare_signing(&pack_dir)?;
        build["signing"] = options["identity"].clone();
        Some(options)
    } else {
        None
    };
    package::write_build(&layout.resources.join("BUILD.json"), &build)?;
    pack(
        &vpk,
        target,
        &pack_dir,
        &pending,
        &managed_files,
        signing
            .as_ref()
            .map(|options| (options, signing_log.as_path())),
    )?;
    if target.os == Os::Macos {
        let installer = pending.join(format!("{PACKAGE_ID}-{}-Setup.pkg", target.channel));
        finalize_macos_installer(&work, &installer, signed.then_some(signing_log.as_path()))?;
    }
    fs::remove_file(pending.join(format!("RELEASES-{}", target.channel)))
        .map_err(|error| error.to_string())?;
    let payload = verify(target, &work, &pending, &layout, &build, mode)?;
    verify_native_release(target.os, mode, &pending, &signing_log)?;

    // In-bundle BUILD.json records identity. Hashes of the final bytes
    // belong outside the artifacts so they do not depend on their own contents.
    build["payload_files"] = json!(package::hashes(&payload)?);
    build["artifacts"] = json!(package::hashes(&pending)?);
    build["velopack_package_sha256"] = json!(VPK_SHA256);
    package::write_build(&pending.join("BUILD.json"), &build)?;
    let finished = work.join("artifacts");
    fs::rename(&pending, &finished).map_err(|error| error.to_string())?;
    println!("Verified managed package: {}", finished.display());
    Ok(())
}

fn set_build_identity(
    build: &mut Value,
    mode: Mode,
    target: &Target,
    layout: &Layout,
    work: &Path,
) -> Result<(), String> {
    let release = mode != Mode::Test;
    if release {
        if build["dirty"] != false {
            return Err("Use a clean checkout for release packaging.".into());
        }
        if build["profile"] != "release" {
            return Err("Use the release build profile for release packaging.".into());
        }
        require_production_app(target, layout, work)?;
    }
    build["label"] = json!(if release {
        "managed release build"
    } else {
        "unsigned managed test build"
    });
    build["package_id"] = json!(PACKAGE_ID);
    build["velopack_version"] = json!(VPK_VERSION);
    build["signing"] = json!(match target.os {
        Os::Macos => "ad-hoc app signature; unsigned installer",
        Os::Linux if release => "platform signing not available",
        Os::Linux | Os::Windows => "unsigned",
    });
    Ok(())
}

fn verify_native_release(os: Os, mode: Mode, pending: &Path, log: &Path) -> Result<(), String> {
    let command = "packaging/velopack/sign.py";
    match mode {
        Mode::Signed => {
            capture(
                python(),
                &[command, "verify", path_text(pending)?, path_text(log)?],
            )?;
        }
        Mode::Release if os != Os::Linux => {
            capture(python(), &[command, "verify-unsigned", path_text(pending)?])?;
        }
        Mode::Test | Mode::Release => {}
    }
    Ok(())
}

fn require_production_app(target: &Target, layout: &Layout, work: &Path) -> Result<(), String> {
    let home = work.join("production-check-home");
    fs::create_dir_all(home.join("tmp")).map_err(|error| error.to_string())?;
    let env = smoke::CleanEnv::new(target.os, &home);
    let app = layout.bin.join(target.exe("splot-studio"));
    let identity = env.run(&app, &["--version"], work)?;
    require_configured_identity(&identity)
}

fn require_configured_identity(identity: &str) -> Result<(), String> {
    let configured = std::env::var("SPLOT_STUDIO_UPDATE_KEYS").ok();
    require_production_identity(identity, configured.as_deref())
}

fn require_production_identity(identity: &str, configured: Option<&str>) -> Result<(), String> {
    let mut status = identity
        .lines()
        .filter_map(|line| line.strip_prefix("update trust: "));
    let reported = status
        .next()
        .and_then(|line| line.strip_prefix("production sha256 "));
    let Some(reported) = reported.filter(|_| status.next().is_none()) else {
        return Err("Use a production Studio build for release packaging.".into());
    };
    let configured = configured
        .filter(|keys| !keys.trim().is_empty())
        .ok_or("Configure the public verification keys before release packaging.")?;
    if sha256::hex(configured.as_bytes()) != reported {
        return Err("The Studio build uses different update verification keys.".into());
    }
    Ok(())
}

fn stage_licences(os: Os, managed_files: &Path, resources: &Path) -> Result<(), String> {
    let licenses = resources.join("licenses");
    for (source, name) in [
        ("LICENSE.txt", "VELOPACK-MIT.txt"),
        ("ZSTANDARD-LICENSE.txt", "VELOPACK-ZSTANDARD-BSD.txt"),
    ] {
        fs::copy(managed_files.join(source), licenses.join(name))
            .map_err(|error| error.to_string())?;
    }
    match os {
        Os::Linux => {
            package::copy_tree(&managed_files.join("appimage"), &licenses.join("AppImage"))
        }
        Os::Windows => package::copy_tree(&managed_files.join("ring"), &licenses.join("Ring")),
        Os::Macos => Ok(()),
    }
}

fn use_stage(target: &Target, source: &Path, input: &Path) -> Result<Value, String> {
    let source = fs::canonicalize(source).map_err(|error| error.to_string())?;
    let output_parent = input.parent().ok_or("Missing managed output directory.")?;
    let output_parent = fs::canonicalize(output_parent).map_err(|error| error.to_string())?;
    if output_parent.starts_with(&source) || !source.join("BUILD.json").is_file() {
        return Err("Use an unpacked raw package separate from the managed output.".into());
    }
    if target.os == Os::Macos {
        command(Command::new("ditto").arg(source).arg(input))?;
    } else {
        package::copy_tree(&source, input)?;
    }
    let mut build = smoke::check_files(input)?;
    let head = capture("git", &["rev-parse", "HEAD"])?;
    let dirty = !capture("git", &["status", "--porcelain"])?
        .trim()
        .is_empty();
    if build["version"] != VERSION
        || build["commit"] != head.trim()
        || build["dirty"] != dirty
        || build["target"] != target.triple
        || build["channel"] != target.channel
        || build["ffmpeg"]["placeholder"] != false
    {
        return Err("Use a raw package from this checkout and host with controlled FFmpeg.".into());
    }
    fs::remove_file(input.join("BUILD.json")).map_err(|error| error.to_string())?;
    build
        .as_object_mut()
        .ok_or("Expected a raw build identity object.")?
        .remove("files");
    Ok(build)
}

fn prepare_signing(pack_dir: &Path) -> Result<Value, String> {
    let response = capture(
        python(),
        &[
            "packaging/velopack/sign.py",
            "prepare",
            path_text(pack_dir)?,
        ],
    )?;
    let signing: Value =
        serde_json::from_str(&response).map_err(|_| "Invalid signing configuration.")?;
    if signing["identity"].is_null() {
        return Err("Missing signing identity.".into());
    }
    Ok(signing)
}

fn path_text(path: &Path) -> Result<&str, String> {
    path.to_str()
        .ok_or_else(|| format!("Use a UTF-8 path. Got {}.", path.display()))
}

fn install_vpk(target: &Target, work: &Path) -> Result<PathBuf, String> {
    let sdk: Value = serde_json::from_str(include_str!("../../global.json"))
        .map_err(|error| error.to_string())?;
    let sdk_version = sdk["sdk"]["version"]
        .as_str()
        .ok_or("Set sdk.version in global.json.")?;
    if capture("dotnet", &["--version"])?.trim() != sdk_version {
        return Err(format!("Install the pinned .NET SDK {sdk_version}."));
    }
    let source = work.join("nuget");
    fs::create_dir(&source).map_err(|error| error.to_string())?;
    let package_name = format!("vpk.{VPK_VERSION}.nupkg");
    let package = source.join(&package_name);
    let url = format!("https://api.nuget.org/v3-flatcontainer/vpk/{VPK_VERSION}/{package_name}");
    command(
        Command::new("curl")
            .args(["--fail", "--silent", "--show-error", "--location"])
            .args(["--proto", "=https", "--proto-redir", "=https", "--output"])
            .arg(&package)
            .arg(url),
    )?;
    if sha256::file(&package)? != VPK_SHA256 {
        return Err(format!("SHA-256 mismatch for {package_name}."));
    }

    // Use only the verified local package. An inherited feed or cache must
    // not supply a different package with the same version.
    let config = work.join("NuGet.Config");
    fs::write(
        &config,
        r#"<configuration><packageSources><clear/><add key="verified" value="nuget"/></packageSources></configuration>"#,
    )
    .map_err(|error| error.to_string())?;
    let tools = work.join("tools");
    command(
        Command::new("dotnet")
            .args([
                "tool",
                "install",
                "vpk",
                "--version",
                VPK_VERSION,
                "--no-cache",
            ])
            .arg("--tool-path")
            .arg(&tools)
            .arg("--configfile")
            .arg(config)
            .env("NUGET_PACKAGES", work.join("nuget-cache"))
            .current_dir(root()),
    )?;
    let vpk = tools.join(target.exe("vpk"));
    let help = capture(vpk.as_os_str(), &["--skip-updates", "-H"])?;
    if !help.contains(&format!("Velopack CLI {VPK_VERSION},")) {
        return Err(format!("Expected Velopack CLI {VPK_VERSION}."));
    }
    Ok(vpk)
}

fn pack(
    vpk: &Path,
    target: &Target,
    input: &Path,
    output: &Path,
    managed_files: &Path,
    signing: Option<(&Value, &Path)>,
) -> Result<(), String> {
    let mut pack = Command::new(vpk);
    // Velopack also reads options from environment variables, including
    // signing options. Accept signing options only from explicit configuration.
    for (name, _) in std::env::vars_os() {
        if name
            .to_string_lossy()
            .to_ascii_uppercase()
            .starts_with("VPK_")
        {
            pack.env_remove(name);
        }
    }
    pack.args(["--skip-updates", "-x", "pack", "--packId", PACKAGE_ID])
        .args(["--packVersion", VERSION, "--packTitle", "Splot Studio"])
        .args([
            "--mainExe",
            &target.exe("splot-studio"),
            "--channel",
            target.channel,
        ])
        .args(["--delta", "None", "--runtime", runtime(target.os)])
        .arg("--packDir")
        .arg(input)
        .arg("--outputDir")
        .arg(output);
    if target.os != Os::Linux {
        pack.arg("--noPortable");
    }
    match target.os {
        Os::Macos => {
            pack.arg("--instWelcome")
                .arg(root().join("packaging/macos/Welcome.txt"));
            if signing.is_none() {
                pack.args(["--signAppIdentity=-", "--signEntitlements"])
                    .arg(managed_files.join("unsigned-test.entitlements"));
            }
        }
        Os::Linux => {
            pack.arg("--icon")
                .arg(root().join("packaging/icons/splot-studio.png"));
        }
        Os::Windows => {
            pack.arg("--icon")
                .arg(root().join("packaging/windows/splot-studio.ico"));
        }
    }
    if let Some((signing, log)) = signing {
        let args = signing["args"]
            .as_array()
            .ok_or("Missing signing arguments.")?;
        let args = args
            .iter()
            .map(|arg| {
                arg.as_str()
                    .map(OsString::from)
                    .ok_or("Invalid signing argument.")
            })
            .collect::<Result<Vec<_>, _>>()?;
        let result = pack
            .args(args)
            .output()
            .map_err(|error| format!("Cannot start Velopack. {error}"))?;
        let mut bytes = result.stdout;
        bytes.extend(result.stderr);
        fs::write(log, bytes).map_err(|error| error.to_string())?;
        if !result.status.success() {
            return Err(format!(
                "Signed packaging failed. See {} on the protected runner.",
                log.display()
            ));
        }
        Ok(())
    } else {
        command(&mut pack)
    }
}

fn finalize_macos_installer(
    work: &Path,
    installer: &Path,
    signing_log: Option<&Path>,
) -> Result<(), String> {
    let stock = work.join("stock-macos-pkg");
    let components = work.join("macos-components");
    let distribution = work.join("macos-distribution.xml");
    let unsigned = work.join("macos-current-user.pkg");
    fs::create_dir(&components).map_err(|error| error.to_string())?;
    command(
        Command::new("pkgutil")
            .arg("--expand")
            .arg(installer)
            .arg(&stock),
    )?;
    let stock_distribution = fs::read_to_string(stock.join("Distribution"))
        .map_err(|error| format!("Cannot read the Velopack installer distribution. {error}"))?;
    fs::write(
        &distribution,
        current_user_distribution(&stock_distribution)?,
    )
    .map_err(|error| error.to_string())?;

    // Keep the Velopack component receipt, scripts and signed app payload.
    command(
        Command::new("pkgutil")
            .arg("--flatten")
            .arg(stock.join("1.pkg"))
            .arg(components.join("1.pkg")),
    )?;
    command(
        Command::new("productbuild")
            .arg("--distribution")
            .arg(&distribution)
            .arg("--package-path")
            .arg(&components)
            .arg("--resources")
            .arg(stock.join("Resources"))
            .arg(&unsigned)
            .current_dir(&components),
    )?;
    let finalized = if let Some(log) = signing_log {
        let signed_dir = work.join("macos-final-signed");
        fs::create_dir(&signed_dir).map_err(|error| error.to_string())?;
        let name = installer
            .file_name()
            .ok_or("Missing macOS installer name.")?;
        let signed = signed_dir.join(name);
        capture(
            "python3",
            &[
                "packaging/velopack/sign.py",
                "finalize-mac-installer",
                path_text(&unsigned)?,
                path_text(&signed)?,
                path_text(log)?,
            ],
        )?;
        signed
    } else {
        unsigned
    };

    let domains = capture("installer", &["-dominfo", "-pkg", path_text(&finalized)?])?;
    if domains.trim() != "CurrentUserHomeDirectory" {
        return Err("The macOS installer must allow only the current user domain.".into());
    }
    let expanded = work.join("final-macos-pkg");
    command(
        Command::new("pkgutil")
            .arg("--expand")
            .arg(&finalized)
            .arg(&expanded),
    )?;
    for directory in ["1.pkg", "Resources"] {
        if package::hashes(&stock.join(directory))? != package::hashes(&expanded.join(directory))? {
            return Err(format!("The final macOS installer changed {directory}."));
        }
    }
    fs::rename(finalized, installer).map_err(|error| error.to_string())
}

fn current_user_distribution(stock: &str) -> Result<String, String> {
    let domains = r#"<domains enable_anywhere="false" enable_currentUserHome="true" enable_localSystem="true"/>"#;
    if stock.matches("<domains").count() != 1 || !stock.contains(domains) {
        return Err("Unexpected Velopack macOS installer domains.".into());
    }
    let home = domains.replace(
        r#"enable_localSystem="true""#,
        r#"enable_localSystem="false""#,
    );
    Ok(stock.replace(domains, &home))
}

fn runtime(os: Os) -> &'static str {
    match os {
        Os::Linux => "linux-x64",
        Os::Macos => "osx-arm64",
        Os::Windows => "win-x64",
    }
}

fn verify(
    target: &Target,
    work: &Path,
    output: &Path,
    input: &Layout,
    build: &Value,
    mode: Mode,
) -> Result<PathBuf, String> {
    let channel = target.channel;
    let filename = format!("{PACKAGE_ID}-{VERSION}-{channel}-full.nupkg");
    let full = output.join(&filename);
    let feed = output.join(format!("releases.{channel}.json"));
    let index: Value = serde_json::from_slice(&read(&feed)?).map_err(|error| error.to_string())?;
    let digest = sha256::file(&full)?;
    let size = full.metadata().map_err(|error| error.to_string())?.len();
    validate_feed(&index, &filename, &digest, size)?;

    let nupkg = work.join("nupkg");
    fs::create_dir(&nupkg).map_err(|error| error.to_string())?;
    if target.os == Os::Windows {
        command(
            Command::new(package::system_tar())
                .arg("-xf")
                .arg(&full)
                .current_dir(&nupkg),
        )?;
    } else {
        command(
            Command::new("unzip")
                .arg("-q")
                .arg(&full)
                .arg("-d")
                .arg(&nupkg),
        )?;
    }
    verify_metadata(target, &nupkg.join(format!("{PACKAGE_ID}.nuspec")))?;
    let nupkg_app = nupkg.join("lib/app");
    let suffix = match target.os {
        Os::Linux => ".AppImage",
        Os::Macos => "-Setup.pkg",
        Os::Windows => "-Setup.exe",
    };
    let installer = output.join(format!("{PACKAGE_ID}-{channel}{suffix}"));
    let assets = output.join(format!("assets.{channel}.json"));
    let expected = [&installer, &assets, &feed, &full];
    let actual = fs::read_dir(output)
        .and_then(Iterator::collect::<Result<Vec<_>, _>>)
        .map_err(|error| error.to_string())?;
    if actual.len() != expected.len() || !expected.iter().all(|path| path.is_file()) {
        return Err("Expected only the installer, full update package and two indexes.".into());
    }

    let home = work.join("verify-home");
    fs::create_dir_all(home.join("tmp")).map_err(|error| error.to_string())?;
    let env = smoke::CleanEnv::new(target.os, &home);
    let payload = match target.os {
        Os::Macos => verify_macos_installer(target, work, &installer, &nupkg_app)?,
        Os::Linux => {
            let update_image = nupkg_app.join(format!("{PACKAGE_ID}.AppImage"));
            if sha256::file(&installer)? != sha256::file(&update_image)? {
                return Err("Update package and installer AppImages differ.".into());
            }
            env.run(&installer, &["--appimage-extract"], work)?;
            work.join("squashfs-root/usr/bin")
        }
        Os::Windows => nupkg_app,
    };
    let layout = Layout::of(target, &payload);
    verify_metadata(target, &layout.bin.join("sq.version"))?;
    verify_payload(target, &layout, input, build, &env, work, mode)?;
    Ok(payload)
}

fn verify_macos_installer(
    target: &Target,
    work: &Path,
    installer: &Path,
    nupkg_app: &Path,
) -> Result<PathBuf, String> {
    let expanded = work.join("installer");
    command(
        Command::new("pkgutil")
            .arg("--expand-full")
            .arg(installer)
            .arg(&expanded),
    )?;
    let payload = expanded.join("1.pkg/Payload");
    let app = payload.join(MAC_APP);
    command(
        Command::new("codesign")
            .args(["--verify", "--deep", "--strict"])
            .arg(&app),
    )?;
    let plist = app.join("Contents/Info.plist");
    let plist = plist
        .to_str()
        .ok_or("The Info.plist path must use UTF-8.")?;
    for (key, expected) in [
        ("CFBundleIdentifier", MACOS_BUNDLE_ID),
        ("CFBundleShortVersionString", VERSION),
        ("CFBundleVersion", VERSION),
    ] {
        if capture("plutil", &["-extract", key, "raw", plist])?.trim() != expected {
            return Err(format!("Unexpected {key} in the installer payload."));
        }
    }
    // The updater ZIP stores symlinks separately. Compare the app's
    // real binaries and resources with the installer payload.
    let layout = Layout::of(target, &payload);
    for (directory, packed) in [
        (&layout.bin, nupkg_app.join("Contents/MacOS")),
        (&layout.resources, nupkg_app.join("Contents/Resources")),
    ] {
        for (relative, hash) in package::hashes(directory)? {
            let version_link = directory == &layout.bin && relative == "sq.version";
            if !version_link && sha256::file(&packed.join(&relative))? != hash {
                return Err(format!(
                    "Update package and installer differ at {relative}."
                ));
            }
        }
    }
    Ok(payload)
}

fn validate_feed(index: &Value, filename: &str, digest: &str, size: u64) -> Result<(), String> {
    let Some([asset]) = index["Assets"].as_array().map(Vec::as_slice) else {
        return Err("Expected one full update package in the feed.".into());
    };
    if asset["Type"] != "Full"
        || asset["PackageId"] != PACKAGE_ID
        || asset["Version"] != VERSION
        || asset["FileName"] != filename
        || asset["Size"] != size
        || !asset["SHA256"]
            .as_str()
            .is_some_and(|hash| hash.eq_ignore_ascii_case(digest))
    {
        return Err(format!("The feed does not match {filename}."));
    }
    Ok(())
}

fn verify_metadata(target: &Target, path: &Path) -> Result<(), String> {
    let manifest = fs::read_to_string(path)
        .map_err(|error| format!("Cannot read {}. {error}", path.display()))?;
    let rid = runtime(target.os);
    let (os, architecture) = rid.split_once('-').ok_or("Invalid packaging runtime.")?;
    for (key, value) in [
        ("id", PACKAGE_ID),
        ("version", VERSION),
        ("channel", target.channel),
        ("os", os),
        ("rid", rid),
        ("machineArchitecture", architecture),
    ] {
        if !manifest.contains(&format!("<{key}>{value}</{key}>")) {
            return Err(format!("Unexpected {key} in {}.", path.display()));
        }
    }
    Ok(())
}

fn verify_payload(
    target: &Target,
    payload: &Layout,
    input: &Layout,
    build: &Value,
    env: &smoke::CleanEnv,
    work: &Path,
    mode: Mode,
) -> Result<(), String> {
    let protocol = format!("protocol version: {}", build["protocol_version"]);
    let commit = build["commit"].as_str().ok_or("Missing Studio commit.")?;
    let dirty = if build["dirty"] == true { "-dirty" } else { "" };
    let expected_commit = format!("commit: {commit}{dirty}");
    for name in ["splot-studio", "splot-studio-engine"] {
        let executable = target.exe(name);
        let packed = payload.bin.join(&executable);
        let version = env.run(&packed, &["--version"], work)?;
        if version.lines().next() != Some(&format!("{name} {VERSION}")) {
            return Err(format!("The packed {name} has a different Studio version."));
        }
        if !version.lines().any(|line| line == protocol) {
            return Err(format!(
                "The packed {name} has a different protocol version."
            ));
        }
        if name == "splot-studio" {
            if !version.lines().any(|line| line == expected_commit) {
                return Err("The packed app has a different Studio commit.".into());
            }
            if mode != Mode::Test {
                require_configured_identity(&version)?;
            }
        }
        if mode == Mode::Release
            && target.os == Os::Windows
            && sha256::file(&packed)? != sha256::file(&input.bin.join(&executable))?
        {
            return Err(format!("The packed {executable} differs from its input."));
        }
    }
    let ffmpeg = build["ffmpeg"]["version"]
        .as_str()
        .ok_or("Missing FFmpeg version in the build identity.")?;
    for name in ["ffmpeg", "ffprobe"] {
        let version = env.run(&payload.tools.join(target.exe(name)), &["-version"], work)?;
        let expected = format!("{name} version {ffmpeg} ");
        if !version.starts_with(&expected) {
            return Err(format!("Unexpected packed {name} version."));
        }
    }

    for file in [
        "BUILD.json",
        "LICENSE.md",
        "THIRD-PARTY-NOTICES.md",
        "README.txt",
    ] {
        compare_resource(input, payload, file)?;
    }
    for directory in ["licenses", "ffmpeg"] {
        for file in package::hashes(&input.resources.join(directory))?.keys() {
            compare_resource(input, payload, &format!("{directory}/{file}"))?;
        }
    }
    if input.resources.join("vmaf").is_dir() {
        for file in package::hashes(&input.resources.join("vmaf"))?.keys() {
            compare_resource(input, payload, &format!("vmaf/{file}"))?;
        }
    }
    Ok(())
}

fn compare_resource(input: &Layout, payload: &Layout, file: &str) -> Result<(), String> {
    if read(&input.resources.join(file))? != read(&payload.resources.join(file))? {
        return Err(format!("The packed {file} differs from its input."));
    }
    Ok(())
}

fn read(path: &Path) -> Result<Vec<u8>, String> {
    fs::read(path).map_err(|error| format!("Cannot read {}. {error}", path.display()))
}

fn command(command: &mut Command) -> Result<(), String> {
    let name = command.get_program().to_string_lossy().into_owned();
    let status = command
        .status()
        .map_err(|error| format!("Cannot start {name}. {error}"))?;
    if !status.success() {
        return Err(format!("{name} exited with {status}."));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn macos_distribution_enables_only_the_home_domain() -> Result<(), String> {
        let domains = r#"<domains enable_anywhere="false" enable_currentUserHome="true" enable_localSystem="true"/>"#;
        let stock = format!(
            "<installer-gui-script>{domains}<pkg-ref>#1.pkg</pkg-ref></installer-gui-script>"
        );
        let expected = stock.replace(
            r#"enable_localSystem="true""#,
            r#"enable_localSystem="false""#,
        );
        assert_eq!(current_user_distribution(&stock)?, expected);
        assert!(current_user_distribution(&expected).is_err());
        assert!(current_user_distribution(&format!("{stock}{domains}")).is_err());
        Ok(())
    }

    #[test]
    fn release_pack_requires_a_stage_and_excludes_explicit_signing() -> Result<(), String> {
        for args in [
            ["--stage", "raw", "--release"],
            ["--release", "--stage", "raw"],
        ] {
            assert_eq!(parse_args(&args)?, (Some(Path::new("raw")), Mode::Release));
        }
        assert_eq!(parse_args(&[])?, (None, Mode::Test));
        assert_eq!(parse_args(&["--signed"])?, (None, Mode::Signed));
        assert!(parse_args(&["--release"]).is_err());
        assert!(parse_args(&["--stage", "raw", "--release", "--signed"]).is_err());
        Ok(())
    }

    #[test]
    fn release_pack_requires_the_exact_provisioned_production_build() {
        let keys = "release 0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n";
        let status = format!(
            "update trust: production sha256 {}\n",
            sha256::hex(keys.as_bytes())
        );
        assert!(require_production_identity(&status, Some(keys)).is_ok());
        assert!(require_production_identity(&status, Some(keys.trim_end())).is_err());
        assert!(require_production_identity(&status, None).is_err());
        assert!(require_production_identity(&status, Some("")).is_err());
        assert!(require_production_identity(&format!("{status}{status}"), Some(keys)).is_err());
        for mode in ["production", "unprovisioned", "installed-test"] {
            assert!(
                require_production_identity(&format!("update trust: {mode}\n"), Some(keys))
                    .is_err()
            );
        }
    }

    #[test]
    fn feed_requires_one_full_package_with_matching_hash_and_size() {
        let file = "studio-full.nupkg";
        let digest = "abcd";
        let mut feed = json!({"Assets": [{
            "PackageId": PACKAGE_ID, "Version": VERSION, "Type": "Full",
            "FileName": file, "SHA256": "ABCD", "Size": 5
        }]});
        assert!(validate_feed(&feed, file, digest, 5).is_ok());
        assert!(validate_feed(&feed, file, "1234", 5).is_err());
        assert!(validate_feed(&feed, file, digest, 4).is_err());
        feed["Assets"][0]["Type"] = json!("Delta");
        assert!(validate_feed(&feed, file, digest, 5).is_err());
        feed["Assets"] = json!([feed["Assets"][0], feed["Assets"][0]]);
        assert!(validate_feed(&feed, file, digest, 5).is_err());
    }
}
