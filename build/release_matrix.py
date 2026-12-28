#!/usr/bin/env python3
"""Emit the GitHub Actions build matrix for all required targets."""

from __future__ import annotations

import json
import sys
from pathlib import Path

BUILD_DIR = Path(__file__).resolve().parent
ROOT = BUILD_DIR.parent
sys.path.insert(0, str(BUILD_DIR))

from manifest import Manifest, Target


def runner_for(target: Target) -> tuple[str, bool]:
    """Return the GitHub-hosted runner label and whether QEMU is required."""

    if target.os == "linux":
        if target.architecture == "x86_64":
            return "ubuntu-latest", False
        if target.architecture == "aarch64":
            return "ubuntu-24.04-arm", False
        return "ubuntu-latest", True
    if target.os == "macos":
        if target.architecture == "x86_64":
            return "macos-15-intel", False
        if target.architecture == "aarch64":
            return "macos-latest", False
    if target.os == "windows":
        if target.architecture == "aarch64":
            return "windows-11-arm", False
        if target.architecture in {"x86_64", "x86"}:
            return "windows-latest", False
    raise RuntimeError(
        f"no GitHub-hosted runner mapping for {target.id} "
        f"({target.os}/{target.architecture})"
    )


def main() -> int:
    manifest = Manifest.load(ROOT / "targets.toml")
    required = [target for target in manifest.targets.values() if target.status == "required"]
    entries = []
    for target in required:
        runner, qemu = runner_for(target)
        entries.append(
            {
                "target": target.id,
                "runner": runner,
                "build": target.build,
                "qemu": qemu,
                "smoke": not qemu,
            }
        )
    print(json.dumps({"include": entries}, separators=(",", ":")))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
