#!/usr/bin/env python3
"""Validate and smoke-test wheels produced by build/build.py."""

from __future__ import annotations

import argparse
import os
import platform
import shutil
import struct
import subprocess
import sys
import zipfile
from pathlib import Path

BUILD_DIR = Path(__file__).resolve().parent
ROOT = BUILD_DIR.parent
sys.path.insert(0, str(BUILD_DIR))

from manifest import BuildSpec, Manifest, host_os

ELF_MACHINE = {
    "x86_64": 62,
    "aarch64": 183,
    "armv7l": 40,
    "i686": 3,
    "ppc64": 21,
    "ppc64le": 21,
    "s390x": 22,
    "riscv64": 243,
    "loongarch64": 258,
}

PE_MACHINE = {
    "x86": 0x14C,
    "x86_64": 0x8664,
    "aarch64": 0xAA64,
}

MACHO_CPU_TYPE = {
    "x86_64": 0x01000007,
    "aarch64": 0x0100000C,
}


def wheel_tags(wheel: Path) -> set[str]:
    with zipfile.ZipFile(wheel) as archive:
        metadata_name = next(name for name in archive.namelist() if name.endswith(".dist-info/WHEEL"))
        metadata = archive.read(metadata_name).decode("utf-8")
    tags: set[str] = set()
    for line in metadata.splitlines():
        if line.startswith("Tag:"):
            tags.add(line.removeprefix("Tag:").strip())
    return tags


def elf_machine(data: bytes) -> int:
    if len(data) < 20 or not data.startswith(b"\x7fELF"):
        raise RuntimeError("file is not an ELF binary")
    endian = data[5]
    if endian == 1:
        return struct.unpack_from("<H", data, 18)[0]
    if endian == 2:
        return struct.unpack_from(">H", data, 18)[0]
    raise RuntimeError(f"invalid ELF byte order {endian}")


def pe_machine(data: bytes) -> int:
    if len(data) < 64 or not data.startswith(b"MZ"):
        raise RuntimeError("file is not a PE binary")
    pe_offset = struct.unpack_from("<I", data, 0x3C)[0]
    if len(data) < pe_offset + 6 or data[pe_offset : pe_offset + 4] != b"PE\0\0":
        raise RuntimeError("file has an invalid PE header")
    return struct.unpack_from("<H", data, pe_offset + 4)[0]


def macho_cpu_type(data: bytes) -> int:
    if len(data) < 8 or data[:4] not in {b"\xcf\xfa\xed\xfe", b"\xce\xfa\xed\xfe"}:
        raise RuntimeError("file is not a little-endian Mach-O binary")
    return struct.unpack_from("<I", data, 4)[0]


def require_member(archive: zipfile.ZipFile, prefix: str, suffix: str) -> str:
    names = [name for name in archive.namelist() if name.startswith(prefix) and name.endswith(suffix)]
    if len(names) != 1:
        matches = ", ".join(names) or "none"
        raise RuntimeError(f"expected one {prefix}*{suffix} member; found {matches}")
    return names[0]


def inspect_wheel(wheel: Path, spec: BuildSpec) -> None:
    tags = wheel_tags(wheel)
    expected = spec.expected_platform_tag
    if tags != {expected}:
        raise RuntimeError(f"wheel tags {sorted(tags)} do not match the expected {expected!r}")

    with zipfile.ZipFile(wheel) as archive:
        names = archive.namelist()
        for required in ("ivaldi/__init__.py", "ivaldi/__main__.py", "ivaldi/_ivaldi.py"):
            if required not in names:
                raise RuntimeError(f"wheel is missing {required}")
        if any(name.startswith("ivaldi/.tools/") for name in names):
            raise RuntimeError("wheel must not bundle local tool caches")
        extension_files = [name for name in names if name.startswith("ivaldi/_ivaldi.") and name != "ivaldi/_ivaldi.py"]
        if extension_files:
            raise RuntimeError(f"wheel unexpectedly contains CPython extension files: {extension_files}")
        library_directories = sorted({name.split("/", 1)[0] for name in names if "/" in name and name.split("/", 1)[0].endswith(".libs")})
        if library_directories:
            raise RuntimeError(f"wheel unexpectedly bundles target runtime libraries: {library_directories}")
        launcher_suffix = ".exe" if spec.target.os == "windows" else ""
        launcher = require_member(archive, "ivaldi/_bin/ivaldi-launcher", launcher_suffix)

        if spec.target.os == "linux":
            expected_machine = ELF_MACHINE.get(spec.target.architecture)
            if expected_machine is not None:
                machine = elf_machine(archive.read(launcher)[:64])
                if machine != expected_machine:
                    raise RuntimeError(f"{launcher} has ELF machine {machine}; expected {expected_machine} for {spec.target.architecture}")
        elif spec.target.os == "macos":
            expected_cpu_type = MACHO_CPU_TYPE.get(spec.target.architecture)
            if expected_cpu_type is not None:
                cpu_type = macho_cpu_type(archive.read(launcher)[:32])
                if cpu_type != expected_cpu_type:
                    raise RuntimeError(f"{launcher} has Mach-O CPU type 0x{cpu_type:x}; expected 0x{expected_cpu_type:x} for {spec.target.architecture}")
        elif spec.target.os == "windows":
            expected_machine = PE_MACHINE.get(spec.target.architecture)
            if expected_machine is not None:
                machine = pe_machine(archive.read(launcher)[:4096])
                if machine != expected_machine:
                    raise RuntimeError(f"{launcher} has PE machine 0x{machine:x}; expected 0x{expected_machine:x} for {spec.target.architecture}")


def native_python(venv: Path) -> Path:
    if os.name == "nt":
        return venv / "Scripts" / "python.exe"
    return venv / "bin" / "python"


def install_wheel_venv(uv: str, venv: Path, python_tag: str, wheel: Path, env: dict[str, str]) -> Path:
    subprocess.run([uv, "python", "install", python_tag], env=env, check=True)
    subprocess.run(
        [
            uv,
            "venv",
            "--clear",
            str(venv),
            "--python",
            python_tag,
            "--python-preference",
            "only-managed",
        ],
        env=env,
        check=True,
    )
    python = native_python(venv)
    subprocess.run([uv, "pip", "install", "--python", str(python), str(wheel)], env=env, check=True)
    return python


def smoke_native(wheel: Path, spec: BuildSpec) -> None:
    uv = shutil.which("uv")
    if uv is None:
        raise RuntimeError("uv was not found; install uv to run native smoke tests")
    env = os.environ.copy()
    if spec.target.os == "windows" and spec.target.architecture == "x86":
        env["UV_PYTHON_ARCH"] = "x86"
    elif spec.target.os == "macos" and spec.target.architecture == "x86_64" and platform.machine().lower() == "arm64":
        # Build the macOS wheel set on the arm64 runner, then run the x86_64
        # wheel with an x86_64 managed Python under Rosetta 2.
        env["UV_PYTHON_ARCH"] = "x86_64"

    venv = BUILD_DIR / "work" / f"{spec.safe_name}-smoke"
    python = install_wheel_venv(uv, venv, "python3.11", wheel, env)
    env.pop("PYTHONPATH", None)
    subprocess.run(
        [str(python), "-c", "import ivaldi; assert ivaldi.version()"],
        env=env,
        cwd=venv,
        check=True,
    )
    subprocess.run(
        [
            str(python),
            str(ROOT / "scripts" / "check_clean_install.py"),
            str(wheel),
        ],
        env=env,
        cwd=venv,
        check=True,
    )

    free_threaded_venv = BUILD_DIR / "work" / f"{spec.safe_name}-smoke-freethreaded"
    free_threaded_python = install_wheel_venv(uv, free_threaded_venv, "python3.15t", wheel, env)
    subprocess.run(
        [
            str(free_threaded_python),
            "-c",
            'import sysconfig; assert sysconfig.get_config_var("Py_GIL_DISABLED"); import ivaldi; assert ivaldi.version()',
        ],
        env=env,
        cwd=free_threaded_venv,
        check=True,
    )


def smoke_container(wheel: Path, spec: BuildSpec) -> None:
    target = spec.target
    if target.build != "cross":
        raise RuntimeError("Docker smoke tests are currently implemented for container targets only")
    if not target.container_image:
        raise RuntimeError(f"target {target.id} has no container_image")

    image = f"ivaldi-cross:{target.id}"
    wheel_directory = wheel.parent
    script = f"""
set -euxo pipefail
PY=/opt/python/cp311-cp311/bin/python
rm -rf /tmp/ivaldi-smoke
"$PY" -m venv /tmp/ivaldi-smoke
/tmp/ivaldi-smoke/bin/python -m pip install --no-deps "/wheels/{wheel.name}"
/tmp/ivaldi-smoke/bin/python -c 'import ivaldi; assert ivaldi.version()'
/tmp/ivaldi-smoke/bin/python /project/scripts/check_clean_install.py "/wheels/{wheel.name}"
FT=/opt/python/cp315-cp315t/bin/python
rm -rf /tmp/ivaldi-ft
"$FT" -m pip install --no-deps --target /tmp/ivaldi-ft "/wheels/{wheel.name}"
PYTHONPATH=/tmp/ivaldi-ft "$FT" -c 'import sysconfig; assert sysconfig.get_config_var("Py_GIL_DISABLED"); import ivaldi; assert ivaldi.version()'
"""

    subprocess.run(
        [
            "docker",
            "run",
            "--rm",
            "--platform",
            target.docker_platform,
            "--volume",
            f"{ROOT}:/project:ro",
            "--volume",
            f"{wheel_directory}:/wheels",
            image,
            "bash",
            "-c",
            script,
        ],
        check=True,
    )


def discover_wheels(directory: Path, manifest: Manifest) -> list[tuple[Path, BuildSpec]]:
    wheels = sorted(directory.rglob("*.whl"))
    if not wheels:
        raise RuntimeError(f"no wheels found in {directory}")
    specs = list(manifest.specs_for())
    discovered: list[tuple[Path, BuildSpec]] = []
    for wheel in wheels:
        matches = [spec for spec in specs if wheel.name.endswith(f"-{spec.expected_platform_tag}.whl")]
        if len(matches) != 1:
            raise RuntimeError(f"could not match wheel {wheel.name} to exactly one target in targets.toml")
        discovered.append((wheel.resolve(), matches[0]))
    return discovered


def verify_wheel(wheel: Path, spec: BuildSpec, *, smoke: bool) -> None:
    inspect_wheel(wheel, spec)
    print(f"Wheel tags, contents, and binary architecture are correct for {spec.id}")

    if smoke:
        if spec.target.build == "cross":
            smoke_container(wheel, spec)
            print(f"Target smoke test passed for {spec.id}")
        elif spec.target.os == host_os():
            smoke_native(wheel, spec)
            print(f"Target smoke test passed for {spec.id}")
        else:
            print(f"Skipping smoke test for {spec.id}: {spec.target.os} wheel cannot run on {host_os()}")


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--wheel")
    parser.add_argument("--wheel-dir")
    parser.add_argument("--target-id")
    parser.add_argument("--smoke", action="store_true")
    args = parser.parse_args()
    if bool(args.wheel) == bool(args.wheel_dir):
        parser.error("specify exactly one of --wheel or --wheel-dir")
    if args.wheel and not args.target_id:
        parser.error("--target-id is required with --wheel")
    if args.wheel_dir and args.target_id:
        parser.error("--target-id cannot be used with --wheel-dir")
    return args


def main() -> int:
    args = parse_args()
    manifest = Manifest.load(ROOT / "targets.toml")

    if args.wheel_dir:
        wheels = discover_wheels(Path(args.wheel_dir), manifest)
    else:
        target = manifest.target(args.target_id)
        wheels = [(Path(args.wheel).resolve(), BuildSpec(target=target))]

    for wheel, spec in wheels:
        verify_wheel(wheel, spec, smoke=args.smoke)

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
