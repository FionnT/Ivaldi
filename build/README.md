# Local wheel build pipeline

This directory contains the local implementation of the Ivaldi wheel policy in
`../targets.toml`. Each target produces one CPython-version-independent
`py3-none-<platform>` wheel containing the native launcher/CLI binary and the
pure-Python package shim. The shim invokes the bundled binary through the
hidden `__api` (JSON API) and `__application` CLI commands. Launchers for all
targets are cross-compiled on Linux: Linux with `cargo-zigbuild`, macOS with
`cargo-zigbuild` plus a macOS SDK, and Windows with `cargo-xwin`. Linux wheels
are packaged and smoke-tested inside matching manylinux/musllinux userspace
containers; macOS and Windows wheels are packaged directly on the host.

This pipeline builds the Ivaldi package wheel itself; `targets.toml` controls
which Ivaldi wheel targets are produced. It is separate from `ivaldi build`,
which wraps an application and uses `[os].targets` in the application's
`ivaldi.toml` to select application build targets (see `../CONFIG.md`).

Source installs (`pip install .`, `pip install <sdist>`, or `pip wheel .`) use
the PEP 517 backend in `build/ivaldi_build_backend.py`, which compiles the host
launcher and builds a platform-tagged wheel with the same wheel builder. On
glibc Linux, source-built wheels use the truthful `linux_<arch>` tag rather
than claiming manylinux compatibility.

Required targets are built by the single release job on `ubuntu-latest`.
Targets that cannot currently satisfy Ivaldi's runtime or PyPI requirements
are documented under `[[excluded]]` in the manifest instead of being silently
omitted.

## Prerequisites

The `toolchain_image` workflow builds `build/toolchain.Dockerfile` and
publishes it to the GitHub Container Registry as
`ghcr.io/fionnt/ivaldi:rust-cross-platform-compiler`. The release workflow
pulls that image instead of building it. It contains Rust, rustup targets from
`targets.toml`, `cargo-zigbuild`, Zig, `cargo-xwin` with its MSVC CRT/SDK
cache, Clang/LLD (with a small wrapper translating cargo-xwin's MSVC `/imsvc`
flags for `ring`'s Windows ARM64 GNU-clang fallback), the macOS SDK, and the
Docker CLI.

For local builds you need:

- Docker running locally
- Rust, Cargo, and rustup
- `cargo-zigbuild` and Zig (`python -m pip install cargo-zigbuild ziglang`)
- `cargo-xwin` (`python -m pip install cargo-xwin`) for Windows targets
- `SDKROOT` pointing to a macOS SDK when cross-compiling macOS targets from
  Linux
- `uv` 0.14 or newer for native smoke tests (the build itself does not need
  Python or `uv`)
- For architectures not native to the Docker VM, Docker must have a working
  platform emulator for packaging and smoke tests (launcher compilation is
  cross-compiled on the host). Docker Desktop uses Rosetta for `linux/amd64` on
  Apple Silicon. Other foreign architectures require `binfmt_misc`, for
  example:

  ```sh
  docker run --privileged --rm tonistiigi/binfmt --install all
  ```

## Commands

List every required build (or a release job group with `--group`):

```sh
.venv/bin/python build/build.py --list
.venv/bin/python build/build.py --group linux --list
```

Check prerequisites:

```sh
.venv/bin/python build/build.py --check
```

Build the wheel for Fedora-compatible ARM64 Linux:

```sh
.venv/bin/python build/build.py \
  --target linux-glibc-aarch64 \
  --verify
```

Build every required target:

```sh
.venv/bin/python build/build.py
```

Add `--smoke` with `--verify` to install and run the wheel inside the target
userspace (and test the wheel under both a regular and free-threaded CPython):

```sh
.venv/bin/python build/build.py \
  --target linux-glibc-aarch64 \
  --verify --smoke
```

Remove generated work and wheel directories:

```sh
.venv/bin/python build/build.py --clean
```

## What the pipeline does

For a `cross` target (a Linux target packaged in its target userspace), the
pipeline:

1. Cross-compiles `ivaldi-launcher` on the host with `cargo-zigbuild`,
   targeting the glibc baseline from the wheel's manylinux tag (for example
   `.2.28`) or the target musl triple.
2. Uses the official manylinux or musllinux image declared by the target
   directly (no derived `docker build`). The image supplies the target libc,
   Python, and auditwheel; no Rust toolchain is installed inside it.
3. Creates a clean staging tree containing the Python package and only the
   launcher/CLI binary for that target.
4. Runs `build/wheel_builder.py` and `auditwheel repair` inside the target
   image to produce the `py3-none-<platform>` wheel and validate its platform
   tag.
5. Verifies the final wheel's tag, contents, and launcher architecture.

Musl launchers are built with `-C target-feature=-crt-static` and
`-C link-arg=-dynamic` so the dynamic loader can open the managed libpython
used by the in-process executor. Native musl builds use a linker wrapper to
link `libgcc_eh`/`libgcc` statically, while Zig cross builds use compiler-rt
statically. During container packaging, Zig's `libc.so` dependency is
normalized with `patchelf` to musl's canonical `libc.musl-<arch>.so.1` SONAME
so auditwheel treats musl libc as part of the platform instead of bundling it.
Generated launchers therefore do not depend on an auditwheel-bundled library
path after being copied into a project's `dist/` directory.

The wheel itself has no CPython ABI dependency. Free-threaded wrapped
applications still work because the managed Python runtime is installed
independently of the Ivaldi wheel: the launcher either spawns that interpreter
in proxy mode or loads its `libpython` in executor mode.

Targets that cannot provide Ivaldi's runtime or publishable wheel tags are
recorded under `[[excluded]]` in `targets.toml` with their concrete blockers.

The release workflow runs `build/build.py --verify` once on `ubuntu-latest`
inside the cached toolchain image. Every target is selected from
`targets.toml` rather than hardcoded in the workflow. Linux targets are
cross-compiled with `cargo-zigbuild` and packaged in their target images
(under QEMU for non-x86_64 targets). macOS targets are cross-compiled with
`cargo-zigbuild` using the SDK from the toolchain image, and Windows targets
are cross-compiled with `cargo-xwin`. The build job verifies wheel structure
for every target, then separate smoke jobs download those artifacts and run
`build/verify.py --smoke`: Linux targets run in parallel in their target images
(under QEMU for non-x86_64 targets), while macOS and Windows wheels run
natively on matching runners. Those smoke jobs do not build any wheels.

## Reusing build work

For each target the pipeline builds the launcher once, then packages it from
the same staging tree and Cargo target directory. Native builds use
`build/native-target/`; cross builds share `build/cross-target/`. Linux glibc
targets are compiled in one `cargo-zigbuild` invocation, musl targets in a
second, and Windows targets in one `cargo-xwin` invocation, so Cargo can reuse
host build scripts and proc macros across those targets. Cargo still compiles
each target triple's dependency graph separately. The toolchain image pre-warms
Zig's musl cache, and the workflow caches the Cargo registry and cross target
directory. Use `--clean` to remove generated work, native target, cross target,
and wheel directories.

## Outputs

Wheels are written to:

```text
build/dist/<target>/<wheel>
```

Packaging sources are normally removed after the build. Pass `--keep-stage` to
retain them under `build/work/` for debugging.
