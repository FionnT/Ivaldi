# Configuration

Ivaldi is configured by a `ivaldi.toml` file at the root of the project being wrapped, or by a `[tool.ivaldi]` table in the project's `pyproject.toml`.

For the security architecture behind the `app.security` setting, see [SECURITY.md](SECURITY.md).

## Configuration file discovery and precedence

- A standalone `ivaldi.toml` in the project root is authoritative.
- If no standalone file exists, Ivaldi reads `[tool.ivaldi]` from `pyproject.toml` and writes it to a project-root `ivaldi.toml` before building. Generated files include a schema directive and are refreshed when `[tool.ivaldi]` changes.
- A hand-written standalone `ivaldi.toml` is never overwritten.
- The formal configuration definition is [`ivaldi.schema.json`](ivaldi.schema.json); the same schema describes the object nested under `[tool.ivaldi]`. Defaults are defined in [`crates/ivaldi-core/src/settings.rs`](crates/ivaldi-core/src/settings.rs) and the schema.

## Example

```toml
[app]
mode = "proxy" # or "executor"
security = "default" # or "install" or "runtime"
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
# targets = ["aarch64-apple-darwin"] # optional; omit to build all supported targets
# skip-broken = false # optional; log warnings and continue if a target fails to build

[linux]
name = "My Application"
alias = "my-app"
location = "my-app"
add_to_path = true
admin = false
targets = ["x86_64-unknown-linux-gnu", "aarch64-unknown-linux-gnu"] # optional subset

[windows]
name = "My Application"
alias = "my-app"
location = "MyApplication"
add_to_path = true
admin = false
# targets = ["x86_64-pc-windows-msvc"] # optional; omit to build all supported targets
```

The same configuration can live under `[tool.ivaldi]` in `pyproject.toml`. Prefix each section with `tool.ivaldi`:

```toml
[tool.ivaldi.app]
entrypoint = "my_package.cli:main"
include = ["my_package/**/*"]

[tool.ivaldi.python]
version = "3.14.5"
```

## Configuration reference

### `[app]`

| Key | Type | Description |
| --- | --- | --- |
| `mode` | `"proxy"` (default) \| `"executor"` | Launch mode. `proxy` spawns the managed Python interpreter; `executor` runs the application in-process inside the compiled launcher by loading the managed shared `libpython`. |
| `security` | `"default"` (default) \| `"install"` \| `"runtime"` | Security tier. `default` preserves existing behavior. `install` pins UV and Python artifact checksums at build time, rejects insecure TLS options and environment overrides, fails closed on checksum problems, and restricts install directory permissions. `runtime` additionally embeds the UV and Python artifacts in the payload (no install-time downloads for those artifacts), hash-pins dependency installs so every wheel or sdist is verified against its pinned hash before use (dependency downloads may still use the network unless `app.build.include_wheels` embeds them), verifies the installed runtime (dist, virtual environment, managed Python, and uv) on every run, and scrubs Python environment variables from the wrapped application. For `install` and `runtime`, a partial `python.version` (for example `3.14`) resolves to the latest matching patch release at build time and the exact resolved artifact is pinned. `python.install_args` are not applied because the pinned Python archive is installed directly. Under `runtime`, dependencies without published wheels are built from their hash-verified sdist at install time; `app.build.include_wheels = true` can prebuild and embed them instead. See [SECURITY.md](SECURITY.md) for the full comparison. |
| `version` | string | Fallback application version when project or built wheel metadata does not provide one. Defaults to `0.0.1`. Ivaldi checks `[project].version`, legacy `[tool.poetry].version`, and built wheel metadata before falling back to `[app].version`. |
| `entrypoint` | string | The entrypoint for your application. Can be a module (e.g. `mycli`) or a specific command (e.g. `mycli:main`). |
| `include` | list of globs | Controls which source files are copied to Ivaldi's clean wheel-build stage. `pyproject.toml` is always included. Add any files referenced by the build configuration, such as a README or license. Example: `["*.py"]`. |
| `exclude` | list of globs | Files to exclude by matching pattern. If a file would be excluded but a more specific `include` matches it, the include wins. Example: `["*.pyc"]`. |

#### `[app.build]`

| Key | Type | Description |
| --- | --- | --- |
| `include_wheels` | bool (default `false`) | Prebuild and embed dependency wheels in the payload so installs do not need the network (also recommended under `runtime` when dependencies are sdists; see [SECURITY.md](SECURITY.md)). |
| `all_extras` | bool (default `false`) | Include all optional dependency extras when building/installing the wrapped project. |

#### `[app.install]`

Accepted boolean settings: `strict`, `exact`, `compile_bytecode`. See `ivaldi.schema.json` for the authoritative definition.

### `[uv]` and `[python]`

| Key | Type | Description |
| --- | --- | --- |
| `version` | string | Which Python or UV version to use for your application. `ivaldi build` uses `uv` from `PATH` when its version matches the configured `uv.version`, otherwise a local `.tools` cache for that version (downloading the release if needed); the generated launcher installs the configured managed Python at first run and executor mode loads its shared `libpython`. |
| `install_args` | list of flags | Passed through to the corresponding UV and Python commands. Overwrites defaults; does not merge them. Example: `["--compile"]`. Under `install`/`runtime`, `python.install_args` are not applied. |
| `build_args` | list of flags | (`[uv]` only) Passed through to the corresponding UV commands. Overwrites defaults; does not merge them. Example: `["--compile"]`. |
| `repo` | string | (`[uv]` only) Base URL for UV release downloads. Defaults to the official Astral release endpoint. |

### `[uvx]`

| Key | Type | Description |
| --- | --- | --- |
| `build_args` | list of flags | Passed through to the corresponding UVX commands. Overwrites defaults; does not merge them. Example: `["--compile"]`. |

### `[darwin]`, `[linux]`, `[windows]`

Per-platform settings. `[darwin]` is used on macOS, `[linux]` on Linux, and `[windows]` on Windows.

| Key | Type | Description |
| --- | --- | --- |
| `name` | string | Display/application name for the platform. |
| `location` | string | The name for a specific subdirectory to install the project to, inside the per-user data directory for that platform (`~/Library/Application Support`, `$XDG_DATA_HOME` or `~/.local/share`, `%LOCALAPPDATA%`). Must be a relative path without `..` and not `.`. Example: `mycli`. |
| `alias` | string | Command alias name. On Unix-like systems, Ivaldi adds an idempotent managed alias pointing to the copied launcher (locating the active shell's startup file: `.zshrc`, `.bash_profile`, `.bashrc`, Fish's `config.fish`, or `.profile` as applicable). When `add_to_path` is false no command alias is installed. Must be a command name without path components. |
| `add_to_path` | bool (default `true`) | When true, Ivaldi copies the launcher into the platform bin directory (`~/.local/bin` on macOS and Linux, `%LOCALAPPDATA%\Microsoft\WindowsApps` on Windows). |
| `admin` | `true` \| `false` \| `"install"` \| `"run"` (default `false`) | Requires sudo/administrator privileges for installation or application runs. `install` requires elevation only for first-run installation and exits after installation; `run` requires elevation only for running the installed application; `true` requires it for both; `false` never requires it. Ivaldi does not elevate itself — it stops and asks to be rerun with sudo (or as Administrator on Windows). |
| `targets` | list of target triples (default: all supported targets for that OS) | Rust target triples to build launchers for. Supported triples: `[linux]` — `x86_64-unknown-linux-gnu`, `aarch64-unknown-linux-gnu`, `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`, `armv7-unknown-linux-gnueabihf`, `powerpc64le-unknown-linux-gnu`, `s390x-unknown-linux-gnu`, `riscv64gc-unknown-linux-gnu`; `[darwin]` — `x86_64-apple-darwin`, `aarch64-apple-darwin`; `[windows]` — `x86_64-pc-windows-msvc`, `aarch64-pc-windows-msvc`, `i686-pc-windows-msvc`. When omitted or empty, Ivaldi builds all supported targets for that OS. Names must belong to the section's OS; invalid or cross-OS names fail at parse time, and duplicates are deduplicated. A subset limits builds to those targets. After all targets are built, `ivaldi build` publishes one launcher per target directly into the wrapped project's `dist/` directory as `dist/<alias>-<target-triple>` (or `<alias>-<target-triple>.exe` on Windows). The host target's launcher is also copied to `dist/<alias>` (or `<alias>.exe`) for backward compatibility; each target uses an internal staging directory under the installed Ivaldi package's `dist/<target-triple>/`. For each target, Ivaldi finds the matching native launcher host from `_bin/<target-triple>/ivaldi-launcher` (or `.exe`) if present, the host target's local launcher (including `IVALDI_LAUNCHER_HOST` and `target/release`/`target/debug` dev paths), or a checksum-verified launcher host extracted from the published Ivaldi wheel for that target and cached in the user cache directory (override with `IVALDI_LAUNCHER_HOST_CACHE`). Pure-Python project wheels (`-none-any.whl`) can be built for foreign targets on the host; a platform-specific project wheel with foreign targets fails with an error asking you to remove foreign targets from `[os].targets` or build on each target host. With `app.build.include_wheels = true`, dependency wheels are resolved for the target platform (using `--platform` and `--only-binary=:all:` for non-host targets), so packages without published target wheels fail with guidance to supply wheels or build on that target; `app.build.all_extras` and free-threaded Python ABI selection (such as `3.14t`) are respected. Target lists containing only the host target remain the low-friction path for projects with native extensions or sdists. |
| `skip-broken` | bool (default `false`) | When true, a target whose build fails is skipped with a warning and the remaining targets continue building instead of failing the whole build. When false, any target failure fails the build. |

### `[launcher]`

Native launcher metadata and icon settings. Relative icon paths are resolved from the wrapped project and validated. On Windows, PE VERSIONINFO and icon resources are rewritten natively; on macOS and Linux metadata/icon resources are embedded natively in Mach-O sections / ELF notes.

| Key | Type | Description |
| --- | --- | --- |
| `company-name` | string | Company name written to native launcher metadata/resources. Example: `My Company`. |
| `product-name` | string | Product name written to native launcher metadata/resources. Example: `My Application`. |
| `file-description` | string | File description written to native launcher metadata/resources. Example: `My packaged Python application`. |
| `icon` | path | Icon embedded natively in Windows PE resources, macOS Mach-O resources, or Linux ELF notes. Example: `./static/mycli.png`. |

## Environment and tooling notes

- `uv.version` is honored for all build operations: Ivaldi uses a `uv` from `PATH` only when its version matches the configured `uv.version`; otherwise it uses (and downloads if needed) `.tools/<uv.version>/bin/uv`.
- `IVALDI_LAUNCHER_HOST` can point at a specific native launcher host binary when building during development; it only applies to the host target.
- `IVALDI_LAUNCHER_HOST_CACHE` overrides the cache root for checksum-verified launcher hosts fetched from published Ivaldi wheels for targets without a local launcher host (default root: `ivaldi/launcher-hosts` under the user cache directory; hosts are stored under `<root>/<version>/<target-triple>/`).
- `IVALDI_LAUNCHER_BIN` can point the Python shim (`ivaldi`, `build`, `install`, and `run` entry points) at a specific native `ivaldi-launcher` binary; otherwise it uses the bundled `ivaldi/_bin/ivaldi-launcher` (or `.exe`) or a local `target/release` or `target/debug` build.
- Run the generated launcher with `--uninstall` to remove its installed runtime, copied command, and managed shell alias. The option is available before or after installation and can be run more than once. Applications configured with `admin = "install"` or `admin = true` must be uninstalled with the required privileges.
