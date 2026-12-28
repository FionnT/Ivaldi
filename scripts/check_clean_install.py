#!/usr/bin/env python3
"""Verify an installed platform wheel can build and run a demo application without Rust or uv on PATH."""

from __future__ import annotations

import os
import platform
import subprocess
import sys
import tempfile
from pathlib import Path


def _is_musl() -> bool:
    if platform.libc_ver()[0] == "musl":
        return True
    return any(Path("/lib").glob("ld-musl-*.so*"))


def host_target() -> str:
    system = platform.system()
    machine = platform.machine().lower()
    if system == "Darwin":
        mapping = {
            "arm64": "aarch64-apple-darwin",
            "x86_64": "x86_64-apple-darwin",
        }
    elif system == "Windows":
        if sys.maxsize <= 2**32:
            return "i686-pc-windows-msvc"
        mapping = {
            "amd64": "x86_64-pc-windows-msvc",
            "x86_64": "x86_64-pc-windows-msvc",
            "arm64": "aarch64-pc-windows-msvc",
            "x86": "i686-pc-windows-msvc",
            "i386": "i686-pc-windows-msvc",
            "i686": "i686-pc-windows-msvc",
        }
    elif system == "Linux":
        musl = _is_musl()
        mapping = {
            "x86_64": "x86_64-unknown-linux-musl" if musl else "x86_64-unknown-linux-gnu",
            "aarch64": "aarch64-unknown-linux-musl" if musl else "aarch64-unknown-linux-gnu",
            "armv7l": "armv7-unknown-linux-gnueabihf",
            "ppc64le": "powerpc64le-unknown-linux-gnu",
            "s390x": "s390x-unknown-linux-gnu",
            "riscv64": "riscv64gc-unknown-linux-gnu",
        }
    else:
        raise RuntimeError(f"Unsupported host platform: {system} ({machine})")
    try:
        return mapping[machine]
    except KeyError:
        raise RuntimeError(f"Unsupported host platform: {system} ({machine})") from None


def venv_paths(venv: Path) -> tuple[Path, Path]:
    if os.name == "nt":
        return venv / "Scripts" / "python.exe", venv / "Scripts" / "ivaldi.exe"
    return venv / "bin" / "python", venv / "bin" / "ivaldi"


def clean_path(venv: Path) -> str:
    if os.name == "nt":
        system_root = os.environ.get("SystemRoot", r"C:\Windows")
        parts = [
            str(venv / "Scripts"),
            str(Path(system_root) / "System32"),
            str(Path(system_root)),
            str(Path(system_root) / "System32" / "Wbem"),
        ]
        return os.pathsep.join(parts)
    return os.pathsep.join([str(venv / "bin"), "/usr/bin", "/bin", "/usr/sbin", "/sbin"])


def main() -> int:
    if len(sys.argv) != 2:
        raise SystemExit("Usage: check_clean_install.py <path-to-wheel>")
    wheel = Path(sys.argv[1]).resolve()
    if not wheel.is_file():
        raise FileNotFoundError(wheel)
    with tempfile.TemporaryDirectory(prefix="ivaldi-clean-install-") as temporary:
        root = Path(temporary)
        venv = root / "venv"
        subprocess.run([sys.executable, "-m", "venv", str(venv)], check=True)
        venv_python, venv_ivaldi = venv_paths(venv)
        subprocess.run([str(venv_python), "-m", "pip", "install", "--no-deps", str(wheel)], check=True)
        project = root / "demo"
        package = project / "clean_demo"
        package.mkdir(parents=True)
        (project / "pyproject.toml").write_text(
            '[build-system]\nrequires = ["setuptools"]\nbuild-backend = "setuptools.build_meta"\n[project]\nname = "clean-demo"\nversion = "0.1.0"\n',
            encoding="utf-8",
        )
        (package / "__init__.py").write_text(
            "import os\nimport sys\n\ndef main():\n    print('clean-install-ok', sys.executable, os.getpid())\n    return 0\n",
            encoding="utf-8",
        )
        target = host_target()
        sections = {
            "darwin": 'location = "com.example.ivaldi-clean-install"\nalias = "clean-demo"\nadd_to_path = false\nadmin = false\n',
            "linux": 'location = "ivaldi-clean-install"\nalias = "clean-demo"\nadd_to_path = false\nadmin = false\n',
            "windows": 'location = "IvaldiCleanInstall"\nalias = "clean-demo"\nadd_to_path = false\nadmin = false\n',
        }
        sections[platform.system().lower()] += f'targets = ["{target}"]\n'
        (project / "ivaldi.toml").write_text(
            '[app]\nmode = "executor"\nentrypoint = "clean_demo:main"\ninclude = ["clean_demo/**/*"]\n'
            '[uv]\nversion = "0.12.3"\n[python]\nversion = "3.14.5"\n'
            + "".join(f"[{name}]\n{body}" for name, body in sections.items()),
            encoding="utf-8",
        )
        environment = os.environ.copy()
        environment["PATH"] = clean_path(venv)
        environment.pop("IVALDI_LAUNCHER_HOST", None)
        subprocess.run([str(venv_ivaldi), "build"], cwd=project, env=environment, check=True)
        expected_name = f"clean-demo-{target}" + (".exe" if os.name == "nt" else "")
        launcher = project / "dist" / target / expected_name
        output = subprocess.check_output([str(launcher)], env=environment, text=True)
        print(output.strip())
        return 0


if __name__ == "__main__":
    raise SystemExit(main())
