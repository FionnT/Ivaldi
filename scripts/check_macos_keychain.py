#!/usr/bin/env python3
"""Smoke-test macOS process identity for a launcher running in executor mode."""

from __future__ import annotations

import platform
import subprocess
import sys
import tempfile
from pathlib import Path


def main() -> int:
    if platform.system() != "Darwin":
        print("Skipping: macOS only")
        return 0
    with tempfile.TemporaryDirectory(prefix="ivaldi-keychain-") as temporary:
        project = Path(temporary) / "demo"
        package = project / "keychain_demo"
        package.mkdir(parents=True)
        (project / "pyproject.toml").write_text(
            '[build-system]\nrequires = ["setuptools"]\nbuild-backend = "setuptools.build_meta"\n[project]\nname = "keychain-demo"\nversion = "0.1.0"\n',
            encoding="utf-8",
        )
        (package / "__init__.py").write_text(
            "import ctypes\nimport ctypes.util\nimport os\nimport sys\n\n"
            "def main():\n"
            "    security = ctypes.CDLL(ctypes.util.find_library('Security'))\n"
            "    security.SecItemCopyMatching.argtypes = [ctypes.c_void_p, ctypes.POINTER(ctypes.c_void_p)]\n"
            "    security.SecItemCopyMatching.restype = ctypes.c_int32\n"
            "    # Query a non-existent generic password item: exercises the Security framework without modifying the keychain.\n"
            "    status = security.SecItemCopyMatching(None, None)\n"
            "    print('process', sys.executable)\n"
            "    print('pid', os.getpid())\n"
            "    print('security_status', status)\n"
            "    return 0\n",
            encoding="utf-8",
        )
        (project / "ivaldi.toml").write_text(
            'mode = "executor"\n[app]\nentrypoint = "keychain_demo:main"\ninclude = ["keychain_demo/**/*"]\n'
            '[uv]\nversion = "0.12.3"\n[python]\nversion = "3.14.5"\n'
            '[darwin]\nlocation = "com.example.ivaldi-keychain-smoke"\nalias = "ivaldi-keychain-smoke"\nadd_to_path = false\nadmin = false\n'
            '[linux]\nlocation = "ivaldi-keychain-smoke"\nalias = "ivaldi-keychain-smoke"\nadd_to_path = false\nadmin = false\n'
            '[windows]\nlocation = "IvaldiKeychainSmoke"\nalias = "ivaldi-keychain-smoke"\nadd_to_path = false\nadmin = false\n',
            encoding="utf-8",
        )
        subprocess.run([sys.executable, "-c", "import ivaldi; raise SystemExit(ivaldi.main(['build']))"], cwd=project, check=True)
        launcher = project / "dist" / "ivaldi-keychain-smoke"
        output = subprocess.check_output([str(launcher)], text=True)
        print(output.strip())
        executable_line = next(line for line in output.splitlines() if line.startswith("process "))
        if str(launcher.resolve()) not in executable_line:
            raise RuntimeError("executor process did not report the launcher executable")
        return 0


if __name__ == "__main__":
    raise SystemExit(main())
