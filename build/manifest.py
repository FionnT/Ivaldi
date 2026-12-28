"""Shared loader and model for the Ivaldi wheel target manifest."""

from __future__ import annotations

import tomllib
from collections.abc import Iterator
from dataclasses import dataclass
from functools import cached_property
from pathlib import Path
from typing import Any


@dataclass(frozen=True)
class Lane:
    """A Python ABI family that can be combined with each platform target."""

    id: str
    kind: str
    minimum: str
    versions: tuple[str, ...]
    abi3: bool
    gil_disabled: bool

    @classmethod
    def from_dict(cls, raw: dict[str, Any]) -> Lane:
        return cls(
            id=raw["id"],
            kind=raw["kind"],
            minimum=raw["minimum"],
            versions=tuple(raw.get("versions", ())),
            abi3=bool(raw.get("abi3")),
            gil_disabled=bool(raw.get("gil_disabled")),
        )


@dataclass(frozen=True)
class Target:
    """A platform target from targets.toml."""

    id: str
    status: str
    os: str
    architecture: str
    environment: str
    rust_target: str
    wheel_platform: str
    build: str
    test: str
    python_lanes: tuple[str, ...]
    container_image: str | None
    notes: str | None

    @classmethod
    def from_dict(cls, raw: dict[str, Any]) -> Target:
        return cls(
            id=raw["id"],
            status=raw["status"],
            os=raw["os"],
            architecture=raw["architecture"],
            environment=raw["environment"],
            rust_target=raw["rust_target"],
            wheel_platform=raw["wheel_platform"],
            build=raw["build"],
            test=raw["test"],
            python_lanes=tuple(raw["python_lanes"]),
            container_image=raw.get("container_image"),
            notes=raw.get("notes"),
        )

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


@dataclass(frozen=True)
class BuildSpec:
    """One concrete Rust build plus one concrete Python wheel build."""

    target: Target
    lane: Lane
    python_version: str

    @property
    def id(self) -> str:
        return f"{self.target.id}/{self.lane.id}/{self.python_version}"

    @property
    def safe_name(self) -> str:
        parts = [self.target.id, self.lane.id, self.python_version]
        return "-".join(parts)

    @property
    def python_tag(self) -> str:
        """Python tag passed to Maturin's ``--interpreter`` argument."""

        if self.lane.gil_disabled:
            return f"python{self.python_version}t"
        return f"python{self.python_version}"

    @property
    def expected_abi_tags(self) -> tuple[str, ...]:
        """ABI tags expected in the final wheel, excluding the platform tag."""

        version_nodot = self.python_version.replace(".", "")
        if self.lane.gil_disabled:
            return (f"cp{version_nodot}-cp{version_nodot}t",)
        return ("cp311-abi3",)

    @property
    def expected_platform_tag(self) -> str:
        return self.target.wheel_platform


class Manifest:
    def __init__(self, raw: dict[str, Any]):
        self.raw = raw
        self.lanes = {lane.id: lane for lane in map(Lane.from_dict, raw["python"]["lanes"])}
        self.targets = {target.id: target for target in map(Target.from_dict, raw["targets"])}
        self._validate()

    @classmethod
    def load(cls, path: Path) -> Manifest:
        with path.open("rb") as handle:
            return cls(tomllib.load(handle))

    def _validate(self) -> None:
        for target in self.targets.values():
            if target.status not in {"required", "candidate"}:
                raise ValueError(f"invalid status for target {target.id}: {target.status}")
            missing_lanes = set(target.python_lanes) - self.lanes.keys()
            if missing_lanes:
                raise ValueError(f"target {target.id} references unknown lanes {missing_lanes}")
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

    def targets_for(
        self,
        target_ids: list[str] | None = None,
        include_candidates: bool = False,
    ) -> list[Target]:
        wanted_statuses = {"required"} | ({"candidate"} if include_candidates else set())
        if target_ids:
            targets = [self.target(target_id) for target_id in target_ids]
        else:
            targets = list(self.targets.values())
        return [target for target in targets if target.status in wanted_statuses]

    def specs_for(
        self,
        target_ids: list[str] | None = None,
        lane_ids: list[str] | None = None,
        python_version: str | None = None,
        include_candidates: bool = False,
    ) -> Iterator[BuildSpec]:
        wanted_lanes = set(lane_ids or self.lanes)
        for target in self.targets_for(target_ids, include_candidates):
            for lane_id in target.python_lanes:
                if lane_id not in wanted_lanes:
                    continue
                lane = self.lanes[lane_id]
                versions = lane.versions or (lane.minimum,)
                for version in versions:
                    if python_version and version != python_version:
                        continue
                    yield BuildSpec(target=target, lane=lane, python_version=version)
