#!/usr/bin/env python3
"""Verify an installed platform wheel can build and run a demo application without Rust or uv on PATH."""

from __future__ import annotations

import os
import subprocess
import sys
import tempfile
from pathlib import Path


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
        (project / "ivaldi.toml").write_text(
            'mode = "executor"\n[app]\nentrypoint = "clean_demo:main"\ninclude = ["clean_demo/**/*"]\n'
            '[uv]\nversion = "0.12.3"\n[python]\nversion = "3.14.5"\n'
            '[darwin]\nlocation = "com.example.ivaldi-clean-install"\nalias = "clean-demo"\nadd_to_path = false\nadmin = false\n'
            '[linux]\nlocation = "ivaldi-clean-install"\nalias = "clean-demo"\nadd_to_path = false\nadmin = false\n'
            '[windows]\nlocation = "IvaldiCleanInstall"\nalias = "clean-demo"\nadd_to_path = false\nadmin = false\n',
            encoding="utf-8",
        )
        environment = os.environ.copy()
        environment["PATH"] = clean_path(venv)
        environment.pop("IVALDI_LAUNCHER_HOST", None)
        subprocess.run([str(venv_ivaldi), "build"], cwd=project, env=environment, check=True)
        launcher = project / "dist" / ("clean-demo.exe" if os.name == "nt" else "clean-demo")
        output = subprocess.check_output([str(launcher)], env=environment, text=True)
        print(output.strip())
        return 0


if __name__ == "__main__":
    raise SystemExit(main())
