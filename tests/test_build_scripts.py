import importlib.util
import subprocess
import sys
import zipfile
from pathlib import Path

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "build"))

import host_build
import ivaldi_build_backend
from manifest import BuildSpec, Manifest
from wheel_builder import build_wheel


def test_linux_compatibility_strips_full_architecture_suffix():
    manifest = Manifest.load(ROOT / "targets.toml")

    assert manifest.target("linux-glibc-x86_64").compatibility == "manylinux_2_28"
    assert manifest.target("linux-glibc-aarch64").compatibility == "manylinux_2_28"
    assert manifest.target("linux-glibc-riscv64").compatibility == "manylinux_2_39"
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


def test_zig_target_pins_glibc_baseline_and_keeps_musl_triple():
    spec = importlib.util.spec_from_file_location("ivaldi_build_pipeline", ROOT / "build" / "build.py")
    assert spec is not None and spec.loader is not None
    build_pipeline = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(build_pipeline)
    manifest = Manifest.load(ROOT / "targets.toml")

    assert build_pipeline.zig_target(manifest.target("linux-glibc-x86_64")) == "x86_64-unknown-linux-gnu.2.28"
    assert build_pipeline.zig_target(manifest.target("linux-glibc-aarch64")) == "aarch64-unknown-linux-gnu.2.28"
    assert build_pipeline.zig_target(manifest.target("linux-glibc-riscv64")) == "riscv64gc-unknown-linux-gnu.2.39"
    assert build_pipeline.zig_target(manifest.target("linux-musl-aarch64")) == "aarch64-unknown-linux-musl"


def test_zig_build_combines_targets_into_one_cargo_invocation(monkeypatch, temp_path):
    spec = importlib.util.spec_from_file_location("ivaldi_build_pipeline", ROOT / "build" / "build.py")
    assert spec is not None and spec.loader is not None
    build_pipeline = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(build_pipeline)
    manifest = Manifest.load(ROOT / "targets.toml")
    targets = [manifest.target("linux-glibc-x86_64"), manifest.target("linux-glibc-aarch64")]
    stage = temp_path / "stage"
    stage.mkdir()
    target_dir = temp_path / "cross-target"

    monkeypatch.setattr(build_pipeline, "BUILD_DIR", temp_path)
    monkeypatch.setattr(build_pipeline, "require_cargo_zigbuild", lambda: "cargo-zigbuild")
    monkeypatch.setattr(build_pipeline, "ensure_rust_target", lambda rust_target: None)

    commands: list[list[str]] = []

    def fake_run(command, *, cwd=None, env=None):
        commands.append(command)
        for target in targets:
            launcher = target_dir / target.rust_target / "release" / target.launcher_host_name
            launcher.parent.mkdir(parents=True, exist_ok=True)
            launcher.write_bytes(b"")

    monkeypatch.setattr(build_pipeline, "run", fake_run)

    launchers = build_pipeline.build_launchers_zig(targets, stage, {})

    assert len(commands) == 1
    command = commands[0]
    assert command.count("--target") == 2
    assert "x86_64-unknown-linux-gnu.2.28" in command
    assert "aarch64-unknown-linux-gnu.2.28" in command
    assert set(launchers) == {"linux-glibc-x86_64", "linux-glibc-aarch64"}


def test_manifest_generates_generic_platform_wheel_tags():
    manifest = Manifest.load(ROOT / "targets.toml")
    target = manifest.target("linux-glibc-aarch64")
    assert BuildSpec(target=target).expected_platform_tag == "py3-none-manylinux_2_28_aarch64"
    assert not hasattr(target, "python_lanes")


def test_release_groups_are_derived_from_targets_manifest():
    manifest = Manifest.load(ROOT / "targets.toml")

    assert [spec.id for spec in manifest.specs_for_group("linux")] == [target.id for target in manifest.targets.values() if target.os == "linux"]
    assert [spec.id for spec in manifest.specs_for_group("macos")] == [target.id for target in manifest.targets.values() if target.os == "macos"]
    assert [spec.id for spec in manifest.specs_for_group("windows-x64")] == [
        target.id for target in manifest.targets.values() if target.os == "windows" and target.architecture in {"x86_64", "x86"}
    ]
    assert [spec.id for spec in manifest.specs_for_group("windows-arm64")] == [
        target.id for target in manifest.targets.values() if target.os == "windows" and target.architecture == "aarch64"
    ]
    assert "windows-x86" not in manifest.targets
    assert "linux-glibc-armv7l" not in manifest.targets
    assert "linux-glibc-ppc64le" not in manifest.targets
    assert "linux-glibc-s390x" not in manifest.targets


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


def test_host_wheel_platform_uses_truthful_host_tags(monkeypatch):
    manifest = Manifest.load(ROOT / "targets.toml")

    monkeypatch.setattr(host_build, "host_target", lambda manifest: manifest.target("linux-glibc-x86_64"))
    assert host_build.host_wheel_platform(manifest) == "linux_x86_64"
    monkeypatch.setattr(host_build, "host_target", lambda manifest: manifest.target("linux-glibc-aarch64"))
    assert host_build.host_wheel_platform(manifest) == "linux_aarch64"

    monkeypatch.setattr(host_build, "host_target", lambda manifest: manifest.target("linux-musl-aarch64"))
    monkeypatch.setattr(host_build, "_musl_version", lambda: (1, 2))
    assert host_build.host_wheel_platform(manifest) == "musllinux_1_2_aarch64"
    monkeypatch.setattr(host_build, "_musl_version", lambda: None)
    assert host_build.host_wheel_platform(manifest) == "musllinux_1_2_aarch64"

    monkeypatch.setattr(host_build, "host_target", lambda manifest: manifest.target("macos-aarch64"))
    assert host_build.host_wheel_platform(manifest) == "macosx_11_0_arm64"
    monkeypatch.setattr(host_build, "host_target", lambda manifest: manifest.target("windows-x86_64"))
    assert host_build.host_wheel_platform(manifest) == "win_amd64"


def test_build_backend_builds_platform_wheel_with_binary(temp_path, monkeypatch):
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
    (package / "targets.toml").write_text((ROOT / "targets.toml").read_text(encoding="utf-8"), encoding="utf-8")
    source = package / "ivaldi"
    source.mkdir()
    (source / "__init__.py").write_text("", encoding="utf-8")
    (source / "_ivaldi.py").write_text("", encoding="utf-8")
    binary = temp_path / "ivaldi-launcher"
    binary.write_bytes(b"binary")
    output = temp_path / "dist"

    monkeypatch.chdir(package)
    monkeypatch.setattr(host_build, "host_target", lambda manifest: manifest.target("linux-glibc-x86_64"))
    monkeypatch.setattr(ivaldi_build_backend, "build_host_launcher", lambda root: binary)

    wheel_name = ivaldi_build_backend.build_wheel(str(output))

    assert wheel_name == "ivaldi-1.2.3-py3-none-linux_x86_64.whl"
    with zipfile.ZipFile(output / wheel_name) as archive:
        names = set(archive.namelist())
        assert "ivaldi/_bin/ivaldi-launcher" in names
        wheel_metadata = archive.read("ivaldi-1.2.3.dist-info/WHEEL").decode()
        assert "Tag: py3-none-linux_x86_64" in wheel_metadata
        assert "py3-none-any" not in wheel_metadata
