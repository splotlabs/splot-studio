# SPDX-FileCopyrightText: Bartosz Tomczyk <bartekplus@gmail.com>
# SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0

"""Check manifest authentication and Setup embedding with disposable fixtures."""

from contextlib import redirect_stdout
from io import StringIO
from hashlib import sha256
import json
import os
from pathlib import Path
import struct
import tempfile
import unittest
from unittest.mock import patch
from zipfile import ZipFile

import sign


class SigningTest(unittest.TestCase):
    def test_manifest_rotation_and_payload_tampering(self):
        target = "aarch64-apple-darwin"
        channel = sign.CHANNELS[target]
        version = "1.2.3"
        with tempfile.TemporaryDirectory() as work:
            folder = Path(work)
            trust = folder / "crates/studio-app/update-keys.txt"
            trust.parent.mkdir(parents=True)
            package = folder / f"{sign.APP_ID}-{version}-{channel}-full.nupkg"
            package.write_bytes(b"fixture package")
            asset = sign.asset(package)
            (folder / f"releases.{channel}.json").write_text(json.dumps({"Assets": [{
                "PackageId": sign.APP_ID, "Version": version, "Type": "Full",
                "FileName": asset["name"], "Size": asset["size"], "SHA256": asset["sha256"],
            }]}))
            config = {}
            anchors = ["# Public test keys."]
            for key_id, suffix in (("current", ""), ("next", "_2")):
                key = folder / f"{key_id}.pem"
                openssl = os.environ.get("SPLOT_OPENSSL") or "openssl"
                sign.run("Create a test key", openssl, "genpkey", "-algorithm", "Ed25519", "-out", key)
                public, _ = sign.run("Read a test key", openssl, "pkey", "-in", key,
                                     "-pubout", "-outform", "DER")
                anchors.append(f"{key_id} {public[-32:].hex()}")
                config[f"SPLOT_UPDATE_SIGNING_KEY_FILE{suffix}"] = str(key)
                config[f"SPLOT_UPDATE_SIGNING_KEY_ID{suffix}"] = key_id
            trust.write_text("\n".join(anchors), encoding="ascii")
            config["SPLOT_STUDIO_UPDATE_KEYS"] = trust.read_text(encoding="ascii")
            trust.unlink()
            with patch.object(sign, "ROOT", folder), patch.dict(os.environ, config):
                sign.manifest(folder, version, channel, target)
                _, signature = sign.manifest_paths(folder, channel)
                self.assertEqual(len(signature.read_text().splitlines()), 2)
                original = signature.read_bytes()
                signature.write_bytes(original[:8] + b"0" * 128 + original[136:])
                with self.assertRaisesRegex(ValueError, "signature failed"):
                    sign.verify_manifest(folder, version, channel, target)
                signature.write_bytes(original)
                with patch.dict(os.environ, {"SPLOT_UPDATE_SIGNING_KEY_ID": "next"}):
                    with self.assertRaisesRegex(ValueError, "against the Studio trust file"):
                        sign.manifest(folder, version, channel, target)
                package.write_bytes(b"changed package")
                with self.assertRaisesRegex(ValueError, "release feed"):
                    sign.verify_manifest(folder, version, channel, target)

    def test_windows_prepare_signs_ffmpeg_before_velopack(self):
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        folder = Path(work.name)
        ffmpeg = folder / "ffmpeg"
        ffmpeg.mkdir()
        records = {}
        for name in ("ffmpeg.exe", "ffprobe.exe"):
            tool = ffmpeg / name
            tool.write_bytes(name.encode("ascii"))
            info = sign.asset(tool)
            records[name] = {"sha256": info["sha256"], "bytes": info["size"]}
        (ffmpeg / "MANIFEST.json").write_text(json.dumps({"executables": records}), encoding="ascii")
        output = StringIO()
        thumbprint = "A" * 40
        timestamp = "https://timestamp.example.test"
        config = {
            "SPLOT_WINDOWS_CERT_SHA1": thumbprint,
            "SPLOT_WINDOWS_TIMESTAMP_URL": timestamp,
            "SPLOT_SIGNTOOL": "test-signtool.exe",
        }
        with (patch.object(sign.sys, "platform", "win32"), patch.dict(os.environ, config),
              patch.object(sign, "run") as run, redirect_stdout(output)):
            sign.prepare(folder)

        params = ["/sha1", thumbprint, "/fd", "SHA256", "/tr", timestamp, "/td", "SHA256"]
        run.assert_called_once_with("Sign the bundled FFmpeg tools", "test-signtool.exe",
                                    "sign", *params, folder / "ffmpeg" / "ffmpeg.exe",
                                    folder / "ffmpeg" / "ffprobe.exe")
        args = json.loads(output.getvalue())["args"]
        self.assertEqual(args[:3], ["--signParams", " ".join(params), "--signExclude"])
        self.assertRegex(r"C:\temp\ffmpeg\ffmpeg.exe", args[3])
        self.assertRegex(r"C:\temp\ffmpeg\FFPROBE.EXE", args[3])
        self.assertNotRegex(r"C:\temp\ffmpeg\other.exe", args[3])
        self.assertNotRegex(r"C:\temp\splot-studio.exe", args[3])

        (ffmpeg / "ffprobe.exe").write_bytes(b"ffprobe.EXE")
        with (patch.object(sign.sys, "platform", "win32"), patch.dict(os.environ, config),
              patch.object(sign, "run") as run):
            with self.assertRaisesRegex(ValueError, "differs from the controlled FFmpeg build manifest"):
                sign.prepare(folder)
            run.assert_not_called()

    def test_mac_installer_receipt_matches_pre_staple_bytes(self):
        with tempfile.TemporaryDirectory() as work:
            folder = Path(work)
            unsigned = folder / "unsigned.pkg"
            signed = folder / "Splot-Studio-Setup.pkg"
            log = folder / "signing.log"
            unsigned.write_bytes(b"current-user installer")
            app_id = "58bf6328-52e2-47a3-aa02-95c0859c01f9"
            pkg_id = "ca433436-134b-4907-9e7b-4fa7157cd152"
            log.write_text(f'[INF] {{"status":"Accepted","id":"{app_id}"}}\n', encoding="utf-8")
            identities = ("Developer ID Application: Example (ABCDEFGHIJ)",
                          "Developer ID Installer: Example (ABCDEFGHIJ)")
            signing_calls = []

            def apple(_, tool, *args):
                signing_calls.append((tool, *args))
                if tool == "productsign":
                    self.assertEqual(args[-2:], (unsigned, signed))
                    signed.write_bytes(unsigned.read_bytes() + b" CMS")
                elif args[:2] == ("notarytool", "submit"):
                    self.assertEqual(args[2], signed)
                    return json.dumps({"status": "Accepted", "id": pkg_id}).encode(), b""
                elif args[:2] == ("stapler", "staple"):
                    signed.write_bytes(signed.read_bytes() + b" ticket")
                else:
                    self.fail(f"Unexpected Apple tool: {tool} {args[:2]}")
                return b"", b""

            with (patch.object(sign.sys, "platform", "darwin"),
                  patch.object(sign, "apple_identities", return_value=identities),
                  patch.object(sign, "notary_profile_args", return_value=["--keychain-profile", "test"]),
                  patch.object(sign, "run", side_effect=apple)):
                sign.finalize_mac_installer(unsigned, signed, log)
            self.assertEqual([call[:2] for call in signing_calls],
                             [("productsign", "--timestamp"), ("xcrun", "notarytool"), ("xcrun", "stapler")])
            receipt = json.loads(log.read_text().splitlines()[-1])
            self.assertNotEqual(receipt["sha256"], sign.asset(signed)["sha256"])

            def notary_logs(digest):
                return [(json.dumps({
                    "status": "Accepted", "jobId": identifier.upper(),
                    "archiveFilename": archive, "sha256": digest, "issues": None,
                }).encode(), b"") for identifier, archive in (
                    (app_id, "notarize.zip"), (pkg_id, signed.name)
                )]

            with patch.object(sign, "notary_profile_args", return_value=[]):
                with patch.object(sign, "run", side_effect=notary_logs(receipt["sha256"])):
                    sign.check_notary_log(log, signed)
                with patch.object(sign, "run", side_effect=notary_logs(sign.asset(signed)["sha256"])):
                    with self.assertRaisesRegex(ValueError, "receipt digest"):
                        sign.check_notary_log(log, signed)

    def test_unsigned_windows_release_checks_the_setup_and_full_package(self):
        pe = b"MZ" + bytes(58) + struct.pack("<I", 64) + b"PE\0\0"
        marker = bytes.fromhex("94f0b17b6893e02937eb34ef53aae7d42b54f5707ef5d6f57854983e5e94ed7d")
        files = {f"lib/app/{name}": pe for name in (
            "splot-studio.exe", "splot-studio-engine.exe", "Squirrel.exe", "Splot Studio_ExecutionStub.exe",
        )}
        executables = {}
        for name in ("ffmpeg.exe", "ffprobe.exe"):
            files[f"lib/app/ffmpeg/{name}"] = pe
            executables[name] = {"sha256": sha256(pe).hexdigest(), "bytes": len(pe)}
        files["lib/app/ffmpeg/MANIFEST.json"] = json.dumps({"executables": executables}).encode()
        with tempfile.TemporaryDirectory() as work, patch.object(sign.sys, "platform", "win32"):
            folder = Path(work)
            setup = folder / "release-Setup.exe"
            package = folder / "release-full.nupkg"

            def pack():
                with ZipFile(package, "w") as archive:
                    for name, data in files.items():
                        archive.writestr(name, data)
                update = package.read_bytes()
                start = len(pe) + 16 + len(marker)
                setup.write_bytes(pe + struct.pack("<QQ", start, len(update)) + marker + update)

            pack()
            sign.verify(folder)
            setup.write_bytes(setup.read_bytes()[:-1] + b"X")
            with self.assertRaisesRegex(ValueError, "embeds the finalized"):
                sign.verify(folder)
            files["lib/app/ffmpeg/ffprobe.exe"] = pe + b"changed"
            pack()
            with self.assertRaisesRegex(ValueError, "differs from the controlled FFmpeg build manifest"):
                sign.verify(folder)
            files["lib/app/Squirrel.exe"] = b"MZ"
            pack()
            with self.assertRaisesRegex(ValueError, "Require a PE executable for Squirrel.exe"):
                sign.verify(folder)

    def test_setup_contains_exact_package(self):
        with tempfile.TemporaryDirectory() as work:
            setup, package = (Path(work) / filename for filename in ("setup.exe", "release.nupkg"))
            marker = bytes.fromhex("94f0b17b6893e02937eb34ef53aae7d42b54f5707ef5d6f57854983e5e94ed7d")
            package.write_bytes(b"update")
            setup.write_bytes(struct.pack("<QQ", 48, 6) + marker + b"update")
            sign.verify_embedded_package(setup, package)
            package.write_bytes(b"change")
            with self.assertRaisesRegex(ValueError, "embeds the finalized"):
                sign.verify_embedded_package(setup, package)


if __name__ == "__main__":
    unittest.main()
