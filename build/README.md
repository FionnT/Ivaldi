# Local wheel build pipeline

This directory contains the local implementation of the Ivaldi wheel policy in
`../targets.toml`. Each target produces one CPython-version-independent
`py3-none-<platform>` wheel containing the native launcher/CLI binary and the
pure-Python package shim. The shim invokes the bundled binary through the
hidden `__api` (JSON API) and `__application` CLI commands. Linux wheels are
built inside matching manylinux/musllinux userspace containers. macOS wheels
are cross-compiled on the arm64 macOS runner, and Windows wheels are built on
Windows runners.

This pipeline builds the Ivaldi package wheel itself; `targets.toml` controls
which Ivaldi wheel targets are produced. It is separate from `ivaldi build`,
which wraps an application and uses `[os].targets` in the application's
`ivaldi.toml` to select application build targets (see `../CONFIG.md`).

Source installs (`pip install .`, `pip install <sdist>`, or `pip wheel .`) use
the PEP 517 backend in `build/ivaldi_build_backend.py`, which compiles the host
launcher and builds a platform-tagged wheel with the same wheel builder. On
glibc Linux, source-built wheels use the truthful `linux_<arch>` tag rather
than claiming manylinux compatibility.

Required targets are built by the release workflow in four grouped jobs
(Linux, macOS, Windows x64/x86, and Windows ARM64). Targets that cannot
currently satisfy Ivaldi's runtime or PyPI requirements are documented under
`[[excluded]]` in the manifest instead of being silently omitted.

## Prerequisites

- Docker running locally
- Rust and Cargo
- `uv` 0.14 or newer for native smoke tests (the build itself does not need
  Python or `uv`)
- For architectures not native to the Docker VM, Docker must have a working
  platform emulator. Docker Desktop uses Rosetta for `linux/amd64` on Apple
  Silicon. Other foreign architectures require `binfmt_misc`, for example:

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

For a `cross` target (built in a target userspace container), the pipeline:

1. Builds a target-specific image from the official manylinux or musllinux
   base image declared by the target.
2. Installs the Rust target toolchain.
3. Compiles `ivaldi-launcher` with Cargo in the target container.
4. Creates a clean staging tree containing the Python package and only the
   launcher/CLI binary for that target.
5. Creates the `py3-none-<platform>` wheel with `build/wheel_builder.py` and
   runs `auditwheel repair` to validate the platform tag and any target
   runtime libraries.
6. Verifies the final wheel's tag, contents, and launcher architecture.

Musl launchers are built with `-C target-feature=-crt-static` so the dynamic
loader can open the managed libpython used by the in-process executor. Their
linker wrapper also links `libgcc_eh`/`libgcc` statically so generated
launchers do not depend on an auditwheel-bundled library path after being
copied into a project's `dist/` directory.

The wheel itself has no CPython ABI dependency. Free-threaded wrapped
applications still work because the managed Python runtime is installed
independently of the Ivaldi wheel: the launcher either spawns that interpreter
in proxy mode or loads its `libpython` in executor mode.

Targets that cannot provide Ivaldi's runtime or publishable wheel tags are
recorded under `[[excluded]]` in `targets.toml` with their concrete blockers.

The release workflow runs `build/build.py --group <group>` once per platform
group, so the targets built by each job are selected from `targets.toml`
rather than hardcoded in the workflow. The Linux job builds all Linux targets
in their target containers (using QEMU for non-x86_64 targets). The macOS job
cross-compiles both architectures on the arm64 runner and smoke-tests the
x86_64 wheel through Rosetta 2. The Windows x64 job handles x64/x86 targets
(including cross-compiling x86 if listed), while Windows ARM64 runs natively
on the ARM runner.

## Reusing build work

For each target the pipeline builds the launcher once, then packages it from
the same staging tree and Cargo target directory. The host Cargo registry is
mounted into the container. Native builds use the same staging and shared
target directory approach. Use `--clean` to remove generated work, native
target, and wheel directories.

## Outputs

Wheels are written to:

```text
build/dist/<target>/<wheel>
```

Packaging sources are normally removed after the build. Pass `--keep-stage` to
retain them under `build/work/` for debugging.
