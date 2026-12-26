import importlib
import importlib.metadata
import os
import subprocess
import sys
from pathlib import Path
from typing import Any

from ivaldi.shared.settings import load_runtime_directories, load_settings
from ivaldi.types.enums import IVALDI, Mode
from ivaldi.types.settings import Settings, require


def entrypoint_command(entrypoint: str, python: Path, args: list[str]) -> list[str]:
    if ":" not in entrypoint:
        return [entrypoint, *args]

    module_name, callable_name = entrypoint.split(":", 1)
    return [str(python.absolute()), "-c", IVALDI.ENTRYPOINT_RUNNER, module_name, callable_name, *args]


def resolve_entrypoint(entrypoint: str) -> tuple[Any, str]:
    """Resolve a module:callable or installed console_scripts entrypoint."""
    if ":" in entrypoint:
        module_name, callable_name = entrypoint.split(":", 1)
        argv0 = module_name
        target = importlib.import_module(module_name)
        for attribute in callable_name.split("."):
            target = getattr(target, attribute)
        return target, argv0

    matches = [ep for ep in importlib.metadata.entry_points(group="console_scripts") if ep.name == entrypoint]
    if not matches:
        raise SystemExit(f"Could not resolve console script entrypoint: {entrypoint}")
    if len(matches) > 1:
        raise SystemExit(f"Ambiguous console script entrypoint: {entrypoint}")
    selected = matches[0]
    target = importlib.import_module(selected.module)
    for attribute in selected.attr.split("."):
        target = getattr(target, attribute)
    return target, entrypoint


def run_executor(settings: Settings, args: list[str]) -> int:
    version = require(settings.python.version, "python.version")
    major_minor = ".".join(str(version).split(".")[:2])
    if os.name == "nt":
        site_packages = settings.dirs.venv / "Lib" / "site-packages"
    else:
        site_packages = settings.dirs.venv / "lib" / f"python{major_minor}" / "site-packages"
    if str(site_packages) not in sys.path:
        sys.path.append(str(site_packages))
    os.chdir(settings.dirs.app)
    if str(settings.dirs.app) not in sys.path:
        sys.path.insert(0, str(settings.dirs.app))
    target, argv0 = resolve_entrypoint(require(settings.app.entrypoint, "app.entrypoint"))
    sys.argv = [argv0, *args]
    try:
        result = target()
    except SystemExit as error:
        code = error.code
        if code is None:
            return 0
        if isinstance(code, int):
            return code
        print(code, file=sys.stderr)
        return 1
    if result is None:
        return 0
    if isinstance(result, int):
        return result
    print(result, file=sys.stderr)
    return 1


def run(location: Path, args: list[str] | None = None) -> int:
    settings = load_settings(location=location, build=False)
    settings = load_runtime_directories(settings)
    forwarded_args = sys.argv[1:] if args is None else args

    if getattr(settings, "mode", Mode.PROXY) == Mode.EXECUTOR:
        return run_executor(settings, forwarded_args)

    command = [
        str(settings.bin.uv.resolve()),
        "run",
        "--no-project",
        "--python",
        str(settings.bin.python.absolute()),
        "--no-python-downloads",
        "--no-config",
        "--cache-dir",
        str(settings.dirs.uv.resolve()),
        "--",
        *entrypoint_command(require(settings.app.entrypoint, "app.entrypoint"), settings.bin.python, forwarded_args),
    ]
    result = subprocess.run(command, shell=False, check=False, cwd=settings.dirs.app)
    return result.returncode
