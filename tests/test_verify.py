# ruff: file-ignore[unannotated-parameter]
import struct
import sys
import zipfile
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "build"))

from manifest import BuildSpec, Manifest
from verify import discover_wheels, inspect_wheel


def test_inspect_wheel_rejects_bundled_runtime_libraries(temp_path):
    manifest = Manifest.load(ROOT / "targets.toml")
    spec = BuildSpec(target=manifest.target("linux-glibc-aarch64"))
    wheel = temp_path / "ivaldi-0.0.0-py3-none-manylinux_2_28_aarch64.whl"
    with zipfile.ZipFile(wheel, "w") as archive:
        archive.writestr("ivaldi/__init__.py", "")
        archive.writestr("ivaldi/__main__.py", "")
        archive.writestr("ivaldi/_ivaldi.py", "")
        archive.writestr("ivaldi/_bin/ivaldi-launcher", b"")
        archive.writestr("ivaldi.libs/libgcc_s.so.1", b"")
        archive.writestr(
            "ivaldi-0.0.0.dist-info/WHEEL",
            "Wheel-Version: 1.0\nTag: py3-none-manylinux_2_28_aarch64\n",
        )

    with pytest.raises(RuntimeError, match="bundles target runtime libraries"):
        inspect_wheel(wheel, spec)


@pytest.mark.parametrize(
    ("target_id", "tag", "cpu_type"),
    [
        ("macos-aarch64", "py3-none-macosx_11_0_arm64", 0x0100000C),
        ("macos-x86_64", "py3-none-macosx_10_12_x86_64", 0x01000007),
    ],
)
def test_inspect_wheel_checks_macho_architecture(temp_path, target_id, tag, cpu_type):
    manifest = Manifest.load(ROOT / "targets.toml")
    spec = BuildSpec(target=manifest.target(target_id))
    wheel = temp_path / f"ivaldi-0.0.0-{tag}.whl"
    with zipfile.ZipFile(wheel, "w") as archive:
        archive.writestr("ivaldi/__init__.py", "")
        archive.writestr("ivaldi/__main__.py", "")
        archive.writestr("ivaldi/_ivaldi.py", "")
        archive.writestr("ivaldi/_bin/ivaldi-launcher", b"\xcf\xfa\xed\xfe" + struct.pack("<I", cpu_type))
        archive.writestr(
            "ivaldi-0.0.0.dist-info/WHEEL",
            f"Wheel-Version: 1.0\nTag: {tag}\n",
        )

    inspect_wheel(wheel, spec)

    wrong_wheel = temp_path / f"ivaldi-0.0.0-wrong-{tag}.whl"
    with zipfile.ZipFile(wrong_wheel, "w") as archive:
        archive.writestr("ivaldi/__init__.py", "")
        archive.writestr("ivaldi/__main__.py", "")
        archive.writestr("ivaldi/_ivaldi.py", "")
        archive.writestr("ivaldi/_bin/ivaldi-launcher", b"\xcf\xfa\xed\xfe" + struct.pack("<I", cpu_type ^ 0xF))
        archive.writestr(
            "ivaldi-0.0.0.dist-info/WHEEL",
            f"Wheel-Version: 1.0\nTag: {tag}\n",
        )

    with pytest.raises(RuntimeError, match="Mach-O CPU type"):
        inspect_wheel(wrong_wheel, spec)


def test_discover_wheels_matches_downloaded_artifacts_to_manifest_targets(temp_path):
    manifest = Manifest.load(ROOT / "targets.toml")
    nested = temp_path / "nested"
    nested.mkdir()
    (nested / "ivaldi-1.0.0-py3-none-macosx_11_0_arm64.whl").write_bytes(b"")
    (temp_path / "ivaldi-1.0.0-py3-none-macosx_10_12_x86_64.whl").write_bytes(b"")

    discovered = discover_wheels(temp_path, manifest)

    assert [(wheel.name, spec.id) for wheel, spec in discovered] == [
        ("ivaldi-1.0.0-py3-none-macosx_10_12_x86_64.whl", "macos-x86_64"),
        ("ivaldi-1.0.0-py3-none-macosx_11_0_arm64.whl", "macos-aarch64"),
    ]
