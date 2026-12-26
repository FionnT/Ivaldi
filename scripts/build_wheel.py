#!/usr/bin/env python3
"""Build a platform-tagged Ivaldi wheel containing the native launcher host and PyO3 extension."""

from __future__ import annotations

import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def build() -> None:
    subprocess.run([sys.executable, str(ROOT / "scripts/build_rust.py")], cwd=ROOT, check=True)
    subprocess.run(
        [sys.executable, "-m", "maturin", "build", "--release", "--out", str(ROOT / "dist")],
        cwd=ROOT,
        check=True,
    )


if __name__ == "__main__":
    build()
