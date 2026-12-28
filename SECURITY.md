# Security Architecture and Design

Ivaldi turns a Python project into a single native launcher that embeds a payload (wheel, configuration, and in hardened modes pinned toolchains) and installs a managed runtime on first run. This document describes the security model, the trust boundaries, and the mechanisms used by each security tier.

For how to configure `app.security` and the rest of the configuration, see [CONFIG.md](CONFIG.md).

## Security tiers

`app.security` selects one of three tiers. Each tier is a superset of the previous one:

- **`default`** — compatibility mode. The payload checksum is verified on every run; embedded UV/Python checksums are checked against a `.sha256` sidecar fetched at install time when available (a missing sidecar is not an error).
- **`install`** — hardens the supply chain and install surface. UV and Python artifacts are pinned to build-time SHA-256 checksums, insecure TLS options and TLS environment overrides are rejected/scrubbed, and install directories are restricted to the owner (`0700` on Unix).
- **`runtime`** — assumes a hostile network and install target and fails closed. In addition to the `install` hardening, UV and Python archives are embedded in the payload, dependency installs are hash-pinned with `uv --require-hashes`, the installed runtime is verified on every run, and `PYTHON*` environment variables are scrubbed before executing the wrapped application.

| Area | `default` | `install` | `runtime` |
| --- | --- | --- | --- |
| **UV and Python artifact checksums** | Verified against a `.sha256` sidecar fetched at install time from the same server as the download (a missing sidecar is not an error) | SHA-256 of the exact UV and Python distributions is resolved at `ivaldi build` time for each build target and pinned in that target's payload `.ivaldi-security.json`; a missing or malformed checksum fails the build | Same build-time pins as `install` |
| **UV and Python installation** | Downloaded at first run by Ivaldi (UV) or `uv python install` (Python) | Downloaded at first run and verified against the build-time pins; missing or mismatched pins fail closed | Exact pinned archives are embedded in the payload; no network download for UV or Python at install time; embedded hashes are verified before extraction |
| **Dependency installation** | `uv pip install` with the configured arguments and index | Same as `default` (not hash-pinned) | Build generates a per-target `.ivaldi-requirements.txt` with `uv pip compile --generate-hashes` (using the target platform for non-host targets); install runs with `--require-hashes`, so every wheel or sdist is verified against its pinned hash before install/build. Network downloads are allowed unless `app.build.include_wheels = true` embeds wheels. `--no-verify-hashes` is rejected |
| **Dependencies without wheels** | Built from sdist at install time | Built from sdist at install time | Sdist is hash-verified and then built at install time; `app.build.include_wheels = true` can prebuild and embed wheels instead |
| **Insecure TLS options** | Passed through as configured | Build warns and install rejects `--native-tls`, `--allow-insecure-host`, `--no-verify*`, `--insecure`, `--trusted-host`, `--no-check-certificate`, and `--disable-tls` in `uv`/`python` install args and build args | Same as `install` |
| **TLS environment overrides** | Inherited | Scrubbed from uv/pip installs: `UV_INSECURE_HOST`, `UV_NATIVE_TLS`, `PIP_TRUSTED_HOST`, `PIP_CERT`, `PIP_CLIENT_CERT`, `SSL_CERT_FILE`, `SSL_CERT_DIR`, `REQUESTS_CA_BUNDLE`, `CURL_CA_BUNDLE` | Same as `install` |
| **Install directory permissions** | OS umask | Data/install directories are `0700` on Unix; launcher copies are not group/world-writable | Same as `install` |
| **Payload and installed-data integrity** | Payload checksum verified on every run; cached extraction reused | Same as `default` | Build writes a dist integrity manifest whose hash is stored in the launcher footer. Cached extractions are verified against it and re-extracted on mismatch. Install writes a runtime manifest covering the whole installed application (`dist`, `venv`/site-packages, managed Python, and `uv`/`uvx`); on every run the installed `dist` is verified against the launcher payload and the rest of the runtime is verified against that manifest (files and symlinks) immediately before execution. Python bytecode (`__pycache__`, `.pyc`/`.pyo`) is ignored so normal execution does not invalidate the manifest. Embedded archives are skipped at runtime and verified individually at install time. Payload checksum is verified on every run |
| **Wrapped-app environment** | Inherited | Inherited | All `PYTHON*` environment variables (`PYTHONPATH`, `PYTHONHOME`, `PYTHONSTARTUP`, `PYTHONUSERBASE`, `PYTHONINSPECT`, `PYTHONEXECUTABLE`, `PYTHONNOUSERSITE`, `PYTHONSAFEPATH`, `PYTHONWARNINGS`, etc.) are removed before spawning (proxy mode) or initialising/executing (executor mode) the application |
| **Python version resolution** | Passed to `uv python install` as configured | A partial `python.version` (for example `3.14`) resolves to the latest matching patch release for each build target at build time; the exact resolved artifact is pinned | Same as `install` |
| **`python.install_args`** | Passed to `uv python install` | Not applied (the pinned Python archive is installed directly) | Not applied |

## Threat model and trust boundaries

### Goals

- Prevent tampering with the payload and with the installed runtime files that are actually executed.
- Prevent unverified toolchain or dependency artifacts from being used in the hardened tiers.
- Fail closed on checksum, pin, or manifest mismatches.
- Avoid weakening the host environment (no silent privilege escalation, scrubbed environment variables, restricted install directory permissions).

### Root of trust

The **launcher executable is the root of trust** for the embedded payload and the installed `dist/`.

The launcher ends with a fixed footer (`crates/ivaldi-core/src/payload.rs`):

- payload length (u64 little-endian)
- SHA-256 of the payload archive
- SHA-256 of `dist/.ivaldi-dist-manifest.json` (all zeros when the payload has no manifest)
- the magic bytes `IVALDI-PAYLOAD01`

On every run, `extract_payload` reads the footer, verifies the payload checksum, verifies the manifest checksum against the extracted manifest, and (when reusing a cached extraction) re-verifies every non-artifact file against that manifest, re-extracting on mismatch.

The footer hashes are **unkeyed SHA-256 checksums, not signatures**. An attacker who can rewrite the launcher binary can recompute the footer and forge a self-consistent launcher — but at that point they can also simply replace the launcher with any program. The integrity checks therefore protect the installed runtime and payload from tampering by processes/users that cannot rewrite the launcher, and provide tamper-evidence for everything else. On macOS, launchers are ad-hoc signed, so keychain/TCC trust is tied to the binary's CDHash and may prompt again after rebuilding.

### Dist manifest

In `runtime` mode, `ivaldi build` writes a per-target `.ivaldi-dist-manifest.json` in the target's staging directory (the installed Ivaldi package's `dist/<target-triple>/`, before native metadata is injected) listing:

- every regular file under `dist/` (SHA-256), excluding the manifest itself, `.ivaldi-metadata.json`, and nothing else
- every symlink under `dist/` and its target

The manifest's SHA-256 is stored in the launcher footer. At runtime the installed `dist/` manifest must be byte-identical to the manifest inside the launcher payload, and every installed file and symlink must match the manifest exactly: modified, missing, or unexpected files/symlinks all fail verification. Embedded toolchain archives under `.ivaldi-artifacts/` are excluded at runtime because they are verified individually against their pinned hashes at install time and are not used again once installed.

### Runtime manifest

The dist manifest only covers files known at build time. In `runtime` mode, `install_all` writes `.ivaldi-runtime-manifest.json` in the application data directory after installation completes, covering the whole installed application tree:

- `dist/` (including the installed dist manifest)
- `venv/` (site-packages, scripts, symlinks such as the venv Python link)
- managed Python and `uv`/`uvx` binaries under `bin/`
- install markers

Excluded from the runtime manifest:

- the uv `cache/` directory (runtime cache writes do not affect executable files)
- `.ivaldi-runtime-manifest.json` itself
- Python bytecode (`__pycache__/`, `*.pyc`, `*.pyo`) so normal Python execution does not invalidate the manifest

On every run in `runtime` mode, `verify_installed_application` verifies:

1. the installed `dist/` against the launcher payload manifest (as above), and
2. the entire application tree against `.ivaldi-runtime-manifest.json` (files and symlinks).

Verification happens inside the execution path immediately before launching:

- **proxy mode**: `run::run_proxy` verifies immediately before spawning `uv`
- **executor mode**: `run::run_executor` verifies immediately before `dlopen`ing the managed `libpython`

File hashing is parallelized across CPU cores; directory walking and result ordering are deterministic so the same verification error is reported for a given tampering.

### Symlinks

- Payload extraction recreates symlinks from the payload only when their targets are relative and contain no `..`/root/prefix components; unsafe symlink targets cause extraction to fail.
- Manifest verification records symlink targets and requires an exact match. Missing, retargeted, or unexpected symlinks are rejected.

### TOCTOU

Verification is performed as late as possible (immediately before `Command::status()` or `Library::open()`), and the verified tree is kept stable during execution (cache directory excluded, bytecode ignored). A process running as the same user can still race the final syscall or modify files after verification; eliminating that completely requires OS-level execution primitives (e.g. exec-by-fd) that are not portable. In the hardened tiers the application directory is `0700`, so other local users cannot modify it.

### Known limitations

- The runtime manifest lives inside the application data directory. An attacker with write access to that directory (in practice, the same user account, or root) can rewrite the manifest as well as the files. The dist manifest remains anchored to the launcher payload; the runtime manifest is an install-time baseline protected by directory permissions and the fact that the same-user threat can also rewrite the launcher itself.
- Hash pinning an sdist verifies its bytes before the build step runs, but does not prevent the sdist's build backend from executing code on the installing machine. Use `app.build.include_wheels = true` to prebuild and embed wheels at build time instead.
- The `install` and `runtime` tiers rely on the host OS enforcing file permissions (`0700` directories, non-group/world-writable launcher copies). Windows ACL hardening is not equivalent to Unix mode bits.
- `runtime` verification does not cover arbitrary files the wrapped application creates at runtime outside the verified tree (e.g. user data or newly generated Python modules); only the installed runtime is verified.

## Hardening details

### Supply chain

- **Build-time pins**: In `install`/`runtime` modes, `ivaldi build` resolves exact UV and Python artifact URLs and SHA-256 checksums for each configured target and writes them to that target's staging directory (the installed Ivaldi package's `dist/<target-triple>/`) as `.ivaldi-security.json` (the staging directory is per target; the resulting launcher payload contains the target's pins and manifests). A missing or malformed checksum fails the build. Partial `python.version` values (e.g. `3.14`) resolve to the latest matching patch release for the target at build time and are pinned exactly.
- **Install-time verification**: `install` downloads UV/Python and verifies them against the pins, failing closed on mismatch. `runtime` embeds the exact pinned archives in the payload under `.ivaldi-artifacts/` (no network download for UV/Python at install time) and verifies their hashes before extraction.
- **Dependency hash pinning**: `runtime` builds a per-target `.ivaldi-requirements.txt` with `uv pip compile --generate-hashes`, resolving for the target platform for non-host targets, and installs with `--require-hashes`. `--no-verify-hashes` is rejected. Dependencies without wheels are hash-verified as sdists and built at install time (see limitations).
- **Insecure TLS options**: `install`/`runtime` reject `--native-tls`, `--allow-insecure-host`, `--no-verify*`, `--insecure`, `--trusted-host`, `--no-check-certificate`, and `--disable-tls` in `uv`/`python` install and build arguments, and scrub TLS override environment variables (`UV_INSECURE_HOST`, `UV_NATIVE_TLS`, `PIP_TRUSTED_HOST`, `PIP_CERT`, `PIP_CLIENT_CERT`, `SSL_CERT_FILE`, `SSL_CERT_DIR`, `REQUESTS_CA_BUNDLE`, `CURL_CA_BUNDLE`) from uv/pip invocations.

### Execution environment

- **Environment scrubbing**: In `runtime` mode, all `PYTHON*` environment variables are removed before spawning the application in proxy mode or before initialising Python in executor mode. The executor bootstrap also sets `sys.executable`, `sys.prefix`, and related interpreter paths explicitly to the managed runtime/launcher identity so child processes and platform process-identity checks stay consistent.
- **Admin/elevation**: `platform.admin` can require elevation for install, run, both, or neither. Ivaldi never elevates itself; it stops with a message asking to rerun with sudo/Administrator. The launcher refuses ambiguous `--uninstall` invocations with extra arguments.
- **Install directory permissions**: In `install`/`runtime` modes, the application data directory and its subdirectories are created `0700` on Unix and launcher copies are made non-group/world-writable.
- **Uninstall**: `--uninstall` removes the installed runtime, copied command, and managed shell alias; applications requiring admin for installation must also be uninstalled with those privileges.

## Reporting a vulnerability

Please report security issues privately via GitHub Security Advisories on the repository rather than opening a public issue.
