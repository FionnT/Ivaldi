"""Pure-Python bridge to the native Ivaldi CLI binary."""

from __future__ import annotations

import json
import os
import subprocess
import sys
import tempfile
from pathlib import Path
from typing import Any

USAGE = "Usage: ivaldi {build,install,run} [args ...]"

_PACKAGE_DIR = Path(__file__).parent
_BINARY_NAME = "ivaldi-launcher.exe" if os.name == "nt" else "ivaldi-launcher"


def _binary() -> Path:
    """Locate the native Ivaldi binary for this package or source checkout."""

    configured = os.environ.get("IVALDI_LAUNCHER_BIN")
    if configured:
        path = Path(configured)
        if path.is_file():
            return path
        raise RuntimeError(f"Configured Ivaldi binary does not exist: {path}")
    candidates = [
        _PACKAGE_DIR / "_bin" / _BINARY_NAME,
        _PACKAGE_DIR.parent / "target" / "release" / _BINARY_NAME,
        _PACKAGE_DIR.parent / "target" / "debug" / _BINARY_NAME,
    ]
    for path in candidates:
        if path.is_file():
            return path
    raise RuntimeError("Could not find the Ivaldi launcher binary; build it with `cargo build --release` or install a packaged Ivaldi wheel.")


def _environment(error_file: Path | None = None) -> dict[str, str]:
    """Build the subprocess environment for a native CLI invocation."""

    environment = os.environ.copy()
    environment["IVALDI_PACKAGE_LOCATION"] = str(_PACKAGE_DIR)
    if error_file is not None:
        environment["IVALDI_CLI_ERROR_FILE"] = str(error_file)
    return environment


def _api(function: str, *args: Any) -> Any:
    """Invoke a JSON-backed helper in the native binary and return its result."""

    completed = subprocess.run(
        [str(_binary()), "__api", function],
        input=json.dumps(list(args)),
        text=True,
        capture_output=True,
        env=_environment(),
        check=False,
    )
    try:
        response = json.loads(completed.stdout)
    except json.JSONDecodeError as error:
        detail = completed.stderr.strip() or completed.stdout.strip() or "no output"
        raise RuntimeError(f"Ivaldi API call {function!r} failed: {detail}") from error
    if not response.get("ok"):
        raise ValueError(response.get("error", "Ivaldi API call failed"))
    return response.get("result")


def _run_command(args: list[str], *, raise_on_nonzero: bool = False) -> int:
    """Run a native CLI command, inheriting stdio and forwarding captured error messages."""

    with tempfile.NamedTemporaryFile(prefix="ivaldi-cli-", delete=False) as handle:
        error_path = Path(handle.name)
    try:
        completed = subprocess.run(
            [str(_binary()), *args],
            env=_environment(error_path),
            check=False,
        )
        error_message = error_path.read_text(encoding="utf-8").strip() if error_path.exists() else ""
        if error_message:
            raise RuntimeError(error_message)
        if raise_on_nonzero and completed.returncode != 0:
            raise RuntimeError(f"Ivaldi command failed with exit code {completed.returncode}")
        return completed.returncode
    finally:
        error_path.unlink(missing_ok=True)


def main(args: list[str] | None = None) -> int:
    """Run the `ivaldi` command-line dispatcher and return its exit code."""

    arguments = list(sys.argv[1:] if args is None else args)
    if not arguments or arguments[0] in {"-h", "--help"}:
        print(USAGE)
        return 0
    command = arguments[0]
    command_args = arguments[1:]
    if command == "run":
        return _run_command(["run", *command_args])
    if command_args:
        raise SystemExit(f"{command} does not accept arguments\n{USAGE}")
    if command == "--version":
        print(version())
        return 0
    if command == "build":
        _run_command(["build"], raise_on_nonzero=True)
        return 0
    if command == "install":
        _run_command(["install"], raise_on_nonzero=True)
        return 0
    raise SystemExit(f"Unknown command: {command}\n{USAGE}")


def build() -> None:
    """Build the launcher for the project in the current directory."""

    _run_command(["build"], raise_on_nonzero=True)


def install() -> None:
    """Install the current project's runtime."""

    _run_command(["install"], raise_on_nonzero=True)


def run() -> int:
    """Run the current project with arguments from `sys.argv[1:]`."""

    return _run_command(["run", *sys.argv[1:]])


def application(args: list[str] | None = None, executable: Any = None) -> int:
    """Run the bundled application or installer and return its exit code."""

    arguments = list(sys.argv[1:] if args is None else args)
    command = ["__application"]
    if executable is not None:
        command.extend(["--executable", os.fspath(executable)])
    command.extend(["--", *arguments])
    return _run_command(command)


def assemble_launcher(host: str, dist: str, output: str, metadata_json: str | None = None) -> None:
    """Assemble a launcher from a host binary and payload directory."""

    _api("assemble_launcher", host, dist, output, metadata_json)


def validate_location(location: str) -> None:
    """Validate an application installation location."""

    _api("validate_location", location)


def load_config_dict(path: str) -> dict[str, Any]:
    """Load and validate an `ivaldi.toml` file into a dictionary."""

    return _api("load_config_dict", path)


def platform_paths(config_path: str) -> dict[str, Any]:
    """Resolve platform installation directories for a configuration file."""

    return _api("platform_paths", config_path)


def is_installed(config_path: str, bundled_dist: str) -> bool:
    """Report whether the runtime for a configuration is installed."""

    return bool(_api("is_installed", config_path, bundled_dist))


def install_runtime(config_path: str, bundled_dist: str, executable: str | None = None) -> None:
    """Install the runtime for a configuration and bundled dist directory."""

    _api("install_runtime", config_path, bundled_dist, executable)


def uninstall(config_path: str) -> None:
    """Uninstall the runtime for a configuration."""

    _api("uninstall", config_path)


def project_version(project: str, dist: str, fallback: str) -> tuple[str, bool]:
    """Resolve the project version and whether the fallback was used."""

    version, used_fallback = _api("project_version", project, dist, fallback)
    return str(version), bool(used_fallback)


def collect_files(project: str, include: list[str], exclude: list[str]) -> list[str]:
    """Collect project-relative files matching include and exclude globs."""

    return list(_api("collect_files", project, include, exclude))


def prepare_build(project: str, stage: str, dist: str) -> None:
    """Prepare a staged build and dist directory."""

    _api("prepare_build", project, stage, dist)


def build_project_wheel(uv: str, stage: str, dist: str) -> str:
    """Build a project wheel using uv and return its filename."""

    return str(_api("build_project_wheel", uv, stage, dist))


def configured_extras(stage: str, all_extras: bool) -> list[str]:
    """Return configured project extras for a staged build."""

    return list(_api("configured_extras", stage, all_extras))


def executable_name(alias: str | None, name: str | None, project_name: str, is_windows: bool) -> str:
    """Derive the launcher executable name."""

    return str(_api("executable_name", alias, name, project_name, is_windows))


def dependency_wheel_command(
    uv: str,
    uv_build_args: list[str],
    uvx_build_args: list[str],
    requirement: str,
    dist: str,
    python_version: str | None = None,
) -> list[str]:
    """Build the command that collects a dependency wheel."""

    return list(_api("dependency_wheel_command", uv, uv_build_args, uvx_build_args, requirement, dist, python_version))


def wheel_requirement(wheel: str, all_extras: bool) -> str:
    """Build a requirement string for a wheel."""

    return str(_api("wheel_requirement", wheel, all_extras))


def format_toml_value(json_value: str) -> str:
    """Format a JSON scalar or array as a TOML value."""

    return str(_api("format_toml_value", json_value))


def format_toml_key(key: str) -> str:
    """Format a key as a TOML key."""

    return str(_api("format_toml_key", key))


def platform_directories_json(system: str, home: str, location: str, env: dict[str, str]) -> str:
    """Return platform installation directories as a JSON string."""

    return str(_api("platform_directories_json", system, home, location, env))


def check_application_location_rs(location: str) -> None:
    """Validate an application location using the Rust settings rules."""

    _api("check_application_location_rs", location)


def is_installed_paths_rs(app: str, dist: str) -> bool:
    """Report whether an install marker matches a bundled wheel manifest."""

    return bool(_api("is_installed_paths_rs", app, dist))


def parse_settings_json_rs(config_path: str, system: str) -> str:
    """Parse and validate settings for a platform, returning JSON."""

    return str(_api("parse_settings_json_rs", config_path, system))


def write_ivaldi_config_json_rs(json_config: str, destination: str, schema_url: str) -> None:
    """Write a JSON configuration as an `ivaldi.toml` file."""

    _api("write_ivaldi_config_json_rs", json_config, destination, schema_url)


def extract_pyproject_config_json_rs(pyproject: str, destination: str, schema_url: str) -> bool:
    """Extract `[tool.ivaldi]` from a pyproject file and write it as `ivaldi.toml`."""

    return bool(_api("extract_pyproject_config_json_rs", pyproject, destination, schema_url))


def version() -> str:
    """Return the native Ivaldi version."""

    return str(_api("version"))
