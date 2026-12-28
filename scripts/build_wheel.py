#!/usr/bin/env python3
"""Build a platform-specific Ivaldi wheel containing the native launcher/CLI binary."""

from __future__ import annotations

import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "build"))

from host_build import host_wheel_platform  # ty: ignore[import-not-found]
from manifest import Manifest, host_target  # ty: ignore[import-not-found]
from wheel_builder import build_wheel  # ty: ignore[import-not-found]


def build() -> Path:
    subprocess.run([sys.executable, str(ROOT / "scripts" / "build_rust.py")], cwd=ROOT, check=True)
    manifest = Manifest.load(ROOT / "targets.toml")
    target = host_target(manifest)
    binary = ROOT / "ivaldi" / "_bin" / target.launcher_host_name
    wheel = build_wheel(ROOT, binary, host_wheel_platform(manifest), ROOT / "dist")
    return Path(wheel)


if __name__ == "__main__":
    print(build())
