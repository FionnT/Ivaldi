import gzip
import hashlib
import importlib
import json
import logging
import os
import platform
import shutil
import stat
import struct
import subprocess
import tarfile
import tempfile
import tomllib
from email.parser import BytesParser
from pathlib import Path
from zipfile import ZipFile

from build import ProjectBuilder
from build.env import DefaultIsolatedEnv

from ivaldi.shared.uv import install_uv
from ivaldi.types.enums import IVALDI
from ivaldi.types.settings import Directories, Settings, require

logger = logging.getLogger(__name__)
_ORIGINAL_PROJECT_BUILDER = ProjectBuilder
_ORIGINAL_ISOLATED_ENV = DefaultIsolatedEnv

try:
    _rust_core = importlib.import_module("ivaldi._ivaldi")
except ImportError:
    _rust_core = None


def prepare_build(settings: Settings):
    """Create clean source and payload directories for a reproducible build."""
    stage = require(settings.dirs.stage, "dirs.stage")
    if _rust_core is not None:
        _rust_core.prepare_build(str(settings.dirs.project), str(stage), str(settings.dirs.dist))
        return
    for directory in (stage, settings.dirs.dist):
        if directory.exists():
            shutil.rmtree(directory)
        directory.mkdir(parents=True)
    (stage / ".gitkeep").touch()

    config = settings.dirs.project / "ivaldi.toml"
    shutil.copy2(config, settings.dirs.dist / config.name)


def build_project_wheel(settings: Settings) -> Path:
    if (
        _rust_core is not None
        and ProjectBuilder is _ORIGINAL_PROJECT_BUILDER
        and DefaultIsolatedEnv is _ORIGINAL_ISOLATED_ENV
    ):
        stage = require(settings.dirs.stage, "dirs.stage")
        uv = get_or_build_uv(settings)
        wheel_name = str(_rust_core.build_project_wheel(str(uv), str(stage), str(settings.dirs.dist)))
        return settings.dirs.dist / wheel_name
    with DefaultIsolatedEnv() as env:
        builder = ProjectBuilder.from_isolated_env(env, require(settings.dirs.stage, "dirs.stage"))
        env.install(builder.build_system_requires)
        env.install(builder.get_requires_for_build(distribution="wheel"))
        wheel = builder.build(distribution="wheel", output_directory=settings.dirs.dist)

    wheel = Path(wheel)
    (settings.dirs.dist / IVALDI.WHEEL_MANIFEST).write_text(wheel.name, encoding="utf-8")
    return wheel


def get_configured_extras(settings: Settings) -> list[str]:
    if not settings.app.build.all_extras:
        return []
    stage = require(settings.dirs.stage, "dirs.stage")
    if _rust_core is not None:
        return list(_rust_core.configured_extras(str(stage), True))
    with open(stage / "pyproject.toml", "rb") as file:
        project = tomllib.load(file).get("project", {})
    return sorted(project.get("optional-dependencies", {}))


def get_or_build_uv(settings: Settings) -> Path:
    available_uv = shutil.which("uv")
    if available_uv:
        return Path(available_uv)

    tools = settings.dirs.dist.parent / ".tools" / settings.uv.version
    executable = tools / "bin" / ("uv.exe" if platform.system() == "Windows" else "uv")
    if executable.is_file():
        return executable

    local_settings = Settings(dirs=Directories(project=settings.dirs.project, dist=settings.dirs.dist), uv=settings.uv)
    local_settings.dirs.app = tools
    local_settings.dirs.bin = tools / "bin"
    local_settings.dirs.bin.mkdir(parents=True, exist_ok=True)
    install_uv(local_settings)
    return local_settings.bin.uv


def build_all_wheels(settings: Settings, wheel_location: Path | None = None):
    """Download wheels for every runtime dependency into the embedded payload."""
    uv = get_or_build_uv(settings)

    if wheel_location is None:
        manifest = settings.dirs.dist / IVALDI.WHEEL_MANIFEST
        if not manifest.is_file():
            raise FileNotFoundError("The application wheel must be built before its dependencies")
        wheel_location = settings.dirs.dist / manifest.read_text(encoding="utf-8").strip()

    extras = get_configured_extras(settings)
    requirement = str(wheel_location.resolve())
    if extras:
        requirement += f"[{','.join(extras)}]"

    if _rust_core is not None:
        command = _rust_core.dependency_wheel_command(
            str(uv.resolve()),
            list(settings.uv.build_args or []),
            list(settings.uvx.build_args or []),
            requirement,
            str(settings.dirs.dist.resolve()),
        )
    else:
        command = [
            str(uv.resolve()),
            *(settings.uv.build_args or []),
            "tool",
            "run",
            *(settings.uvx.build_args or []),
            "--from",
            "pip",
            "pip",
            "wheel",
            requirement,
            "--wheel-dir",
            str(settings.dirs.dist.resolve()),
        ]
    subprocess.run(command, shell=False, check=True, cwd=settings.dirs.project)


def get_executable_name(settings: Settings) -> str:
    if _rust_core is not None:
        return str(_rust_core.executable_name(settings.platform.alias, settings.platform.name, settings.dirs.project.name, platform.system() == "Windows"))
    name = settings.platform.alias or settings.platform.name or settings.dirs.project.name
    if platform.system() == "Windows" and not name.lower().endswith(".exe"):
        name += ".exe"
    return name


def get_project_version(settings: Settings) -> str:
    """Resolve the wrapped project's version, with app.version as fallback."""
    if _rust_core is not None:
        version, used_fallback = _rust_core.project_version(
            str(settings.dirs.project),
            str(settings.dirs.dist),
            str(settings.app.version),
        )
        version = str(version)
        if used_fallback and version == "0.0.1":
            logger.warning("No application version metadata found; using the implicit fallback version 0.0.1")
        return version

    pyproject = settings.dirs.project / "pyproject.toml"
    if pyproject.is_file():
        with open(pyproject, "rb") as file:
            config = tomllib.load(file)
        version = config.get("project", {}).get("version")
        if version is None:
            version = config.get("tool", {}).get("poetry", {}).get("version")
        if version is not None:
            return str(version)

    manifest = settings.dirs.dist / IVALDI.WHEEL_MANIFEST
    if manifest.is_file():
        wheel = settings.dirs.dist / manifest.read_text(encoding="utf-8").strip()
        if wheel.is_file():
            with ZipFile(wheel) as archive:
                metadata_files = [name for name in archive.namelist() if name.endswith(".dist-info/METADATA")]
                if len(metadata_files) == 1:
                    version = BytesParser().parsebytes(archive.read(metadata_files[0])).get("Version")
                    if version:
                        return version

    version = str(settings.app.version)
    if version == "0.0.1":
        logger.warning("No application version metadata found; using the implicit fallback version 0.0.1")
    return version


def get_nuitka_metadata_args(settings: Settings) -> list[str]:
    """Build Nuitka metadata and platform-specific icon arguments."""
    arguments = []
    for option, value in (
        ("company-name", settings.nuitka.company_name),
        ("product-name", settings.nuitka.product_name),
        ("file-description", settings.nuitka.file_description),
    ):
        if value:
            arguments.append(f"--{option}={value}")

    if platform.system() == "Windows" and settings.nuitka.company_name:
        version = get_project_version(settings)
        version_parts = version.split(".")
        if not 1 <= len(version_parts) <= 4 or any(not part.isdigit() or int(part) > 65535 for part in version_parts):
            raise ValueError("The application version must contain one to four numbers between 0 and 65535 for Windows builds")
        arguments.extend((f"--file-version={version}", f"--product-version={version}"))

    if settings.nuitka.icon:
        icon = Path(settings.nuitka.icon)
        if not icon.is_absolute():
            icon = settings.dirs.project / icon
        icon = icon.resolve()
        if not icon.is_file():
            raise FileNotFoundError(f"Could not find the configured Nuitka icon: {icon}")
        icon_option = {
            "Darwin": "macos-app-icon",
            "Windows": "windows-icon-from-ico",
            "Linux": "linux-icon",
        }.get(platform.system())
        if icon_option is None:
            raise RuntimeError(f"Nuitka icons are not supported on {platform.system()}")
        arguments.append(f"--{icon_option}={icon}")

    return arguments


PAYLOAD_MAGIC = b"IVALDI-PAYLOAD01"
PAYLOAD_FOOTER_LEN = 8 + 32 + 16


def find_launcher_host() -> Path:
    """Locate the prebuilt Rust launcher host bundled with Ivaldi or built in the workspace."""
    configured = os.environ.get("IVALDI_LAUNCHER_HOST")
    if configured:
        host = Path(configured).expanduser().resolve()
        if not host.is_file():
            raise FileNotFoundError(f"Configured launcher host does not exist: {host}")
        return host

    executable = "ivaldi-launcher.exe" if platform.system() == "Windows" else "ivaldi-launcher"
    candidates = [
        Path(__file__).resolve().parents[1] / "_bin" / executable,
        Path(__file__).resolve().parents[2] / "target" / "release" / executable,
        Path(__file__).resolve().parents[2] / "target" / "debug" / executable,
    ]
    for candidate in candidates:
        if candidate.is_file():
            return candidate

    workspace = Path(__file__).resolve().parents[2]
    if (workspace / "Cargo.toml").is_file():
        logger.info("Building Ivaldi launcher host with cargo")
        subprocess.run(["cargo", "build", "--release", "-p", "ivaldi-launcher"], cwd=workspace, check=True)
        candidate = workspace / "target" / "release" / executable
        if candidate.is_file():
            return candidate

    raise FileNotFoundError("Could not find the Ivaldi launcher host. Build it with `cargo build --release` or install a packaged Ivaldi wheel.")


def collect_native_metadata(settings: Settings) -> dict[str, object]:
    """Collect legacy [nuitka] settings into native launcher metadata."""
    nuitka = settings.nuitka
    metadata: dict[str, object] = {}
    if nuitka.company_name:
        metadata["company_name"] = nuitka.company_name
    if nuitka.product_name:
        metadata["product_name"] = nuitka.product_name
    if nuitka.file_description:
        metadata["file_description"] = nuitka.file_description
    if nuitka.icon:
        icon = Path(nuitka.icon)
        if not icon.is_absolute():
            icon = settings.dirs.project / icon
        metadata["icon"] = str(icon.resolve())
    if hasattr(settings, "app") and getattr(settings.app, "version", None):
        metadata["version"] = get_project_version(settings)
    return metadata


def create_payload_archive(dist: Path, metadata: dict[str, object] | None = None) -> bytes:
    """Create a deterministic gzip-compressed tar archive of the dist directory."""
    with tempfile.SpooledTemporaryFile() as buffer:
        with (
            gzip.GzipFile(filename="", mode="wb", fileobj=buffer, mtime=0) as compressed,
            tarfile.open(fileobj=compressed, mode="w") as archive,
        ):
            entries = sorted(dist.rglob("*"), key=lambda item: item.relative_to(dist).as_posix())
            for entry in entries:
                relative = entry.relative_to(dist)
                arcname = Path("dist") / relative
                info = archive.gettarinfo(str(entry), arcname=arcname.as_posix())
                if entry.is_file():
                    info.uid = 0
                    info.gid = 0
                    info.uname = ""
                    info.gname = ""
                    info.mtime = 0
                    with open(entry, "rb") as file:
                        archive.addfile(info, file)
                else:
                    archive.addfile(info)
            if metadata:
                import io
                import json

                data = json.dumps(metadata, sort_keys=True).encode("utf-8")
                info = tarfile.TarInfo("dist/.ivaldi-metadata.json")
                info.size = len(data)
                info.mode = 0o644
                info.mtime = 0
                archive.addfile(info, io.BytesIO(data))
        buffer.seek(0)
        return buffer.read()


def validate_nuitka_settings(settings: Settings) -> None:
    """Validate legacy [nuitka] settings for native launcher metadata handling."""
    # Reuse the existing validation (icon existence/platform and Windows version rules).
    get_nuitka_metadata_args(settings)
    supported_flags = {
        "--nofollow-import-to=*.tests",
        "--nofollow-import-to=tests",
        "--nofollow-import-to=*.benchmarks",
        "--nofollow-import-to=_decimal",
        "--onefile-no-compression",
        "--remove-output",
        "--assume-yes-for-downloads",
        "--no-prefer-source-code",
        "--static-libpython=no",
    }
    unsupported = [flag for flag in (settings.nuitka.build_args or []) if flag not in supported_flags]
    if unsupported:
        raise ValueError(
            "Unsupported native launcher build_args: "
            + ", ".join(unsupported)
            + ". Native Ivaldi supports launcher metadata and icon settings directly; remove Nuitka-specific flags."
        )


def build_executable(location: Path, settings: Settings) -> Path:
    """Assemble the native Rust launcher host with the embedded installation payload."""
    del location
    output_dir = require(settings.dirs.output, "dirs.output")
    output_dir.mkdir(exist_ok=True, parents=True)
    output_name = get_executable_name(settings)
    validate_nuitka_settings(settings)

    host = find_launcher_host()
    output = output_dir / output_name
    metadata = collect_native_metadata(settings)
    if _rust_core is not None:
        _rust_core.assemble_launcher(str(host), str(settings.dirs.dist), str(output), json.dumps(metadata, sort_keys=True))
        logger.info("Assembled native Ivaldi launcher with Rust core: %s", output)
        return output

    payload = create_payload_archive(settings.dirs.dist, metadata)
    digest = hashlib.sha256(payload).digest()
    footer = struct.pack("<Q", len(payload)) + digest + PAYLOAD_MAGIC

    temporary = output.with_name(f".{output.name}.tmp")
    with open(host, "rb") as source, open(temporary, "wb") as target:
        shutil.copyfileobj(source, target)
        target.write(payload)
        target.write(footer)
    if os.name != "nt":
        temporary.chmod(temporary.stat().st_mode | stat.S_IXUSR | stat.S_IXGRP | stat.S_IXOTH)
    temporary.replace(output)
    logger.info("Assembled native Ivaldi launcher: %s", output)
    return output
