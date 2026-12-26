#!/usr/bin/env python3
"""Build a platform-tagged Ivaldi wheel containing the native launcher host."""

from __future__ import annotations

import platform
import shutil
import subprocess
import sys
import sysconfig
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]


def platform_tag() -> str:
    system = platform.system()
    machine = platform.machine().lower()
    arch = {"amd64": "x86_64", "x64": "x86_64", "aarch64": "arm64"}.get(machine, machine)
    if system == "Darwin":
        mac = platform.mac_ver()[0] or "11.0"
        parts = mac.split(".")
        major = int(parts[0]) if parts[0].isdigit() else 11
        minor = int(parts[1]) if len(parts) > 1 and parts[1].isdigit() else 0
        if arch == "arm64":
            major, minor = max(major, 11), 0
        return f"macosx_{major}_{minor}_{arch}"
    if system == "Windows":
        return f"win_{'arm64' if arch == 'arm64' else 'amd64'}"
    if system == "Linux":
        libc_name, libc_version = platform.libc_ver()
        if libc_name.lower() == "musl" or Path("/etc/alpine-release").exists():
            return f"musllinux_1_2_{arch}"
        if libc_version:
            parts = libc_version.split(".")
            major = int(parts[0]) if parts[0].isdigit() else 2
            minor = int(parts[1]) if len(parts) > 1 and parts[1].isdigit() else 17
            if (major, minor) < (2, 17):
                major, minor = 2, 17
            return f"manylinux_{major}_{minor}_{arch}"
        return f"manylinux_2_17_{arch}"
    raise RuntimeError(f"Unsupported platform: {system}")


def build() -> None:
    subprocess.run([sys.executable, str(ROOT / "scripts/build_rust.py"), "--host-only"], cwd=ROOT, check=True)
    subprocess.run(["poetry", "build", "-f", "wheel"], cwd=ROOT, check=True)
    tag = platform_tag()
    dist = ROOT / "dist"
    wheels = sorted(dist.glob("ivaldi-*-py3-none-any.whl"))
    if not wheels:
        raise RuntimeError("Poetry did not produce an Ivaldi wheel")
    source = wheels[-1]
    target = source.with_name(source.name.replace("py3-none-any", f"py3-none-{tag}"))
    temporary = target.with_suffix(".tmp.whl")
    with zipfile.ZipFile(source) as input_archive, zipfile.ZipFile(temporary, "w", compression=zipfile.ZIP_DEFLATED) as output_archive:
        for item in input_archive.infolist():
            data = input_archive.read(item.filename)
            if item.filename.endswith(".dist-info/WHEEL"):
                text = data.decode("utf-8").replace("Tag: py3-none-any", f"Tag: py3-none-{tag}")
                data = text.encode("utf-8")
            output_archive.writestr(item, data)
    temporary.replace(target)
    source.unlink()
    print(f"Built {target}")


if __name__ == "__main__":
    build()
