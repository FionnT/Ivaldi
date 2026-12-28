#!/usr/bin/env python3
"""Build a platform-specific, CPython-version-independent Ivaldi wheel."""

from __future__ import annotations

import argparse
import base64
import hashlib
import tomllib
import zipfile
from pathlib import Path
from typing import Any

WHEEL_TIMESTAMP = (1980, 1, 1, 0, 0, 0)
SKIPPED_PACKAGE_DIRECTORIES = {"_bin", "dist", "__pycache__", ".tools"}


def _record_entry(name: str, data: bytes) -> str:
    digest = base64.urlsafe_b64encode(hashlib.sha256(data).digest()).rstrip(b"=").decode("ascii")
    return f"{name},sha256={digest},{len(data)}"


def _package_files(package_dir: Path) -> list[tuple[str, bytes]]:
    source = package_dir / "ivaldi"
    if not source.is_dir():
        raise RuntimeError(f"package directory is missing: {source}")
    files: list[tuple[str, bytes]] = []
    for path in sorted(source.rglob("*")):
        if not path.is_file():
            continue
        relative = path.relative_to(package_dir)
        if any(part in SKIPPED_PACKAGE_DIRECTORIES for part in relative.parts):
            continue
        name = path.name
        if name.endswith(".pyc") or name == ".DS_Store":
            continue
        if name.startswith("_ivaldi.") and name != "_ivaldi.py":
            continue
        files.append((relative.as_posix(), path.read_bytes()))
    return files


def _metadata(package_dir: Path) -> tuple[str, str, str]:
    project = tomllib.loads((package_dir / "pyproject.toml").read_text(encoding="utf-8"))["project"]
    name = str(project["name"])
    version = str(project["version"])
    lines = [
        "Metadata-Version: 2.4",
        f"Name: {name}",
        f"Version: {version}",
    ]
    if description := project.get("description"):
        lines.append(f"Summary: {description}")
    authors = project.get("authors", [])
    if authors:
        author = authors[0].get("name")
        if author:
            lines.append(f"Author: {author}")
    license_value = project.get("license")
    if isinstance(license_value, str):
        lines.append(f"License-Expression: {license_value}")
    requires_python = project.get("requires-python")
    if requires_python:
        lines.append(f"Requires-Python: {str(requires_python).replace(',', ', ')}")
    for dependency in project.get("dependencies", []):
        lines.append(f"Requires-Dist: {dependency}")
    lines.extend(f"License-File: {license_file}" for license_file in project.get("license-files", []))
    lines.extend(("Description-Content-Type: text/markdown; charset=UTF-8; variant=GFM", ""))
    readme = project.get("readme", "README.md")
    if isinstance(readme, dict):
        readme = readme.get("file", "README.md")
    lines.append((package_dir / str(readme)).read_text(encoding="utf-8"))
    metadata = "\n".join(lines)
    return name, version, metadata


def _entry_points(package_dir: Path) -> str:
    project = tomllib.loads((package_dir / "pyproject.toml").read_text(encoding="utf-8"))["project"]
    scripts: dict[str, Any] = project.get("scripts", {})
    lines = ["[console_scripts]"]
    for name in sorted(scripts):
        lines.append(f"{name}={scripts[name]}")
    return "\n".join(lines) + "\n"


def _write_member(archive: zipfile.ZipFile, name: str, data: bytes, mode: int = 0o644) -> None:
    info = zipfile.ZipInfo(name, date_time=WHEEL_TIMESTAMP)
    info.compress_type = zipfile.ZIP_DEFLATED
    info.external_attr = (0o100000 | mode) << 16
    archive.writestr(info, data)


def build_wheel(package_dir: Path, binary: Path, wheel_platform: str, output_dir: Path) -> Path:
    """Create `ivaldi-<version>-py3-none-<platform>.whl` and return its path."""

    if not binary.is_file():
        raise RuntimeError(f"launcher binary does not exist: {binary}")
    name, version, metadata = _metadata(package_dir)
    dist_info = f"{name}-{version}.dist-info"
    binary_name = "ivaldi-launcher.exe" if wheel_platform.startswith("win") else "ivaldi-launcher"

    members: list[tuple[str, bytes, int]] = [(relative, data, 0o644) for relative, data in _package_files(package_dir)]
    wheel_metadata = f"Wheel-Version: 1.0\nGenerator: ivaldi-build\nRoot-Is-Purelib: false\nTag: py3-none-{wheel_platform}\n"
    members.extend(
        (
            (f"ivaldi/_bin/{binary_name}", binary.read_bytes(), 0o755),
            (f"{dist_info}/METADATA", metadata.encode("utf-8"), 0o644),
            (f"{dist_info}/WHEEL", wheel_metadata.encode("utf-8"), 0o644),
            (f"{dist_info}/entry_points.txt", _entry_points(package_dir).encode("utf-8"), 0o644),
        )
    )
    for license_name in ("LICENSE", "THIRD_PARTY_NOTICES.md"):
        license_path = package_dir / license_name
        if license_path.is_file():
            members.append((f"{dist_info}/licenses/{license_name}", license_path.read_bytes(), 0o644))

    record_lines = [_record_entry(member, data) for member, data, _ in members]
    record_lines.append(f"{dist_info}/RECORD,,")
    record = ("\n".join(record_lines) + "\n").encode("utf-8")

    output_dir.mkdir(parents=True, exist_ok=True)
    wheel = output_dir / f"{name}-{version}-py3-none-{wheel_platform}.whl"
    with zipfile.ZipFile(wheel, "w") as archive:
        for member, data, mode in members:
            _write_member(archive, member, data, mode)
        _write_member(archive, f"{dist_info}/RECORD", record)
    return wheel


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--package-dir", type=Path, default=Path())
    parser.add_argument("--binary", type=Path, required=True)
    parser.add_argument("--wheel-platform", required=True)
    parser.add_argument("--output", type=Path, required=True)
    return parser.parse_args()


def main() -> int:
    args = parse_args()
    wheel = build_wheel(args.package_dir, args.binary, args.wheel_platform, args.output)
    print(wheel)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
