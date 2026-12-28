#!/usr/bin/env python3
"""Build the native Ivaldi launcher/CLI binary for local development."""

from __future__ import annotations

import platform
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def build() -> None:
    subprocess.run(
        ["cargo", "build", "--release", "--package", "ivaldi-launcher"],
        cwd=ROOT,
        check=True,
    )

    target = ROOT / "target" / "release"
    host_name = "ivaldi-launcher.exe" if platform.system() == "Windows" else "ivaldi-launcher"
    host_source = target / host_name
    host_destination = ROOT / "ivaldi" / "_bin" / host_name
    host_destination.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(host_source, host_destination)
    for stale in (ROOT / "ivaldi").glob("_ivaldi.*"):
        if stale.suffix in {".so", ".pyd", ".dll", ".dylib"}:
            stale.unlink()
    print(f"Copied launcher host to {host_destination}")


if __name__ == "__main__":
    build()
    sys.exit(0)
