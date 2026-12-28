# Ivaldi

Ivaldi turns a Python project into a platform-specific, one-file launcher. The launcher embeds the project's wheel and configuration, installs a UV-managed Python environment on its first run, and forwards every later invocation to the installed application.

[![Contributions Welcome](https://img.shields.io/badge/contributions-welcome-brightgreen.svg?style=flat)](https://github.com/FionnT/ivaldi/issues) | [![Code Quality and Tests](https://github.com/FionnT/Ivaldi/actions/workflows/code_quality.yaml/badge.svg)](https://github.com/FionnT/Ivaldi/actions/workflows/code_quality.yaml) [![Python coverage](https://github.com/FionnT/ivaldi/raw/coverage-badges/python-coverage.svg)](https://github.com/FionnT/ivaldi/tree/coverage-badges) [![Rust coverage](https://github.com/FionnT/ivaldi/raw/coverage-badges/rust-coverage.svg)](https://github.com/FionnT/ivaldi/tree/coverage-badges)

## Build and run

From the wrapped project:

```console
ivaldi build
```

The command builds the project wheel in an isolated environment, places the wheel and `ivaldi.toml` in the embedded payload, optionally collects dependency wheels, and assembles the native Rust launcher host with that payload. After all targets are built, launchers are published directly into the project's `dist/` directory as `dist/<alias>-<target-triple>` (or `<alias>-<target-triple>.exe` on Windows). The host target's launcher is also copied to `dist/<alias>` (or `<alias>.exe`) for backward compatibility. By default, all targets supported for the current OS are built; configure `[os].targets` to select a subset. The launcher embeds a cached, checksum-verified payload.

The native launcher host is built from `crates/ivaldi-launcher` with `cargo build --release` during development, or bundled as a prebuilt binary in packaged Ivaldi wheels. For foreign targets, Ivaldi uses `_bin/<target-triple>/ivaldi-launcher` if present or extracts a checksum-verified launcher host from the published Ivaldi wheel for that target (cached under the user cache directory; override with `IVALDI_LAUNCHER_HOST_CACHE`). `IVALDI_LAUNCHER_HOST` can point at a specific host binary and applies only to the host target. Pure-Python project wheels can be built for foreign targets; a platform-specific project wheel with foreign targets fails with an error telling you to remove them or build on each target host. With `app.build.include_wheels = true`, dependency wheels are resolved for the target platform, so packages without published target wheels must be supplied as wheels or built on that target.

The implementation is split into a Rust workspace under `crates/`:

- `crates/ivaldi-core`: settings/config parsing, platform paths, build orchestration, file collection, wheel/version handling, payload assembly, native resource rewriting, installer/runtime logic, command execution, and the native CLI bridge.
- `crates/ivaldi-launcher`: the native launcher/CLI binary embedded into generated launchers and packaged in Ivaldi wheels.

The Python package is a pure-Python shim (`ivaldi/__init__.py`, `ivaldi/__main__.py`, and `ivaldi/_ivaldi.py`). It invokes the bundled native binary through a JSON-backed bridge, so one `py3-none-<platform>` wheel works across CPython versions, including free-threaded builds. Run `python scripts/build_rust.py` to build the native launcher/CLI into the local package tree, or `python scripts/build_wheel.py` to build a platform-tagged wheel containing it.

Set `app.mode` to `proxy` (default) to spawn the managed Python interpreter, or `executor` to load the UV-managed shared `libpython` into the launcher process and execute the wrapped application in-process.

Ivaldi uses `uv` from `PATH` only when it matches the configured `uv.version`; otherwise it uses a versioned local tool cache under `.tools/<uv.version>/bin`, downloading that release if needed.

On the launcher's first run, Ivaldi downloads UV and the configured Python, creates a dedicated virtual environment in the platform data directory, installs the embedded wheel, and runs the configured entrypoint. Subsequent runs skip installation and forward their arguments through UV to that managed Python environment.

Run the compiled launcher with `--uninstall` to remove its installed runtime, copied command, and managed shell alias. The option is available before or after installation and can safely be run more than once. Applications configured to require administrator privileges for installation must also be uninstalled with those privileges.

## Configuration

See [CONFIG.md](CONFIG.md) for the full configuration reference for `ivaldi.toml` and `[tool.ivaldi]` in `pyproject.toml`, including every setting, default, and platform option.

## Security

See [SECURITY.md](SECURITY.md) for the security architecture, trust model, hardening details, and comparison of the `default`, `install`, and `runtime` security tiers.

## Development

Requirements: Rust stable (with `rustfmt`, `clippy`, and `llvm-tools-preview`) and Python 3.11+ with Poetry.

```console
# Build the native launcher/CLI binary into the package tree
python scripts/build_rust.py

# Run tests and strict lint checks
cargo fmt --all -- --check
cargo clippy --all-targets --all-features --workspace -- -D warnings
cargo test --release --workspace
pytest -q

# Build a platform-tagged wheel containing the launcher/CLI binary
python scripts/build_wheel.py

# Verify a wheel installs and builds a demo app without Rust or uv on PATH
python scripts/check_clean_install.py dist/ivaldi-*.whl

```

The workspace enforces strict Clippy lints (`clippy::all`, `correctness`, `suspicious`, `complexity`, `perf`, `style`, `unwrap_used`, `expect_used`, `panic`, `todo`, `unimplemented`, `unreachable`, and `dbg_macro`). The Rust coverage check enforces at least 95% line coverage.
