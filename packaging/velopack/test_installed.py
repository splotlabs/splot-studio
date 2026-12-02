# SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
# SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

"""Build and test three managed installers on a disposable native runner."""

import hashlib
import http.server
import json
import os
from pathlib import Path
import re
import shutil
import signal
import subprocess
import sys
import tempfile
import threading
import time

import sign

ROOT = Path(__file__).resolve().parents[2]
APP = "Splot Studio.app"
APP_ID = "SplotLabs.SplotStudio"
RELEASES = "/splotlabs/splot-studio/releases"
VERSIONS = ("90.0.0", "90.0.1", "90.0.2")
LANES = {
    "win32": ("windows-x86_64", "x86_64-pc-windows-msvc", "win-x64-stable", "-Setup.exe"),
    "darwin": ("macos-arm64", "aarch64-apple-darwin", "osx-arm64-stable", "-Setup.pkg"),
    "linux": ("linux-x86_64", "x86_64-unknown-linux-gnu", "linux-x64-stable", ".AppImage"),
}


def run(*args, cwd=ROOT, env=None, capture=False, timeout=180, quiet=False):
    if not quiet:
        print("+", *args, flush=True)
    return subprocess.run(
        args, cwd=cwd, env=env, check=True, timeout=timeout,
        stdout=subprocess.PIPE if capture else None,
    ).stdout


def sha(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def public_key(scratch):
    openssl = os.environ.get("SPLOT_OPENSSL", "openssl")
    key, public = scratch / "test-key.pem", scratch / "test-key.txt"
    run(openssl, "genpkey", "-algorithm", "Ed25519", "-out", key)
    der = run(openssl, "pkey", "-in", key, "-pubout", "-outform", "DER", capture=True)
    if not der.startswith(sign.ED25519_SPKI_PREFIX) or len(der) != len(sign.ED25519_SPKI_PREFIX) + 32:
        raise ValueError("Check the fixture public key format.")
    public.write_bytes(f"installed-test {der[-32:].hex()}\n".encode("ascii"))
    return key, public


def sign_bytes(key, scratch, raw):
    message = scratch / "manifest-to-sign"
    try:
        message.write_bytes(sign.MANIFEST_DOMAIN + raw)
        sig = run(os.environ.get("SPLOT_OPENSSL", "openssl"), "pkeyutl", "-sign", "-rawin",
                  "-inkey", key, "-in", message, capture=True)
        return b"installed-test " + sig.hex().encode("ascii") + b"\n"
    finally:
        message.unlink(missing_ok=True)


class Feed:
    def __init__(self, scratch):
        self.scratch = scratch
        self.mode = "disconnect"
        self.version = VERSIONS[1]
        self.half = threading.Event()
        self.requests = []
        self.server = http.server.ThreadingHTTPServer(("127.0.0.1", 0), self.handler())

    @property
    def origin(self):
        return f"http://127.0.0.1:{self.server.server_port}"

    def handler(self):
        feed = self

        class Handler(http.server.BaseHTTPRequestHandler):
            def log_message(self, fmt, *args):
                pass

            def do_GET(self):
                mode, version, path = feed.mode, feed.version, self.path
                feed.requests.append(path)
                fwd = f"{RELEASES}/download/v{version}/"
                latest = f"{RELEASES}/latest/download/"
                if mode == "disconnect":
                    return
                if mode == "timeout":
                    time.sleep(35)
                    return
                if mode == "limited":
                    self.send_response(429)
                    self.send_header("Retry-After", "1")
                    self.end_headers()
                    return
                if path.startswith(latest):
                    self.send_response(302)
                    self.send_header("Location", feed.origin + fwd + path[len(latest):])
                    self.end_headers()
                    return
                name = path.removeprefix(fwd)
                if name == path or "/" in name or name in (".", ".."):
                    self.send_error(404)
                    return
                asset = feed.scratch / version / "artifacts" / name
                if name.startswith("studio-update.") and mode in ("malformed", "wrong-target", "signature"):
                    alternate = asset.with_name(f"{mode}-{name}")
                    if alternate.is_file():
                        asset = alternate
                if not asset.is_file():
                    self.send_error(404)
                    return
                size = asset.stat().st_size
                self.send_response(200)
                content_length = min(size, 1024 * 1024) if mode == "truncated" and name.endswith(".nupkg") else size
                self.send_header("Content-Length", str(content_length))
                self.end_headers()
                with asset.open("rb") as stream:
                    try:
                        if name.endswith(".nupkg") and mode in ("truncated", "disconnected-payload", "interrupted", "corrupt"):
                            block = stream.read(min(size, 1024 * 1024))
                            if mode == "corrupt":
                                self.wfile.write(bytes([block[0] ^ 1]) + block[1:])
                            else:
                                self.wfile.write(block)
                                self.wfile.flush()
                                feed.half.set()
                                if mode == "interrupted":
                                    time.sleep(25)
                                return
                        shutil.copyfileobj(stream, self.wfile)
                    except (BrokenPipeError, ConnectionResetError):
                        return

        return Handler

    def __enter__(self):
        self.thread = threading.Thread(target=self.server.serve_forever, daemon=True)
        self.thread.start()
        return self

    def __exit__(self, *exc):
        self.server.shutdown()
        self.server.server_close()
        self.thread.join()


def fixture_builds(scratch, feed, lane, target, channel):
    source = scratch / "source"
    run("git", "clone", "--shared", ROOT, source, timeout=120)
    revision = run("git", "rev-parse", "HEAD", capture=True).decode().strip()
    run("git", "checkout", "--detach", revision, cwd=source)
    shutil.copytree(ROOT / "native/ffmpeg/out" / lane, source / "native/ffmpeg/out" / lane)
    key, public = public_key(scratch)
    environment = {
        **os.environ,
        "SPLOT_STUDIO_TEST_UPDATE_ORIGIN": feed.origin,
        "SPLOT_STUDIO_TEST_UPDATE_KEYS": str(public),
    }
    cargo, lock = source / "Cargo.toml", source / "Cargo.lock"
    original_cargo, original_lock = cargo.read_bytes(), lock.read_bytes()
    workspace = json.loads(run("cargo", "metadata", "--locked", "--format-version", "1",
                               "--no-deps", cwd=source, capture=True))
    names = {entry["name"] for entry in workspace["packages"]}
    package_block = re.compile(rb'(\[\[package\]\]\r?\nname = "([^"]+)"\r?\nversion = ")[^"]+')
    print(f"Studio source revision: {revision}", flush=True)
    for version in VERSIONS:
        cargo.write_bytes(re.sub(rb'(?m)^version = "[^"]+"', f'version = "{version}"'.encode(),
                                 original_cargo, count=1))
        lock.write_bytes(package_block.sub(
            lambda part: part[1] + version.encode() if part[2].decode() in names else part[0],
            original_lock,
        ))
        run("git", "-c", "user.name=Studio fixture", "-c", "user.email=fixture@example.invalid",
            "-c", "commit.gpgsign=false", "commit", "-am", f"Build test version {version}", cwd=source)
        if version == VERSIONS[0]:
            run("cargo", "xtask", "package", cwd=source, env=environment, timeout=3600)
            raw_stage = source / "target/package" / f"splot-studio-{version}-unsigned-test-{lane}"
            release_guard = subprocess.run(
                ["cargo", "xtask", "managed-package", "--signed", "--stage", raw_stage],
                cwd=source, env=environment, capture_output=True, timeout=180,
            )
            if (release_guard.returncode == 0
                    or b"Use a production Studio build for signed packaging." not in release_guard.stderr):
                raise ValueError(f"Signed packaging did not reject the fixture. {release_guard.stderr!r}")
        run("cargo", "xtask", "managed-package", cwd=source, env=environment, timeout=3600)
        artifacts, = (source / "target/managed-package").glob("*/artifacts")
        folder = scratch / version / "artifacts"
        folder.parent.mkdir()
        shutil.move(artifacts, folder)
        for staged in (source / "target/managed-package").iterdir():
            shutil.rmtree(staged)
        raw = sign.manifest_bytes(folder, version, channel, target)
        manifest, signature = sign.manifest_paths(folder, channel)
        manifest.write_bytes(raw)
        signature.write_bytes(sign_bytes(key, scratch, raw))
        wrong = json.loads(raw)
        wrong["target"] = "wrong-target"
        wrong = json.dumps(wrong).encode()
        manifest.with_name(f"wrong-target-{manifest.name}").write_bytes(wrong)
        signature.with_name(f"wrong-target-{signature.name}").write_bytes(sign_bytes(key, scratch, wrong))
        manifest.with_name(f"malformed-{manifest.name}").write_bytes(b"{")
        signature.with_name(f"signature-{signature.name}").write_bytes(b"installed-test " + b"0" * 128 + b"\n")
    return source, revision


def verify_macos_domain(artifact):
    domains = run("/usr/sbin/installer", "-dominfo", "-pkg", artifact, capture=True)
    if domains.split() != [b"CurrentUserHomeDirectory"]:
        raise ValueError(f"Require the current-user Installer domain. {domains!r}")


def test_macos_reject_system_domain(artifact):
    system_app = Path("/Applications") / APP
    if system_app.exists() or system_app.is_symlink():
        raise ValueError("Use a runner without a system installation of Splot Studio.")
    run("sudo", "-n", "/usr/bin/true")
    result = subprocess.run(
        ["sudo", "-n", "/usr/sbin/installer", "-pkg", artifact, "-allowUntrusted", "-target", "/"],
        stdout=subprocess.PIPE, stderr=subprocess.STDOUT, timeout=180,
    )
    print(result.stdout.decode(errors="replace"), end="", flush=True)
    if result.returncode == 0 or system_app.exists() or system_app.is_symlink():
        raise ValueError("The package accepted the system installation destination.")


class Installation:
    def __init__(self, scratch, initial, channel, suffix, *, expand_pkg, admin_owned=False,
                 windows_default=False):
        self.scratch = scratch
        self.initial = initial
        self.artifact = initial / f"{APP_ID}-{channel}{suffix}"
        self.expand_pkg = expand_pkg
        self.admin_owned = admin_owned
        self.windows_default = windows_default
        self.fuse_launch = False
        self.macos_permissions = None
        self.place = scratch / "installed"
        self.data = scratch / "user-data"
        self.data.mkdir(parents=True)
        shutil.copyfile(scratch.parent / "test-key.txt", self.data / ".installed-update-fixture")
        self.env = {**os.environ, "SPLOT_STUDIO_DATA_DIR": str(self.data)}
        if sys.platform != "win32":
            test_home = scratch / "home"
            test_temp = scratch / "tmp"
            (test_home / "Library/Logs").mkdir(parents=True)
            test_temp.mkdir()
            self.env.update(HOME=str(test_home), TMPDIR=str(test_temp))
        if sys.platform == "linux":
            self.env["APPIMAGE_EXTRACT_AND_RUN"] = "1"

    def __enter__(self):
        if sys.platform == "win32":
            if self.windows_default:
                self.place = Path(os.environ["LOCALAPPDATA"]).resolve(strict=True) / APP_ID
                if os.path.lexists(self.place):
                    raise ValueError("Use a runner without an existing Windows Studio installation.")
                run(self.artifact, "--silent", env=self.env)
            else:
                run(self.artifact, "--silent", "--installto", self.place, env=self.env)
        elif sys.platform == "darwin":
            verify_macos_domain(self.artifact)
            if self.expand_pkg or self.admin_owned:
                expanded = self.scratch / "expanded"
                run("pkgutil", "--expand-full", self.artifact, expanded)
                self.place.mkdir()
                run("ditto", expanded / "1.pkg/Payload" / APP, self.place / APP)
            else:
                user_home = Path.home()
                self.place = user_home / "Applications"
                bundle_path = self.place / APP
                if bundle_path.exists() or bundle_path.is_symlink():
                    raise ValueError("Use a runner without an existing copy of Splot Studio.")
                installer_env = {**self.env, "HOME": str(user_home)}
                run("/usr/sbin/installer", "-pkg", self.artifact, "-allowUntrusted",
                    "-target", "CurrentUserHomeDirectory", env=installer_env)
            if self.admin_owned:
                # The canonical package cannot install system-wide. Exercise
                # an administrator-owned legacy installation in scratch.
                run("sudo", "-n", "chown", "-R", "root:wheel", self.place / APP)
            if not self.expand_pkg:
                parent = self.place.stat()
                bundle = (self.place / APP).stat()
                self.macos_permissions = {
                    "fixture_uid": os.geteuid(),
                    "install_parent_mode": oct(parent.st_mode & 0o7777),
                    "install_parent_uid": parent.st_uid,
                    "install_parent_writable": os.access(self.place, os.W_OK),
                    "installed_bundle_uid": bundle.st_uid,
                }
                wanted_uid = 0 if self.admin_owned else os.geteuid()
                if os.geteuid() == 0 or bundle.st_uid != wanted_uid:
                    raise ValueError(f"Check the installed macOS bundle owner. {self.macos_permissions}")
                if not self.macos_permissions["install_parent_writable"]:
                    raise ValueError(f"Use a writable macOS fixture parent. {self.macos_permissions}")
        else:
            self.place.mkdir()
            shutil.copy2(self.artifact, self.image)
        return self

    def __exit__(self, *exc):
        if sys.platform == "win32":
            updater = self.place / "Update.exe"
            if updater.is_file():
                run(updater, "uninstall", "--silent", env=self.env)
        elif sys.platform == "darwin" and not self.expand_pkg:
            app = self.place / APP
            if app.is_dir():
                if self.admin_owned:
                    run("sudo", "-n", "rm", "-r", "--", app)
                else:
                    shutil.rmtree(app)

    @property
    def image(self):
        return self.place / self.artifact.name

    @property
    def bin(self):
        if sys.platform == "win32":
            return self.place / "current"
        if sys.platform == "darwin":
            return self.place / APP / "Contents/MacOS"
        raise ValueError("Extract the AppImage to inspect its binaries.")

    @property
    def app(self):
        if sys.platform == "linux":
            return self.image
        return self.bin / ("splot-studio.exe" if sys.platform == "win32" else "splot-studio")

    def command(self, *args, env=None):
        return run(self.app, *args, cwd=self.scratch, env=self.env if env is None else env, capture=True)

    def verify(self, source, manifest, label):
        # The outer AppImage is the installed file. Verify its digest before
        # extracting it to run the bundled engine directly.
        manifest = manifest.resolve()
        metadata = json.loads(manifest.read_bytes())
        text = self.command("--version").decode()
        if (f"splot-studio {metadata['version']}\n" not in text
                or f"commit: {metadata['commit']}\n" not in text
                or "update trust: installed-test\n" not in text):
            raise ValueError(f"Check the installed Studio build. {text}")
        folder = self.scratch / label
        folder.mkdir()
        if sys.platform == "linux":
            wanted = metadata["artifacts"][self.artifact.name]
            if sha(self.image) != wanted:
                raise ValueError("The installed AppImage does not match the finalized payload.")
            run(self.image, "--appimage-extract", cwd=folder, capture=True)
            payload = folder / "squashfs-root/usr/bin"
            bin_dir = payload
            if label == "fresh":
                # A direct extracted executable has no AppImage runtime
                # parent. Environment paths cannot select its update target.
                forged = {**self.env, "APPDIR": str(folder / "squashfs-root"),
                          "APPIMAGE": str(self.artifact)}
                run(bin_dir / "splot-studio", "--installed-test-service", "Unmanaged", env=forged)
                with_target = {**self.env, "TARGET_APPIMAGE": str(self.artifact)}
                self.command("--installed-test-service", "Unmanaged", env=with_target)
                if sha(self.image) != wanted or sha(self.artifact) != wanted:
                    raise ValueError("An untrusted target changed an AppImage.")
                if os.access("/dev/fuse", os.R_OK | os.W_OK):
                    native = dict(self.env)
                    native.pop("APPIMAGE_EXTRACT_AND_RUN", None)
                    self.command("--installed-test-service", "Offline", env=native)
                    self.fuse_launch = True
                else:
                    print("FUSE launch skipped. The runner cannot access /dev/fuse.", flush=True)
        elif sys.platform == "darwin":
            payload, bin_dir = self.place, self.bin
            run("codesign", "--verify", "--deep", "--strict", self.place / APP)
        else:
            payload = bin_dir = self.bin
        files = metadata["payload_files"]
        stub = "Splot Studio_ExecutionStub.exe"
        if sys.platform == "win32" and stub not in files:
            raise ValueError("The Windows package manifest must list the execution stub.")
        for path, digest in files.items():
            installed_file = payload / path
            if sys.platform == "win32" and path == stub:
                # Setup and Update.exe extract the archive stub into the
                # install root and remove the archive-only suffix.
                if installed_file.exists():
                    raise ValueError("The Windows execution stub remains in current.")
                installed_file = self.place / "Splot Studio.exe"
            # The macOS installer adds a compatibility copy. The full
            # package retains the signed manifest in Contents/Resources.
            if (sys.platform == "darwin" and label == "upgraded"
                    and path == f"{APP}/Contents/MacOS/sq.version" and not (payload / path).exists()):
                continue
            if sha(installed_file) != digest:
                raise ValueError(f"Check the installed payload digest. {installed_file}")
        hashes = folder / "outputs.json"
        run("cargo", "xtask", "installed-smoke", bin_dir, manifest,
            folder / "smoke", hashes, cwd=source, timeout=600)
        return folder / "smoke" / "media ä", json.loads(hashes.read_bytes())

    def seed(self, source, output):
        self.command("--installed-test-seed", source, output)
        return self.state()

    def state(self):
        return json.loads(self.command("--installed-test-probe"))

    def service(self, result, *, restart=False):
        environment = dict(self.env)
        if restart:
            environment["SPLOT_STUDIO_TEST_RESTART"] = "1"
        try:
            output = self.command("--installed-test-service", result, env=environment)
        except subprocess.CalledProcessError as error:
            if result != "apply-exit" or error.returncode != 97 or b"ApplyLaunched" not in error.stdout:
                raise
            output = error.stdout
        print(output.decode(), end="", flush=True)


def wait_restart(marker, metadata, state):
    deadline = time.monotonic() + 120
    while time.monotonic() < deadline:
        if marker.is_file():
            text = marker.read_text(encoding="utf-8")
            identity, separator, raw = text.partition("\n\n")
            if separator and raw.endswith("\n"):
                if (f"splot-studio {metadata['version']}\n" not in identity + "\n"
                        or f"commit: {metadata['commit']}\n" not in identity + "\n"):
                    raise ValueError(f"The updater restarted the wrong build. {identity}")
                if json.loads(raw) != state:
                    raise ValueError("The restarted app restored different data.")
                return
        time.sleep(0.25)
    raise ValueError("The updater did not restart Studio.")


def saved_bytes(media, data):
    return {path: sha(path) for path in [*media.iterdir(), data / "queue.json"] if path.is_file()}


def assert_data(install, before, state):
    if install.state() != state or any(sha(path) != digest for path, digest in before.items()):
        raise ValueError("Studio changed the journal or media during the update.")


def legacy_seed(install, source, scratch, lane):
    archive, = [file for file in (source / "target/package").glob(f"splot-studio-*-{lane}.*")
                if file.suffix in (".gz", ".zip")]
    expanded = scratch / "legacy"
    expanded.mkdir()
    if sys.platform == "darwin":
        run("ditto", "-x", "-k", archive, expanded)
    else:
        run("tar", "-xf", archive, "-C", expanded)
    folder, = expanded.iterdir()
    if sys.platform == "darwin":
        exe = folder / APP / "Contents/MacOS/splot-studio"
    else:
        exe = folder / ("splot-studio.exe" if sys.platform == "win32" else "splot-studio")
    smoke, hashes = scratch / "legacy-smoke", scratch / "legacy-hashes.json"
    run("cargo", "xtask", "installed-smoke", exe.parent, folder / "BUILD.json",
        smoke, hashes, cwd=source, timeout=600)
    media = smoke / "media ä"
    run(exe, "--installed-test-seed", media / "clip ü.mp4", media / "clip ü out.ivf",
        env=install.env)
    state = json.loads(run(exe, "--installed-test-probe", env=install.env, capture=True))
    run(exe, "--installed-test-service", "Unmanaged", env=install.env)
    return state, saved_bytes(media, install.data), json.loads(hashes.read_bytes())


def test_rejections(install, feed, source, manifest, baseline, before, state):
    for mode, reason in [
        ("disconnect", "Offline"), ("timeout", "Offline"), ("limited", "RateLimited"),
        ("malformed", "Verification"), ("wrong-target", "Verification"),
        ("signature", "Verification"), ("truncated", "Verification"),
        ("disconnected-payload", "Offline"), ("corrupt", "Verification"),
    ]:
        feed.mode = mode
        install.service(reason)
        assert_data(install, before, state)
        _, outputs = install.verify(source, manifest, f"after-{mode}")
        if outputs != baseline:
            raise ValueError(f"The installed encode changed after {mode}.")
    feed.mode = "interrupted"
    feed.half.clear()
    with subprocess.Popen([install.app, "--installed-test-service", "ready"], env=install.env,
                          cwd=install.scratch, start_new_session=sys.platform != "win32") as process:
        try:
            if not feed.half.wait(timeout=45):
                raise ValueError("Studio did not start to download the update.")
            probe = subprocess.run([install.app, "--installed-test-probe"], env=install.env,
                                   cwd=install.scratch, capture_output=True, timeout=15)
            if probe.returncode == 0 or b"owns the data folder" not in probe.stderr:
                raise ValueError("A second process acquired the active download's data folder.")
        finally:
            if process.poll() is None:
                if sys.platform == "win32":
                    run("taskkill", "/F", "/T", "/PID", str(process.pid))
                else:
                    os.killpg(process.pid, signal.SIGKILL)
            process.wait(timeout=15)
    assert_data(install, before, state)
    install.verify(source, manifest, "after-interrupt")

    feed.mode = "healthy"
    if sys.platform == "linux" and os.environ.get("RUNNER_ENVIRONMENT") == "github-hosted":
        cache = install.data / "verified-update-packages"
        # Mount a small volume only over this fixture's cache. The normal data
        # and media directories keep their space and permissions.
        run("sudo", "mount", "-t", "tmpfs", "-o",
            f"size=1m,mode=0700,uid={os.getuid()},gid={os.getgid()}", "tmpfs", cache)
        try:
            install.service("Storage")
            assert_data(install, before, state)
            install.verify(source, manifest, "after-full-storage")
        finally:
            run("sudo", "umount", cache)
    install.service("MediaBusy")
    assert_data(install, before, state)
    install.verify(source, manifest, "after-busy")
    install.service("apply-corrupt")
    assert_data(install, before, state)
    install.verify(source, manifest, "after-apply-rejection")
    install.service("ready")
    feed.mode = "signature"
    assert_data(install, before, state)  # Restart with stale verified bytes and a pending record.
    install.service("Verification")
    assert_data(install, before, state)
    install.verify(source, manifest, "after-stale-cache")

    if sys.platform == "linux" or install.expand_pkg:
        permissions = install.place.stat().st_mode
        install.place.chmod(0o555)
        try:
            install.service("ReadOnly")
            assert_data(install, before, state)
        finally:
            install.place.chmod(permissions)


def scenario(scratch, source, feed, lane, channel, suffix, desired, expand_pkg):
    initial = feed.scratch / VERSIONS[0] / "artifacts"
    update = feed.scratch / desired / "artifacts"
    feed.version = desired
    feed.mode = "disconnect"
    windows_default = sys.platform == "win32" and desired == VERSIONS[1]
    install = Installation(scratch, initial, channel, suffix, expand_pkg=expand_pkg,
                           windows_default=windows_default)
    linux_upgrade_mode = None
    if sys.platform == "linux":
        linux_upgrade_mode = "extract-and-run"
        # Keep the interrupted-download checks in the extract-and-run case.
        if desired == VERSIONS[2] and os.access("/dev/fuse", os.R_OK | os.W_OK):
            install.env.pop("APPIMAGE_EXTRACT_AND_RUN")
            linux_upgrade_mode = "fuse"
        print(f"Linux AppImage upgrade mode: {linux_upgrade_mode}.", flush=True)
    legacy = (legacy_seed(install, source, scratch, lane)
              if desired == VERSIONS[1] else None)
    with install:
        media, baseline = install.verify(source, initial / "BUILD.json", "fresh")
        if legacy is not None:
            unmarked = scratch / "unmarked-data"
            unmarked.mkdir()
            for data in ("", str(unmarked)):
                env = {**install.env, "SPLOT_STUDIO_DATA_DIR": data}
                rejected = subprocess.run([install.app, "--installed-test-probe"], env=env,
                                          cwd=scratch, capture_output=True, timeout=15)
                if (rejected.returncode == 0
                        or b"Use a marked installed-update fixture folder." not in rejected.stderr):
                    raise ValueError("The fixture accepted an unsafe data folder.")
            if any(unmarked.iterdir()):
                raise ValueError("The fixture wrote to an unmarked data folder.")
            state, copies, raw_outputs = legacy
            if raw_outputs != baseline:
                raise ValueError("The managed installation changed the legacy encode.")
        else:
            state = install.seed(media / "clip ü.mp4", media / "clip ü out.ivf")
            copies = saved_bytes(media, install.data)
        assert_data(install, copies, state)
        if desired == VERSIONS[1]:
            test_rejections(install, feed, source, initial / "BUILD.json", baseline, copies, state)
        feed.mode = "healthy"
        marker = install.data / "restart-result"
        # Test a graceful handoff and an abrupt process exit after the
        # native helper starts waiting for Studio.
        result = "apply" if desired == VERSIONS[1] else "apply-exit"
        install.service(result, restart=True)
        metadata = json.loads((update / "BUILD.json").read_bytes())
        wait_restart(marker, metadata, state)
        assert_data(install, copies, state)
        _, changed = install.verify(source, update / "BUILD.json", "upgraded")
        if changed != baseline:
            raise ValueError("The updated engine produced different encoded bytes.")
        install.service("Current")
        feed.version = VERSIONS[0]
        install.service("Verification")
        assert_data(install, copies, state)
        previous = json.loads((initial / "BUILD.json").read_bytes())
        if install.macos_permissions is not None:
            log = scratch / "home/Library/Logs" / f"velopack_{APP_ID}.log"
            install.macos_permissions["helper_requested_elevation"] = (
                "will attempt to elevate permissions" in log.read_text(encoding="utf-8")
                if log.is_file() else None
            )
        return {"old": VERSIONS[0], "old_commit": previous["commit"],
                "new": desired, "commit": metadata["commit"],
                "handoff": result, "fuse_launch": install.fuse_launch,
                "linux_upgrade_mode": linux_upgrade_mode,
                "windows_setup_default_destination": windows_default if sys.platform == "win32" else None,
                "macos_permissions": install.macos_permissions,
                "artifacts": metadata["artifacts"], "output_sha256": changed}


def test_macos_admin_owned_bundle(scratch, source, feed, channel, suffix):
    initial = feed.scratch / VERSIONS[0] / "artifacts"
    feed.mode, feed.version = "healthy", VERSIONS[1]
    requests = len(feed.requests)
    with Installation(scratch, initial, channel, suffix, expand_pkg=False, admin_owned=True) as install:
        media, hashes = install.verify(source, initial / "BUILD.json", "fresh")
        state = install.seed(media / "clip ü.mp4", media / "clip ü out.ivf")
        copies = saved_bytes(media, install.data)
        install.service("ReadOnly")
        assert_data(install, copies, state)
        _, after = install.verify(source, initial / "BUILD.json", "after-system-rejection")
        if after != hashes or len(feed.requests) != requests:
            raise ValueError("The administrator-owned bundle used the update feed or changed the output.")
        return install.macos_permissions


def main():
    if len(sys.argv) not in (2, 3) or (len(sys.argv) == 3 and sys.argv[2] != "--expand-pkg"):
        raise ValueError("Use test_installed.py NEW_REPORT_DIR [--expand-pkg].")
    expand_pkg = len(sys.argv) == 3
    if expand_pkg and sys.platform != "darwin":
        raise ValueError("Use --expand-pkg only on macOS.")
    if sys.platform != "linux" and not expand_pkg and os.environ.get("RUNNER_ENVIRONMENT") != "github-hosted":
        raise ValueError("Use a disposable GitHub-hosted runner for native installer tests.")
    report_dir = Path(sys.argv[1]).absolute()
    report_dir.mkdir(mode=0o700, parents=True)
    scratch = report_dir
    windows_normal_data = None
    if sys.platform == "win32":
        local_data = Path(os.environ["LOCALAPPDATA"]).resolve(strict=True)
        windows_normal_data = local_data / "SplotStudio"
        if os.path.lexists(windows_normal_data):
            raise ValueError("Use a runner without an existing Windows Studio data folder.")
        # Inherit the profile ACL. The compiled marker root and every test
        # data folder stay here, outside the checkout and the real data path.
        scratch = Path(tempfile.mkdtemp(prefix="splot-fixture-", dir=local_data))
        print(f"Windows fixture directory: {scratch}", flush=True)
    lane, target, channel, suffix = LANES[sys.platform]
    with Feed(scratch) as feed:
        try:
            source, revision = fixture_builds(scratch, feed, lane, target, channel)
        finally:
            (scratch / "test-key.pem").unlink(missing_ok=True)
        system_destination_rejected = None
        if sys.platform == "darwin" and not expand_pkg:
            artifact = scratch / VERSIONS[0] / "artifacts" / f"{APP_ID}-{channel}{suffix}"
            verify_macos_domain(artifact)
            test_macos_reject_system_domain(artifact)
            system_destination_rejected = True
        evidence = [
            scenario(scratch / ("install-" + desired), source, feed, lane, channel, suffix, desired, expand_pkg)
            for desired in VERSIONS[1:]
        ]
        macos_admin_owned = (
            test_macos_admin_owned_bundle(scratch / "install-admin-owned", source, feed, channel, suffix)
            if sys.platform == "darwin" and not expand_pkg else None
        )
        for path in feed.requests:
            if not path.startswith(RELEASES + "/") or "clip" in path or "media" in path or "?" in path:
                raise ValueError("Check the requests sent to the update host.")
    if windows_normal_data is not None and os.path.lexists(windows_normal_data):
        raise ValueError("The Windows fixture created the normal Studio data folder.")
    report = {
        "target": target,
        "checkout": revision,
        "run_id": os.environ.get("GITHUB_RUN_ID"),
        "run_attempt": os.environ.get("GITHUB_RUN_ATTEMPT"),
        "installer": suffix,
        "pkg_expanded_without_installer": expand_pkg,
        "macos_system_destination_rejected": system_destination_rejected,
        "macos_admin_owned_bundle": macos_admin_owned,
        "upgrades": evidence,
    }
    text = json.dumps(report, indent=2)
    (report_dir / "installed-updates.json").write_text(text + "\n", encoding="utf-8")
    print(text)


if __name__ == "__main__":
    main()
