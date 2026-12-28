"""Shared host-platform detection and native launcher build helpers."""

from __future__ import annotations

import os
import platform
import re
import shutil
import subprocess
import tempfile
from pathlib import Path

from manifest import Manifest, Target, host_target


def musl_linker_wrapper(directory: Path) -> Path:
    """Create a linker wrapper that statically links libgcc for musl targets."""

    directory.mkdir(parents=True, exist_ok=True)
    wrapper = directory / "ivaldi-musl-linker.sh"
    wrapper.write_text(
        """#!/usr/bin/env bash
set -euo pipefail
args=()
for arg in "$@"; do
  if [ "$arg" = "-lgcc_s" ]; then
    args+=(-Wl,-Bstatic -lgcc_eh -lgcc -Wl,-Bdynamic)
  else
    args+=("$arg")
  fi
done
exec cc "${args[@]}"
""",
        encoding="utf-8",
    )
    wrapper.chmod(0o755)
    return wrapper


def build_environment(target: Target, stage: Path | None = None) -> dict[str, str]:
    """Return target-specific environment required for consistent wheel builds."""

    env: dict[str, str] = {}
    if target.environment == "musl":
        # Musl targets default to static libc, which cannot dlopen the managed
        # CPython runtime used by the in-process executor launcher. Link libgcc
        # statically so generated launchers do not rely on auditwheel's bundled
        # library path when copied into a project's dist directory.
        flags = "-C target-feature=-crt-static"
        if stage is not None:
            flags += f" -C linker={musl_linker_wrapper(stage)}"
        env["RUSTFLAGS"] = flags
    if target.os == "macos":
        match = re.match(r"^macosx_(\d+)_(\d+)_", target.wheel_platform)
        if match is None:
            raise RuntimeError(f"target {target.id} has invalid macOS wheel platform {target.wheel_platform!r}")
        env["MACOSX_DEPLOYMENT_TARGET"] = f"{match.group(1)}.{match.group(2)}"
    return env


def _musl_version() -> tuple[int, int] | None:
    libc, version = platform.libc_ver()
    if libc != "musl":
        return None
    match = re.match(r"(\d+)\.(\d+)", version)
    if match is None:
        return None
    return int(match.group(1)), int(match.group(2))


def host_wheel_platform(manifest: Manifest) -> str:
    """Return a truthful wheel platform tag for a wheel built on this host."""

    target = host_target(manifest)
    if target.os == "linux":
        if target.environment == "glibc":
            return f"linux_{target.architecture}"
        if target.environment == "musl":
            version = _musl_version()
            if version is not None:
                return f"musllinux_{version[0]}_{version[1]}_{target.architecture}"
            return target.wheel_platform
    return target.wheel_platform


def build_host_launcher(root: Path, target_dir: Path | None = None) -> Path:
    """Build `ivaldi-launcher` for the current host and return the binary path."""

    root = root.resolve()
    manifest = Manifest.load(root / "targets.toml")
    target = host_target(manifest)
    cargo = shutil.which("cargo")
    if cargo is None:
        raise RuntimeError("cargo was not found")
    target_dir = (target_dir or root / "target").resolve()
    target_dir.mkdir(parents=True, exist_ok=True)
    env = os.environ.copy()
    with tempfile.TemporaryDirectory(prefix="ivaldi-musl-") as temporary:
        stage = Path(temporary) if target.environment == "musl" else None
        env.update(build_environment(target, stage))
        command = [
            cargo,
            "build",
            "--release",
            "--locked",
            "--target-dir",
            str(target_dir),
            "--package",
            "ivaldi-launcher",
        ]
        print("+", " ".join(command), flush=True)
        subprocess.run(command, cwd=root, check=True, env=env)
    launcher = target_dir / "release" / target.launcher_host_name
    if not launcher.is_file():
        raise RuntimeError(f"cargo did not produce {launcher}")
    return launcher
