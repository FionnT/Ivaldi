"""Shared loader and model for the Ivaldi wheel target manifest."""

from __future__ import annotations

import platform
import sys
import tomllib
from collections.abc import Iterator
from dataclasses import dataclass
from functools import cached_property
from pathlib import Path
from typing import Any


@dataclass(frozen=True)
class Target:
    """A platform target from targets.toml."""

    id: str
    os: str
    architecture: str
    environment: str
    rust_target: str
    wheel_platform: str
    build: str
    container_image: str | None

    @classmethod
    def from_dict(cls, raw: dict[str, Any]) -> Target:
        return cls(
            id=raw["id"],
            os=raw["os"],
            architecture=raw["architecture"],
            environment=raw["environment"],
            rust_target=raw["rust_target"],
            wheel_platform=raw["wheel_platform"],
            build=raw["build"],
            container_image=raw.get("container_image"),
        )

    @property
    def launcher_host_name(self) -> str:
        return "ivaldi-launcher.exe" if self.os == "windows" else "ivaldi-launcher"

    @cached_property
    def docker_platform(self) -> str:
        platforms = {
            "x86_64": "linux/amd64",
            "aarch64": "linux/arm64",
            "armv7l": "linux/arm/v7",
            "i686": "linux/386",
            "ppc64": "linux/ppc64",
            "ppc64le": "linux/ppc64le",
            "s390x": "linux/s390x",
            "riscv64": "linux/riscv64",
            "loongarch64": "linux/loong64",
        }
        if self.os != "linux" or self.architecture not in platforms:
            raise ValueError(f"target {self.id} has no Docker platform mapping")
        return platforms[self.architecture]

    @cached_property
    def compatibility(self) -> str:
        if self.environment not in {"glibc", "musl"}:
            raise ValueError(f"target {self.id} does not use a Linux compatibility policy")
        suffix = f"_{self.architecture}"
        if not self.wheel_platform.endswith(suffix):
            raise ValueError(f"target {self.id} wheel platform {self.wheel_platform!r} does not end with {suffix!r}")
        return self.wheel_platform.removesuffix(suffix)


TARGET_GROUPS = ("linux", "macos", "windows-x64", "windows-arm64")


def target_group(target: Target) -> str:
    """Return the release job group responsible for a target."""

    if target.os == "linux":
        return "linux"
    if target.os == "macos":
        return "macos"
    if target.os == "windows":
        if target.architecture == "aarch64":
            return "windows-arm64"
        if target.architecture in {"x86_64", "x86"}:
            return "windows-x64"
    raise ValueError(f"target {target.id} ({target.os}/{target.architecture}) has no release job group")


@dataclass(frozen=True)
class BuildSpec:
    """One concrete platform wheel build."""

    target: Target

    @property
    def id(self) -> str:
        return self.target.id

    @property
    def safe_name(self) -> str:
        return self.target.id

    @property
    def expected_platform_tag(self) -> str:
        return f"py3-none-{self.target.wheel_platform}"


class Manifest:
    def __init__(self, raw: dict[str, Any]):
        self.raw = raw
        self.targets = {target.id: target for target in map(Target.from_dict, raw["targets"])}
        self._validate()

    @classmethod
    def load(cls, path: Path) -> Manifest:
        with path.open("rb") as handle:
            return cls(tomllib.load(handle))

    def _validate(self) -> None:
        for target in self.targets.values():
            if target.os == "linux":
                _ = target.docker_platform
                if target.environment in {"glibc", "musl"}:
                    _ = target.compatibility

    def target(self, target_id: str) -> Target:
        try:
            return self.targets[target_id]
        except KeyError as error:
            known = ", ".join(sorted(self.targets))
            raise ValueError(f"unknown target {target_id}; known targets: {known}") from error

    def targets_for(self, target_ids: list[str] | None = None) -> list[Target]:
        if target_ids:
            return [self.target(target_id) for target_id in target_ids]
        return list(self.targets.values())

    def specs_for(self, target_ids: list[str] | None = None) -> Iterator[BuildSpec]:
        for target in self.targets_for(target_ids):
            yield BuildSpec(target=target)

    def specs_for_group(self, group: str) -> Iterator[BuildSpec]:
        if group not in TARGET_GROUPS:
            known = ", ".join(TARGET_GROUPS)
            raise ValueError(f"unknown target group {group!r}; known groups: {known}")
        for target in self.targets.values():
            if target_group(target) == group:
                yield BuildSpec(target=target)


def _is_musl() -> bool:
    if platform.libc_ver()[0] == "musl":
        return True
    return any(Path("/lib").glob("ld-musl-*.so*"))


def host_os() -> str:
    """Return the manifest OS name for the current host."""

    system = platform.system()
    mapping = {"Darwin": "macos", "Linux": "linux", "Windows": "windows"}
    try:
        return mapping[system]
    except KeyError:
        raise RuntimeError(f"Unsupported host platform: {system}") from None


def host_rust_target() -> str:
    """Return the Rust target triple for the current host."""

    system = platform.system()
    machine = platform.machine().lower()
    if system == "Darwin":
        mapping = {"arm64": "aarch64-apple-darwin", "x86_64": "x86_64-apple-darwin"}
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


def host_target(manifest: Manifest) -> Target:
    """Resolve the manifest target matching the current host."""

    triple = host_rust_target()
    for target in manifest.targets.values():
        if target.rust_target == triple:
            return target
    raise RuntimeError(f"Host target {triple} is not declared in targets.toml")
