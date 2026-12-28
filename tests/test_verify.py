# ruff: file-ignore[unannotated-parameter]
import sys
import zipfile
from pathlib import Path

import pytest

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, str(ROOT / "build"))

from manifest import BuildSpec, Manifest
from verify import inspect_wheel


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
