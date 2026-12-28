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

from manifest import BuildSpec, Manifest, Target, host_rust_target
from wheel_builder import build_wheel


def run(command: list[str], *, cwd: Path = ROOT, env: dict[str, str] | None = None) -> None:
    print("+", " ".join(command), flush=True)
    subprocess.run(command, cwd=cwd, check=True, env=env)


def require_docker() -> None:
    if shutil.which("docker") is None:
        raise RuntimeError("docker was not found; start Docker and install it on PATH")


def musl_linker_wrapper(stage: Path) -> Path:
    """Create a linker wrapper that statically links libgcc for musl targets."""

    wrapper = stage / "ivaldi-musl-linker.sh"
    wrapper.write_text(
        """#!/usr/bin/env bash
set -euo pipefail
args=()
for arg in "$@"; do
  if [ "$arg" = "-lgcc_s" ]; then
    args+=(-Wl,-Bstatic -lgcc_eh -lgcc -Wl,-Bdynamic)
  else
    args+=("$arg")
  fi
done
exec cc "${args[@]}"
""",
        encoding="utf-8",
    )
    wrapper.chmod(0o755)
    return wrapper


def build_environment(target: Target, stage: Path | None = None) -> dict[str, str]:
    """Return target-specific environment required for consistent wheel builds."""

    env: dict[str, str] = {}
    if target.environment == "musl":
        # Musl targets default to static libc, which cannot dlopen the managed
        # CPython runtime used by the in-process executor launcher. Link libgcc
        # statically so generated launchers do not rely on auditwheel's bundled
        # library path when copied into a project's dist directory.
        flags = "-C target-feature=-crt-static"
        if stage is not None:
            flags += f" -C linker={musl_linker_wrapper(stage)}"
        env["RUSTFLAGS"] = flags
    if target.os == "macos":
        match = re.match(r"^macosx_(\d+)_(\d+)_", target.wheel_platform)
        if match is None:
            raise RuntimeError(f"target {target.id} has invalid macOS wheel platform {target.wheel_platform!r}")
        env["MACOSX_DEPLOYMENT_TARGET"] = f"{match.group(1)}.{match.group(2)}"
    return env


def build_image(target: Target) -> str:
    require_docker()
    if not target.container_image:
        raise RuntimeError(f"target {target.id} uses container builds but does not declare container_image in targets.toml")

    image = f"ivaldi-cross:{target.id}"
    run(
        [
            "docker",
            "build",
            "--platform",
            target.docker_platform,
            "--build-arg",
            f"BASE_IMAGE={target.container_image}",
            "--build-arg",
            f"RUST_TARGET={target.rust_target}",
            "--tag",
            image,
            "--file",
            str(BUILD_DIR / "Dockerfile"),
            str(ROOT),
        ]
    )
    return image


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


def cargo_registry() -> Path:
    path = Path.home() / ".cargo" / "registry"
    path.mkdir(parents=True, exist_ok=True)
    return path


def container_docker_args(
    target: Target,
    stage: Path,
    image: str,
    *,
    output: Path | None = None,
) -> list[str]:
    """Build the shared Docker arguments for a target container build."""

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
        "--volume",
        f"{cargo_registry()}:/cargo-home/registry",
        "--env",
        "CARGO_HOME=/cargo-home",
    ]
    if output is not None:
        command.extend(["--volume", f"{output}:/out"])
    for key, value in build_environment(target, stage).items():
        command.extend(["--env", f"{key}={value}"])
    command.append(image)
    return command


def build_launcher_container(target: Target, stage: Path, image: str) -> Path:
    """Compile the unified launcher/CLI binary in the target container."""

    require_docker()
    command = container_docker_args(target, stage, image)
    command.extend(
        [
            "cargo",
            "build",
            "--release",
            "--locked",
            "--target",
            target.rust_target,
            "--package",
            "ivaldi-launcher",
        ]
    )
    run(command)
    launcher = stage / "target" / target.rust_target / "release" / target.launcher_host_name
    if not launcher.is_file():
        raise RuntimeError(f"cargo did not produce {launcher}")
    return launcher


def package_container(spec: BuildSpec, stage: Path, image: str, launcher: Path) -> Path:
    require_docker()
    target = spec.target
    output = BUILD_DIR / "dist" / spec.safe_name
    output.mkdir(parents=True, exist_ok=True)
    for stale in output.glob("*.whl"):
        stale.unlink()
    stage_launcher(stage, launcher, windows=target.os == "windows")

    script = f"""
set -euxo pipefail
rm -rf /tmp/ivaldi-wheel
python3 wheel_builder.py \\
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


def build_native_group(
    specs: list[BuildSpec],
    keep_stage: bool = False,
) -> list[tuple[BuildSpec, Path]]:
    target = specs[0].target
    host = host_rust_target()
    cross_arch_windows = target.os == "windows" and target.architecture == "x86" and "windows" in host
    if target.rust_target != host and not cross_arch_windows:
        raise RuntimeError(f"target {target.id} is marked native but requested {target.rust_target} on a {host} host")

    cargo = shutil.which("cargo")
    if cargo is None:
        raise RuntimeError("cargo was not found")

    if cross_arch_windows:
        rustup = shutil.which("rustup")
        if rustup is None:
            raise RuntimeError("rustup is required to add the 32-bit Windows Rust target")
        run([rustup, "target", "add", target.rust_target])

    stage = prepare_stage(target.id)
    target_dir = BUILD_DIR / "native-target" / target.id
    target_dir.mkdir(parents=True, exist_ok=True)
    base_env = os.environ.copy()
    base_env.update(build_environment(target, stage))

    cargo_command = [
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
        cargo_command.extend(["--target", target.rust_target])
    results: list[tuple[BuildSpec, Path]] = []
    try:
        run(cargo_command, cwd=stage, env=base_env)
        cargo_target = target_dir
        if target.rust_target != host:
            cargo_target = cargo_target / target.rust_target
        cargo_target = cargo_target / "release" / target.launcher_host_name
        if not cargo_target.is_file():
            raise RuntimeError(f"cargo did not produce {cargo_target}")
        launcher = stage_launcher(stage, cargo_target, windows=target.os == "windows")

        for spec in specs:
            print(f"==> Packaging {spec.id}")
            output = BUILD_DIR / "dist" / spec.safe_name
            output.mkdir(parents=True, exist_ok=True)
            for stale in output.glob("*.whl"):
                stale.unlink()
            wheel = build_wheel(stage, launcher, target.wheel_platform, output)
            results.append((spec, wheel))
    finally:
        if not keep_stage:
            shutil.rmtree(stage, ignore_errors=True)
    return results


def build_container_group(
    specs: list[BuildSpec],
    keep_stage: bool,
) -> list[tuple[BuildSpec, Path]]:
    target = specs[0].target
    print(f"==> Preparing {target.id}")
    image = build_image(target)
    stage = prepare_stage(target.id)
    try:
        launcher = build_launcher_container(target, stage, image)
        results: list[tuple[BuildSpec, Path]] = []
        for spec in specs:
            print(f"==> Packaging {spec.id}")
            wheel = package_container(spec, stage, image, launcher)
            results.append((spec, wheel))
        return results
    finally:
        if not keep_stage:
            shutil.rmtree(stage, ignore_errors=True)


def clean() -> None:
    shutil.rmtree(BUILD_DIR / "work", ignore_errors=True)
    shutil.rmtree(BUILD_DIR / "native-target", ignore_errors=True)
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
    parser.add_argument(
        "--candidates",
        action="store_true",
        help="also include candidate targets when no explicit target is selected",
    )
    parser.add_argument("--list", action="store_true", help="list selected build specifications")
    parser.add_argument("--check", action="store_true", help="validate prerequisites and exit")
    parser.add_argument("--clean", action="store_true", help="remove local build outputs")
    parser.add_argument("--verify", action="store_true", help="check the wheel after building")
    parser.add_argument("--smoke", action="store_true", help="with --verify, run target smoke tests")
    parser.add_argument("--keep-stage", action="store_true", help="keep packaging source trees")
    return parser.parse_args()


def main() -> int:
    args = parse_args()
    manifest = Manifest.load(ROOT / "targets.toml")

    if args.clean:
        clean()
        print("Removed build/work, build/native-target, and build/dist")
        return 0

    include_candidates = args.candidates or bool(args.target)
    specs = list(manifest.specs_for(target_ids=args.target, include_candidates=include_candidates))

    if args.list:
        for spec in specs:
            print(f"{spec.id}: {spec.expected_platform_tag} [{spec.target.build}/{spec.target.test}]")
        return 0

    if not specs:
        print("No build specifications selected", file=sys.stderr)
        return 2

    if args.check:
        host = host_rust_target()
        if any(spec.target.build == "cross" for spec in specs):
            require_docker()
        if any(spec.target.build == "native" for spec in specs) and shutil.which("cargo") is None:
            raise RuntimeError("cargo was not found")
        print(f"Build prerequisites are available; host target is {host}")
        return 0

    failures: list[str] = []
    groups: dict[str, list[BuildSpec]] = {}
    for spec in specs:
        groups.setdefault(spec.target.id, []).append(spec)

    for group in groups.values():
        target = group[0].target
        try:
            if target.build == "cross":
                results = build_container_group(group, args.keep_stage)
            else:
                results = build_native_group(group, args.keep_stage)
        except (OSError, RuntimeError, subprocess.SubprocessError) as error:
            for spec in group:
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
