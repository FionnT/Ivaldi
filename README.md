# Ivaldi

Ivaldi turns a Python project into a platform-specific, one-file native launcher. The launcher embeds the project wheel and configuration, installs a UV-managed Python environment on first run, and forwards later invocations to the installed application.

[![Contributions Welcome](https://img.shields.io/badge/contributions-welcome-brightgreen.svg?style=flat)](https://github.com/FionnT/ivaldi/issues) | [![Code Quality and Tests](https://github.com/FionnT/Ivaldi/actions/workflows/code_quality.yaml/badge.svg)](https://github.com/FionnT/Ivaldi/actions/workflows/code_quality.yaml) [![Python coverage](https://github.com/FionnT/Ivaldi/raw/coverage-badges/python-coverage.svg)](https://github.com/FionnT/ivaldi/tree/coverage-badges) [![Rust coverage](https://github.com/FionnT/Ivaldi/raw/coverage-badges/rust-coverage.svg)](https://github.com/FionnT/ivaldi/tree/coverage-badges) [![Publish to PyPI](https://github.com/FionnT/Ivaldi/actions/workflows/ivaldi.yaml/badge.svg)](https://github.com/FionnT/Ivaldi/actions/workflows/ivaldi.yaml)

## Usage

From the project root (with `ivaldi.toml` or `[tool.ivaldi]` in `pyproject.toml`):

```console
ivaldi build
```

The command builds the project wheel, embeds it and the configuration in a checksum-verified payload, and assembles the native launcher. Launchers are written to the project's `dist/` directory. 

By default, all targets supported for the current OS are built; configure `[darwin].targets`, `[linux].targets`, or `[windows].targets` to select a subset. Set `[os].skip-broken = true` to log a warning and skip targets that fail to build instead of failing the whole build.

On first run, the launcher installs UV and the configured Python, creates a managed virtual environment in the platform data directory, installs the embedded wheel, and runs the configured entrypoint. Later runs forward arguments to that entrypoint. 

Run the launcher with `--uninstall` to remove its installed runtime, copied command, and managed shell alias.

Set `app.mode` to `proxy` (default) to spawn the managed Python interpreter, or `executor` to load the managed shared `libpython` into the launcher process and run the application in-process - `executor` mode is useful to ensure a consistent a application identity, especially when using protected resources such as keychains.

## Architecture

Ivaldi is split into a Rust workspace under `crates/` and a pure-Python package under `ivaldi/`:

- `crates/ivaldi-core`: configuration parsing, build orchestration, payload assembly, native resource rewriting, installer/runtime logic, and the native CLI bridge.
- `crates/ivaldi-launcher`: the unified native binary. It acts as the `ivaldi` CLI (`build`, `install`, `run`) and as the host for generated launchers; generated launchers are detected by their embedded payload footer.
- `ivaldi/`: the pure-Python shim (`__init__.py`, `__main__.py`, `_ivaldi.py`). It invokes the bundled native binary through hidden CLI commands (`__api` for JSON API calls and `__application` for bundled application runs) and maps CLI errors through `IVALDI_CLI_ERROR_FILE`.

Each target publishes one CPython-independent `py3-none-<platform>` wheel containing the shim and the matching native binary, so the wheel works across CPython versions, including free-threaded builds. See [build/README.md](build/README.md) for the Ivaldi wheel build pipeline and [targets.toml](targets.toml) for the publication policy.

## Configuration and security

- See [CONFIG.md](CONFIG.md) for the full `ivaldi.toml` and `[tool.ivaldi]` reference, including target selection, launcher host resolution, and platform options.
- See [SECURITY.md](SECURITY.md) for the security architecture, trust model, and the `default`, `install`, and `runtime` security tiers.

## Development

Requirements: Rust stable (with `rustfmt`, `clippy`, and `llvm-tools-preview`) and Python 3.11+ with Poetry.

```console
# Build the native launcher/CLI binary into the package tree
python scripts/build_rust.py

# Build a py3-none-<platform> wheel for the host
python scripts/build_wheel.py

# Run tests and strict lint checks
cargo fmt --all -- --check
cargo clippy --all-targets --all-features --workspace -- -D warnings
cargo test --release --workspace
pytest -q

# Verify a wheel installs and builds a demo app without Rust or uv on PATH
python scripts/check_clean_install.py dist/ivaldi-*.whl
```

The workspace enforces strict Clippy lints (`clippy::all`, `correctness`, `suspicious`, `complexity`, `perf`, `style`, `unwrap_used`, `expect_used`, `panic`, `todo`, `unimplemented`, `unreachable`, and `dbg_macro`). The Rust coverage check enforces at least 95% line coverage.
