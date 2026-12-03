#!/usr/bin/env python3
# SPDX-FileCopyrightText: Bartosz Tomczyk <bartekplus@gmail.com>
# SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0

"""Sign and check native Velopack distributions and update manifests."""

import argparse
import base64
import hashlib
import json
import mmap
import os
from pathlib import Path
import plistlib
import re
import secrets
import shutil
import stat
import struct
import subprocess
import sys
import tempfile
from urllib.parse import urlsplit
from xml.etree import ElementTree
from zipfile import ZipFile


ROOT = Path(__file__).resolve().parents[2]
APP_ID = "SplotLabs.SplotStudio"
APP_NAME = "Splot Studio.app"
APPLE_BINARIES = ("splot-studio", "splot-studio-engine", "ffmpeg", "ffprobe")
CHANNELS = {
    "x86_64-pc-windows-msvc": "win-x64-stable",
    "aarch64-apple-darwin": "osx-arm64-stable",
    "x86_64-unknown-linux-gnu": "linux-x64-stable",
}
MANIFEST_DOMAIN = b"splot-studio/update-manifest/v1\0"
ED25519_SPKI_PREFIX = bytes.fromhex("302a300506032b6570032100")


def need(name):
    value = os.environ.get(name)
    if not value:
        raise ValueError(f"Set {name} in the protected signing environment.")
    return value


def run(label, *args, env=None):
    try:
        completed = subprocess.run(args, check=False, env=env, capture_output=True)
    except OSError:
        raise ValueError(f"{label} failed. Check that the signing tool is available.") from None
    if completed.returncode:
        # Arguments and tool streams can contain credentials.
        raise ValueError(f"{label} failed (exit {completed.returncode}).")
    return completed.stdout, completed.stderr


def windows_certificate():
    thumbprint = need("SPLOT_WINDOWS_CERT_SHA1").upper()
    if not re.fullmatch(r"[0-9A-F]{40}", thumbprint):
        raise ValueError("Set SPLOT_WINDOWS_CERT_SHA1 to a certificate thumbprint.")
    return thumbprint


def apple_identities():
    app = need("SPLOT_MAC_APP_IDENTITY")
    installer = need("SPLOT_MAC_INSTALLER_IDENTITY")
    app_team = re.fullmatch(r"Developer ID Application: .+ \(([A-Z0-9]{10})\)", app)
    pkg_team = re.fullmatch(r"Developer ID Installer: .+ \(([A-Z0-9]{10})\)", installer)
    if not app_team or not pkg_team or app_team[1] != pkg_team[1]:
        raise ValueError("Use Developer ID Application and Installer identities from the same Apple team.")
    return app, installer


def prepare(folder):
    args = []
    identity = "platform signing not available"
    if sys.platform == "win32":
        identity = windows_certificate()
        timestamp = need("SPLOT_WINDOWS_TIMESTAMP_URL")
        # vpk forwards this option as a command argument string to SignTool.
        uri = urlsplit(timestamp)
        if (uri.scheme not in ("http", "https") or not uri.hostname or
                not re.fullmatch(r"[A-Za-z0-9:/._-]+", timestamp)):
            raise ValueError("Use an RFC 3161 endpoint URL without credentials or query parameters.")
        params = ["/sha1", identity, "/fd", "SHA256", "/tr", timestamp, "/td", "SHA256"]
        signtool = os.environ.get("SPLOT_SIGNTOOL") or "signtool.exe"
        # Sign the controlled copies after checking the raw build hashes. Keep
        # these signed bytes as the reference for the final payload comparison.
        tools = check_windows_ffmpeg(folder)
        run("Sign the bundled FFmpeg tools", signtool, "sign", *params, *tools)
        args = ["--signParams", " ".join(params), "--signExclude",
                r"(?i)[/\\]ffmpeg[/\\]ff(?:mpeg|probe)\.exe$"]
    elif sys.platform == "darwin":
        app, installer = apple_identities()
        identity = {"application": app, "installer": installer}
        profile = need("SPLOT_MAC_NOTARY_PROFILE")
        keychain = os.environ.get("SPLOT_MAC_KEYCHAIN")
        keychain_args = ["--keychain", keychain] if keychain else []
        for name in APPLE_BINARIES[1:]:
            run(f"Sign {name}", "codesign", "--force", "--options", "runtime",
                "--timestamp", "--sign", app, *keychain_args,
                folder / "Contents" / "MacOS" / name)
        args = [
            "--signAppIdentity", app,
            "--notaryProfile", profile, "--signEntitlements",
            str(Path(__file__).with_name("unsigned-test.entitlements")), *keychain_args,
        ]
    elif sys.platform != "linux":
        raise ValueError("Use a supported native release runner.")
    print(json.dumps({"args": args, "identity": identity}))


def exactly_one(folder, pattern):
    candidates = list(folder.glob(pattern))
    if len(candidates) != 1 or not candidates[0].is_file():
        raise ValueError(f"Require exactly one {pattern} file.")
    return candidates[0].resolve()


def expand_full_package(archive, app):
    with ZipFile(archive) as package:
        for entry in package.infolist():
            if not entry.filename.startswith("lib/app/") or entry.is_dir():
                continue
            name = entry.filename.removeprefix("lib/app/")
            parts = name.split("/")
            if any(part in ("", ".", "..") or ":" in part or "\\" in part for part in parts):
                raise ValueError("Reject an invalid path in the full package.")
            path = app.joinpath(*parts)
            path.parent.mkdir(parents=True, exist_ok=True)
            with package.open(entry) as src, path.open("xb") as dst:
                shutil.copyfileobj(src, dst)
            if sys.platform == "darwin":
                path.chmod(stat.S_IMODE(entry.external_attr >> 16) & 0o777)
    if sys.platform == "darwin":
        # Velopack serializes this relative link as a file with a reserved suffix.
        markers = list(app.rglob("*.__symlink"))
        marker = app / "Contents" / "MacOS" / "sq.version.__symlink"
        if markers != [marker] or marker.read_bytes() != b"../Resources/sq.version":
            raise ValueError("Reject an unexpected Velopack bundle symlink.")
        marker.with_name("sq.version").symlink_to("../Resources/sq.version")
        marker.unlink()


def check_windows_ffmpeg(folder):
    ffmpeg = folder / "ffmpeg"
    tools = [ffmpeg / name for name in ("ffmpeg.exe", "ffprobe.exe")]
    records = json.loads((ffmpeg / "MANIFEST.json").read_bytes())["executables"]
    for tool in tools:
        staged = asset(tool)
        if (staged["sha256"], staged["size"]) != (records[tool.name]["sha256"], records[tool.name]["bytes"]):
            raise ValueError(f"{tool.name} differs from the controlled FFmpeg build manifest.")
    return tools


def verify_mac_app(app, identity):
    macos = app / "Contents" / "MacOS"
    binaries = {*APPLE_BINARIES, "UpdateMac"}
    if {entry.name for entry in macos.iterdir()} != binaries | {"sq.version"}:
        raise ValueError("Check the executable files in the Studio app bundle.")
    for name in sorted(binaries):
        target = macos / name
        architectures, _ = run(f"Read the architectures of {name}", "lipo", "-archs", target)
        for arch in architectures.decode("ascii").split():
            _, details = run(f"Read the signature of {name}", "codesign", "-dv",
                             "--verbose=4", "--arch", arch, target)
            flags = re.search(rb"^CodeDirectory .* flags=0x[0-9a-f]+\(([^)]*)\)", details, re.M)
            if not flags or b"runtime" not in flags[1].split(b","):
                raise ValueError(f"Require hardened runtime for {name}.")
            if identity is None:
                if b"Signature=adhoc" not in details.splitlines():
                    raise ValueError(f"Require an ad hoc signature for {name}.")
            elif (f"Authority={identity}".encode() not in details.splitlines() or
                  not re.search(rb"^Timestamp=\S", details, re.M)):
                raise ValueError(f"Check the Developer ID and timestamp for {name}.")
            entitlements, _ = run(f"Read entitlements for {name}", "codesign", "-d",
                                  "--arch", arch, "--entitlements", "-", "--xml", target)
            if entitlements and plistlib.loads(entitlements):
                raise ValueError(f"Remove unexpected entitlements from {name}.")
    run("Check the bundle signature", "codesign", "--verify", "--deep", "--strict", app)
    if identity is not None:
        run("Check the bundle ticket", "xcrun", "stapler", "validate", app)
        run("Assess the bundle with Gatekeeper", "spctl", "--assess", "--type", "execute", app)


def verify_windows_tree(folder, required, thumbprint):
    files = set()
    for path in folder.rglob("*"):
        if not path.is_file():
            continue
        with path.open("rb") as binary:
            if binary.read(2) == b"MZ" or path.suffix.casefold() in {".exe", ".dll"}:
                files.add(path)
    if not required <= {path.name for path in files}:
        raise ValueError("Require the Studio and Velopack executable files.")
    if thumbprint is None:
        for path in sorted(files):
            verify_pe(path)
    else:
        verify_windows_files(files, thumbprint)


def verify_pe(path, *, unsigned=False):
    invalid = f"Require a PE executable for {path.name}."
    with path.open("rb") as file:
        dos = file.read(64)
        if len(dos) != 64 or not dos.startswith(b"MZ"):
            raise ValueError(invalid)
        offset, = struct.unpack_from("<I", dos, 60)
        if offset < len(dos):
            raise ValueError(invalid)
        file.seek(offset)
        coff = file.read(24)  # PE signature and COFF file header.
        if len(coff) != 24 or not coff.startswith(b"PE\0\0"):
            raise ValueError(invalid)
        if unsigned:
            size, = struct.unpack_from("<H", coff, 20)
            optional = file.read(size)
            count_offset = {b"\x0b\x01": 92, b"\x0b\x02": 108}.get(optional[:2])
            if count_offset is None or len(optional) != size or size < count_offset + 4:
                raise ValueError(invalid)
            count, = struct.unpack_from("<I", optional, count_offset)
            start = count_offset + 4
            if count > (size - start) // 8:
                raise ValueError(invalid)
            # Directory 4 is the embedded certificate table, after four other entries.
            if count > 4 and optional[start + 32:start + 40] != bytes(8):
                raise ValueError(f"Remove the embedded certificate table from {path.name}.")


def verify_windows_files(files, thumbprint):
    signtool = os.environ.get("SPLOT_SIGNTOOL") or "signtool.exe"
    for path in sorted(files):
        run(f"Check the Authenticode signature and timestamp of {path.name}",
            signtool, "verify", "/pa", "/tw", path)
        env = {**os.environ, "SPLOT_VERIFY_TARGET": str(path)}
        signer, _ = run(
            f"Read the signer of {path.name}",
            "powershell.exe", "-NoProfile", "-NonInteractive", "-Command",
            "(Get-AuthenticodeSignature -LiteralPath $env:SPLOT_VERIFY_TARGET).SignerCertificate.Thumbprint",
            env=env,
        )
        if signer.decode("ascii").strip().upper() != thumbprint:
            raise ValueError(f"Check the signer certificate for {path.name}.")


def verify_embedded_package(setup, package):
    # These are the pinned Velopack SetupBundle marker and little-endian fields.
    marker = bytes.fromhex("94f0b17b6893e02937eb34ef53aae7d42b54f5707ef5d6f57854983e5e94ed7d")
    with setup.open("rb") as file, mmap.mmap(file.fileno(), 0, access=mmap.ACCESS_READ) as bundle:
        position = bundle.find(marker)
        if position < 16:
            raise ValueError("Require the Velopack Setup bundle header.")
        offset, length = struct.unpack_from("<QQ", bundle, position - 16)
        with package.open("rb") as source:
            if length != package.stat().st_size or not position < offset <= len(bundle) - length:
                raise ValueError("Check the Velopack Setup bundle size and offset.")
            while part := source.read(1024 * 1024):
                if bundle[offset:offset + len(part)] != part:
                    raise ValueError("Check that Setup embeds the finalized full package.")
                offset += len(part)


def notary_profile_args():
    args = ["--keychain-profile", need("SPLOT_MAC_NOTARY_PROFILE")]
    if keychain := os.environ.get("SPLOT_MAC_KEYCHAIN"):
        args += ["--keychain", keychain]
    return args


def submission_id(record):
    identifier = record.get("id")
    if (record.get("status") == "Accepted" and isinstance(identifier, str)
            and re.fullmatch(r"[a-fA-F0-9]{8}(?:-[a-fA-F0-9]{4}){3}-[a-fA-F0-9]{12}", identifier)):
        return identifier.lower()
    return None


def finalize_mac_installer(unsigned, signed, log):
    if sys.platform != "darwin" or not unsigned.is_file() or signed.exists():
        raise ValueError("Use a new installer output path on the macOS runner.")
    _, identity = apple_identities()
    profile_args = notary_profile_args()
    args = ["--keychain", os.environ["SPLOT_MAC_KEYCHAIN"]] if "SPLOT_MAC_KEYCHAIN" in os.environ else []
    run("Sign the final current-user installer", "productsign", "--timestamp",
        "--sign", identity, *args, unsigned, signed)
    digest = asset(signed)["sha256"]
    output, _ = run("Submit the final installer for notarization", "xcrun", "notarytool",
                    "submit", signed, "--wait", "--output-format", "json", *profile_args)
    identifier = submission_id(json.loads(output))
    if not identifier:
        raise ValueError("Apple did not accept the final installer. Review the protected notary account.")
    if digest != asset(signed)["sha256"]:
        raise ValueError("Check that the signed installer stayed unchanged during notarization.")
    run("Staple the final installer", "xcrun", "stapler", "staple", signed)
    # The receipt digest describes the signed archive before stapling.
    with log.open("a", encoding="utf-8") as file:
        record = {
            "id": identifier, "status": "Accepted", "sha256": digest, "name": signed.name,
            "stapled_sha256": asset(signed)["sha256"],
        }
        file.write("\n" + json.dumps(record) + "\n")


def check_notary_log(log, installer):
    # The pinned Velopack CLI emits the app submission response as JSON.
    text = log.read_text(encoding="utf-8", errors="replace")
    accepted = []
    decoder = json.JSONDecoder()
    for match in re.finditer(r'\{\s*"', text):
        try:
            submission, _ = decoder.raw_decode(text, match.start())
        except json.JSONDecodeError:
            continue
        if identifier := submission_id(submission):
            accepted.append((identifier, submission))
    if len(accepted) != 2 or accepted[0][0] == accepted[1][0]:
        raise ValueError("Require accepted app and installer notarization submissions.")
    installer_receipt = accepted[1][1]
    if (installer_receipt.get("name") != installer.name
            or installer_receipt.get("stapled_sha256") != asset(installer)["sha256"]):
        raise ValueError("Check the stapled installer against its notarization record.")
    profile_args = notary_profile_args()
    for (identifier, submission), filename in zip(accepted, ("notarize.zip", installer.name)):
        output, _ = run("Read the notarization log", "xcrun", "notarytool", "log",
                        identifier, *profile_args)
        report = json.loads(output)
        if (report.get("status") != "Accepted" or str(report.get("jobId")).lower() != identifier
                or report.get("archiveFilename") != filename):
            raise ValueError("Check the accepted notarization log.")
        if filename == installer.name and (
            not re.fullmatch(r"[0-9a-f]{64}", submission.get("sha256", ""))
            or str(report.get("sha256")).lower() != submission["sha256"]
        ):
            raise ValueError("Check the Apple receipt digest against the submitted installer.")
        for issue in report.get("issues") or []:
            if issue.get("severity") != "warning" or re.search(
                    r"ffmpeg|ffprobe", issue.get("path", ""), re.I):
                raise ValueError("Review the notarization issue in the protected Apple account.")
            print("Review the notarization warning in the protected Apple account.")


def verify(folder, log=None):
    if sys.platform == "linux":
        return
    package = exactly_one(folder, "*-full.nupkg")
    with tempfile.TemporaryDirectory(dir=folder.parent) as temp:
        temp = Path(temp)
        if sys.platform == "darwin":
            installer = exactly_one(folder, "*-Setup.pkg")
            app_id = None
            if log is None:
                verify_unsigned_mac_installer(installer)
            else:
                app_id, installer_id = apple_identities()
                verify_mac_installer_signature(installer, installer_id)
            run("Expand the final installer", "pkgutil", "--expand-full", installer, temp / "installer")
            update = temp / "update" / APP_NAME
            expand_full_package(package, update)
            for bundle in (exactly_one_bundle(temp / "installer"), update):
                verify_mac_app(bundle, app_id)
            if log is not None:
                check_notary_log(log, installer)
        elif sys.platform == "win32":
            setup = exactly_one(folder, "*-Setup.exe")
            thumbprint = windows_certificate() if log is not None else None
            if thumbprint is None:
                verify_pe(setup, unsigned=True)
            else:
                verify_windows_files([setup], thumbprint)
            verify_embedded_package(setup, package)
            update = temp / "update"
            expand_full_package(package, update)
            required = {"splot-studio.exe", "splot-studio-engine.exe", "ffmpeg.exe", "ffprobe.exe",
                        "Squirrel.exe", "Splot Studio_ExecutionStub.exe"}
            verify_windows_tree(update, required, thumbprint)
            if thumbprint is None:
                check_windows_ffmpeg(update)
        else:
            raise ValueError("Use a supported native release runner.")


def verify_unsigned_mac_installer(installer):
    xml, _ = run("Read the installer table of contents", "xar", "--dump-toc=-", "-f", installer)
    invalid = "Require a valid installer table of contents."
    try:
        toc = ElementTree.fromstring(xml).find("toc")
    except ElementTree.ParseError as error:
        raise ValueError(invalid) from error
    if toc is None:
        raise ValueError(invalid)
    if any(entry.tag.rsplit("}", 1)[-1] in {"signature", "x-signature"} for entry in toc):
        raise ValueError("Remove the macOS installer signature.")


def verify_mac_installer_signature(installer, installer_id):
    certificate, _ = run("Check the installer signature", "pkgutil", "--check-signature", installer)
    leaf = re.search(rb"^\s*1\. (.+)$", certificate, re.M)
    if not leaf or leaf[1].decode().strip() != installer_id:
        raise ValueError("Check the Developer ID Installer identity.")
    run("Check the installer ticket", "xcrun", "stapler", "validate", installer)
    run("Assess the installer with Gatekeeper", "spctl", "--assess", "--type", "install", installer)


def exactly_one_bundle(folder):
    bundles = list(folder.rglob(APP_NAME))
    if len(bundles) != 1 or not bundles[0].is_dir():
        raise ValueError("Require exactly one Studio app bundle.")
    return bundles[0]


def asset(path):
    if not path.is_file() or path.is_symlink():
        raise ValueError(f"Require a finalized release file named {path.name}.")
    with path.open("rb") as stream:
        return {
            "name": path.name, "size": path.stat().st_size,
            "sha256": hashlib.file_digest(stream, "sha256").hexdigest(),
        }


def manifest_bytes(folder, version, channel, target):
    if not re.fullmatch(r"(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)\.(?:0|[1-9][0-9]*)", version):
        raise ValueError("Use a stable X.Y.Z version.")
    if CHANNELS.get(target) != channel:
        raise ValueError("Use the stable channel for the target triple.")
    feed_path = folder / f"releases.{channel}.json"
    filename = f"{APP_ID}-{version}-{channel}-full.nupkg"
    feed = asset(feed_path)
    package = asset(folder / filename)
    if not 0 < feed["size"] <= 256 * 1024 or not 0 < package["size"] <= 2 * 1024**3:
        raise ValueError("Check the feed and package size against the updater limits.")
    contents = json.loads(feed_path.read_bytes())
    entries = contents.get("Assets") if isinstance(contents, dict) else None
    if not isinstance(entries, list) or len(entries) != 1:
        raise ValueError("Require one full package in the feed.")
    entry = entries[0]
    if not isinstance(entry, dict):
        raise ValueError("Require a full package record in the feed.")
    if (entry.get("PackageId"), entry.get("Version"), entry.get("Type"), entry.get("FileName"),
            entry.get("Size"), str(entry.get("SHA256")).lower()) != (
                APP_ID, version, "Full", filename, package["size"], package["sha256"]):
        raise ValueError("Check the finalized full package against the release feed.")
    return json.dumps({
        "schema": 1, "app_id": APP_ID, "version": version, "tag": f"v{version}",
        "channel": channel, "target": target, "feed": feed, "package": package,
    }, separators=(",", ":")).encode() + b"\n"

def update_crypto():
    openssl = os.environ.get("SPLOT_OPENSSL") or "openssl"
    anchors = {}
    trust_file = ROOT / "crates/studio-app/update-keys.txt"
    source = os.environ.get("SPLOT_STUDIO_UPDATE_KEYS")
    if source is None:
        source = trust_file.read_text(encoding="ascii")
    source = source.replace("\r\n", "\n")
    if not re.fullmatch(r"[ -~\n]*", source):
        raise ValueError("Use ASCII lines for the Studio update verification keys.")
    for line in source.split("\n"):
        if not line or line.startswith("#"):
            continue
        key_id, _, key = line.partition(" ")
        if (not re.fullmatch(r"[A-Za-z0-9_-]{1,32}", key_id) or key_id in anchors
                or len(anchors) >= 4 or not re.fullmatch(r"[0-9a-fA-F]{64}", key)):
            raise ValueError("Check the key IDs and Ed25519 keys in the Studio trust file.")
        anchors[key_id] = ED25519_SPKI_PREFIX + bytes.fromhex(key)
    if not anchors:
        raise ValueError("Configure the Studio update verification keys.")
    return openssl, anchors


def manifest_paths(folder, channel):
    return folder / f"studio-update.{channel}.json", folder / f"studio-update.{channel}.sig"


def manifest(folder, version, channel, target):
    raw = manifest_bytes(folder, version, channel, target)
    openssl, anchors = update_crypto()
    signatures = {}
    with tempfile.TemporaryDirectory() as temp:
        # OpenSSL requires a regular input file for one-shot Ed25519.
        message = Path(temp) / "manifest"
        message.write_bytes(MANIFEST_DOMAIN + raw)
        for suffix in ("", "_2"):
            var_name = f"SPLOT_UPDATE_SIGNING_KEY_FILE{suffix}"
            if suffix and not os.environ.get(var_name):
                continue
            key, key_id = need(var_name), need(f"SPLOT_UPDATE_SIGNING_KEY_ID{suffix}")
            if not re.fullmatch(r"[A-Za-z0-9_-]{1,32}", key_id) or key_id in signatures or key_id not in anchors:
                raise ValueError("Use a distinct key ID from the Studio trust file.")
            public, _ = run("Read the update public key", openssl, "pkey", "-in", key,
                            "-passin", "pass:", "-pubout", "-outform", "DER")
            if public != anchors[key_id]:
                raise ValueError("Check the update key against the Studio trust file.")
            signature, _ = run("Sign the update manifest", openssl, "pkeyutl", "-sign", "-rawin",
                               "-inkey", key, "-passin", "pass:", "-in", message)
            if len(signature) != 64:
                raise ValueError("Require an Ed25519 signature.")
            signatures[key_id] = signature.hex()
    manifest_path, signature_path = manifest_paths(folder, channel)
    if manifest_path.exists() or signature_path.exists():
        raise ValueError("Use a fresh directory for the signed manifest.")
    with manifest_path.open("xb") as file:
        file.write(raw)
    with signature_path.open("x", encoding="ascii", newline="\n") as file:
        for key_id, signature in signatures.items():
            file.write(f"{key_id} {signature}\n")
    verify_manifest(folder, version, channel, target)


def verify_manifest(folder, version, channel, target):
    manifest_path, signature_path = manifest_paths(folder, channel)
    raw = manifest_bytes(folder, version, channel, target)
    if manifest_path.read_bytes() != raw:
        raise ValueError("Check the manifest against the finalized release files.")
    openssl, anchors = update_crypto()
    keys = set()
    signatures = signature_path.read_bytes()
    if not signatures.endswith(b"\n") or len(signatures) > 4 * (32 + 1 + 128 + 1):
        raise ValueError("Require one to four Ed25519 signatures.")
    lines = signatures.decode("ascii").splitlines()
    if not 1 <= len(lines) <= 4:
        raise ValueError("Require one to four Ed25519 signatures.")
    with tempfile.TemporaryDirectory() as temp:
        message = Path(temp) / "manifest"
        public_file = Path(temp) / "public.der"
        signature_file = Path(temp) / "manifest.sig"
        message.write_bytes(MANIFEST_DOMAIN + raw)
        for line in lines:
            match = re.fullmatch(r"([A-Za-z0-9_-]{1,32}) ([0-9a-fA-F]{128})", line)
            if not match or match[1] in keys or match[1] not in anchors:
                raise ValueError("Use distinct key IDs from the Studio trust file.")
            keys.add(match[1])
            public_file.write_bytes(anchors[match[1]])
            signature_file.write_bytes(bytes.fromhex(match[2]))
            run("Check the update manifest signature", openssl, "pkeyutl", "-verify", "-rawin",
                "-pubin", "-keyform", "DER", "-inkey", public_file, "-in", message,
                "-sigfile", signature_file)


def mac_ci(stage):
    if sys.platform != "darwin" or os.environ.get("RUNNER_OS") != "macOS":
        raise ValueError("Use the protected disposable macOS runner.")
    if not stage.is_dir():
        raise ValueError("Specify the managed package stage directory.")
    apple_identities()
    with tempfile.TemporaryDirectory() as temp:
        temp = Path(temp)
        keychain = temp / "studio.keychain-db"
        password = secrets.token_hex(24)
        profile = "studio-notary"
        run("Create the temporary signing keychain", "security", "create-keychain", "-p", password, keychain)
        try:
            run("Unlock the signing keychain", "security", "unlock-keychain", "-p", password, keychain)
            run("Set the keychain timeout", "security", "set-keychain-settings", "-lut", "21600", keychain)
            for kind in ("APP", "INSTALLER"):
                cert = temp / f"{kind}.p12"
                cert.write_bytes(base64.b64decode(need(f"SPLOT_MAC_{kind}_P12_BASE64"), validate=True))
                run(f"Import the {kind.lower()} certificate", "security", "import", cert,
                    "-k", keychain, "-P", need(f"SPLOT_MAC_{kind}_P12_PASSWORD"),
                    "-T", "/usr/bin/codesign", "-T", "/usr/bin/productsign")
                cert.unlink()
            run("Authorize the Apple signing tools", "security", "set-key-partition-list",
                "-S", "apple-tool:,apple:,codesign:", "-s", "-k", password, keychain)
            key = temp / "notary.p8"
            key.write_bytes(base64.b64decode(need("SPLOT_MAC_NOTARY_KEY_BASE64"), validate=True))
            run("Store the notarization profile", "xcrun", "notarytool", "store-credentials", profile,
                "--keychain", keychain, "--key", key, "--key-id", need("SPLOT_MAC_NOTARY_KEY_ID"),
                "--issuer", need("SPLOT_MAC_NOTARY_ISSUER"))
            key.unlink()
            env = {name: value for name, value in os.environ.items()
                   if "_P12_" not in name and not name.startswith("SPLOT_MAC_NOTARY_KEY")
                   and name != "SPLOT_MAC_NOTARY_ISSUER"}
            env.update(SPLOT_MAC_KEYCHAIN=str(keychain), SPLOT_MAC_NOTARY_PROFILE=profile)
            if subprocess.run(
                ["cargo", "xtask", "managed-package", "--stage", str(stage.resolve()), "--signed"],
                cwd=ROOT, env=env, check=False,
            ).returncode:
                raise ValueError("The managed package command failed.")
        finally:
            run("Delete the temporary signing keychain", "security", "delete-keychain", keychain)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="action", required=True)
    commands.add_parser("check-keys")
    finalizer = commands.add_parser("finalize-mac-installer")
    finalizer.add_argument("unsigned", type=Path)
    finalizer.add_argument("signed", type=Path)
    finalizer.add_argument("log", type=Path)
    for name in ("prepare", "verify", "verify-unsigned", "manifest", "verify-manifest"):
        cmd = commands.add_parser(name)
        cmd.add_argument("folder", type=Path)
        if name == "verify":
            cmd.add_argument("log", type=Path)
        if name in ("manifest", "verify-manifest"):
            cmd.add_argument("version")
            cmd.add_argument("channel")
            cmd.add_argument("target")
    commands.add_parser("mac-ci").add_argument("--stage", type=Path, required=True)
    args = vars(parser.parse_args())
    action = args.pop("action")
    try:
        {"check-keys": update_crypto, "prepare": prepare, "verify": verify, "verify-unsigned": verify,
         "manifest": manifest, "verify-manifest": verify_manifest, "mac-ci": mac_ci,
         "finalize-mac-installer": finalize_mac_installer}[action](**args)
    except ValueError as error:
        parser.exit(1, f"{error}\n")
    except (OSError, KeyError, TypeError, plistlib.InvalidFileException):
        parser.exit(1, "Check the signing tools, configuration and release files.\n")


if __name__ == "__main__":
    main()
