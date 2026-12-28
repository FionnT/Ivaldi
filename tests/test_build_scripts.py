import subprocess
import sys
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "build"))

from manifest import BuildSpec, Manifest
from wheel_builder import build_wheel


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
        '[workspace]\nmembers = ["crates/core", "crates/launcher"]\n\n[workspace.package]\nversion = "0.1.0"\n',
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
        "version = 4\n\n"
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


def test_manifest_generates_generic_platform_wheel_tags():
    manifest = Manifest.load(ROOT / "targets.toml")
    target = manifest.target("linux-glibc-aarch64")
    assert BuildSpec(target=target).expected_platform_tag == "py3-none-manylinux_2_28_aarch64"
    assert not hasattr(target, "python_lanes")


def test_wheel_builder_creates_cpython_independent_wheel(temp_path):
    package = temp_path / "package"
    package.mkdir()
    (package / "pyproject.toml").write_text(
        "[project]\n"
        'name = "ivaldi"\n'
        'version = "1.2.3"\n'
        'description = "Demo"\n'
        'license = "MIT"\n'
        'license-files = ["LICENSE"]\n'
        'readme = "README.md"\n'
        'requires-python = ">=3.11,<4.0"\n'
        "[project.scripts]\n"
        'ivaldi = "ivaldi:main"\n',
        encoding="utf-8",
    )
    (package / "README.md").write_text("# Demo\n", encoding="utf-8")
    (package / "LICENSE").write_text("MIT\n", encoding="utf-8")
    source = package / "ivaldi"
    source.mkdir()
    (source / "__init__.py").write_text("", encoding="utf-8")
    (source / "_ivaldi.py").write_text("", encoding="utf-8")
    (source / "_ivaldi.abi3.so").write_bytes(b"stale")
    binary = temp_path / "ivaldi-launcher"
    binary.write_bytes(b"binary")
    output = temp_path / "dist"

    wheel = build_wheel(package, binary, "manylinux_2_28_aarch64", output)

    assert wheel.name == "ivaldi-1.2.3-py3-none-manylinux_2_28_aarch64.whl"
    with zipfile.ZipFile(wheel) as archive:
        names = set(archive.namelist())
        assert "ivaldi/_ivaldi.py" in names
        assert "ivaldi/_ivaldi.abi3.so" not in names
        assert "ivaldi/_bin/ivaldi-launcher" in names
        assert archive.getinfo("ivaldi/_bin/ivaldi-launcher").external_attr >> 16 & 0o777 == 0o755
        wheel_metadata = archive.read("ivaldi-1.2.3.dist-info/WHEEL").decode()
        assert "Tag: py3-none-manylinux_2_28_aarch64" in wheel_metadata
        assert "Root-Is-Purelib: false" in wheel_metadata
        record = archive.read("ivaldi-1.2.3.dist-info/RECORD").decode()
        assert "ivaldi/_bin/ivaldi-launcher,sha256=" in record
