# SPDX-License-Identifier: PolyForm-Noncommercial-1.0.0
# SPDX-FileCopyrightText: 2026 Bartosz Tomczyk <bartekplus@gmail.com>

"""Interrupt the pinned UpdateNix helper at the AppImage replacement boundary."""

from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import select
import shutil
import signal
import subprocess
import sys
import tempfile
import time


def digest(path):
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


@contextmanager
def separate_installation(scratch, required):
    """Use a private directory on an existing executable filesystem."""
    for parent in (Path(f"/run/user/{os.getuid()}"), Path("/mnt"), Path("/run")):
        if not parent.is_dir() or parent.stat().st_dev == scratch.stat().st_dev:
            continue
        volume = os.statvfs(parent)
        if volume.f_flag & os.ST_NOEXEC or volume.f_bavail * volume.f_frsize < required:
            continue
        if os.access(parent, os.W_OK):
            with tempfile.TemporaryDirectory(prefix="splot-appimage-repair-", dir=parent) as owned:
                yield Path(owned) / "installed"
                return
        if parent == Path("/run"):
            made = subprocess.run(
                ["sudo", "-n", "mktemp", "-d", "--", "/run/splot-appimage-repair.XXXXXXXX"],
                capture_output=True, text=True, timeout=15)
            if made.returncode:
                continue
            owned = Path(made.stdout.strip())
            try:
                subprocess.run(
                    ["sudo", "-n", "chown", f"{os.getuid()}:{os.getgid()}", owned],
                    check=True, timeout=15)
            except (OSError, subprocess.SubprocessError):
                subprocess.run(["sudo", "-n", "rmdir", "--", owned], check=True, timeout=15)
                raise
            try:
                with tempfile.TemporaryDirectory(dir=owned) as fixture:
                    yield Path(fixture) / "installed"
            finally:
                # Removing this empty entry requires write access to /run.
                subprocess.run(["sudo", "-n", "rmdir", "--", owned], check=True, timeout=15)
            return
    yield None


def copy_until_file_size_limit(mv, args, source, destination, staged_size):
    # This interpreter is a dedicated subprocess. Only mv inherits this limit.
    import resource

    def limit_child():
        resource.setrlimit(resource.RLIMIT_FSIZE, (1024 * 1024, 1024 * 1024))

    result = subprocess.run([mv, *args], preexec_fn=limit_child, timeout=30, check=False)
    size = destination.stat().st_size
    if not result.returncode or not 0 < size < staged_size:
        raise ValueError("The interrupted native move did not leave a partial AppImage.")
    with source.open("rb") as staged:
        if destination.read_bytes() != staged.read(size):
            raise ValueError("The partial AppImage does not match the start of the staged image.")
    return size


def interrupt(install, before, after, phase):
    probe = install.scratch / "replacement-probe"
    probe.mkdir(mode=0o700)
    mv = shutil.which("mv", path=os.defpath)
    if mv is None:
        raise ValueError("The Linux runner has no system mv.")
    config = probe / "configuration.json"
    config.write_text(json.dumps({
        "destination": str(install.image.resolve(strict=True)),
        "cache": str(install.data.resolve(strict=True) / "verified-update-packages" / "VelopackTemp"),
        "phase": phase,
        "before": before,
        "after": after,
        "mv": mv,
    }), encoding="utf-8")
    wrapper = probe / "mv"
    wrapper.write_text(
        '#!/bin/sh\nexec "$SPLOT_PROBE_PYTHON" "$SPLOT_PROBE_MODULE" "$@"\n', encoding="utf-8")
    wrapper.chmod(0o700)
    inherited_path = install.env.get("PATH", os.defpath)
    env = {**install.env, "SPLOT_PROBE_PYTHON": sys.executable,
           "SPLOT_PROBE_MODULE": str(Path(__file__).resolve()),
           "SPLOT_PROBE_CONFIGURATION": str(config),
           "PATH": f"{probe}{os.pathsep}{inherited_path}"}
    output = install.command("--installed-test-service", "apply", env=env)
    if b"ApplyLaunched" not in output:
        raise ValueError("Studio did not launch the native update helper.")

    result = probe / "result.json"
    deadline = time.monotonic() + 30
    while not result.is_file() and time.monotonic() < deadline:
        time.sleep(0.1)
    if not result.is_file():
        raise ValueError("UpdateNix did not reach the AppImage replacement boundary.")
    evidence = json.loads(result.read_bytes())
    if "error" in evidence:
        raise ValueError(evidence["error"])
    return evidence


def replacement(settings, args):
    source, destination = map(Path, args[1:])
    if source.parent != Path(settings["cache"]) or not source.name.startswith("tmp_"):
        raise ValueError("UpdateNix did not use the fixture's temporary AppImage.")
    previous, staged = destination.stat(), source.stat()
    phase = settings["phase"]
    same_device = previous.st_dev == staged.st_dev
    if phase == "cross-copy":
        if same_device:
            raise ValueError("Use two filesystems for the cross-filesystem copy.")
    elif not same_device or previous.st_ino == staged.st_ino:
        raise ValueError("Use distinct AppImages on the same filesystem.")
    if digest(destination) != settings["before"] or digest(source) != settings["after"]:
        raise ValueError("The files at the replacement boundary have unexpected bytes.")
    if phase == "cross-copy":
        size = copy_until_file_size_limit(settings["mv"], args, source, destination, staged.st_size)
        if digest(source) != settings["after"]:
            raise ValueError("The interrupted move changed the staged AppImage.")
        return {"phase": phase, "installed": digest(destination), "partial_bytes": size,
                "destination_device": previous.st_dev, "staging_device": staged.st_dev}
    if phase == "after":
        subprocess.run([settings["mv"], *args], check=True, timeout=30)
        current = destination.stat()
        if (source.exists() or (current.st_dev, current.st_ino) != (staged.st_dev, staged.st_ino)
                or digest(destination) != settings["after"]):
            raise ValueError("The native move did not replace the AppImage with the staged inode.")
    elif phase != "before":
        raise ValueError("Use the before or after replacement phase.")
    return {"phase": phase, "installed": digest(destination)}


def intercept(args):
    config = Path(os.environ["SPLOT_PROBE_CONFIGURATION"])
    settings = json.loads(config.read_bytes())
    mv = settings["mv"]
    destination = Path(settings["destination"])
    # Do not intercept other tools' use of mv.
    if len(args) != 3 or args[0] != "-f" or Path(args[-1]) != destination:
        os.execv(mv, [mv, *args])
    parent = os.getppid()
    helper = os.pidfd_open(parent)
    try:
        process = Path(f"/proc/{parent}")
        exe = Path(os.readlink(process / "exe").removesuffix(" (deleted)"))
        command = (process / "cmdline").read_bytes().split(b"\0")
        root = command.index(b"--root") if b"--root" in command else -1
        if (exe.name != "UpdateNix" or command[1:2] != [b"apply"]
                or root < 0 or command[root + 1:root + 2] != [os.fsencode(destination)]):
            os.execv(mv, [mv, *args])
        try:
            result = replacement(settings, args)
        except (OSError, ValueError, subprocess.SubprocessError) as error:
            result = {"error": str(error)}
        signal.pidfd_send_signal(helper, signal.SIGKILL)
        poll = select.poll()
        poll.register(helper, select.POLLIN)
        if not poll.poll(5000):
            result = {"error": "The interrupted native helper did not exit."}
    finally:
        os.close(helper)
    pending = config.with_name("result.pending")
    pending.write_text(json.dumps(result), encoding="utf-8")
    pending.replace(config.with_name("result.json"))


if __name__ == "__main__":
    intercept(sys.argv[1:])
