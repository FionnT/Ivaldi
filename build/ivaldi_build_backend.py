"""PEP 517 build backend for Ivaldi.

Metadata, sdist, and editable builds delegate to poetry-core. Regular wheels
are built with the native launcher/CLI binary compiled for the current host and
tagged with the corresponding platform tag.
"""

from __future__ import annotations

from pathlib import Path
from typing import Any

from poetry.core.masonry import api as poetry_api

from host_build import build_host_launcher, host_wheel_platform
from manifest import Manifest
from wheel_builder import build_wheel as build_platform_wheel


def get_requires_for_build_wheel(config_settings: dict[str, Any] | None = None) -> list[str]:
    return poetry_api.get_requires_for_build_wheel(config_settings)


def get_requires_for_build_sdist(config_settings: dict[str, Any] | None = None) -> list[str]:
    return poetry_api.get_requires_for_build_sdist(config_settings)


def get_requires_for_build_editable(config_settings: dict[str, Any] | None = None) -> list[str]:
    return poetry_api.get_requires_for_build_editable(config_settings)


def prepare_metadata_for_build_wheel(metadata_directory: str, config_settings: dict[str, Any] | None = None) -> str:
    return poetry_api.prepare_metadata_for_build_wheel(metadata_directory, config_settings)


def prepare_metadata_for_build_editable(metadata_directory: str, config_settings: dict[str, Any] | None = None) -> str:
    return poetry_api.prepare_metadata_for_build_editable(metadata_directory, config_settings)


def build_sdist(sdist_directory: str, config_settings: dict[str, Any] | None = None) -> str:
    return poetry_api.build_sdist(sdist_directory, config_settings)


def build_editable(
    wheel_directory: str,
    config_settings: dict[str, Any] | None = None,
    metadata_directory: str | None = None,
) -> str:
    return poetry_api.build_editable(wheel_directory, config_settings, metadata_directory)


def build_wheel(
    wheel_directory: str,
    config_settings: dict[str, Any] | None = None,
    metadata_directory: str | None = None,
) -> str:
    root = Path.cwd()
    manifest = Manifest.load(root / "targets.toml")
    platform_tag = host_wheel_platform(manifest)
    binary = build_host_launcher(root)
    wheel = build_platform_wheel(root, binary, platform_tag, Path(wheel_directory))
    return wheel.name
