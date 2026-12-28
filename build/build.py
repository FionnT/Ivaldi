#!/usr/bin/env python3
"""Local wheel pipeline driven by targets.toml."""

from __future__ import annotations

import argparse
import os
import re
import shutil
import subprocess
import sys
from pathlib import Path

BUILD_DIR = Path(__file__).resolve().parent
ROOT = BUILD_DIR.parent
sys.path.insert(0, str(BUILD_DIR))

from host_build import build_environment
from manifest import TARGET_GROUPS, BuildSpec, Manifest, Target, host_os, host_rust_target
from wheel_builder import build_wheel


def run(command: list[str], *, cwd: Path = ROOT, env: dict[str, str] | None = None) -> None:
    print("+", " ".join(command), flush=True)
    subprocess.run(command, cwd=cwd, check=True, env=env)


def require_docker() -> None:
    if shutil.which("docker") is None:
        raise RuntimeError("docker was not found; start Docker and install it on PATH")


def require_cargo_zigbuild() -> str:
    zigbuild = shutil.which("cargo-zigbuild")
    if zigbuild is None:
        raise RuntimeError("cargo-zigbuild was not found; install it with `python -m pip install cargo-zigbuild`")
    return zigbuild


def require_cargo_xwin() -> str:
    xwin = shutil.which("cargo-xwin")
    if xwin is None:
        raise RuntimeError("cargo-xwin was not found; install it with `python -m pip install cargo-xwin`")
    return xwin


def require_tool(name: str) -> str:
    tool = shutil.which(name)
    if tool is None:
        raise RuntimeError(f"{name} was not found")
    return tool


def ensure_rust_target(rust_target: str) -> None:
    rustup = require_tool("rustup")
    installed = subprocess.run([rustup, "target", "list", "--installed"], check=True, capture_output=True, text=True).stdout.splitlines()
    if rust_target not in installed:
        run([rustup, "target", "add", rust_target])


def zig_target(target: Target) -> str:
    """Return the cargo-zigbuild target, including the glibc baseline if needed."""

    if target.environment != "glibc":
        return target.rust_target
    match = re.fullmatch(r"manylinux_(\d+)_(\d+)", target.compatibility)
    if match is None:
        raise RuntimeError(f"target {target.id} has invalid glibc compatibility policy {target.compatibility!r}")
    return f"{target.rust_target}.{int(match.group(1))}.{int(match.group(2))}"


def container_image(target: Target) -> str:
    if not target.container_image:
        raise RuntimeError(f"target {target.id} uses container builds but does not declare container_image in targets.toml")
    return target.container_image


def prepare_stage(name: str) -> Path:
    stage = BUILD_DIR / "work" / name
    if stage.exists():
        shutil.rmtree(stage)
    stage.mkdir(parents=True)

    for file_name in (
        "Cargo.toml",
        "Cargo.lock",
        "rust-toolchain.toml",
        "pyproject.toml",
        "README.md",
        "LICENSE",
        "THIRD_PARTY_NOTICES.md",
    ):
        shutil.copy2(ROOT / file_name, stage / file_name)
    shutil.copy2(BUILD_DIR / "wheel_builder.py", stage / "wheel_builder.py")

    shutil.copytree(
        ROOT / "crates",
        stage / "crates",
        ignore=shutil.ignore_patterns("__pycache__", "*.pyc", ".DS_Store"),
    )

    package_source = ROOT / "ivaldi"
    package_destination = stage / "ivaldi"
    package_destination.mkdir()
    for item in package_source.iterdir():
        if item.name in {"_bin", "dist", "__pycache__", ".tools"}:
            continue
        if item.name.startswith("_ivaldi.") and item.name != "_ivaldi.py":
            continue
        if item.is_dir():
            shutil.copytree(
                item,
                package_destination / item.name,
                ignore=shutil.ignore_patterns("__pycache__", "*.pyc", ".DS_Store"),
            )
        else:
            shutil.copy2(item, package_destination / item.name)

    return stage


def stage_launcher(stage: Path, launcher: Path, windows: bool = False) -> Path:
    name = "ivaldi-launcher.exe" if windows else "ivaldi-launcher"
    destination = stage / "ivaldi" / "_bin" / name
    destination.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2(launcher, destination)
    return destination


def find_wheel(output: Path) -> Path:
    wheels = sorted(output.glob("*.whl"))
    if not wheels:
        raise RuntimeError(f"wheel builder did not produce a wheel in {output}")
    if len(wheels) != 1:
        names = ", ".join(wheel.name for wheel in wheels)
        raise RuntimeError(f"expected one wheel in {output}, found: {names}")
    return wheels[0]


def container_docker_args(
    target: Target,
    stage: Path,
    image: str,
    *,
    output: Path | None = None,
) -> list[str]:
    """Build the shared Docker arguments for target userspace packaging/verification."""

    stage_path = str(stage)
    command = [
        "docker",
        "run",
        "--rm",
        "--platform",
        target.docker_platform,
        "--workdir",
        stage_path,
        "--volume",
        f"{stage_path}:{stage_path}",
    ]
    if output is not None:
        command.extend(["--volume", f"{output}:/out"])
    command.append(image)
    return command


def build_launcher_zig(target: Target, stage: Path) -> Path:
    """Cross-compile the unified launcher/CLI binary with cargo-zigbuild."""

    zigbuild = require_cargo_zigbuild()
    env = os.environ.copy()
    env.update(build_environment(target))
    if target.environment == "musl":
        # Zig's musl target is static by default; keep musl dynamic so the
        # launcher can dlopen the managed libpython in executor mode.
        env["RUSTFLAGS"] = f"{env.get('RUSTFLAGS', '')} -C link-arg=-dynamic".strip()
    if target.os == "macos" and host_os() != "macos" and not env.get("SDKROOT"):
        raise RuntimeError("SDKROOT must point to a macOS SDK when cross-compiling macOS wheels")
    ensure_rust_target(target.rust_target)

    target_dir = BUILD_DIR / "cross-target"
    target_dir.mkdir(parents=True, exist_ok=True)
    command = [
        zigbuild,
        "zigbuild",
        "--release",
        "--locked",
        "--target",
        zig_target(target),
        "--target-dir",
        str(target_dir),
        "--package",
        "ivaldi-launcher",
    ]
    run(command, cwd=stage, env=env)
    launcher = target_dir / target.rust_target / "release" / target.launcher_host_name
    if not launcher.is_file():
        raise RuntimeError(f"cargo-zigbuild did not produce {launcher}")
    return launcher


def build_launchers_zig(targets: list[Target], stage: Path, env: dict[str, str]) -> dict[str, Path]:
    """Cross-compile several zig targets in one Cargo invocation.

    Cargo keys compiled artifacts by target triple, so dependencies are still
    built per target. Running all zig targets in one invocation lets Cargo
    share host-side build scripts and proc macros and schedule the target
    builds together.
    """

    zigbuild = require_cargo_zigbuild()
    for target in targets:
        ensure_rust_target(target.rust_target)

    target_dir = BUILD_DIR / "cross-target"
    target_dir.mkdir(parents=True, exist_ok=True)
    command = [
        zigbuild,
        "zigbuild",
        "--release",
        "--locked",
        "--target-dir",
        str(target_dir),
        "--package",
        "ivaldi-launcher",
    ]
    for target in targets:
        command.extend(["--target", zig_target(target)])

    run(command, cwd=stage, env=env)

    launchers: dict[str, Path] = {}
    for target in targets:
        launcher = target_dir / target.rust_target / "release" / target.launcher_host_name
        if not launcher.is_file():
            raise RuntimeError(f"cargo-zigbuild did not produce {launcher}")
        launchers[target.id] = launcher
    return launchers


def build_launchers_xwin(targets: list[Target], stage: Path) -> dict[str, Path]:
    """Cross-compile several Windows MSVC targets in one cargo-xwin invocation."""

    xwin = require_cargo_xwin()
    for target in targets:
        ensure_rust_target(target.rust_target)

    target_dir = BUILD_DIR / "cross-target"
    target_dir.mkdir(parents=True, exist_ok=True)
    command = [
        xwin,
        "build",
        "--release",
        "--locked",
        "--target-dir",
        str(target_dir),
        "--package",
        "ivaldi-launcher",
    ]
    for target in targets:
        command.extend(["--target", target.rust_target])

    run(command, cwd=stage)

    launchers: dict[str, Path] = {}
    for target in targets:
        launcher = target_dir / target.rust_target / "release" / target.launcher_host_name
        if not launcher.is_file():
            raise RuntimeError(f"cargo-xwin did not produce {launcher}")
        launchers[target.id] = launcher
    return launchers


def package_container(spec: BuildSpec, stage: Path, image: str, launcher: Path) -> Path:
    require_docker()
    target = spec.target
    output = BUILD_DIR / "dist" / spec.safe_name
    output.mkdir(parents=True, exist_ok=True)
    for stale in output.glob("*.whl"):
        stale.unlink()
    stage_launcher(stage, launcher, windows=target.os == "windows")

    musl_patch = ""
    if target.environment == "musl":
        # Zig emits a DT_NEEDED entry of `libc.so`, while musl's canonical
        # SONAME is `libc.musl-<arch>.so.1`. Normalize it so auditwheel treats
        # musl libc as part of the platform instead of bundling it.
        musl_patch = f'patchelf --replace-needed libc.so "libc.musl-{target.architecture}.so.1" "ivaldi/_bin/{target.launcher_host_name}"\n'

    script = f"""
set -euxo pipefail
rm -rf /tmp/ivaldi-wheel
{musl_patch}python3 wheel_builder.py \\
  --package-dir . \\
  --binary "ivaldi/_bin/{target.launcher_host_name}" \\
  --wheel-platform "{target.wheel_platform}" \\
  --output /tmp/ivaldi-wheel
auditwheel repair --plat "{target.wheel_platform}" --wheel-dir /out /tmp/ivaldi-wheel/*.whl
"""

    command = container_docker_args(target, stage, image, output=output)
    command.extend(["bash", "-c", script])
    run(command)
    return find_wheel(output)


def build_launcher_native(target: Target, stage: Path) -> Path:
    """Compile the launcher on a matching host OS."""

    host = host_rust_target()
    cross_arch_windows = target.os == "windows" and target.architecture == "x86" and "windows" in host
    cross_arch_macos = target.os == "macos" and target.rust_target != host and "apple-darwin" in host
    if target.rust_target != host and not (cross_arch_windows or cross_arch_macos):
        raise RuntimeError(f"target {target.id} cannot be built natively on a {host} host")

    cargo = require_tool("cargo")
    if cross_arch_windows or cross_arch_macos:
        ensure_rust_target(target.rust_target)

    target_dir = BUILD_DIR / "native-target" / target.id
    target_dir.mkdir(parents=True, exist_ok=True)
    env = os.environ.copy()
    env.update(build_environment(target, stage))
    command = [
        cargo,
        "build",
        "--release",
        "--locked",
        "--target-dir",
        str(target_dir),
        "--package",
        "ivaldi-launcher",
    ]
    if target.rust_target != host:
        command.extend(["--target", target.rust_target])
    run(command, cwd=stage, env=env)
    cargo_target = target_dir
    if target.rust_target != host:
        cargo_target = cargo_target / target.rust_target
    launcher = cargo_target / "release" / target.launcher_host_name
    if not launcher.is_file():
        raise RuntimeError(f"cargo did not produce {launcher}")
    return launcher


def build_native_group(
    specs: list[BuildSpec],
    keep_stage: bool = False,
) -> list[tuple[BuildSpec, Path]]:
    target = specs[0].target
    stage = prepare_stage(target.id)
    try:
        if target.os == host_os():
            launcher = build_launcher_native(target, stage)
        elif target.os == "macos":
            launcher = build_launcher_zig(target, stage)
        elif target.os == "windows":
            launcher = build_launchers_xwin([target], stage)[target.id]
        else:
            raise RuntimeError(f"cannot build {target.id} on {host_os()}")

        results: list[tuple[BuildSpec, Path]] = []
        for spec in specs:
            print(f"==> Packaging {spec.id}")
            output = BUILD_DIR / "dist" / spec.safe_name
            output.mkdir(parents=True, exist_ok=True)
            for stale in output.glob("*.whl"):
                stale.unlink()
            wheel = build_wheel(stage, launcher, target.wheel_platform, output)
            results.append((spec, wheel))
        return results
    finally:
        if not keep_stage:
            shutil.rmtree(stage, ignore_errors=True)


def build_cross_group(
    environment: str,
    specs: list[BuildSpec],
    keep_stage: bool,
) -> list[tuple[BuildSpec, Path]]:
    """Build cross-compiled Linux wheels for one libc in a single Cargo invocation."""

    targets = [spec.target for spec in specs]
    print(f"==> Preparing {', '.join(target.id for target in targets)}")
    stage = prepare_stage(f"cross-{environment}")
    env = os.environ.copy()
    if environment == "musl":
        # Zig's musl target is static by default; keep musl dynamic so the
        # launcher can dlopen the managed libpython in executor mode.
        env["RUSTFLAGS"] = "-C target-feature=-crt-static -C link-arg=-dynamic"
    try:
        launchers = build_launchers_zig(targets, stage, env)
        results: list[tuple[BuildSpec, Path]] = []
        for spec in specs:
            print(f"==> Packaging {spec.id}")
            wheel = package_container(spec, stage, container_image(spec.target), launchers[spec.target.id])
            results.append((spec, wheel))
        return results
    finally:
        if not keep_stage:
            shutil.rmtree(stage, ignore_errors=True)


def build_windows_group(
    specs: list[BuildSpec],
    keep_stage: bool,
) -> list[tuple[BuildSpec, Path]]:
    """Build Windows wheels, sharing one cargo-xwin invocation."""

    targets = [spec.target for spec in specs]
    print(f"==> Preparing {', '.join(target.id for target in targets)}")
    stage = prepare_stage("windows")
    try:
        launchers = build_launchers_xwin(targets, stage)
        results: list[tuple[BuildSpec, Path]] = []
        for spec in specs:
            print(f"==> Packaging {spec.id}")
            output = BUILD_DIR / "dist" / spec.safe_name
            output.mkdir(parents=True, exist_ok=True)
            for stale in output.glob("*.whl"):
                stale.unlink()
            wheel = build_wheel(stage, launchers[spec.target.id], spec.target.wheel_platform, output)
            results.append((spec, wheel))
        return results
    finally:
        if not keep_stage:
            shutil.rmtree(stage, ignore_errors=True)


def clean() -> None:
    shutil.rmtree(BUILD_DIR / "work", ignore_errors=True)
    shutil.rmtree(BUILD_DIR / "native-target", ignore_errors=True)
    shutil.rmtree(BUILD_DIR / "cross-target", ignore_errors=True)
    shutil.rmtree(BUILD_DIR / "dist", ignore_errors=True)


def verify(wheel: Path, spec: BuildSpec, smoke: bool) -> None:
    command = [
        sys.executable,
        str(BUILD_DIR / "verify.py"),
        "--wheel",
        str(wheel),
        "--target-id",
        spec.target.id,
    ]
    if smoke:
        command.append("--smoke")
    run(command)


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", action="append", help="target ID from targets.toml")
    parser.add_argument("--group", choices=TARGET_GROUPS, help="build all targets in a release job group from targets.toml")
    parser.add_argument("--rust-targets", action="store_true", help="print comma-separated Rust targets required by targets.toml")
    parser.add_argument("--list", action="store_true", help="list selected build specifications")
    parser.add_argument("--check", action="store_true", help="validate prerequisites and exit")
    parser.add_argument("--clean", action="store_true", help="remove local build outputs")
    parser.add_argument("--verify", action="store_true", help="check the wheel after building")
    parser.add_argument("--smoke", action="store_true", help="with --verify, run target smoke tests")
    parser.add_argument("--keep-stage", action="store_true", help="keep packaging source trees")
    args = parser.parse_args()
    if args.target and args.group:
        parser.error("--target and --group cannot be used together")
    return args


def main() -> int:
    args = parse_args()
    manifest = Manifest.load(ROOT / "targets.toml")

    if args.rust_targets:
        print(",".join(dict.fromkeys(target.rust_target for target in manifest.targets.values())))
        return 0

    if args.clean:
        clean()
        print("Removed build/work, build/native-target, build/cross-target, and build/dist")
        return 0

    if args.group:
        specs = list(manifest.specs_for_group(args.group))
    else:
        specs = list(manifest.specs_for(target_ids=args.target))

    if args.list:
        for spec in specs:
            print(f"{spec.id}: {spec.expected_platform_tag} [{spec.target.build}]")
        return 0

    if not specs:
        if args.group:
            print(f"No build specifications selected for group {args.group}")
            return 0
        print("No build specifications selected", file=sys.stderr)
        return 2

    if args.check:
        host = host_rust_target()
        current_os = host_os()
        if any(spec.target.build == "cross" for spec in specs):
            require_docker()
            require_cargo_zigbuild()
            require_tool("cargo")
            require_tool("rustup")
        if any(spec.target.os == "macos" and current_os != "macos" for spec in specs):
            require_cargo_zigbuild()
            require_tool("rustup")
            if not os.environ.get("SDKROOT"):
                raise RuntimeError("SDKROOT must point to a macOS SDK when cross-compiling macOS wheels")
        if any(spec.target.os == "windows" and current_os != "windows" for spec in specs):
            require_cargo_xwin()
            require_tool("rustup")
        if any(spec.target.build == "native" for spec in specs):
            require_tool("cargo")
        print(f"Build prerequisites are available; host target is {host}")
        return 0

    failures: list[str] = []
    cross_specs = [spec for spec in specs if spec.target.build == "cross"]
    windows_specs = [spec for spec in specs if spec.target.build != "cross" and spec.target.os == "windows" and host_os() != "windows"]
    cross_ids = {spec.id for spec in cross_specs}
    windows_ids = {spec.id for spec in windows_specs}
    native_specs = [spec for spec in specs if spec.id not in cross_ids and spec.id not in windows_ids]

    build_units: list[tuple[list[BuildSpec], object]] = []
    cross_groups: dict[str, list[BuildSpec]] = {}
    for spec in cross_specs:
        cross_groups.setdefault(spec.target.environment, []).append(spec)
    for environment, group in cross_groups.items():
        build_units.append((group, lambda environment=environment, group=group: build_cross_group(environment, group, args.keep_stage)))
    if windows_specs:
        build_units.append((windows_specs, lambda: build_windows_group(windows_specs, args.keep_stage)))
    for spec in native_specs:
        build_units.append(([spec], lambda spec=spec: build_native_group([spec], args.keep_stage)))

    for unit_specs, builder in build_units:
        try:
            results = builder()
        except (OSError, RuntimeError, subprocess.SubprocessError) as error:
            for spec in unit_specs:
                failures.append(f"{spec.id}: {error}")
                print(f"ERROR {spec.id}: {error}", file=sys.stderr)
            continue
        for spec, wheel in results:
            print(f"==> Built {wheel}")
            if args.verify:
                try:
                    verify(wheel, spec, args.smoke)
                    print(f"==> Verified {wheel}")
                except (OSError, RuntimeError, subprocess.SubprocessError) as error:
                    failures.append(f"{spec.id}: {error}")
                    print(f"ERROR {spec.id}: {error}", file=sys.stderr)

    if failures:
        print("\nFailed builds:", file=sys.stderr)
        print("\n".join(f"  {failure}" for failure in failures), file=sys.stderr)
        return 1

    return 0


if __name__ == "__main__":
    raise SystemExit(main())
