# Local wheel build pipeline

This directory contains the local implementation of the Ivaldi wheel policy in
`../targets.toml`. It builds Linux wheels inside the matching manylinux/musllinux
userspace containers and native macOS/Windows wheels on their host platforms.

This pipeline builds the Ivaldi package wheel itself; `targets.toml` controls
which Ivaldi wheel targets are produced. It is separate from `ivaldi build`,
which wraps an application and uses `[os].targets` in the application's
`ivaldi.toml` to select application build targets (see `../CONFIG.md`).

Required targets are built by the release workflow through
`build/release_matrix.py`. Targets that cannot currently satisfy Ivaldi's
runtime or PyPI requirements are documented under `[[excluded]]` in the
manifest instead of being silently omitted.

## Prerequisites

- Docker running locally
- Rust and Cargo
- `uv` 0.14 or newer for native macOS/Windows builds and their free-threaded
  Python interpreters
- For architectures not native to the Docker VM, Docker must have a working
  platform emulator. Docker Desktop uses Rosetta for `linux/amd64` on Apple
  Silicon. Other foreign architectures require `binfmt_misc`, for example:

  ```sh
  docker run --privileged --rm tonistiigi/binfmt --install all
  ```

## Commands

List every required build:

```sh
.venv/bin/python build/build.py --list
```

Check prerequisites:

```sh
.venv/bin/python build/build.py --check
```

Build the ABI3 wheel for Fedora-compatible ARM64 Linux:

```sh
.venv/bin/python build/build.py \
  --target linux-glibc-aarch64 \
  --lane cpython-abi3 \
  --verify
```

Build the Python 3.14 free-threaded wheel for the same target:

```sh
.venv/bin/python build/build.py \
  --target linux-glibc-aarch64 \
  --lane cpython-freethreaded \
  --python 3.14 \
  --verify
```

Build every lane for one target:

```sh
.venv/bin/python build/build.py --target linux-glibc-aarch64
```

Build every required target and lane:

```sh
.venv/bin/python build/build.py
```

Add `--smoke` with `--verify` to install and run the wheel inside the target
userspace:

```sh
.venv/bin/python build/build.py \
  --target linux-glibc-aarch64 \
  --lane cpython-freethreaded \
  --python 3.14 \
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
2. Installs the Rust target and CPython interpreters needed by the manifest.
3. Compiles `ivaldi-launcher` with Cargo in the target container.
4. Creates a clean staging tree containing the Python package and only the
   launcher for that target.
5. Runs Maturin in the same container, working directory, and Cargo target
   directory using the selected CPython ABI.
6. Uses `--compatibility manylinux_2_28` or `musllinux_1_2` and Maturin's
   auditwheel integration.
7. Verifies the final wheel's ABI/platform tags and the machine architecture of
   both the launcher and the extension.

Musl launchers are built with `-C target-feature=-crt-static` so the dynamic
loader can open the managed libpython used by the in-process executor.

The free-threaded lane builds version-specific wheels with `t`-suffixed ABI
tags. The ABI3 lane is unaffected and remains one wheel per platform.

Targets that cannot provide Ivaldi's runtime or publishable wheel tags are
recorded under `[[excluded]]` in `targets.toml` with their concrete blockers.

`build/release_matrix.py` converts the required targets into the GitHub Actions
matrix used by the release workflow.

## Reusing build work

For each target the pipeline builds the launcher once, then packages every
selected Python lane from that same workspace and shared Cargo target directory.
Cargo reuses all dependency artifacts between the launcher build and the wheel
builds, and across lanes where their configuration matches. The host Cargo
registry is mounted into the container, and uv's package cache is retained
under `build/cache/`. Native builds use the same staging and shared target
directory approach. `build/cache/` survives normal builds; use `--clean` to
remove generated work and wheels (the uv cache is kept).

## Outputs

Wheels are written to:

```text
build/dist/<target>-<python-lane>-<python-version>/<wheel>
```

Packaging sources are normally removed after the build. Pass `--keep-stage` to
retain them under `build/work/` for debugging.
