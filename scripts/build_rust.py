#!/usr/bin/env python3
"""Build the native Ivaldi launcher/CLI binary for local development."""

from __future__ import annotations

import shutil
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "build"))

from host_build import build_host_launcher  # ty: ignore[import-not-found]
from manifest import Manifest, host_target  # ty: ignore[import-not-found]


def build() -> None:
    manifest = Manifest.load(ROOT / "targets.toml")
    target = host_target(manifest)
    host_source = build_host_launcher(ROOT)
    host_destination = ROOT / "ivaldi" / "_bin" / target.launcher_host_name
    host_destination.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(host_source, host_destination)
    for stale in (ROOT / "ivaldi").glob("_ivaldi.*"):
        if stale.suffix in {".so", ".pyd", ".dll", ".dylib"}:
            stale.unlink()
    print(f"Copied launcher host to {host_destination}")


if __name__ == "__main__":
    build()
    sys.exit(0)
