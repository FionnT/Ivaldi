# Ivaldi

Ivaldi turns a Python project into a platform-specific, one-file launcher. The launcher embeds the project's wheel and configuration, installs a UV-managed Python environment on its first run, and forwards every later invocation to the installed application.

[![Contributions Welcome](https://img.shields.io/badge/contributions-welcome-brightgreen.svg?style=flat)](https://github.com/FionnT/ivaldi/issues) | [![Code Quality and Tests](https://github.com/FionnT/Ivaldi/actions/workflows/code_quality.yaml/badge.svg)](https://github.com/FionnT/Ivaldi/actions/workflows/code_quality.yaml) [![Python coverage](https://github.com/FionnT/ivaldi/raw/coverage-badges/python-coverage.svg)](https://github.com/FionnT/ivaldi/tree/coverage-badges) [![Rust coverage](https://github.com/FionnT/ivaldi/raw/coverage-badges/rust-coverage.svg)](https://github.com/FionnT/ivaldi/tree/coverage-badges)

## Build and run

From the wrapped project:

```console
ivaldi build
```

The command builds the project wheel in an isolated environment, places the wheel and `ivaldi.toml` in the embedded payload, optionally collects dependency wheels, and assembles the native Rust launcher host with that payload. The generated launcher is written to the project's `dist/` directory using the current platform's `alias`. The launcher embeds a cached, checksum-verified payload.

The native launcher host is built from `crates/ivaldi-launcher` with `cargo build --release` during development, or bundled as a prebuilt binary in packaged Ivaldi wheels. `IVALDI_LAUNCHER_HOST` can point at a specific host binary.

The implementation is split into a Rust workspace under `crates/`:

- `crates/ivaldi-core`: settings/config parsing, platform paths, build orchestration, file collection, wheel/version handling, payload assembly, native resource rewriting, installer/runtime logic, and command execution.
- `crates/ivaldi-launcher`: the native launcher host binary embedded into generated launchers.
- `crates/ivaldi-python`: the PyO3 extension exposing the public Python API through `ivaldi._ivaldi`.

The Python package is only a thin shim (`ivaldi/__init__.py` and `ivaldi/__main__.py`). Run `python scripts/build_rust.py` to build both the launcher host and PyO3 extension into the local package tree, or `python scripts/build_wheel.py` to build a platform-tagged wheel containing both artifacts.

Set `app.mode` to `proxy` (default) to spawn the managed Python interpreter, or `executor` to load the UV-managed shared `libpython` into the launcher process and execute the wrapped application in-process.

Ivaldi uses `uv` from `PATH` only when it matches the configured `uv.version`; otherwise it uses a versioned local tool cache under `.tools/<uv.version>/bin`, downloading that release if needed.

On the launcher's first run, Ivaldi downloads UV and the configured Python, creates a dedicated virtual environment in the platform data directory, installs the embedded wheel, and runs the configured entrypoint. Subsequent runs skip installation and forward their arguments through UV to that managed Python environment.

Run the compiled launcher with `--uninstall` to remove its installed runtime, copied command, and managed shell alias. The option is available before or after installation and can safely be run more than once. Applications configured to require administrator privileges for installation must also be uninstalled with those privileges.

## Configuration

Add `ivaldi.toml` to the project being wrapped:

```toml
[app]
mode = "proxy" # or "executor"
security = "default" # or "secure" or "strict"
entrypoint = "my_package.cli:main"
include = ["my_package/**/*", "README.md"]

[uv]
version = "0.12.3"
install_args = []
build_args = []

[uvx]
build_args = []

[python]
version = "3.14.5"
install_args = []

[launcher]
company-name = "Example Company"
product-name = "My Application"
file-description = "My packaged Python application"
icon = "./docs/icon.png"

[darwin]
name = "My Application"
alias = "my-app"
location = "com.example.my-app"
add_to_path = true
admin = false

[linux]
name = "My Application"
alias = "my-app"
location = "my-app"
add_to_path = true
admin = false

[windows]
name = "My Application"
alias = "my-app"
location = "MyApplication"
add_to_path = true
admin = false
```

The configuration can instead live under `[tool.ivaldi]` in `pyproject.toml`. Prefix each normal section with `tool.ivaldi`, for example:

```toml
[tool.ivaldi.app]
entrypoint = "my_package.cli:main"
include = ["my_package/**/*"]

[tool.ivaldi.python]
version = "3.14.5"

...

```

When no standalone configuration exists, Ivaldi extracts `[tool.ivaldi.*]` and writes it to a project-root `ivaldi.toml` before building. Generated files include a schema directive and are refreshed when `[tool.ivaldi]` changes; a hand-written standalone file remains authoritative.

The formal configuration definition is available in [`ivaldi.schema.json`](https://github.com/FionnT/Ivaldi/blob/main/ivaldi.schema.json), and the same schema describes the object nested under `[tool.ivaldi]`.

---

## Security modes

`app.security` selects one of three tiers. Each tier is a superset of the one before it: `secure` adds hardening to `default`, and `strict` adds hardening to `secure`. `default` preserves existing behavior.

| Area                                     | `default`                                                                                                                             | `secure`                                                                                                                                                                                                            | `strict`                                                                                                                                                                                                                                                                                                                                   |
| ---------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| **Intent**                               | Existing behavior, unchanged                                                                                                          | Harden the supply chain and install surface                                                                                                                                                                         | Assume a hostile network and install target; fail closed                                                                                                                                                                                                                                                                                   |
| **UV and Python artifact checksums**     | Verified against a `.sha256` sidecar fetched at install time from the same server as the download (a missing sidecar is not an error) | SHA-256 of the exact UV and Python distributions is resolved at `ivaldi build` time and pinned in the payload's `.ivaldi-security.json`; a missing or malformed checksum fails the build                            | Same build-time pins as `secure`                                                                                                                                                                                                                                                                                                           |
| **UV and Python installation**           | Downloaded at first run by Ivaldi (UV) or `uv python install` (Python)                                                                | Downloaded at first run and verified against the build-time pins; missing or mismatched pins fail closed                                                                                                            | Exact pinned archives are embedded in the payload; no network download for UV or Python at install time; embedded hashes are verified before extraction                                                                                                                                                                                    |
| **Dependency installation**              | `uv pip install` with the configured arguments and index                                                                              | Same as `default` (not hash-pinned)                                                                                                                                                                                 | Build generates `.ivaldi-requirements.txt` with `uv pip compile --generate-hashes`; install runs with `--require-hashes`, so every wheel or sdist is verified against its pinned hash before install/build. Network downloads are allowed unless `app.build.include_wheels = true` embeds wheels. `--no-verify-hashes` is rejected         |
| **Dependencies without wheels**          | Built from sdist at install time                                                                                                      | Built from sdist at install time                                                                                                                                                                                    | Sdist is hash-verified and then built at install time; `app.build.include_wheels = true` can prebuild and embed wheels instead                                                                                                                                                                                                             |
| **Insecure TLS options**                 | Passed through as configured                                                                                                          | Build warns and install rejects `--native-tls`, `--allow-insecure-host`, `--no-verify*`, `--insecure`, `--trusted-host`, `--no-check-certificate`, and `--disable-tls` in `uv`/`python` install args and build args | Same as `secure`                                                                                                                                                                                                                                                                                                                           |
| **TLS environment overrides**            | Inherited                                                                                                                             | Scrubbed from uv/pip installs: `UV_INSECURE_HOST`, `UV_NATIVE_TLS`, `PIP_TRUSTED_HOST`, `PIP_CERT`, `PIP_CLIENT_CERT`, `SSL_CERT_FILE`, `SSL_CERT_DIR`, `REQUESTS_CA_BUNDLE`, `CURL_CA_BUNDLE`                      | Same as `secure`                                                                                                                                                                                                                                                                                                                           |
| **Install directory permissions**        | OS umask                                                                                                                              | Data/install directories are `0700` on Unix; launcher copies are not group/world-writable                                                                                                                           | Same as `secure`                                                                                                                                                                                                                                                                                                                           |
| **Payload and installed-data integrity** | Payload checksum verified on every run; cached extraction reused                                                                      | Same as `default`                                                                                                                                                                                                   | Build writes a dist integrity manifest whose hash is stored in the launcher footer. Cached extractions are verified against it and re-extracted on mismatch; the installed `dist` is verified on every run (embedded archives are skipped at runtime and verified individually at install time). Payload checksum is verified on every run |
| **Wrapped-app environment**              | Inherited                                                                                                                             | Inherited                                                                                                                                                                                                           | All `PYTHON*` environment variables (`PYTHONPATH`, `PYTHONHOME`, `PYTHONSTARTUP`, `PYTHONUSERBASE`, `PYTHONINSPECT`, `PYTHONEXECUTABLE`, `PYTHONNOUSERSITE`, `PYTHONSAFEPATH`, `PYTHONWARNINGS`, etc.) are removed before spawning (proxy mode) or initialising/executing (executor mode) the application                                  |
| **Python version resolution**            | Passed to `uv python install` as configured                                                                                           | A partial `python.version` (for example `3.14`) resolves to the latest matching patch release at build time; the exact resolved artifact is pinned                                                                  | Same as `secure`                                                                                                                                                                                                                                                                                                                           |
| **`python.install_args`**                | Passed to `uv python install`                                                                                                         | Not applied (the pinned Python archive is installed directly)                                                                                                                                                       | Not applied                                                                                                                                                                                                                                                                                                                                |
| **Admin, PATH, and alias behavior**      | Follows platform settings                                                                                                             | Follows platform settings                                                                                                                                                                                           | Follows platform settings                                                                                                                                                                                                                                                                                                                  |

Notes:

- `uv.version` is honored for all build operations: Ivaldi uses a `uv` from `PATH` only when its version matches the configured `uv.version`; otherwise it uses (and downloads if needed) `.tools/<uv.version>/bin/uv`.
- Under `strict`, hash-pinning an sdist verifies its bytes before the build step runs; it does not prevent the sdist's build backend from executing on the installing machine. Use `app.build.include_wheels = true` to prebuild wheels at build time instead.
- On macOS, launchers are ad-hoc signed, so keychain trust is tied to the launcher binary's CDHash and macOS may prompt again after rebuilding.

## Configuration Flags

All default settings and flags are visible in [`crates/ivaldi-core/src/settings.rs`](https://github.com/FionnT/Ivaldi/blob/main/crates/ivaldi-core/src/settings.rs) and `ivaldi.schema.json`.

```yaml
[app]
  mode:
    description: Launch mode. `proxy` spawns the managed Python interpreter; `executor` runs the application in-process inside the compiled launcher.
    type: str
    values:
      - `proxy` (default)
      - `executor`
  security:
    description: Security tier. `default` keeps current behavior. `secure` pins UV and Python artifact checksums at build time, rejects insecure TLS options and environment overrides, fails closed on checksum problems, and restricts install directory permissions. `strict` additionally embeds the UV and Python artifacts in the payload (no install-time downloads for those artifacts), hash-pins dependency installs so every wheel or sdist is verified against its pinned hash before use (dependency downloads may still use the network unless `app.build.include_wheels` embeds them), verifies the installed payload on every run, and scrubs Python environment variables from the wrapped application.
    note: For `secure` and `strict`, a partial `python.version` (for example `3.14`) resolves to the latest matching patch release at build time, and the exact resolved artifact is pinned. `python.install_args` are not applied because the pinned Python archive is installed directly. Under `strict`, dependencies without published wheels are built from their hash-verified sdist at install time; `app.build.include_wheels = true` can prebuild and embed them instead.
    type: str
    values:
      - `default` (default)
      - `secure`
      - `strict`
  entrypoint:
    description: The entrypoint for your application. Can be a module e.g. `mycli` or a specific command, e.g. `mycli:main`
    type: str
    example: mycli:main
  include:
    description: Controls which source files are copied to Ivaldi's clean wheel-build stage.
    note: `pyproject.toml` is always included. Add any files referenced by the build configuration, such as a README or license.
    type: list[glob]
    example: ["*.py"]
  exclude:
    description: Specify files to exclude by a matching pattern.
    note: If a file would be excluded, but a more specific include would include it, it is superseded by include
    type: list[glob]
    example: ["*.pyc"]
[uv,python]
  version:
    description: Which Python or UV version to use for your application.
    `ivaldi build` uses `uv` from `PATH` when its version matches the configured `uv.version`, otherwise a local `.tools` cache for that version; the generated launcher installs the configured managed Python at first run and the executor mode loads its shared libpython.
  install_args:
    description: Are passed through to the corresponding UV and Python commands.
    note: Overwrites defaults, does not merge them.
    type: list[flag]
    example: ["--compile"]
[uv,uvx]:
  build_args:
    description: Are passed through to the corresponding UV and UVX commands.
    note: Overwrites defaults, does not merge them.
    type: list[flag]
    example: ["--compile",]
[darwin, windows, linux]:
  location:
    description: The name for a specific subdirectory to install the project to, inside the per-user data directory for that platform (`~/Library/Application Support`, `$XDG_DATA_HOME` or `~/.local/share`, `%LOCALAPPDATA%`)
    type: str
    example: mycli
  add_to_path:
    description: When true, Ivaldi copies the launcher into the platform bin directory (`~/.local/bin` on macOS and Linux, `%LOCALAPPDATA%\Microsoft\WindowsApps` on Windows)
    type: bool
  alias:
    description: In Unix-like systems, adds an idempotent managed alias pointing to that copy.
    note: Attempts to locate the active shell's startup file (`.zshrc`, `.bash_profile`, `.bashrc`, Fish's `config.fish`, or `.profile` as applicable).
    When false, no command alias is installed. Your command might still be accessible if `add_to_path` was `true`
    type: string
  admin:
    description: Requires sudo/administrator privileges for installation or application runs.
    note: Ivaldi does not elevate itself. It stops and asks to be rerun with sudo (or as Administrator on Windows).
    values:
      - `install` requires sudo only for first-run installation. exits after installation so the application can subsequently be run without elevation.
      - `run` requires sudo only for running the installed application.
      - `true` requires sudo for running and installation.
      - `false` never requires them.
    type: Literal[true, false, 'install', 'run']
[launcher]:
  description: Native launcher metadata and icon settings (`company-name`, `product-name`, `file-description`, `icon`).
  note: Relative icon paths are resolved from the wrapped project and validated. On Windows, PE VERSIONINFO and icon resources are rewritten natively. On macOS and Linux, metadata/icon resources are embedded natively in Mach-O sections / ELF notes. Ivaldi checks `[project].version`, legacy `[tool.poetry].version`, and built wheel metadata before falling back to `[app].version`.
  company-name:
    description: Company name written to native launcher metadata/resources.
    type: str
    example: My Company
  product-name:
    description: Product name written to native launcher metadata/resources.
    type: str
    example: My Application
  file-description:
    description: File description written to native launcher metadata/resources.
    type: str
    example: My packaged Python application
  icon:
    description: Icon embedded natively in Windows PE resources, macOS Mach-O resources, or Linux ELF notes.
    type: str(path)
    example: ./static/mycli.png

```

## Development

Requirements: Rust stable (with `rustfmt`, `clippy`, and `llvm-tools-preview`) and Python 3.11+ with Poetry and `maturin`.

```console
# Build the native launcher host and PyO3 extension into the package tree
python scripts/build_rust.py

# Run tests and strict lint checks
cargo fmt --all -- --check
cargo clippy --all-targets --all-features --workspace -- -D warnings
cargo test --release --workspace
pytest -q

# Build a platform-tagged wheel containing the launcher host and extension
python scripts/build_wheel.py

# Verify a wheel installs and builds a demo app without Rust or uv on PATH
python scripts/check_clean_install.py dist/ivaldi-*.whl

# macOS-only process identity smoke test for executor mode
python scripts/check_macos_keychain.py
```

The workspace enforces strict Clippy lints (`clippy::all`, `correctness`, `suspicious`, `complexity`, `perf`, `style`, `unwrap_used`, `expect_used`, `panic`, `todo`, `unimplemented`, `unreachable`, and `dbg_macro`). The Rust coverage check enforces at least 95% line coverage.

## Migrating from the Python-based release

- The previous metadata configuration section has been replaced by the native `[launcher]` section (`company-name`, `product-name`, `file-description`, `icon`). Legacy metadata `build_args` and underscore aliases are no longer accepted.
- The launcher is built from the Rust workspace. Python internals were removed; the Python package is now only the public shim over `ivaldi._ivaldi`.
- `pip install ivaldi` installs a platform-tagged wheel containing the prebuilt launcher host and the `abi3` PyO3 extension. Building from source requires Rust stable with the components listed in `rust-toolchain.toml`.
- The launch mode lives under `[app]`: `mode = "proxy"` (default) preserves subprocess execution; `mode = "executor"` runs the application in-process inside the launcher binary.
