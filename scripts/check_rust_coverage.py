#!/usr/bin/env python3
"""Run the Rust test suite with instrumentation and enforce a minimum line-coverage threshold."""

from __future__ import annotations

import argparse
import os
import shutil
import subprocess
import sys
import tempfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def find_tool(name: str) -> str:
    sysroot = subprocess.check_output(["rustc", "--print", "sysroot"], text=True).strip()
    for candidate in Path(sysroot).rglob(name):
        if candidate.is_file() and candidate.parent.name == "bin":
            return str(candidate)
    found = shutil.which(name)
    if found:
        return found
    raise FileNotFoundError(f"Could not locate {name}; install the llvm-tools-preview component")


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("--minimum", type=float, default=95.0)
    args = parser.parse_args()

    llvm_cov = find_tool("llvm-cov")
    llvm_profdata = find_tool("llvm-profdata")
    with tempfile.TemporaryDirectory(prefix="ivaldi-coverage-") as temporary:
        temporary_path = Path(temporary)
        target = temporary_path / "target"
        env = os.environ.copy()
        env["RUSTFLAGS"] = "-C instrument-coverage"
        env["LLVM_PROFILE_FILE"] = str(temporary_path / "default-%p-%m.profraw")
        env["CARGO_TARGET_DIR"] = str(target)
        subprocess.run(["cargo", "test", "--release", "--workspace"], cwd=ROOT, env=env, check=True)
        profdata = temporary_path / "merged.profdata"
        subprocess.run(
            [llvm_profdata, "merge", "-sparse", *map(str, temporary_path.glob("*.profraw")), "-o", str(profdata)],
            cwd=ROOT,
            check=True,
        )
        binaries = [path for path in (target / "release" / "build").rglob("ivaldi_core-*") if path.is_file() and path.suffix != ".d"]
        if not binaries:
            raise RuntimeError("Could not find the instrumented ivaldi-core test binary")
        report = subprocess.run(
            [
                llvm_cov,
                "report",
                "--summary-only",
                "--ignore-filename-regex=registry|rustc|\\.rustup|ivaldi-coverage",
                str(max(binaries)),
                f"-instr-profile={profdata}",
            ],
            cwd=ROOT,
            capture_output=True,
            text=True,
            check=True,
        ).stdout
        total = next(line for line in report.splitlines() if line.startswith("TOTAL"))
        columns = total.split()
        coverage = float(columns[9].rstrip("%"))
        print(f"Rust line coverage: {coverage:.2f}% (minimum {args.minimum:.2f}%)")
        return 0 if coverage >= args.minimum else 1


if __name__ == "__main__":
    sys.exit(main())
