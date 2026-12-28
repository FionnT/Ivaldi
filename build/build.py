#!/usr/bin/env python3
"""Local wheel pipeline driven by targets.toml and cross."""

from __future__ import annotations

import argparse
import os
import shutil
import subprocess
import sys
from pathlib import Path

BUILD_DIR = Path(__file__).resolve().parent
ROOT = BUILD_DIR.parent
sys.path.insert(0, str(BUILD_DIR))

from manifest import BuildSpec, Manifest, Target

MATURIN_VERSION = os.environ.get("IVALDI_MATURIN_VERSION", "1.17.1")


def run(command: list[str], *, cwd: Path = ROOT, env: dict[str, str] | None = None) -> None:
    print("+", " ".join(command), flush=True)
    subprocess.run(command, cwd=cwd, check=True, env=env)


def host_rust_target() -> str:
    output = subprocess.check_output(["rustc", "-vV"], text=True)
    for line in output.splitlines():
        if line.startswith("host: "):
            return line.removeprefix("host: ").strip()
    raise RuntimeError("could not determine the host Rust target")


def require_docker() -> None:
    if shutil.which("docker") is None:
        raise RuntimeError("docker was not found; start Docker and install it on PATH")


def require_cross() -> str:
    cross = shutil.which("cross")
    if cross is None:
        raise RuntimeError(
            "cross was not found; install the pinned revision documented in build/README.md"
        )
    return cross


def cross_environment(target: Target, base_env: dict[str, str] | None = None) -> dict[str, str]:
    env = (base_env or os.environ).copy()
    env["CROSS_CONFIG"] = str(BUILD_DIR / "Cross.toml")
    env["CROSS_CONTAINER_ENGINE"] = "docker"
    env["CROSS_BUILD_OPTS"] = f"--platform {target.docker_platform}"
    env["CROSS_CONTAINER_OPTS"] = f"--platform {target.docker_platform}"
    return env


def build_image(target: Target, manifest: Manifest) -> str:
    require_docker()
    if not target.container_image:
        raise RuntimeError(
            f"target {target.id} uses cross but does not declare container_image "
            "in targets.toml"
        )

    image = f"ivaldi-cross:{target.id}"
    requested_versions = []
    for lane_id in target.python_lanes:
        lane = manifest.lanes[lane_id]
        if lane.abi3:
            requested_versions.append(lane.minimum)
        else:
            requested_versions.extend(f"{version}t" for version in lane.versions)
    python_versions = " ".join(dict.fromkeys(requested_versions))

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
            "--build-arg",
            f"PYTHON_VERSIONS={python_versions}",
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
    ):
        shutil.copy2(ROOT / file_name, stage / file_name)

    shutil.copytree(
        ROOT / "crates",
        stage / "crates",
        ignore=shutil.ignore_patterns("__pycache__", "*.pyc", ".DS_Store"),
    )

    package_source = ROOT / "ivaldi"
    package_destination = stage / "ivaldi"
    package_destination.mkdir()
    for item in package_source.iterdir():
        if item.name in {"_bin", "dist", "__pycache__"}:
            continue
        if item.name.startswith("_ivaldi."):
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


def stage_launcher(stage: Path, launcher: Path, windows: bool = False) -> None:
    name = "ivaldi-launcher.exe" if windows else "ivaldi-launcher"
    destination = stage / "ivaldi" / "_bin"
    destination.mkdir(parents=True, exist_ok=True)
    shutil.copy2(launcher, destination / name)


def find_wheel(output: Path) -> Path:
    wheels = sorted(output.glob("*.whl"))
    if not wheels:
        raise RuntimeError(f"maturin did not produce a wheel in {output}")
    if len(wheels) != 1:
        names = ", ".join(wheel.name for wheel in wheels)
        raise RuntimeError(f"expected one wheel in {output}, found: {names}")
    return wheels[0]


def build_launcher_cross(target: Target, stage: Path) -> Path:
    cross = require_cross()
    env = cross_environment(target)
    run(
        [
            cross,
            "build",
            "--release",
            "--locked",
            "--target",
            target.rust_target,
            "--package",
            "ivaldi-launcher",
        ],
        cwd=stage,
        env=env,
    )
    launcher = stage / "target" / target.rust_target / "release" / "ivaldi-launcher"
    if not launcher.is_file():
        raise RuntimeError(f"cross did not produce {launcher}")
    return launcher


def package_cross(spec: BuildSpec, stage: Path, image: str) -> Path:
    require_docker()
    output = BUILD_DIR / "dist" / spec.safe_name
    output.mkdir(parents=True, exist_ok=True)
    for stale in output.glob("*.whl"):
        stale.unlink()
    uv_cache = BUILD_DIR / "cache" / "uv"
    uv_cache.mkdir(parents=True, exist_ok=True)
    cargo_registry = Path.home() / ".cargo" / "registry"
    cargo_registry.mkdir(parents=True, exist_ok=True)
    stage_path = str(stage)

    script = f"""
set -euxo pipefail
uv venv /tmp/ivaldi-build --python "{spec.python_tag}" --python-preference only-managed
uv pip install --python /tmp/ivaldi-build/bin/python "maturin=={MATURIN_VERSION}"
/tmp/ivaldi-build/bin/maturin build \\
  --release \\
  --interpreter /tmp/ivaldi-build/bin/python \\
  --target {spec.target.rust_target} \\
  --out /out \\
  --target-dir {stage_path}/target \\
  --compatibility {spec.target.compatibility} \\
  --auditwheel repair
"""

    run(
        [
            "docker",
            "run",
            "--rm",
            "--platform",
            spec.target.docker_platform,
            "--workdir",
            stage_path,
            "--volume",
            f"{stage_path}:{stage_path}",
            "--volume",
            f"{output}:/out",
            "--volume",
            f"{cargo_registry}:/cargo-home/registry",
            "--volume",
            f"{uv_cache}:/opt/uv/cache",
            "--env",
            "CARGO_HOME=/cargo-home",
            "--env",
            f"MATURIN_VERSION={MATURIN_VERSION}",
            image,
            "bash",
            "-c",
            script,
        ]
    )
    return find_wheel(output)


def venv_python(venv: Path) -> Path:
    if os.name == "nt":
        return venv / "Scripts" / "python.exe"
    return venv / "bin" / "python"


def venv_maturin(venv: Path) -> Path:
    if os.name == "nt":
        return venv / "Scripts" / "maturin.exe"
    return venv / "bin" / "maturin"


def package_native(spec: BuildSpec, keep_stage: bool = False) -> Path:
    host = host_rust_target()
    cross_arch_windows = (
        spec.target.os == "windows"
        and spec.target.architecture == "x86"
        and "windows" in host
    )
    if spec.target.rust_target != host and not cross_arch_windows:
        raise RuntimeError(
            f"target {spec.target.id} is marked native but requested {spec.target.rust_target} "
            f"on a {host} host"
        )

    cargo = shutil.which("cargo")
    if cargo is None:
        raise RuntimeError("cargo was not found")
    uv = shutil.which("uv")
    if uv is None:
        raise RuntimeError("uv was not found; install uv to build native wheels")

    launcher_name = "ivaldi-launcher.exe" if spec.target.os == "windows" else "ivaldi-launcher"
    if cross_arch_windows:
        rustup = shutil.which("rustup")
        if rustup is None:
            raise RuntimeError("rustup is required to add the 32-bit Windows Rust target")
        run([rustup, "target", "add", spec.target.rust_target])
    if spec.target.rust_target == host:
        cargo_target = ROOT / "target" / "release" / launcher_name
        cargo_command = [cargo, "build", "--release", "--locked", "--package", "ivaldi-launcher"]
    else:
        cargo_target = (
            ROOT / "target" / spec.target.rust_target / "release" / launcher_name
        )
        cargo_command = [
            cargo,
            "build",
            "--release",
            "--locked",
            "--target",
            spec.target.rust_target,
            "--package",
            "ivaldi-launcher",
        ]
    run(cargo_command)
    if not cargo_target.is_file():
        raise RuntimeError(f"cargo did not produce {cargo_target}")

    stage = prepare_stage(spec.safe_name)
    stage_launcher(stage, cargo_target, windows=spec.target.os == "windows")
    output = BUILD_DIR / "dist" / spec.safe_name
    output.mkdir(parents=True, exist_ok=True)
    for stale in output.glob("*.whl"):
        stale.unlink()

    venv = BUILD_DIR / "work" / f"{spec.safe_name}-venv"
    native_env = os.environ.copy()
    if spec.target.os == "windows" and spec.target.architecture == "x86":
        native_env["UV_PYTHON_ARCH"] = "x86"
    run([uv, "python", "install", spec.python_tag], env=native_env)
    run(
        [
            uv,
            "venv",
            "--clear",
            str(venv),
            "--python",
            spec.python_tag,
            "--python-preference",
            "only-managed",
        ],
        env=native_env,
    )
    python = venv_python(venv)
    packages = [f"maturin=={MATURIN_VERSION}"]
    if spec.target.os == "linux":
        packages.append("auditwheel")
    run([uv, "pip", "install", "--python", str(python), *packages], env=native_env)

    command = [
        str(venv_maturin(venv)),
        "build",
        "--release",
        "--interpreter",
        str(python),
        "--out",
        str(output),
        "--target-dir",
        str(BUILD_DIR / "native-target" / spec.safe_name),
    ]
    if spec.target.rust_target != host:
        command.extend(["--target", spec.target.rust_target])
    if spec.target.os == "linux":
        command.extend(
            [
                "--compatibility",
                spec.target.compatibility,
                "--auditwheel",
                "repair",
            ]
        )
    native_env["PATH"] = f"{venv_python(venv).parent}{os.pathsep}{native_env.get('PATH', '')}"
    run(command, cwd=stage, env=native_env)
    if not keep_stage:
        shutil.rmtree(stage, ignore_errors=True)
    return find_wheel(output)


def build_cross_group(
    specs: list[BuildSpec],
    manifest: Manifest,
    keep_stage: bool,
) -> list[tuple[BuildSpec, Path]]:
    target = specs[0].target
    print(f"==> Preparing {target.id}")
    image = build_image(target, manifest)
    stage = prepare_stage(target.id)
    launcher = build_launcher_cross(target, stage)
    stage_launcher(stage, launcher)

    results: list[tuple[BuildSpec, Path]] = []
    for spec in specs:
        print(f"==> Packaging {spec.id}")
        wheel = package_cross(spec, stage, image)
        results.append((spec, wheel))
    if not keep_stage:
        shutil.rmtree(stage, ignore_errors=True)
    return results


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
        "--lane-id",
        spec.lane.id,
        "--python",
        spec.python_version,
    ]
    if smoke:
        command.append("--smoke")
    run(command)


def parse_args() -> argparse.Namespace:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--target", action="append", help="target ID from targets.toml")
    parser.add_argument("--lane", action="append", help="Python lane ID from targets.toml")
    parser.add_argument(
        "--python",
        help="Python version for the free-threaded lane; abi3 ignores this",
    )
    parser.add_argument(
        "--candidates",
        action="store_true",
        help="also include candidate targets when no explicit target is selected",
    )
    parser.add_argument("--list", action="store_true", help="list selected build specifications")
    parser.add_argument("--check", action="store_true", help="validate prerequisites and exit")
    parser.add_argument("--clean", action="store_true", help="remove local build outputs")
    parser.add_argument("--verify", action="store_true", help="check the wheel after building")
    parser.add_argument("--smoke", action="store_true", help="with --verify, run in target Docker")
    parser.add_argument("--keep-stage", action="store_true", help="keep cross packaging sources")
    return parser.parse_args()


def main() -> int:
    args = parse_args()
    manifest = Manifest.load(ROOT / "targets.toml")

    if args.clean:
        clean()
        print("Removed build/work, build/native-target, and build/dist")
        return 0

    include_candidates = args.candidates or bool(args.target)
    specs = list(
        manifest.specs_for(
            target_ids=args.target,
            lane_ids=args.lane,
            python_version=args.python,
            include_candidates=include_candidates,
        )
    )

    if args.list:
        for spec in specs:
            expected = "-".join([spec.expected_abi_tags[0], spec.expected_platform_tag])
            print(f"{spec.id}: {expected} [{spec.target.build}/{spec.target.test}]")
        return 0

    if not specs:
        print("No build specifications selected", file=sys.stderr)
        return 2

    if args.check:
        require_docker()
        require_cross()
        host = host_rust_target()
        print(f"Docker and cross are available; host target is {host}")
        return 0

    failures: list[str] = []
    groups: dict[str, list[BuildSpec]] = {}
    for spec in specs:
        groups.setdefault(spec.target.id, []).append(spec)

    for group in groups.values():
        target = group[0].target
        if target.build == "cross":
            try:
                results = build_cross_group(group, manifest, args.keep_stage)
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
            continue

        for spec in group:
            try:
                wheel = package_native(spec, args.keep_stage)
                print(f"==> Built {wheel}")
                if args.verify:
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
