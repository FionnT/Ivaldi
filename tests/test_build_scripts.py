import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "build"))

from manifest import Manifest


def test_linux_compatibility_strips_full_architecture_suffix():
    manifest = Manifest.load(ROOT / "targets.toml")

    assert manifest.target("linux-glibc-x86_64").compatibility == "manylinux_2_28"
    assert manifest.target("linux-glibc-aarch64").compatibility == "manylinux_2_28"
    assert manifest.target("linux-glibc-armv7l").compatibility == "manylinux_2_31"
    assert manifest.target("linux-musl-x86_64").compatibility == "musllinux_1_2"
    assert manifest.target("linux-musl-aarch64").compatibility == "musllinux_1_2"


def test_set_version_updates_workspace_versions_in_lockfile(temp_path):
    (temp_path / "crates" / "core").mkdir(parents=True)
    (temp_path / "crates" / "launcher").mkdir(parents=True)
    (temp_path / "Cargo.toml").write_text(
        '[workspace]\nmembers = ["crates/core", "crates/launcher"]\n\n'
        '[workspace.package]\nversion = "0.1.0"\n',
        encoding="utf-8",
    )
    (temp_path / "crates" / "core" / "Cargo.toml").write_text(
        '[package]\nname = "ivaldi-core"\nversion.workspace = true\n',
        encoding="utf-8",
    )
    (temp_path / "crates" / "launcher" / "Cargo.toml").write_text(
        '[package]\nname = "ivaldi-launcher"\nversion.workspace = true\n',
        encoding="utf-8",
    )
    (temp_path / "Cargo.lock").write_text(
        'version = 4\n\n'
        '[[package]]\nname = "ivaldi-core"\nversion = "0.1.0"\n\n'
        '[[package]]\nname = "ivaldi-launcher"\nversion = "0.1.0"\n\n'
        '[[package]]\nname = "serde"\nversion = "1.0.0"\n',
        encoding="utf-8",
    )
    (temp_path / "pyproject.toml").write_text(
        '[project]\nname = "ivaldi"\nversion = "0.1.0"\n',
        encoding="utf-8",
    )

    subprocess.run(
        [
            sys.executable,
            str(ROOT / "scripts" / "set_version.py"),
            "0.25.0",
            "--root",
            str(temp_path),
        ],
        check=True,
    )

    lockfile = (temp_path / "Cargo.lock").read_text(encoding="utf-8")
    assert 'name = "ivaldi-core"\nversion = "0.25.0"' in lockfile
    assert 'name = "ivaldi-launcher"\nversion = "0.25.0"' in lockfile
    assert 'name = "serde"\nversion = "1.0.0"' in lockfile
    assert 'version = "0.25.0"' in (temp_path / "Cargo.toml").read_text(encoding="utf-8")
    assert 'version = "0.25.0"' in (temp_path / "pyproject.toml").read_text(encoding="utf-8")
