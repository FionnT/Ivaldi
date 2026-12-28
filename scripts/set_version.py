#!/usr/bin/env python3
"""Set the project version in pyproject.toml, Cargo.toml, and Cargo.lock from a release or dev version string."""

from __future__ import annotations

import argparse
import re
import tomllib
from pathlib import Path
from typing import cast

ROOT = Path(__file__).resolve().parents[1]

RELEASE_PATTERN = re.compile(r"^v?(\d+\.\d+\.\d+)$")
DEV_PATTERN = re.compile(r"^v?(\d+\.\d+\.\d+)\.dev(\d+)$")


def normalize_version(raw: str) -> tuple[str, str]:
    """Return the (PEP 440, Cargo semver) forms of a release or dev version string."""
    release = RELEASE_PATTERN.match(raw)
    if release:
        version = cast(str, release.group(1))
        return version, version
    dev = DEV_PATTERN.match(raw)
    if dev:
        base = cast(str, dev.group(1))
        number = cast(str, dev.group(2))
        return f"{base}.dev{number}", f"{base}-dev.{number}"
    raise SystemExit(f"Unsupported version {raw!r}; expected X.Y.Z or X.Y.Z.devN")


def replace_section_version(text: str, section: str, version: str, path: Path) -> str:
    pattern = re.compile(rf"(?ms)^(\[{re.escape(section)}\]\n(?:(?!^\[).)*?^version\s*=\s*\")[^\"]*(\")")
    updated, count = pattern.subn(lambda match: f"{match.group(1)}{version}{match.group(2)}", text, count=1)
    if count != 1:
        raise SystemExit(f"Could not find version in [{section}] of {path}")
    return updated


def workspace_package_names(root: Path) -> set[str]:
    """Return the package names of all workspace members under ``root``."""

    workspace = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
    members = workspace.get("workspace", {}).get("members", [])
    names: set[str] = set()
    for member in members:
        member_manifest = root / member / "Cargo.toml"
        package = tomllib.loads(member_manifest.read_text(encoding="utf-8")).get("package", {})
        name = package.get("name")
        if not isinstance(name, str) or not name:
            raise SystemExit(f"Could not find package name in {member_manifest}")
        names.add(name)
    return names


def replace_lock_versions(text: str, package_names: set[str], version: str) -> str:
    """Update ``version`` fields for workspace packages in a Cargo.lock file."""

    separator = "\n[[package]]\n"
    sections = text.split(separator)
    for index, section in enumerate(sections[1:], start=1):
        name_match = re.search(r'(?m)^name = "([^"]+)"$', section)
        if name_match is None or name_match.group(1) not in package_names:
            continue
        updated, count = re.subn(r'(?m)^version = "[^"]*"$', f'version = "{version}"', section, count=1)
        if count != 1:
            raise SystemExit(f"Could not find version for {name_match.group(1)} in Cargo.lock")
        sections[index] = updated
    return separator.join(sections)


def main() -> int:
    parser = argparse.ArgumentParser()
    parser.add_argument("version", help="Version to set: a release tag (X.Y.Z) or dev version (X.Y.Z.devN)")
    parser.add_argument("--root", type=Path, default=ROOT)
    args = parser.parse_args()

    pyproject_path = args.root / "pyproject.toml"
    cargo_path = args.root / "Cargo.toml"
    pep440_version, cargo_version = normalize_version(args.version)

    pyproject_text = pyproject_path.read_text(encoding="utf-8")
    pyproject_path.write_text(replace_section_version(pyproject_text, "project", pep440_version, pyproject_path), encoding="utf-8")

    cargo_text = cargo_path.read_text(encoding="utf-8")
    cargo_path.write_text(replace_section_version(cargo_text, "workspace.package", cargo_version, cargo_path), encoding="utf-8")

    lock_path = args.root / "Cargo.lock"
    if lock_path.is_file():
        lock_text = lock_path.read_text(encoding="utf-8")
        package_names = workspace_package_names(args.root)
        lock_path.write_text(replace_lock_versions(lock_text, package_names, cargo_version), encoding="utf-8")

    print(f"Set version to {pep440_version} (Cargo: {cargo_version})")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
