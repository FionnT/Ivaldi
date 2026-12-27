#!/usr/bin/env python3
"""Build the native Ivaldi launcher host and PyO3 extension for local development."""

from __future__ import annotations

import platform
import shutil
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def build(host_only: bool = False) -> None:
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
    print(f"Copied launcher host to {host_destination}")
    if host_only:
        return

    subprocess.run(
        [
            "cargo",
            "build",
            "--release",
            "--package",
            "ivaldi-python",
            "--features",
            "pyo3/extension-module",
        ],
        cwd=ROOT,
        check=True,
    )
    if platform.system() == "Windows":
        library = target / "_ivaldi.dll"
    elif platform.system() == "Darwin":
        library = target / "lib_ivaldi.dylib"
    else:
        library = target / "lib_ivaldi.so"
    if library.is_file():
        extension_name = "_ivaldi.pyd" if platform.system() == "Windows" else "_ivaldi.abi3.so"
        extension_destination = ROOT / "ivaldi" / extension_name
        shutil.copy2(library, extension_destination)
        print(f"Copied PyO3 extension to {extension_destination}")


if __name__ == "__main__":
    build(host_only="--host-only" in sys.argv[1:])
