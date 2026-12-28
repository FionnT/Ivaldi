#!/usr/bin/env python3
"""Smoke-test macOS process identity and Security.framework access for an executor-mode launcher."""

from __future__ import annotations

import platform
import subprocess
import sys
import tempfile
from pathlib import Path

DEMO_MAIN = r"""
import ctypes
import ctypes.util
import os
import sys


def _cf_string(corefoundation, value):
    create = corefoundation.CFStringCreateWithCString
    create.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_uint32]
    create.restype = ctypes.c_void_p
    return create(None, value.encode("utf-8"), 0x08000100)


def _read_cf_string(corefoundation, value):
    if not value:
        return ""
    buffer = ctypes.create_string_buffer(1024)
    get = corefoundation.CFStringGetCString
    get.argtypes = [ctypes.c_void_p, ctypes.c_char_p, ctypes.c_long, ctypes.c_uint32]
    get.restype = ctypes.c_bool
    if not get(value, buffer, len(buffer), 0x08000100):
        return ""
    return buffer.value.decode("utf-8", errors="replace")


def main():
    security = ctypes.CDLL("/System/Library/Frameworks/Security.framework/Security")
    corefoundation = ctypes.CDLL("/System/Library/Frameworks/CoreFoundation.framework/CoreFoundation")

    class_ = ctypes.c_void_p.in_dll(security, "kSecClass").value
    generic_password = ctypes.c_void_p.in_dll(security, "kSecClassGenericPassword").value
    service_key = ctypes.c_void_p.in_dll(security, "kSecAttrService").value
    keys = (ctypes.c_void_p * 2)(class_, service_key)
    values = (ctypes.c_void_p * 2)(generic_password, _cf_string(corefoundation, "com.example.ivaldi.keychain-smoke.missing"))
    callbacks = ctypes.c_void_p.in_dll(corefoundation, "kCFTypeDictionaryKeyCallBacks")
    value_callbacks = ctypes.c_void_p.in_dll(corefoundation, "kCFTypeDictionaryValueCallBacks")
    create_dict = corefoundation.CFDictionaryCreate
    create_dict.argtypes = [ctypes.c_void_p, ctypes.POINTER(ctypes.c_void_p), ctypes.POINTER(ctypes.c_void_p), ctypes.c_long, ctypes.c_void_p, ctypes.c_void_p]
    create_dict.restype = ctypes.c_void_p
    query = create_dict(None, keys, values, 2, ctypes.addressof(callbacks), ctypes.addressof(value_callbacks))

    copy_matching = security.SecItemCopyMatching
    copy_matching.argtypes = [ctypes.c_void_p, ctypes.POINTER(ctypes.c_void_p)]
    copy_matching.restype = ctypes.c_int32
    result = ctypes.c_void_p()
    status = copy_matching(query, ctypes.byref(result))

    create_task = security.SecTaskCreateFromSelf
    create_task.argtypes = [ctypes.c_void_p]
    create_task.restype = ctypes.c_void_p
    copy_identifier = security.SecTaskCopySigningIdentifier
    copy_identifier.argtypes = [ctypes.c_void_p, ctypes.POINTER(ctypes.c_void_p)]
    copy_identifier.restype = ctypes.c_void_p
    task = create_task(None)
    identifier = copy_identifier(task, None) if task else None

    print("process", sys.executable)
    print("pid", os.getpid())
    print("security_status", status)
    print("signing_identifier", _read_cf_string(corefoundation, identifier))
    return 0
"""


def host_target() -> str:
    machine = platform.machine().lower()
    mapping = {
        "arm64": "aarch64-apple-darwin",
        "x86_64": "x86_64-apple-darwin",
    }
    try:
        return mapping[machine]
    except KeyError:
        raise RuntimeError(f"Unsupported macOS host architecture: {machine}") from None


def main() -> int:
    if platform.system() != "Darwin":
        print("Skipping: macOS only")
        return 0
    target = host_target()
    with tempfile.TemporaryDirectory(prefix="ivaldi-keychain-") as temporary:
        project = Path(temporary) / "demo"
        package = project / "keychain_demo"
        package.mkdir(parents=True)
        (project / "pyproject.toml").write_text(
            '[build-system]\nrequires = ["setuptools"]\nbuild-backend = "setuptools.build_meta"\n[project]\nname = "keychain-demo"\nversion = "0.1.0"\n',
            encoding="utf-8",
        )
        (package / "__init__.py").write_text(DEMO_MAIN, encoding="utf-8")
        (project / "ivaldi.toml").write_text(
            '[app]\nmode = "executor"\nentrypoint = "keychain_demo:main"\ninclude = ["keychain_demo/**/*"]\n'
            '[uv]\nversion = "0.12.3"\n[python]\nversion = "3.14.5"\n'
            f'[darwin]\nlocation = "com.example.ivaldi-keychain-smoke"\nalias = "ivaldi-keychain-smoke"\nadd_to_path = false\nadmin = false\ntargets = ["{target}"]\n'
            '[linux]\nlocation = "ivaldi-keychain-smoke"\nalias = "ivaldi-keychain-smoke"\nadd_to_path = false\nadmin = false\n'
            '[windows]\nlocation = "IvaldiKeychainSmoke"\nalias = "ivaldi-keychain-smoke"\nadd_to_path = false\nadmin = false\n',
            encoding="utf-8",
        )
        subprocess.run([sys.executable, "-c", "import ivaldi; raise SystemExit(ivaldi.main(['build']))"], cwd=project, check=True)
        launcher = project / "dist" / target / f"ivaldi-keychain-smoke-{target}"
        output = subprocess.check_output([str(launcher)], text=True)
        print(output.strip())
        values = dict(line.split(" ", 1) for line in output.splitlines() if " " in line)
        if str(launcher.resolve()) not in values.get("process", ""):
            raise RuntimeError("executor process did not report the launcher executable")
        if values.get("security_status") != "-25300":
            raise RuntimeError(f"expected errSecItemNotFound (-25300), got {values.get('security_status')}")
        if not values.get("signing_identifier"):
            raise RuntimeError("launcher did not expose a code-signing identifier")
        return 0


if __name__ == "__main__":
    raise SystemExit(main())
