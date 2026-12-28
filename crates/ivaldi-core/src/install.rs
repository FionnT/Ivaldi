use anyhow::{anyhow, bail, Context, Result};
use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use crate::paths::{ensure_install_directories, Settings};
use crate::security::{self, SecurityManifest, REQUIREMENTS_FILE};
use crate::status::{output_detail, Status};

const UV_INSTALL_MARKER: &str = ".ivaldi-installed";
const WHEEL_MANIFEST: &str = ".ivaldi-wheel";

/// Report whether the app is installed.
///
/// When a bundled wheel manifest exists the recorded wheel name is compared against the marker,
/// so a mismatched payload counts as not installed.
pub fn is_installed(settings: &Settings) -> bool {
    let marker = settings.app.join(UV_INSTALL_MARKER);
    if !marker.is_file() {
        return false;
    }
    let manifest = settings.dist.join(WHEEL_MANIFEST);
    if manifest.is_file() {
        let marker_wheel = fs::read_to_string(&marker).unwrap_or_default();
        let manifest_wheel = fs::read_to_string(&manifest).unwrap_or_default();
        return marker_wheel.trim() == manifest_wheel.trim();
    }
    true
}

/// Install the app and then transfer ownership of the install tree to the invoking (sudo) user.
///
/// Runs [`install_all`] first and always attempts the ownership fixes afterwards so a failed
/// install still restores ownership of any directories it created.
pub fn install_with_ownership(
    settings: &mut Settings,
    bundled_dist: &Path,
    executable: Option<&Path>,
) -> Result<()> {
    let result = install_all(settings, bundled_dist, executable);
    if let Some(parent) = settings.app.parent() {
        crate::admin::claim_root_owned(&[parent]);
    }
    crate::admin::restore_sudo_ownership(&settings.app);
    result
}

/// Picks the friendliest available name for the app in user-facing output.
fn install_display_name(settings: &Settings) -> String {
    settings
        .config
        .platform
        .alias
        .clone()
        .or_else(|| settings.config.platform.name.clone())
        .unwrap_or_else(|| settings.config.platform.location.clone())
}

/// Runs a prepared command without showing its raw output; on failure, includes the captured
/// output in the returned error so the cause is still visible.
fn run_captured(command: &mut Command, context: &str, failure: &str) -> Result<()> {
    let output = command
        .output()
        .map_err(|error| anyhow!("{context}: {error}"))?;
    if output.status.success() {
        return Ok(());
    }
    let code = output.status.code().unwrap_or(1);
    let detail = output_detail(&output);
    if detail.is_empty() {
        bail!("{failure} failed - exited with code {code}");
    }
    bail!("{failure} failed - exited with code {code}\n{detail}");
}

/// Perform the full install sequence: create and harden directories, install UV, Python and the
/// project, install the alias, mark the install, and run security verification for runtime tiers.
pub fn install_all(
    settings: &mut Settings,
    bundled_dist: &Path,
    executable: Option<&Path>,
) -> Result<()> {
    let name = install_display_name(settings);
    let alias_enabled = settings.config.platform.add_to_path && executable.is_some();
    let mut status = Status::stderr(5 + usize::from(alias_enabled));
    status.heading(&format!("Installing {name}"));
    let result = (|| -> Result<()> {
        status.step(
            "Getting the installation ready",
            Some("Setting up the folders this app needs to run."),
        );
        ensure_install_directories(settings, bundled_dist, true)?;
        harden_install_directories(settings)?;

        status.step(
            "Installing the runtime helper",
            Some("Fetching the small tool that manages Python for this app."),
        );
        install_uv(settings)?;

        let python_step = format!("Installing Python {}", settings.config.python.version);
        status.step(
            &python_step,
            Some("Downloading a private copy of Python for this app."),
        );
        install_python(settings)?;

        let project_step = format!("Installing {name} and its dependencies");
        status.step(
            &project_step,
            Some("Downloading and unpacking the packages this app needs. This can take a moment."),
        );
        install_project(settings)?;

        if alias_enabled {
            let alias = settings
                .config
                .platform
                .alias
                .clone()
                .unwrap_or_else(|| name.clone());
            let alias_step = format!("Making `{alias}` available in your terminal");
            let alias_detail =
                format!("Adding a shortcut so you can type `{alias}` from anywhere.");
            status.step(&alias_step, Some(&alias_detail));
            install_alias(settings, executable)?;
        }

        status.step(
            "Finishing up",
            Some("Checking that everything is in place and ready to go."),
        );
        mark_installed(settings)?;
        if settings.config.security.is_runtime() {
            status.detail("Verifying that every file matches what was built...");
            security::verify_installed_dist(&settings.dist, bundled_dist)?;
            security::write_runtime_manifest(&settings.app)?;
        }
        Ok(())
    })();
    if result.is_ok() {
        status.success(&format!("Installation complete! {name} is ready to use."));
        if alias_enabled {
            if let Some(alias) = settings.config.platform.alias.as_deref() {
                status.line(&format!("You can now run `{alias}` from your terminal."));
            }
        }
    }
    result
}

/// Restrict the install directories to the owner (0700 on unix) for hardened tiers.
///
/// The directories are created by [`ensure_install_directories`]; this is invoked immediately
/// afterwards so the app, bin, uv cache and installed dist are all hardened at rest.
fn harden_install_directories(settings: &Settings) -> Result<()> {
    if !settings.config.security.is_hardened() {
        return Ok(());
    }
    security::harden_directory(&settings.app)?;
    security::harden_directory(&settings.bin)?;
    security::harden_directory(&settings.uv_cache)?;
    security::harden_directory(&settings.dist)?;
    Ok(())
}

/// Return an absolute form of `path`, falling back to the path unchanged when the current
/// directory cannot be determined.
fn absolute_path(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .map(|cwd| cwd.join(path))
            .unwrap_or_else(|_| path.to_path_buf())
    }
}

/// Install UV into the app and bin directories after validating `uv.install_args`.
///
/// Hardened tiers install the pinned artifact from the security manifest; other tiers download
/// and verify the published release.
pub fn install_uv(settings: &Settings) -> Result<()> {
    security::validate_security_args(
        settings.config.security,
        &settings.config.uv.install_args,
        "uv.install_args",
    )?;
    if settings.config.security.is_hardened() {
        return install_uv_pinned(settings);
    }
    install_uv_into(
        &settings.app,
        &settings.bin,
        &settings.config.uv.version,
        &settings.config.uv.repo,
        &settings.config.uv.install_args,
    )
    .map(|_| ())
}

/// Install UV from the pinned security manifest instead of resolving a release and trusting a
/// remote `.sha256` sidecar.
fn install_uv_pinned(settings: &Settings) -> Result<()> {
    fs::create_dir_all(&settings.app)?;
    let manifest = SecurityManifest::load(&settings.dist)?;
    if manifest.security != settings.config.security.as_str() {
        bail!(
            "security manifest tier {:?} does not match app.security {:?}",
            manifest.security,
            settings.config.security.as_str()
        );
    }
    let pin = manifest.uv.ok_or_else(|| {
        anyhow!(
            "app.security = {:?} requires a pinned UV artifact in the security manifest",
            settings.config.security.as_str()
        )
    })?;

    let (archive, remove_after) = if settings.config.security.is_runtime() {
        let embedded = pin.embedded.as_deref().ok_or_else(|| {
            anyhow!("app.security = \"runtime\" requires an embedded UV artifact (uv.embedded)")
        })?;
        let archive = security::artifact_path(&settings.dist, embedded)?;
        if !archive.is_file() {
            bail!("embedded UV artifact is missing: {}", archive.display());
        }
        let actual = security::sha256_file(&archive)?;
        if actual != pin.sha256 {
            bail!(
                "embedded UV artifact checksum mismatch for {}: expected {}, got {}",
                archive.display(),
                pin.sha256,
                actual
            );
        }
        (archive, false)
    } else {
        let url = format!(
            "{repo}/{version}/{release}",
            repo = settings.config.uv.repo,
            version = settings.config.uv.version,
            release = pin.release,
        );
        let downloaded = download_with_retries(&url, &settings.app, Some(&pin.sha256))?;
        let destination = settings.app.join(&pin.release);
        if destination.exists() {
            fs::remove_file(&destination).ok();
        }
        fs::rename(&downloaded, &destination)?;
        (destination, true)
    };

    let result = extract_uv_archive(&archive, &settings.bin);
    if remove_after {
        fs::remove_file(&archive).ok();
    }
    result?;

    let uv = settings.bin.join(format!("uv{}", executable_suffix()));
    let uvx = settings.bin.join(format!("uvx{}", executable_suffix()));
    if !uv.is_file() || !uvx.is_file() {
        bail!("UV archive did not contain the expected executable(s): uv, uvx");
    }
    Ok(())
}

#[cfg(target_os = "windows")]
pub(crate) fn executable_suffix() -> &'static str {
    ".exe"
}

#[cfg(not(target_os = "windows"))]
pub(crate) fn executable_suffix() -> &'static str {
    ""
}

/// Download and extract UV for the current platform into `bin_dir`.
///
/// Uses the network to resolve the release and its published `.sha256` sidecar, checksum-verifying
/// the archive when one is available. Returns the installed `uv` and `uvx` executable paths.
pub fn install_uv_into(
    app_dir: &Path,
    bin_dir: &Path,
    version: &str,
    repo: &str,
    _install_args: &[String],
) -> Result<(PathBuf, PathBuf)> {
    fs::create_dir_all(app_dir)?;
    let release = resolve_release()?;
    let url = format!("{repo}/{version}/{release}");
    let expected_checksum = fetch_expected_checksum(&format!("{url}.sha256"))?;
    let downloaded = download_with_retries(&url, app_dir, expected_checksum.as_deref())?;
    let destination = app_dir.join(&release);
    if destination.exists() {
        fs::remove_file(&destination).ok();
    }
    fs::rename(&downloaded, &destination)?;
    extract_uv_archive(&destination, bin_dir)?;
    fs::remove_file(&destination).ok();
    let uv = bin_dir.join(format!("uv{}", executable_suffix()));
    let uvx = bin_dir.join(format!("uvx{}", executable_suffix()));
    if !uv.is_file() || !uvx.is_file() {
        bail!("UV archive did not contain the expected executable(s): uv, uvx");
    }
    Ok((uv, uvx))
}

/// Resolve the UV release archive name for the current platform.
pub fn resolve_release() -> Result<String> {
    resolve_release_for(std::env::consts::OS, std::env::consts::ARCH, is_musl())
}

/// Resolve the UV release archive name for an explicit [`crate::target::BuildTarget`].
pub fn resolve_release_for_target(target: &crate::target::BuildTarget) -> Result<String> {
    resolve_release_for(target.uv_os_name(), target.arch, target.is_musl())
}

/// Map an OS/arch pair (plus a musl flag) to its UV release archive name, erroring on unsupported
/// combinations.
fn resolve_release_for(os: &str, arch: &str, musl: bool) -> Result<String> {
    let artifact = match (os, arch) {
        ("macos", "aarch64") => "uv-aarch64-apple-darwin.tar.gz",
        ("macos", "x86_64") => "uv-x86_64-apple-darwin.tar.gz",
        ("windows", "aarch64") => "uv-aarch64-pc-windows-msvc.zip",
        ("windows", "x86") => "uv-i686-pc-windows-msvc.zip",
        ("windows", "x86_64") => "uv-x86_64-pc-windows-msvc.zip",
        ("linux", "aarch64") => {
            if musl {
                "uv-aarch64-unknown-linux-musl.tar.gz"
            } else {
                "uv-aarch64-unknown-linux-gnu.tar.gz"
            }
        }
        ("linux", "x86_64") => {
            if musl {
                "uv-x86_64-unknown-linux-musl.tar.gz"
            } else {
                "uv-x86_64-unknown-linux-gnu.tar.gz"
            }
        }
        ("linux", "x86") => {
            if musl {
                "uv-i686-unknown-linux-musl.tar.gz"
            } else {
                "uv-i686-unknown-linux-gnu.tar.gz"
            }
        }
        ("linux", "arm") => {
            if musl {
                "uv-arm-unknown-linux-musleabihf.tar.gz"
            } else {
                "uv-armv7-unknown-linux-gnueabihf.tar.gz"
            }
        }
        ("linux", "powerpc64") => "uv-powerpc64le-unknown-linux-gnu.tar.gz",
        ("linux", "riscv64") => "uv-riscv64gc-unknown-linux-gnu.tar.gz",
        ("linux", "s390x") => "uv-s390x-unknown-linux-gnu.tar.gz",
        _ => bail!("UV does not provide an artifact for {os} on {arch}"),
    };
    Ok(artifact.to_string())
}

/// Detect a musl libc target via the Alpine release file or `ldd --version` output.
pub(crate) fn is_musl() -> bool {
    Path::new("/etc/alpine-release").exists()
        || ldd_reports_musl(
            std::process::Command::new("ldd")
                .arg("--version")
                .output()
                .ok(),
        )
}

fn ldd_reports_musl(output: Option<std::process::Output>) -> bool {
    output.is_some_and(|output| {
        String::from_utf8_lossy(&output.stdout)
            .to_lowercase()
            .contains("musl")
    })
}

/// Fetch the published SHA-256 sidecar for a UV artifact.
///
/// Returns `None` when the sidecar is absent (HTTP 404), and errors on any other failure or when
/// the body is not a 64-character hex checksum.
fn fetch_expected_checksum(url: &str) -> Result<Option<String>> {
    match ureq::get(url).call() {
        Ok(response) => {
            let mut text = String::new();
            response.into_reader().read_to_string(&mut text)?;
            let fields: Vec<&str> = text.split_whitespace().collect();
            if fields.is_empty() || fields[0].len() != 64 {
                bail!("The UV checksum published at {url} is malformed");
            }
            Ok(Some(fields[0].to_ascii_lowercase()))
        }
        Err(ureq::Error::Status(404, _)) => Ok(None),
        Err(error) => Err(anyhow!(
            "Could not fetch the UV checksum from {url}: {error}"
        )),
    }
}

/// Download `url` into `directory`, retrying once after a short delay on failure.
fn download_with_retries(
    url: &str,
    directory: &Path,
    expected_checksum: Option<&str>,
) -> Result<PathBuf> {
    let mut last_error = None;
    for attempt in 1..=2 {
        match download_file(url, directory, expected_checksum) {
            Ok(path) => return Ok(path),
            Err(error) => {
                last_error = Some(error);
                if attempt < 2 {
                    std::thread::sleep(std::time::Duration::from_secs(2));
                }
            }
        }
    }
    Err(last_error.unwrap_or_else(|| anyhow!("Download failed: {url}")))
}

/// Stream `url` into a temporary file in `directory`, verifying the reported content length and,
/// when provided, the SHA-256 checksum. The temporary file is deleted on any validation failure.
fn download_file(url: &str, directory: &Path, expected_checksum: Option<&str>) -> Result<PathBuf> {
    let temporary = directory.join(format!(".uv-download-{}", std::process::id()));
    let response = ureq::get(url)
        .call()
        .map_err(|error| anyhow!("Download of {url} failed: {error}"))?;
    let expected_length = response
        .header("content-length")
        .and_then(|value| value.parse::<u64>().ok());
    let mut reader = response.into_reader();
    let mut file = File::create(&temporary)?;
    let mut digest = Sha256::new();
    let mut written = 0u64;
    let mut buffer = [0u8; 64 * 1024];
    loop {
        let count = reader.read(&mut buffer)?;
        if count == 0 {
            break;
        }
        file.write_all(&buffer[..count])?;
        digest.update(&buffer[..count]);
        written += count as u64;
    }
    file.flush()?;
    if written == 0 {
        fs::remove_file(&temporary).ok();
        bail!("Downloaded an empty file from {url}. Please check the URL passed.");
    }
    if let Some(expected_length) = expected_length {
        if written != expected_length {
            fs::remove_file(&temporary).ok();
            bail!(
                "Download from {url} was truncated: received {written} of {expected_length} bytes"
            );
        }
    }
    if let Some(expected) = expected_checksum {
        let actual = format!("{:x}", digest.finalize());
        if actual != expected {
            fs::remove_file(&temporary).ok();
            bail!("Checksum mismatch for {url}: expected {expected}, got {actual}");
        }
    }
    Ok(temporary)
}

/// Extract a UV `.tar.gz`/`.tgz` or `.zip` archive into `destination`, stripping the archive's
/// top-level directory and preserving unix permission bits. Errors on an unsupported format.
fn extract_uv_archive(archive: &Path, destination: &Path) -> Result<()> {
    fs::create_dir_all(destination)?;
    let name = archive
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default();
    if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        let file = File::open(archive)?;
        let mut tar = tar::Archive::new(GzDecoder::new(file));
        for entry in tar.entries()? {
            let mut entry = entry?;
            let path = entry.path()?.into_owned();
            if let Some(stripped) = strip_archive_root(&path) {
                let target = destination.join(&stripped);
                let mut output = File::create(&target)?;
                std::io::copy(&mut entry, &mut output)?;
                #[cfg(unix)]
                if let Ok(mode) = entry.header().mode() {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(&target, fs::Permissions::from_mode(mode));
                }
            }
        }
    } else if name.ends_with(".zip") {
        let file = File::open(archive)?;
        let mut zip = zip::ZipArchive::new(file)?;
        for index in 0..zip.len() {
            let mut entry = zip.by_index(index)?;
            let path = entry.mangled_name();
            if entry.is_dir() {
                continue;
            }
            if let Some(stripped) = strip_archive_root(&path) {
                let target = destination.join(&stripped);
                let mut output = File::create(&target)?;
                std::io::copy(&mut entry, &mut output)?;
            }
        }
    } else {
        bail!("Unsupported archive format: {}", archive.display());
    }
    Ok(())
}

/// Strip the leading path component from an archive entry.
///
/// Returns the single remaining component, or `None` when the entry is empty or leaves a nested
/// remainder.
fn strip_archive_root(path: &Path) -> Option<PathBuf> {
    let components: Vec<_> = path.components().collect();
    match components.len() {
        0 => None,
        1 => Some(components[0].as_os_str().into()),
        _ => {
            let stripped: PathBuf = components[1..].iter().collect();
            if stripped.components().count() == 1 {
                Some(stripped)
            } else {
                None
            }
        }
    }
}

/// Build the environment for spawning `uv`: ambient variables with virtualenv/conda overrides
/// removed (and TLS variables removed for hardened tiers), plus managed-Python settings.
fn uv_environment(settings: &Settings) -> Vec<(String, String)> {
    let mut env = Vec::new();
    for (key, value) in std::env::vars() {
        if matches!(
            key.as_str(),
            "CONDA_PREFIX" | "PYENV_VERSION" | "VIRTUAL_ENV"
        ) {
            continue;
        }
        if settings.config.security.is_hardened() && security::is_tls_env_var(&key) {
            continue;
        }
        env.push((key, value));
    }
    env.push((
        "UV_PYTHON_INSTALL_DIR".to_string(),
        settings
            .bin
            .canonicalize()
            .unwrap_or_else(|_| settings.bin.clone())
            .to_string_lossy()
            .into_owned(),
    ));
    env.push(("UV_MANAGED_PYTHON".to_string(), "1".to_string()));
    env
}

/// Install the configured Python with `uv`, then create the venv from the managed interpreter.
///
/// Validates `python.install_args` and rejects an interpreter that `uv` resolves outside the
/// managed install directory. Executes `uv` processes; hardened tiers use [`install_python_pinned`].
pub fn install_python(settings: &mut Settings) -> Result<()> {
    security::validate_security_args(
        settings.config.security,
        &settings.config.python.install_args,
        "python.install_args",
    )?;
    if settings.config.security.is_hardened() {
        return install_python_pinned(settings);
    }
    let env = uv_environment(settings);
    let mut command = Command::new(&settings.uv);
    command
        .arg("python")
        .arg("install")
        .arg(&settings.config.python.version)
        .arg("--cache-dir")
        .arg(&settings.uv_cache)
        .arg("-i")
        .arg(&settings.bin);
    for flag in &settings.config.python.install_args {
        command.arg(flag);
    }
    command.arg("--directory").arg(&settings.app);
    command.env_clear().envs(env.clone());
    run_captured(
        &mut command,
        "could not run uv python install",
        "Python install",
    )?;

    let output = Command::new(&settings.uv)
        .arg("python")
        .arg("find")
        .arg(&settings.config.python.version)
        .arg("--managed-python")
        .arg("--no-python-downloads")
        .arg("--no-config")
        .arg("--resolve-links")
        .env_clear()
        .envs(env.clone())
        .output()
        .context("could not run uv python find")?;
    if !output.status.success() {
        bail!(
            "Python lookup failed - exited with code {:?}",
            output.status.code().unwrap_or(1)
        );
    }
    let managed_python = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    let managed_python = managed_python.canonicalize().unwrap_or(managed_python);
    let bin_root = settings
        .bin
        .canonicalize()
        .unwrap_or_else(|_| settings.bin.clone());
    if !managed_python.starts_with(&bin_root) {
        bail!(
            "uv selected a Python outside its managed install directory: {}",
            managed_python.display()
        );
    }

    if settings.venv.exists() {
        fs::remove_dir_all(&settings.venv)?;
    }
    let mut command = Command::new(&settings.uv);
    command
        .arg("venv")
        .arg(
            settings
                .venv
                .canonicalize()
                .unwrap_or_else(|_| settings.venv.clone()),
        )
        .arg("--python")
        .arg(managed_python.canonicalize().unwrap_or(managed_python))
        .arg("--managed-python")
        .arg("--no-python-downloads")
        .arg("--no-config")
        .arg("--cache-dir")
        .arg(&settings.uv_cache)
        .env_clear()
        .envs(env);
    run_captured(
        &mut command,
        "could not run uv venv",
        "Virtual environment creation",
    )?;
    Ok(())
}

/// Install Python from the pinned security manifest instead of resolving a download via `uv`.
fn install_python_pinned(settings: &mut Settings) -> Result<()> {
    fs::create_dir_all(&settings.app)?;
    fs::create_dir_all(&settings.bin)?;
    let manifest = SecurityManifest::load(&settings.dist)?;
    if manifest.security != settings.config.security.as_str() {
        bail!(
            "security manifest tier {:?} does not match app.security {:?}",
            manifest.security,
            settings.config.security.as_str()
        );
    }
    let pin = manifest.python.ok_or_else(|| {
        anyhow!(
            "app.security = {:?} requires a pinned Python artifact in the security manifest",
            settings.config.security.as_str()
        )
    })?;

    let (archive, remove_after) = if settings.config.security.is_runtime() {
        let embedded = pin.embedded.as_deref().ok_or_else(|| {
            anyhow!(
                "app.security = \"runtime\" requires an embedded Python artifact (python.embedded)"
            )
        })?;
        let archive = security::artifact_path(&settings.dist, embedded)?;
        if !archive.is_file() {
            bail!("embedded Python artifact is missing: {}", archive.display());
        }
        let actual = security::sha256_file(&archive)?;
        if actual != pin.sha256 {
            bail!(
                "embedded Python artifact checksum mismatch for {}: expected {}, got {}",
                archive.display(),
                pin.sha256,
                actual
            );
        }
        (archive, false)
    } else {
        let downloaded = download_with_retries(&pin.url, &settings.app, Some(&pin.sha256))?;
        (downloaded, true)
    };

    let destination = settings.bin.join(&pin.key);
    if destination.exists() {
        fs::remove_dir_all(&destination)?;
    }
    let result = extract_python_archive(&archive, &destination);
    if remove_after {
        fs::remove_file(&archive).ok();
    }
    result?;

    let extracted_python = locate_extracted_python(&destination)?;

    if settings.venv.exists() {
        fs::remove_dir_all(&settings.venv)?;
    }
    let env: Vec<(String, String)> = uv_environment(settings)
        .into_iter()
        .filter(|(key, _)| key != "UV_MANAGED_PYTHON")
        .collect();
    let mut command = Command::new(&settings.uv);
    command
        .arg("venv")
        .arg(
            settings
                .venv
                .canonicalize()
                .unwrap_or_else(|_| settings.venv.clone()),
        )
        .arg("--python")
        .arg(extracted_python.canonicalize().unwrap_or(extracted_python))
        .arg("--no-python-downloads")
        .arg("--no-config")
        .arg("--cache-dir")
        .arg(&settings.uv_cache)
        .env_clear()
        .envs(env);
    run_captured(
        &mut command,
        "could not run uv venv",
        "Virtual environment creation",
    )?;

    security::harden_directory(&destination)?;
    security::harden_directory(&settings.venv)?;
    Ok(())
}

/// Extract a `python-build-standalone` `.tar.gz` archive, stripping its leading `python/`
/// component into `destination` and preserving unix permission bits.
fn extract_python_archive(archive: &Path, destination: &Path) -> Result<()> {
    fs::create_dir_all(destination)?;
    let file =
        File::open(archive).with_context(|| format!("could not read {}", archive.display()))?;
    let mut tar = tar::Archive::new(GzDecoder::new(file));
    for entry in tar.entries()? {
        let mut entry = entry?;
        let path = entry.path()?.into_owned();
        if path.is_absolute()
            || path.components().any(|component| {
                matches!(
                    component,
                    Component::ParentDir | Component::RootDir | Component::Prefix(_)
                )
            })
        {
            continue;
        }
        let mut components = path.components();
        if components.next().is_none() {
            continue;
        }
        let stripped = components.as_path().to_path_buf();
        if stripped.as_os_str().is_empty() {
            continue;
        }
        let target = destination.join(&stripped);
        match entry.header().entry_type() {
            tar::EntryType::Directory => {
                fs::create_dir_all(&target)?;
            }
            tar::EntryType::Regular => {
                if let Some(parent) = target.parent() {
                    fs::create_dir_all(parent)?;
                }
                let mut output = File::create(&target)?;
                std::io::copy(&mut entry, &mut output)?;
                #[cfg(unix)]
                if let Ok(mode) = entry.header().mode() {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(&target, fs::Permissions::from_mode(mode));
                }
            }
            tar::EntryType::Symlink => {
                // python-build-standalone links `bin/python3` and `bin/python` to `bin/python3.X`;
                // recreating them is required to locate the interpreter. Only safe relative
                // targets are honoured.
                #[cfg(unix)]
                if let Ok(Some(link)) = entry.link_name() {
                    if !link.is_absolute()
                        && !link.components().any(|component| {
                            matches!(
                                component,
                                Component::ParentDir | Component::RootDir | Component::Prefix(_)
                            )
                        })
                    {
                        if let Some(parent) = target.parent() {
                            fs::create_dir_all(parent)?;
                        }
                        if target.symlink_metadata().is_ok() {
                            fs::remove_file(&target).ok();
                        }
                        let _ = std::os::unix::fs::symlink(&link, &target);
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Locate the interpreter inside an extracted python-build-standalone directory.
fn locate_extracted_python(destination: &Path) -> Result<PathBuf> {
    locate_extracted_python_for(destination, cfg!(target_os = "windows"))
}

/// Locate the interpreter inside an extracted python-build-standalone directory, erroring when the
/// expected executable is missing.
fn locate_extracted_python_for(destination: &Path, windows: bool) -> Result<PathBuf> {
    let candidate = if windows {
        destination.join("python.exe")
    } else {
        let python3 = destination.join("bin").join("python3");
        if python3.is_file() {
            python3
        } else {
            destination.join("bin").join("python")
        }
    };
    if !candidate.is_file() {
        bail!(
            "could not locate the extracted Python interpreter in {}",
            destination.display()
        );
    }
    Ok(candidate)
}

/// Resolve the project wheel to install from `dist`.
///
/// Uses the `.ivaldi-wheel` manifest when present (rejecting path-like names); otherwise expects
/// exactly one `.whl` file and errors otherwise.
fn handle_wheel(settings: &Settings) -> Result<PathBuf> {
    let manifest = settings.dist.join(WHEEL_MANIFEST);
    if manifest.is_file() {
        let wheel_name = fs::read_to_string(&manifest)?.trim().to_string();
        if wheel_name.is_empty()
            || Path::new(&wheel_name).file_name().and_then(|v| v.to_str())
                != Some(wheel_name.as_str())
        {
            bail!("The bundled wheel manifest is invalid");
        }
        let wheel = settings.dist.join(&wheel_name);
        if !wheel.is_file() {
            bail!("The bundled project wheel is missing: {wheel_name}");
        }
        return Ok(wheel);
    }
    let mut wheels = Vec::new();
    for entry in fs::read_dir(&settings.dist)? {
        let entry = entry?;
        if entry.path().extension().and_then(|v| v.to_str()) == Some("whl")
            && entry.path().is_file()
        {
            wheels.push(entry.path());
        }
    }
    wheels.sort();
    if wheels.len() == 1 {
        Ok(wheels.remove(0))
    } else {
        bail!("Could not find the wheel for the program on install! Something went wrong.")
    }
}

/// Read the `Provides-Extra` values from the wheel's `dist-info` metadata, sorted and deduped.
pub fn wheel_extras(wheel: &Path) -> Result<Vec<String>> {
    let file = File::open(wheel)?;
    let mut zip = zip::ZipArchive::new(file)?;
    let mut extras = Vec::new();
    for index in 0..zip.len() {
        let mut entry = zip.by_index(index)?;
        let name = entry.name().to_string();
        if name.ends_with(".dist-info/METADATA") {
            let mut text = String::new();
            entry.read_to_string(&mut text)?;
            for line in text.lines() {
                if let Some(value) = line.strip_prefix("Provides-Extra:") {
                    let value = value.trim();
                    if !value.is_empty() {
                        extras.push(value.to_string());
                    }
                }
            }
        }
    }
    extras.sort();
    extras.dedup();
    Ok(extras)
}

/// Install the project wheel into the venv with `uv pip`, optionally appending every wheel extra.
///
/// Validates `uv.install_args`; `include_wheels` forces an offline install from `dist`, and
/// runtime tiers delegate to [`install_project_strict`]. Executes the `uv` process.
pub fn install_project(settings: &Settings) -> Result<()> {
    security::validate_security_args(
        settings.config.security,
        &settings.config.uv.install_args,
        "uv.install_args",
    )?;
    let wheel = handle_wheel(settings)?;
    let mut requirement = wheel
        .canonicalize()
        .unwrap_or(wheel.clone())
        .to_string_lossy()
        .into_owned();
    if settings.config.app.all_extras {
        let extras = wheel_extras(&wheel)?;
        if !extras.is_empty() {
            requirement.push_str(&format!("[{}]", extras.join(",")));
        }
    }

    if settings.config.security.is_runtime() {
        return install_project_strict(settings);
    }

    let mut command = Command::new(&settings.uv);
    command
        .arg("pip")
        .arg("install")
        .arg(&requirement)
        .arg("--cache-dir")
        .arg(&settings.uv_cache)
        .arg("--python")
        .arg(absolute_path(&settings.python));
    for flag in &settings.config.uv.install_args {
        command.arg(flag);
    }
    if settings.config.app.include_wheels {
        command.arg("--no-index");
    }
    command
        .arg("--find-links")
        .arg(&settings.dist)
        .arg("--directory")
        .arg(&settings.dist);
    if settings.config.security.is_hardened() {
        security::scrub_tls_env(&mut command);
    }
    run_captured(
        &mut command,
        "could not run uv pip install",
        "Project install",
    )?;
    Ok(())
}

/// Runtime dependency install: install exclusively from a hashed requirements file.
///
/// `--require-hashes` verifies every wheel or sdist against its pinned hash before it is
/// installed or built. `--directory` (and the working directory) keep relative `./<wheel>`
/// entries resolvable.
fn install_project_strict(settings: &Settings) -> Result<()> {
    let requirements = settings.dist.join(REQUIREMENTS_FILE);
    if !requirements.is_file() {
        bail!(
            "app.security = \"runtime\" requires a hashed requirements file at {}",
            requirements.display()
        );
    }
    let mut command = Command::new(&settings.uv);
    command
        .arg("pip")
        .arg("install")
        .arg("-r")
        .arg(&requirements);
    // User-configured flags go first so the security-critical flags below always win.
    let mut arguments: Vec<String> = Vec::new();
    for flag in &settings.config.uv.install_args {
        if !arguments.contains(flag) {
            arguments.push(flag.clone());
        }
    }
    if !arguments
        .iter()
        .any(|argument| argument == "--require-hashes")
    {
        arguments.push("--require-hashes".to_string());
    }
    command.args(&arguments);
    command
        .arg("--python")
        .arg(absolute_path(&settings.python))
        .arg("--cache-dir")
        .arg(&settings.uv_cache);
    if settings.config.app.include_wheels {
        command
            .arg("--no-index")
            .arg("--find-links")
            .arg(&settings.dist);
    }
    command
        .arg("--directory")
        .arg(&settings.dist)
        .current_dir(&settings.dist);
    security::scrub_tls_env(&mut command);
    run_captured(
        &mut command,
        "could not run uv pip install",
        "Project install",
    )?;
    Ok(())
}

/// Write the `.ivaldi-installed` marker recording the installed wheel name, taken from the dist
/// wheel manifest; errors when that manifest is absent.
pub fn mark_installed(settings: &Settings) -> Result<()> {
    let manifest = settings.dist.join(WHEEL_MANIFEST);
    if !manifest.is_file() {
        bail!("The installed payload does not contain a wheel manifest");
    }
    let wheel_name = fs::read_to_string(manifest)?.trim().to_string();
    fs::write(settings.app.join(UV_INSTALL_MARKER), wheel_name)?;
    Ok(())
}

/// Resolve the platform command name for `alias`, applying the Windows `.exe` suffix.
fn command_name(alias: &str) -> Result<String> {
    command_name_for(alias, cfg!(target_os = "windows"))
}

/// Validate `alias` as a bare command name (rejecting empty, `.`/`..` and path separators) and
/// apply the Windows `.exe` suffix.
fn command_name_for(alias: &str, windows: bool) -> Result<String> {
    if alias.is_empty()
        || alias == "."
        || alias == ".."
        || alias.contains('/')
        || alias.contains('\\')
    {
        bail!("platform.alias must be a command name without path components");
    }
    if windows && !alias.to_ascii_lowercase().ends_with(".exe") {
        return Ok(format!("{alias}.exe"));
    }
    Ok(alias.to_string())
}

/// Copy the launcher executable into the exec directory under the configured alias and, on unix,
/// install the shell alias and PATH entry.
///
/// Returns `None` when `platform.add_to_path` is disabled or no executable is provided. On unix
/// this edits the user's shell config files and claims root ownership of the created paths.
pub fn install_alias(settings: &Settings, executable: Option<&Path>) -> Result<Option<PathBuf>> {
    if !settings.config.platform.add_to_path {
        return Ok(None);
    }
    let executable = match executable {
        Some(path) => path,
        None => return Ok(None),
    };
    let alias = settings
        .config
        .platform
        .alias
        .as_deref()
        .ok_or_else(|| anyhow!("Missing required Ivaldi setting: platform.alias"))?;
    let alias = command_name(alias)?;
    let source = executable
        .canonicalize()
        .unwrap_or_else(|_| executable.to_path_buf());
    if !source.is_file() {
        bail!(
            "Could not find the launcher executable: {}",
            source.display()
        );
    }
    let destination = settings.exec.join(&alias);
    if source
        != destination
            .canonicalize()
            .unwrap_or_else(|_| destination.clone())
    {
        fs::create_dir_all(&settings.exec).ok();
        let temporary = settings
            .exec
            .join(format!(".{}.{}", alias, std::process::id()));
        fs::copy(&source, &temporary)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&temporary)?.permissions().mode();
            fs::set_permissions(&temporary, fs::Permissions::from_mode(mode | 0o111))?;
        }
        if settings.config.security.is_hardened() {
            security::harden_file(&temporary)?;
        }
        if destination.exists() {
            fs::remove_file(&destination).ok();
        }
        fs::rename(&temporary, &destination)?;
    }
    if settings.config.security.is_hardened() {
        security::harden_file(&destination)?;
    }
    #[cfg(unix)]
    {
        let (config, syntax) = shell_config_in(&settings.home, &settings.shell);
        install_shell_alias(alias.as_str(), &destination, &config, syntax)?;
        install_shell_path(&settings.exec, &config, syntax)?;
        crate::admin::claim_root_owned(&[&settings.exec, &destination, &config]);
    }
    Ok(Some(destination))
}

/// Resolve the shell config file and syntax for the current shell on unix.
#[cfg(unix)]
fn shell_config_in(home: &Path, shell: &str) -> (PathBuf, &'static str) {
    shell_config_for(home, shell, cfg!(target_os = "macos"))
}

/// Map a shell name to its config file and syntax, defaulting to `~/.profile` (posix).
#[cfg(unix)]
fn shell_config_for(home: &Path, shell: &str, macos: bool) -> (PathBuf, &'static str) {
    let name = Path::new(shell)
        .file_name()
        .and_then(|v| v.to_str())
        .unwrap_or("");
    match name {
        "zsh" => (home.join(".zshrc"), "posix"),
        "bash" => (
            if macos {
                home.join(".bash_profile")
            } else {
                home.join(".bashrc")
            },
            "posix",
        ),
        "fish" => (home.join(".config/fish/config.fish"), "fish"),
        _ => (home.join(".profile"), "posix"),
    }
}

/// Quote a value for safe embedding in a posix shell config by wrapping it in single quotes and
/// escaping embedded single quotes.
#[cfg(unix)]
fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

/// Canonicalize a shell config path, falling back to the original when it does not yet exist.
#[cfg(unix)]
fn resolve_config_path(config: &Path) -> PathBuf {
    config
        .canonicalize()
        .unwrap_or_else(|_| config.to_path_buf())
}

/// Atomically replace `config` with `content` via a temporary file, preserving existing
/// permissions and removing the temporary file on failure.
#[cfg(unix)]
fn write_config_atomic(config: &Path, content: &str) -> Result<()> {
    let parent = config.parent().unwrap_or_else(|| Path::new("."));
    fs::create_dir_all(parent)?;
    let name = config
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("config");
    let temporary = parent.join(format!(".{name}.ivaldi-{}", std::process::id()));
    fs::write(&temporary, content)?;
    if let Ok(metadata) = fs::metadata(config) {
        if let Err(error) = fs::set_permissions(&temporary, metadata.permissions()) {
            let _ = fs::remove_file(&temporary);
            return Err(error.into());
        }
    }
    if let Err(error) = fs::rename(&temporary, config) {
        let _ = fs::remove_file(&temporary);
        return Err(error.into());
    }
    Ok(())
}

/// Insert or replace an ivaldi-managed block delimited by `start_marker`/`end_marker` in the shell
/// config, appending it when absent, then write the file atomically.
#[cfg(unix)]
fn upsert_managed_block(
    config: &Path,
    start_marker: &str,
    end_marker: &str,
    block: &str,
) -> Result<()> {
    let config = resolve_config_path(config);
    let mut content = if config.is_file() {
        fs::read_to_string(&config)?
    } else {
        String::new()
    };
    if let Some(start) = content.find(start_marker) {
        if let Some(end_rel) = content[start + start_marker.len()..].find(end_marker) {
            let mut end = start + start_marker.len() + end_rel + end_marker.len();
            if end < content.len() && content.as_bytes()[end] == b'\n' {
                end += 1;
            }
            content = format!("{}{}{}", &content[..start], block, &content[end..]);
        } else {
            if !content.is_empty() && !content.ends_with('\n') {
                content.push('\n');
            }
            content.push_str(block);
        }
    } else {
        if !content.is_empty() && !content.ends_with('\n') {
            content.push('\n');
        }
        content.push_str(block);
    }
    write_config_atomic(&config, &content)
}

/// Install a shell `alias` line pointing at `source` as a managed block in the shell config.
#[cfg(unix)]
fn install_shell_alias(alias: &str, source: &Path, config: &Path, syntax: &str) -> Result<()> {
    let quoted = shell_quote(&source.to_string_lossy());
    let command = if syntax == "fish" {
        format!("alias {alias} {quoted}")
    } else {
        format!("alias {alias}={quoted}")
    };
    let start = format!("# >>> ivaldi alias: {alias} >>>");
    let end = format!("# <<< ivaldi alias: {alias} <<<");
    upsert_managed_block(
        config,
        &start,
        &end,
        &format!("{start}\n{command}\n{end}\n"),
    )
}

/// Ensure `directory` is on `PATH` by upserting a managed block in the shell config.
#[cfg(unix)]
fn install_shell_path(directory: &Path, config: &Path, syntax: &str) -> Result<()> {
    let quoted = shell_quote(&directory.to_string_lossy());
    let command = if syntax == "fish" {
        format!("contains -- {quoted} $PATH; or set -gx PATH $PATH {quoted}")
    } else {
        format!("case \":$PATH:\" in *:{quoted}:*) ;; *) export PATH=\"$PATH:\"{quoted} ;; esac")
    };
    let start = format!("# >>> ivaldi path: {} >>>", directory.display());
    let end = format!("# <<< ivaldi path: {} <<<", directory.display());
    upsert_managed_block(
        config,
        &start,
        &end,
        &format!("{start}\n{command}\n{end}\n"),
    )
}

/// Remove the app directory, the installed command and, on unix, the managed shell alias.
pub fn uninstall(settings: &Settings) -> Result<()> {
    if settings.app.is_symlink() || settings.app.is_file() {
        fs::remove_file(&settings.app).ok();
    } else if settings.app.is_dir() {
        fs::remove_dir_all(&settings.app)?;
    }
    if settings.config.platform.add_to_path {
        if let Some(alias) = settings.config.platform.alias.as_deref() {
            let name = command_name(alias)?;
            let destination = settings.exec.join(name);
            remove_command(&destination)?;
            if !cfg!(target_os = "windows") {
                remove_shell_alias_in(&settings.home, alias)?;
            }
        }
    }
    Ok(())
}

/// Remove the installed command, tolerating a Windows failure to delete a running executable.
fn remove_command(destination: &Path) -> Result<()> {
    remove_command_for(destination, cfg!(target_os = "windows"))
}

/// Delete `destination` if present, ignoring deletion errors on Windows.
fn remove_command_for(destination: &Path, windows: bool) -> Result<()> {
    if destination.exists() {
        match fs::remove_file(destination) {
            Ok(()) => {}
            Err(error) if windows => {
                let _ = error;
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

/// Remove every ivaldi-managed alias block for `alias` from the user's shell config files.
#[cfg(unix)]
fn remove_shell_alias_in(home: &Path, alias: &str) -> Result<()> {
    let configs = [
        home.join(".zshrc"),
        home.join(".bash_profile"),
        home.join(".bashrc"),
        home.join(".config/fish/config.fish"),
        home.join(".profile"),
    ];
    let start_marker = format!("# >>> ivaldi alias: {alias} >>>");
    let end_marker = format!("# <<< ivaldi alias: {alias} <<<");
    for config in configs {
        if !config.is_file() {
            continue;
        }
        let config = resolve_config_path(&config);
        let mut content = fs::read_to_string(&config)?;
        let original = content.clone();
        while let Some(start) = content.find(&start_marker) {
            let Some(end_rel) = content[start + start_marker.len()..].find(&end_marker) else {
                break;
            };
            let mut end = start + start_marker.len() + end_rel + end_marker.len();
            if end < content.len() && content.as_bytes()[end] == b'\n' {
                end += 1;
            }
            content.replace_range(start..end, "");
        }
        if content != original {
            write_config_atomic(&config, &content)?;
        }
    }
    Ok(())
}

/// No-op on platforms without shell config files.
#[cfg(not(unix))]
fn remove_shell_alias_in(_home: &Path, _alias: &str) -> Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn temp_root(name: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
        let root =
            std::env::temp_dir().join(format!("ivaldi-install-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root)?;
        Ok(root)
    }

    fn settings_for(root: &Path) -> Result<Settings, Box<dyn std::error::Error>> {
        let config = crate::config::parse_config(
            "[app]\nmode = \"proxy\"\nentrypoint = \"pkg:main\"\n[python]\nversion = \"3.14.5\"\n[darwin]\nlocation = \"app\"\nalias = \"app\"\n[linux]\nlocation = \"app\"\nalias = \"app\"\n[windows]\nlocation = \"app\"\nalias = \"app\"\n",
        )?;
        let mut settings = crate::paths::set_platform_home(config)?;
        settings.app = root.join("app");
        settings.exec = root.join("bin");
        settings.bin = settings.app.join("bin");
        settings.venv = settings.app.join("venv");
        settings.uv_cache = settings.app.join("cache");
        settings.uv = settings.bin.join("uv");
        settings.uvx = settings.bin.join("uvx");
        settings.python = settings.venv.join("bin/python");
        settings.dist = root.join("dist");
        settings.home = root.join("home");
        settings.shell = "/bin/zsh".to_string();
        Ok(settings)
    }

    #[cfg(unix)]
    fn executable_script(path: &Path, body: &str) -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt;
        fs::create_dir_all(path.parent().ok_or("missing parent")?)?;
        fs::write(path, format!("#!/bin/sh\n{body}\n"))?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
        crate::settle_script();
        Ok(())
    }

    #[test]
    fn resolves_release_for_supported_and_unsupported_platforms(
    ) -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(
            resolve_release_for("macos", "aarch64", false)?,
            "uv-aarch64-apple-darwin.tar.gz"
        );
        assert_eq!(
            resolve_release_for("macos", "x86_64", false)?,
            "uv-x86_64-apple-darwin.tar.gz"
        );
        assert_eq!(
            resolve_release_for("windows", "aarch64", false)?,
            "uv-aarch64-pc-windows-msvc.zip"
        );
        assert_eq!(
            resolve_release_for("windows", "x86", false)?,
            "uv-i686-pc-windows-msvc.zip"
        );
        assert_eq!(
            resolve_release_for("windows", "x86_64", false)?,
            "uv-x86_64-pc-windows-msvc.zip"
        );
        assert_eq!(
            resolve_release_for("linux", "aarch64", true)?,
            "uv-aarch64-unknown-linux-musl.tar.gz"
        );
        assert_eq!(
            resolve_release_for("linux", "x86_64", false)?,
            "uv-x86_64-unknown-linux-gnu.tar.gz"
        );
        assert_eq!(
            resolve_release_for("linux", "x86", true)?,
            "uv-i686-unknown-linux-musl.tar.gz"
        );
        assert_eq!(
            resolve_release_for("linux", "arm", false)?,
            "uv-armv7-unknown-linux-gnueabihf.tar.gz"
        );
        assert_eq!(
            resolve_release_for("linux", "powerpc64", false)?,
            "uv-powerpc64le-unknown-linux-gnu.tar.gz"
        );
        assert_eq!(
            resolve_release_for("linux", "riscv64", false)?,
            "uv-riscv64gc-unknown-linux-gnu.tar.gz"
        );
        assert_eq!(
            resolve_release_for("linux", "s390x", false)?,
            "uv-s390x-unknown-linux-gnu.tar.gz"
        );
        assert!(resolve_release_for("plan9", "x86_64", false).is_err());
        let _ = resolve_release();
        let _ = is_musl();
        assert!(!ldd_reports_musl(None));
        assert!(ldd_reports_musl(Some(std::process::Output {
            status: std::process::ExitStatus::default(),
            stdout: b"musl libc".to_vec(),
            stderr: Vec::new(),
        })));
        Ok(())
    }

    fn serve_once(responses: Vec<(String, Vec<u8>)>) -> Result<String, Box<dyn std::error::Error>> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        std::thread::spawn(move || {
            for (path, body) in responses {
                let Ok((mut stream, _)) = listener.accept() else {
                    continue;
                };
                let mut buffer = [0u8; 4096];
                let _ = stream.read(&mut buffer);
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&body);
                let _ = path;
            }
        });
        Ok(format!("http://{address}"))
    }

    #[test]
    fn downloads_files_and_fetches_checksums() -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_root("download")?;
        let archive = b"archive".to_vec();
        let checksum = format!("{:x}  file\n", Sha256::digest(&archive));
        let base = serve_once(vec![
            ("/file".to_string(), archive.clone()),
            ("/file.sha256".to_string(), checksum.into_bytes()),
            ("/empty".to_string(), Vec::new()),
        ])?;
        let downloaded = download_file(&format!("{base}/file"), &root, None)?;
        assert_eq!(fs::read(&downloaded)?, archive);
        let expected =
            fetch_expected_checksum(&format!("{base}/file.sha256"))?.ok_or("missing checksum")?;
        assert_eq!(expected.len(), 64);
        assert!(download_file(&format!("{base}/empty"), &root, None).is_err());
        assert!(download_file(
            &format!("{base}/file"),
            &root,
            Some("0".repeat(64).as_str())
        )
        .is_err());

        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        std::thread::spawn(move || {
            for _ in 0..2 {
                let Ok((mut stream, _)) = listener.accept() else {
                    continue;
                };
                let mut buffer = [0u8; 4096];
                let _ = stream.read(&mut buffer);
                let _ = stream.write_all(
                    b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
                );
            }
        });
        assert_eq!(
            fetch_expected_checksum(&format!("http://{addr}/missing.sha256"))?,
            None
        );
        let malformed = serve_once(vec![("/bad.sha256".to_string(), b"nonsense".to_vec())])?;
        assert!(fetch_expected_checksum(&format!("{malformed}/bad.sha256")).is_err());
        let _ = download_with_retries(&format!("http://{addr}/bad"), &root, None);
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[test]
    fn extracts_uv_archives() -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_root("extract")?;
        let destination = root.join("bin");
        let tar_path = root.join("uv-test.tar.gz");
        {
            let file = File::create(&tar_path)?;
            let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::default());
            let mut archive = tar::Builder::new(encoder);
            for name in ["uv", "uvx"] {
                let mut header = tar::Header::new_gnu();
                header.set_size(2);
                header.set_mode(0o755);
                header.set_cksum();
                archive.append_data(&mut header, format!("top/{name}"), &b"hi"[..])?;
            }
            archive.finish()?;
        }
        extract_uv_archive(&tar_path, &destination)?;
        assert!(destination.join("uv").is_file());
        assert!(destination.join("uvx").is_file());

        let zip_path = root.join("uv-test.zip");
        {
            let file = File::create(&zip_path)?;
            let mut archive = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default();
            archive.start_file("top/uv.exe", options)?;
            archive.write_all(b"hi")?;
            archive.start_file("top/uvx.exe", options)?;
            archive.write_all(b"hi")?;
            archive.finish()?;
        }
        let destination2 = root.join("bin2");
        extract_uv_archive(&zip_path, &destination2)?;
        assert!(destination2.join("uv.exe").is_file());
        let root_zip = root.join("uv-root.zip");
        {
            let file = File::create(&root_zip)?;
            let mut archive = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default();
            archive.start_file("uv.exe", options)?;
            archive.write_all(b"hi")?;
            archive.finish()?;
        }
        let destination3 = root.join("bin3");
        extract_uv_archive(&root_zip, &destination3)?;
        assert!(destination3.join("uv.exe").is_file());
        let bad = root.join("bad.txt");
        fs::write(&bad, "x")?;
        assert!(extract_uv_archive(&bad, &destination).is_err());
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[test]
    fn uv_environment_filters_known_variables() -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_root("env")?;
        let settings = settings_for(&root)?;
        std::env::set_var("VIRTUAL_ENV", "/tmp/venv");
        let env = uv_environment(&settings);
        assert!(!env.iter().any(|(key, _)| key == "VIRTUAL_ENV"));
        assert!(env.iter().any(|(key, value)| key == "UV_MANAGED_PYTHON"
            || (key == "UV_MANAGED_PYTHON" && value == "1")));
        std::env::remove_var("VIRTUAL_ENV");
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn installs_python_project_and_wheels_with_fake_uv() -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_root("project")?;
        let mut settings = settings_for(&root)?;
        fs::create_dir_all(&settings.bin)?;
        let managed = settings.bin.join("cpython-3.14.5/bin/python");
        fs::create_dir_all(managed.parent().ok_or("missing parent")?)?;
        fs::write(&managed, "")?;
        let uv = settings.uv.clone();
        executable_script(
            &uv,
            &format!(
                "if [ \"$1 $2\" = \"python find\" ]; then echo '{}'; fi\nexit 0",
                managed.display()
            ),
        )?;
        settings.uvx = settings.bin.join("uvx");
        fs::write(&settings.uvx, "")?;
        install_python(&mut settings)?;
        assert_eq!(settings.python, settings.venv.join("bin/python"));

        let dist = settings.dist.clone();
        fs::create_dir_all(&dist)?;
        let wheel = dist.join("demo-1.0-py3-none-any.whl");
        {
            let file = File::create(&wheel)?;
            let mut archive = zip::ZipWriter::new(file);
            archive.start_file(
                "demo-1.0.dist-info/METADATA",
                zip::write::SimpleFileOptions::default(),
            )?;
            archive.write_all(b"Provides-Extra: reports\n")?;
            archive.finish()?;
        }
        settings.config.app.all_extras = true;
        settings.config.app.include_wheels = true;
        install_project(&settings)?;
        assert_eq!(handle_wheel(&settings)?, wheel);
        fs::write(dist.join(".ivaldi-wheel"), "demo-1.0-py3-none-any.whl")?;
        mark_installed(&settings)?;
        assert!(is_installed(&settings));

        fs::write(dist.join(".ivaldi-wheel"), "../bad.whl")?;
        assert!(handle_wheel(&settings).is_err());
        fs::write(dist.join(".ivaldi-wheel"), "missing.whl")?;
        assert!(handle_wheel(&settings).is_err());
        fs::remove_file(dist.join(".ivaldi-wheel"))?;
        fs::remove_file(&wheel)?;
        assert!(handle_wheel(&settings).is_err());
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn handles_aliases_shell_blocks_and_uninstall() -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_root("alias")?;
        let settings = settings_for(&root)?;
        assert_eq!(command_name("app")?, "app");
        assert!(command_name("../bad").is_err());
        assert_eq!(shell_quote("a'b"), "'a'\\''b'");
        let home = root.join("home");
        assert_eq!(
            shell_config_for(&home, "/bin/zsh", true).0,
            home.join(".zshrc")
        );
        assert_eq!(
            shell_config_for(&home, "/bin/bash", true).0,
            home.join(".bash_profile")
        );
        assert_eq!(
            shell_config_for(&home, "/bin/bash", false).0,
            home.join(".bashrc")
        );
        assert_eq!(shell_config_for(&home, "/usr/bin/fish", false).1, "fish");
        assert_eq!(
            shell_config_for(&home, "/bin/other", false).0,
            home.join(".profile")
        );
        let config = home.join(".zshrc");
        fs::create_dir_all(&home)?;
        fs::write(&config, "export KEEP=true\n")?;
        upsert_managed_block(&config, "# start", "# end", "# start\nfirst\n# end\n")?;
        upsert_managed_block(&config, "# start", "# end", "# start\nsecond\n# end\n")?;
        let text = fs::read_to_string(&config)?;
        assert!(text.contains("export KEEP=true"));
        assert!(text.contains("second"));
        assert!(!text.contains("first"));
        install_shell_alias("app", &root.join("launcher"), &config, "posix")?;
        install_shell_path(&root.join("bin"), &config, "posix")?;
        let text = fs::read_to_string(&config)?;
        assert!(text.contains("export KEEP=true"));
        assert!(text.contains("alias app="));
        remove_shell_alias_in(&home, "app")?;
        let text = fs::read_to_string(&config)?;
        assert!(text.contains("export KEEP=true"));
        assert!(!text.contains("alias app="));
        assert!(fs::read_dir(&home)?
            .flatten()
            .all(|entry| !entry.file_name().to_string_lossy().contains(".ivaldi-")));

        let executable = root.join("launcher");
        fs::write(&executable, b"launcher")?;
        let mut alias_settings = settings;
        alias_settings.config.platform.add_to_path = false;
        assert!(install_alias(&alias_settings, Some(&executable))?.is_none());
        alias_settings.config.platform.add_to_path = true;
        alias_settings.exec = root.join("exec");
        let installed =
            install_alias(&alias_settings, Some(&executable))?.ok_or("missing alias")?;
        assert!(installed.is_file());
        let text = fs::read_to_string(&config)?;
        assert!(text.contains("export KEEP=true"));
        assert!(text.contains("alias app="));
        let app = alias_settings.app.clone();
        fs::create_dir_all(app.join("sub"))?;
        fs::write(app.join("file"), "x")?;
        alias_settings.config.platform.add_to_path = false;
        uninstall(&alias_settings)?;
        assert!(!app.exists());
        remove_command(&installed)?;
        assert!(!installed.exists());
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn preserves_symlinked_shell_configs() -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_root("symlink")?;
        let home = root.join("home");
        fs::create_dir_all(&home)?;
        let target = root.join("dotfiles-zshrc");
        fs::write(&target, "export KEEP=true\n")?;
        let link = home.join(".zshrc");
        std::os::unix::fs::symlink(&target, &link)?;
        install_shell_alias("app", &root.join("launcher"), &link, "posix")?;
        assert!(fs::symlink_metadata(&link)?.file_type().is_symlink());
        let text = fs::read_to_string(&target)?;
        assert!(text.contains("export KEEP=true"));
        assert!(text.contains("alias app="));
        remove_shell_alias_in(&home, "app")?;
        assert!(fs::symlink_metadata(&link)?.file_type().is_symlink());
        let text = fs::read_to_string(&target)?;
        assert!(text.contains("export KEEP=true"));
        assert!(!text.contains("alias app="));
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    fn tar_gz_archive(
        entries: &[(&str, &[u8], u32)],
    ) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        let mut bytes = Vec::new();
        {
            let encoder = flate2::write::GzEncoder::new(&mut bytes, flate2::Compression::default());
            let mut archive = tar::Builder::new(encoder);
            for (name, data, mode) in entries {
                let mut header = tar::Header::new_gnu();
                header.set_size(data.len() as u64);
                header.set_mode(*mode);
                header.set_cksum();
                archive.append_data(&mut header, *name, *data)?;
            }
            archive.finish()?;
        }
        Ok(bytes)
    }

    #[test]
    fn secure_tier_uses_pinned_uv_checksum_without_sidecar(
    ) -> Result<(), Box<dyn std::error::Error>> {
        use crate::security::ArtifactPin;
        let root = temp_root("secure-uv")?;
        let mut settings = settings_for(&root)?;
        fs::create_dir_all(&settings.dist)?;
        settings.config.security = crate::config::Security::Install;
        settings.config.uv.version = "1.0".to_string();

        let suffix = if cfg!(target_os = "windows") {
            ".exe"
        } else {
            ""
        };
        let uv_name = format!("uv{suffix}");
        let uvx_name = format!("uvx{suffix}");
        let uv_entry = format!("top/{uv_name}");
        let uvx_entry = format!("top/{uvx_name}");
        let archive_bytes = tar_gz_archive(&[
            (uv_entry.as_str(), &b"hi"[..], 0o755),
            (uvx_entry.as_str(), &b"hi"[..], 0o755),
        ])?;
        let digest = format!("{:x}", Sha256::digest(&archive_bytes));
        let release = "uv-aarch64-apple-darwin.tar.gz".to_string();
        // Only the archive is served: a sidecar fetch would be refused, so success proves the
        // pinned checksum was used instead of a `.sha256` request.
        let base = serve_once(vec![(format!("/1.0/{release}"), archive_bytes.clone())])?;
        settings.config.uv.repo = base;
        SecurityManifest {
            security: "install".to_string(),
            uv: Some(ArtifactPin {
                release: release.clone(),
                sha256: digest,
                embedded: None,
            }),
            python: None,
        }
        .write(&settings.dist)?;
        fs::create_dir_all(&settings.app)?;
        fs::write(settings.app.join(&release), b"old")?;

        install_uv(&settings)?;
        assert!(settings.bin.join(&uv_name).is_file());
        assert!(settings.bin.join(&uvx_name).is_file());
        assert!(!settings.app.join(&release).exists());
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[test]
    fn strict_tier_fails_closed_on_missing_pins() -> Result<(), Box<dyn std::error::Error>> {
        use crate::security::{ArtifactPin, PythonPin};
        let root = temp_root("strict-missing")?;
        let mut settings = settings_for(&root)?;
        fs::create_dir_all(&settings.dist)?;
        settings.config.security = crate::config::Security::Runtime;
        SecurityManifest {
            security: "runtime".to_string(),
            uv: Some(ArtifactPin {
                release: "uv-aarch64-apple-darwin.tar.gz".to_string(),
                sha256: "a".repeat(64),
                embedded: None,
            }),
            python: Some(PythonPin {
                key: "cpython-3.14.5-macos-aarch64-none".to_string(),
                url: "https://example.test/python.tar.gz".to_string(),
                sha256: "b".repeat(64),
                embedded: None,
            }),
        }
        .write(&settings.dist)?;
        assert!(install_uv(&settings).is_err());
        assert!(install_python(&mut settings).is_err());

        // Missing python manifest entry fails closed.
        SecurityManifest {
            security: "runtime".to_string(),
            uv: None,
            python: None,
        }
        .write(&settings.dist)?;
        assert!(install_python(&mut settings).is_err());

        // A manifest whose tier disagrees with app.security fails closed.
        settings.config.security = crate::config::Security::Install;
        SecurityManifest {
            security: "runtime".to_string(),
            uv: Some(ArtifactPin {
                release: "uv.tar.gz".to_string(),
                sha256: "a".repeat(64),
                embedded: None,
            }),
            python: None,
        }
        .write(&settings.dist)?;
        assert!(install_uv(&settings).is_err());
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[cfg(unix)]
    fn python_archive() -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        let mut bytes = Vec::new();
        {
            let encoder = flate2::write::GzEncoder::new(&mut bytes, flate2::Compression::default());
            let mut archive = tar::Builder::new(encoder);
            // Leading `python/` component is stripped on extraction.
            let mut interp = tar::Header::new_gnu();
            interp.set_size(2);
            interp.set_mode(0o755);
            interp.set_cksum();
            archive.append_data(&mut interp, "python/bin/python3.14", &b"py"[..])?;
            for (name, target) in [
                ("python/bin/python3", "python3.14"),
                ("python/bin/python", "python3"),
            ] {
                let mut link = tar::Header::new_gnu();
                link.set_entry_type(tar::EntryType::Symlink);
                link.set_size(0);
                link.set_mode(0o777);
                link.set_cksum();
                archive.append_link(&mut link, name, target)?;
            }
            archive.finish()?;
        }
        Ok(bytes)
    }

    #[cfg(unix)]
    #[test]
    fn extracts_pinned_python_archive_and_locates_interpreter(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_root("python-archive")?;
        let archive = root.join("python.tar.gz");
        fs::write(&archive, python_archive()?)?;
        let destination = root.join("cpython-3.14.5-macos-aarch64-none");
        extract_python_archive(&archive, &destination)?;
        assert!(destination.join("bin/python3.14").is_file());
        assert!(destination.join("bin/python3").is_file());
        assert!(fs::symlink_metadata(destination.join("bin/python3"))?
            .file_type()
            .is_symlink());
        assert_eq!(
            locate_extracted_python(&destination)?,
            destination.join("bin/python3")
        );
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn secure_pinned_python_install_filters_managed_env() -> Result<(), Box<dyn std::error::Error>>
    {
        use crate::security::PythonPin;
        let root = temp_root("secure-python")?;
        let mut settings = settings_for(&root)?;
        settings.config.security = crate::config::Security::Install;
        fs::create_dir_all(&settings.dist)?;

        let archive_bytes = python_archive()?;
        let digest = format!("{:x}", Sha256::digest(&archive_bytes));
        let base = serve_once(vec![("/python.tar.gz".to_string(), archive_bytes)])?;
        let key = "cpython-3.14.5-macos-aarch64-none".to_string();
        SecurityManifest {
            security: "install".to_string(),
            uv: None,
            python: Some(PythonPin {
                key: key.clone(),
                url: format!("{base}/python.tar.gz"),
                sha256: digest,
                embedded: None,
            }),
        }
        .write(&settings.dist)?;

        let args_file = root.join("venv-args.txt");
        let env_file = root.join("venv-env.txt");
        executable_script(
            &settings.uv,
            &format!(
                "printf '%s\\n' \"$@\" > '{args}'\nif [ -n \"$UV_MANAGED_PYTHON\" ]; then echo present > '{env}'; else echo absent > '{env}'; fi\nexit 0",
                args = args_file.display(),
                env = env_file.display(),
            ),
        )?;

        install_python(&mut settings)?;
        assert!(settings.bin.join(&key).join("bin/python3").is_file());
        let recorded = fs::read_to_string(&args_file)?;
        assert!(recorded.contains("--python"), "{recorded}");
        assert!(recorded.contains("--no-python-downloads"), "{recorded}");
        assert!(!recorded.contains("--managed-python"), "{recorded}");
        assert_eq!(fs::read_to_string(&env_file)?.trim(), "absent");
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn strict_project_install_requires_hashes() -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_root("strict-project")?;
        let mut settings = settings_for(&root)?;
        settings.config.security = crate::config::Security::Runtime;
        settings.config.app.include_wheels = true;
        let dist = settings.dist.clone();
        fs::create_dir_all(&dist)?;
        fs::create_dir_all(&settings.bin)?;
        fs::write(dist.join("demo-1.0-py3-none-any.whl"), b"wheel")?;
        fs::write(dist.join(".ivaldi-wheel"), "demo-1.0-py3-none-any.whl")?;
        let args_file = root.join("uv-args.txt");
        executable_script(
            &settings.uv,
            &format!("printf '%s\\n' \"$@\" > '{}'\nexit 0", args_file.display()),
        )?;

        // Without a hashed requirements file the strict install refuses to run.
        assert!(install_project(&settings).is_err());

        fs::write(dist.join(REQUIREMENTS_FILE), "demo==1.0 --hash=sha256:00\n")?;
        install_project(&settings)?;
        let recorded = fs::read_to_string(&args_file)?;
        assert!(recorded.contains("--require-hashes"), "{recorded}");
        assert!(!recorded.contains("--only-binary"), "{recorded}");
        assert!(recorded.contains("-r"), "{recorded}");
        assert!(recorded.contains(".ivaldi-requirements.txt"), "{recorded}");
        assert!(recorded.contains("--no-index"), "{recorded}");
        assert!(recorded.contains("--find-links"), "{recorded}");
        assert!(recorded.contains("--directory"), "{recorded}");
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn strict_project_install_orders_security_flags_last_and_scrubs_tls_env(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_root("strict-order")?;
        let mut settings = settings_for(&root)?;
        settings.config.security = crate::config::Security::Runtime;
        settings.config.uv.install_args = vec!["--compile-bytecode".to_string()];
        let dist = settings.dist.clone();
        fs::create_dir_all(&dist)?;
        fs::create_dir_all(&settings.bin)?;
        fs::write(dist.join("demo-1.0-py3-none-any.whl"), b"wheel")?;
        fs::write(dist.join(".ivaldi-wheel"), "demo-1.0-py3-none-any.whl")?;
        fs::write(dist.join(REQUIREMENTS_FILE), "demo==1.0 --hash=sha256:00\n")?;
        let args_file = root.join("uv-args.txt");
        let env_file = root.join("uv-env.txt");
        executable_script(
            &settings.uv,
            &format!(
                "printf '%s\\n' \"$@\" > '{}'\nprintf '%s' \"${{UV_INSECURE_HOST:-missing}}\" > '{}'\nexit 0",
                args_file.display(),
                env_file.display()
            ),
        )?;

        std::env::set_var("UV_INSECURE_HOST", "evil");
        let result = install_project(&settings);
        std::env::remove_var("UV_INSECURE_HOST");
        result?;

        let recorded = fs::read_to_string(&args_file)?;
        let user_arg = recorded
            .find("--compile-bytecode")
            .ok_or("missing user arg")?;
        assert_eq!(recorded.matches("--compile-bytecode").count(), 1);
        let hashes = recorded
            .find("--require-hashes")
            .ok_or("missing hashes flag")?;
        assert!(user_arg < hashes, "{recorded}");
        assert_eq!(fs::read_to_string(&env_file)?, "missing");

        settings.config.uv.install_args = vec!["--no-verify-hashes".to_string()];
        assert!(install_project(&settings).is_err());
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn hardened_install_directories_are_owner_only() -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt;
        let root = temp_root("harden")?;
        let mut settings = settings_for(&root)?;
        for dir in [
            &settings.app,
            &settings.bin,
            &settings.uv_cache,
            &settings.dist,
        ] {
            fs::create_dir_all(dir)?;
            fs::set_permissions(dir, fs::Permissions::from_mode(0o755))?;
            crate::settle_script();
        }
        // Default tier leaves permissions untouched.
        harden_install_directories(&settings)?;
        assert_eq!(
            fs::metadata(&settings.app)?.permissions().mode() & 0o777,
            0o755
        );

        settings.config.security = crate::config::Security::Install;
        harden_install_directories(&settings)?;
        for dir in [
            &settings.app,
            &settings.bin,
            &settings.uv_cache,
            &settings.dist,
        ] {
            assert_eq!(fs::metadata(dir)?.permissions().mode() & 0o777, 0o700);
        }
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn hardened_alias_install_is_not_world_writable() -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt;
        let root = temp_root("alias-harden")?;
        let mut settings = settings_for(&root)?;
        settings.config.security = crate::config::Security::Runtime;
        settings.config.platform.add_to_path = true;
        settings.exec = root.join("exec");
        fs::create_dir_all(&settings.exec)?;
        fs::create_dir_all(&settings.home)?;
        let launcher = root.join("launcher");
        fs::write(&launcher, b"launcher")?;
        let installed = install_alias(&settings, Some(&launcher))?.ok_or("missing alias")?;
        assert_eq!(fs::metadata(&installed)?.permissions().mode() & 0o022, 0);
        fs::remove_dir_all(root).ok();
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod more_tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn temp_root(name: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
        let root =
            std::env::temp_dir().join(format!("ivaldi-install2-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root)?;
        Ok(root)
    }

    fn settings_for(root: &Path) -> Result<Settings, Box<dyn std::error::Error>> {
        let mut config = crate::config::parse_config(
            "[app]\nmode = \"proxy\"\nentrypoint = \"pkg:main\"\n[python]\nversion = \"3.14.5\"\n[uv]\nversion = \"1.0\"\n[darwin]\nlocation = \"app\"\nalias = \"app\"\n[linux]\nlocation = \"app\"\nalias = \"app\"\n[windows]\nlocation = \"app\"\nalias = \"app\"\n",
        )?;
        config.platform.add_to_path = false;
        let mut settings = crate::paths::set_platform_home(config)?;
        settings.app = root.join("app");
        settings.exec = root.join("bin");
        settings.bin = settings.app.join("bin");
        settings.venv = settings.app.join("venv");
        settings.uv_cache = settings.app.join("cache");
        settings.uv = settings.bin.join("uv");
        settings.uvx = settings.bin.join("uvx");
        settings.python = settings.venv.join("bin/python");
        settings.dist = root.join("dist");
        settings.home = root.join("home");
        settings.shell = "/bin/zsh".to_string();
        Ok(settings)
    }

    #[cfg(unix)]
    fn executable(path: &Path, body: &str) -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt;
        fs::create_dir_all(path.parent().ok_or("missing parent")?)?;
        fs::write(path, format!("#!/bin/sh\n{body}\n"))?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
        crate::settle_script();
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn install_all_downloads_uv_and_installs_runtime() -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_root("all")?;
        let mut settings = settings_for(&root)?;
        let managed = settings.bin.join("cpython-3.14.5/bin/python");
        fs::create_dir_all(managed.parent().ok_or("missing parent")?)?;
        fs::write(&managed, "")?;
        let uv_script = format!(
            "if [ \"$1 $2\" = \"python find\" ]; then mkdir -p '{}'; touch '{}'; echo '{}'; fi\nexit 0",
            managed.parent().ok_or("missing parent")?.display(),
            managed.display(),
            managed.display()
        );
        let mut archive_bytes = Vec::new();
        {
            let encoder =
                flate2::write::GzEncoder::new(&mut archive_bytes, flate2::Compression::default());
            let mut archive = tar::Builder::new(encoder);
            for name in ["uv", "uvx"] {
                let data = format!("#!/bin/sh\n{uv_script}\n").into_bytes();
                let mut header = tar::Header::new_gnu();
                header.set_size(data.len() as u64);
                header.set_mode(0o755);
                header.set_cksum();
                archive.append_data(&mut header, format!("top/{name}"), data.as_slice())?;
            }
            archive.finish()?;
        }
        let digest = format!("{:x}", Sha256::digest(&archive_bytes));
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let archive_clone = archive_bytes.clone();
        let digest_clone = digest.clone();
        std::thread::spawn(move || {
            for _ in 0..2 {
                let Ok((mut stream, _)) = listener.accept() else {
                    continue;
                };
                let mut buffer = [0u8; 4096];
                let _ = stream.read(&mut buffer);
                let request = String::from_utf8_lossy(&buffer);
                let body = if request.contains(".sha256") {
                    digest_clone.clone().into_bytes()
                } else {
                    archive_clone.clone()
                };
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&body);
            }
        });
        settings.config.uv.repo = format!("http://{addr}");
        let dist = settings.dist.clone();
        fs::create_dir_all(&dist)?;
        let wheel = dist.join("app-1.0-py3-none-any.whl");
        fs::write(&wheel, b"wheel")?;
        fs::write(
            dist.join(".ivaldi-wheel"),
            wheel
                .file_name()
                .and_then(|name| name.to_str())
                .ok_or("missing filename")?,
        )?;
        settings.config.platform.add_to_path = true;
        let launcher = root.join("launcher");
        fs::write(&launcher, b"launcher")?;
        install_with_ownership(&mut settings, &dist, Some(&launcher))?;
        assert!(is_installed(&settings));
        assert!(settings.app.join(".ivaldi-installed").is_file());
        assert!(settings.exec.join("app").is_file());
        assert!(fs::read_to_string(settings.home.join(".zshrc"))?.contains("alias app="));
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn reports_install_failures_and_handles_uv_archive_errors(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_root("fail")?;
        let mut settings = settings_for(&root)?;
        fs::create_dir_all(&settings.bin)?;
        executable(&settings.uv, "exit 1")?;
        fs::write(&settings.uvx, "")?;
        assert!(install_python(&mut settings).is_err());

        executable(
            &settings.uv,
            "if [ \"$1 $2\" = \"python find\" ]; then echo /outside/python; fi\nexit 0",
        )?;
        assert!(install_python(&mut settings).is_err());

        let managed = settings.bin.join("cpython-3.14.5/bin/python");
        fs::create_dir_all(managed.parent().ok_or("missing parent")?)?;
        fs::write(&managed, "")?;
        executable(
            &settings.uv,
            &format!("if [ \"$1 $2\" = \"python find\" ]; then echo '{}'; fi\nif [ \"$1\" = \"venv\" ]; then exit 2; fi\nexit 0", managed.display()),
        )?;
        assert!(install_python(&mut settings).is_err());

        let dist = settings.dist.clone();
        fs::create_dir_all(&dist)?;
        let wheel = dist.join("demo-1.0-py3-none-any.whl");
        fs::write(&wheel, b"wheel")?;
        executable(&settings.uv, "exit 3")?;
        settings.config.app.include_wheels = false;
        assert!(install_project(&settings).is_err());
        fs::remove_file(&wheel)?;
        assert!(install_project(&settings).is_err());
        assert!(mark_installed(&settings).is_err());

        let archive = root.join("bad.tar.gz");
        fs::write(&archive, b"not archive")?;
        assert!(extract_uv_archive(&archive, &settings.bin).is_err());
        let zip_path = root.join("empty.zip");
        {
            let file = fs::File::create(&zip_path)?;
            let mut zip = zip::ZipWriter::new(file);
            zip.start_file("top/readme.txt", zip::write::SimpleFileOptions::default())?;
            zip.write_all(b"x")?;
            zip.finish()?;
        }
        assert!(extract_uv_archive(&zip_path, &settings.bin).is_ok());
        let tar_path = root.join("empty.tar.gz");
        {
            let file = fs::File::create(&tar_path)?;
            let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::default());
            let mut archive = tar::Builder::new(encoder);
            archive.finish()?;
        }
        assert!(extract_uv_archive(&tar_path, &settings.bin).is_ok());
        fs::remove_dir_all(root).ok();
        Ok(())
    }
}

#[cfg(test)]
mod coverage_tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    fn root(name: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("ivaldi-cov-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root)?;
        Ok(root)
    }

    #[cfg(unix)]
    fn settings_for(root: &Path) -> Result<Settings, Box<dyn std::error::Error>> {
        let mut config = crate::config::parse_config(
            "[app]\nmode = \"proxy\"\nentrypoint = \"pkg:main\"\n[python]\nversion = \"3.14.5\"\n[uv]\nversion = \"1.0\"\n[darwin]\nlocation = \"app\"\nalias = \"app\"\n[linux]\nlocation = \"app\"\nalias = \"app\"\n[windows]\nlocation = \"app\"\nalias = \"app\"\n",
        )?;
        config.platform.add_to_path = false;
        let mut settings = crate::paths::set_platform_home(config)?;
        settings.app = root.join("app");
        settings.exec = root.join("bin");
        settings.bin = settings.app.join("bin");
        settings.venv = settings.app.join("venv");
        settings.uv_cache = settings.app.join("cache");
        settings.uv = settings.bin.join("uv");
        settings.uvx = settings.bin.join("uvx");
        settings.python = settings.venv.join("bin/python");
        settings.dist = root.join("dist");
        settings.home = root.join("home");
        settings.shell = "/bin/zsh".to_string();
        Ok(settings)
    }

    #[cfg(unix)]
    fn executable(path: &Path, body: &str) -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt;
        fs::create_dir_all(path.parent().ok_or("missing parent")?)?;
        fs::write(path, format!("#!/bin/sh\n{body}\n"))?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o755))?;
        crate::settle_script();
        Ok(())
    }

    #[test]
    fn resolves_remaining_releases_and_errors() -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(
            resolve_release_for("linux", "aarch64", false)?,
            "uv-aarch64-unknown-linux-gnu.tar.gz"
        );
        assert_eq!(
            resolve_release_for("linux", "x86_64", true)?,
            "uv-x86_64-unknown-linux-musl.tar.gz"
        );
        assert_eq!(
            resolve_release_for("linux", "x86", false)?,
            "uv-i686-unknown-linux-gnu.tar.gz"
        );
        assert_eq!(
            resolve_release_for("linux", "arm", true)?,
            "uv-arm-unknown-linux-musleabihf.tar.gz"
        );
        let _ = absolute_path(Path::new("relative"));
        assert!(fetch_expected_checksum("http://127.0.0.1:1/nope.sha256").is_err());
        Ok(())
    }

    #[test]
    fn download_edge_cases_and_archive_skips() -> Result<(), Box<dyn std::error::Error>> {
        let root = root("download-edges")?;
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        std::thread::spawn(move || {
            for (body, length) in [(&b"abc"[..], 99usize), (&b"abc"[..], 3usize)] {
                let Ok((mut stream, _)) = listener.accept() else {
                    continue;
                };
                let mut buffer = [0u8; 4096];
                let _ = stream.read(&mut buffer);
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {length}\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(body);
            }
        });
        let url = format!("http://{addr}/file");
        assert!(download_file(&url, &root, None).is_err());
        assert!(download_file(&url, &root, Some("0".repeat(64).as_str())).is_err());

        let archive = root.join("skip.tar.gz");
        {
            let file = File::create(&archive)?;
            let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::default());
            let mut tar = tar::Builder::new(encoder);
            let mut header = tar::Header::new_gnu();
            header.set_size(1);
            header.set_mode(0o644);
            header.set_cksum();
            tar.append_data(&mut header, "top", &b"x"[..])?;
            let mut nested = tar::Header::new_gnu();
            nested.set_size(1);
            nested.set_mode(0o644);
            nested.set_cksum();
            tar.append_data(&mut nested, "top/nested/file", &b"x"[..])?;
            tar.finish()?;
        }
        extract_uv_archive(&archive, &root.join("bin"))?;

        let zip_path = root.join("skip.zip");
        {
            let file = File::create(&zip_path)?;
            let mut zip = zip::ZipWriter::new(file);
            let options = zip::write::SimpleFileOptions::default();
            zip.add_directory("top", options)?;
            zip.start_file("top/readme.txt", options)?;
            zip.write_all(b"x")?;
            zip.start_file("top/nested/file", options)?;
            zip.write_all(b"x")?;
            zip.finish()?;
        }
        extract_uv_archive(&zip_path, &root.join("bin2"))?;
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn install_python_and_project_edge_cases() -> Result<(), Box<dyn std::error::Error>> {
        let root = root("python-edges")?;
        let mut settings = settings_for(&root)?;
        fs::create_dir_all(&settings.bin)?;
        let managed = settings.bin.join("cpython-3.14.5/bin/python");
        fs::create_dir_all(managed.parent().ok_or("missing parent")?)?;
        fs::write(&managed, "")?;
        fs::write(&settings.uvx, "")?;
        executable(
            &settings.uv,
            "if [ \"$1 $2\" = \"python find\" ]; then exit 1; fi\nexit 0",
        )?;
        assert!(install_python(&mut settings).is_err());
        executable(
            &settings.uv,
            &format!(
                "if [ \"$1 $2\" = \"python find\" ]; then echo '{}'; fi\nexit 0",
                managed.display()
            ),
        )?;
        fs::create_dir_all(settings.venv.join("stale"))?;
        fs::write(settings.venv.join("stale/file"), "x")?;
        install_python(&mut settings)?;
        assert!(!settings.venv.join("stale").exists());

        let dist = settings.dist.clone();
        fs::create_dir_all(&dist)?;
        let wheel = dist.join("demo-1.0-py3-none-any.whl");
        fs::write(&wheel, b"x")?;
        fs::write(dist.join("extra.whl"), b"x")?;
        fs::write(dist.join(".ivaldi-wheel"), "demo-1.0-py3-none-any.whl")?;
        assert!(install_project(&settings).is_ok());
        fs::write(dist.join(".ivaldi-wheel"), "missing.whl")?;
        assert!(handle_wheel(&settings).is_err());
        fs::write(dist.join(".ivaldi-wheel"), "../bad.whl")?;
        assert!(handle_wheel(&settings).is_err());
        fs::remove_file(dist.join(".ivaldi-wheel"))?;
        fs::remove_file(&wheel)?;
        fs::remove_file(dist.join("extra.whl"))?;
        assert!(handle_wheel(&settings).is_err());
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn alias_and_shell_edge_cases() -> Result<(), Box<dyn std::error::Error>> {
        let root = root("alias-edges")?;
        let mut settings = settings_for(&root)?;
        let executable_path = root.join("launcher");
        fs::write(&executable_path, b"x")?;
        assert!(install_alias(&settings, None)?.is_none());
        settings.config.platform.add_to_path = true;
        settings.config.platform.alias = None;
        assert!(install_alias(&settings, Some(&executable_path)).is_err());
        settings.config.platform.alias = Some("app".to_string());
        assert!(install_alias(&settings, Some(&root.join("missing"))).is_err());
        settings.exec = root.join("exec");
        fs::create_dir_all(&settings.exec)?;
        fs::write(settings.exec.join("app"), b"old")?;
        install_alias(&settings, Some(&executable_path))?;
        let home = root.join("home");
        fs::create_dir_all(&home)?;
        let zshrc = home.join(".zshrc");
        fs::write(&zshrc, "export KEEP=true")?;
        upsert_managed_block(&zshrc, "# start", "# end", "# start\nbody\n# end\n")?;
        upsert_managed_block(&zshrc, "# start", "# end", "# start\nnew\n# end\n")?;
        fs::write(&zshrc, "# >>> ivaldi alias: app >>>\nalias app=x\n")?;
        remove_shell_alias_in(&home, "app")?;
        fs::write(&zshrc, "# >>> ivaldi alias: app >>>\nalias app=x")?;
        upsert_managed_block(&zshrc, "# start", "# end", "# start\nbody\n# end\n")?;
        let dir = root.join("dir");
        fs::create_dir_all(&dir)?;
        assert!(remove_command(&dir).is_err());
        let file_app = root.join("appfile");
        fs::write(&file_app, "x")?;
        settings.app = file_app.clone();
        settings.config.platform.add_to_path = false;
        uninstall(&settings)?;
        assert!(!file_app.exists());
        settings.app = root.join("appdir");
        fs::create_dir_all(&settings.app)?;
        settings.config.platform.add_to_path = true;
        settings.config.platform.alias = Some("app".to_string());
        settings.exec = root.join("exec2");
        fs::create_dir_all(&settings.exec)?;
        uninstall(&settings)?;
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    fn serve_sequence(
        responses: Vec<(String, Vec<u8>)>,
    ) -> Result<String, Box<dyn std::error::Error>> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        std::thread::spawn(move || {
            for (_path, body) in responses {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut buffer = [0u8; 4096];
                let _ = stream.read(&mut buffer);
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&body);
            }
        });
        Ok(format!("http://{address}"))
    }

    fn tar_gz(entries: &[(&str, &[u8])]) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        let mut bytes = Vec::new();
        {
            let encoder = flate2::write::GzEncoder::new(&mut bytes, flate2::Compression::default());
            let mut archive = tar::Builder::new(encoder);
            for (name, data) in entries {
                let mut header = tar::Header::new_gnu();
                header.set_size(data.len() as u64);
                header.set_mode(0o755);
                header.set_cksum();
                archive.append_data(&mut header, *name, *data)?;
            }
            archive.finish()?;
        }
        Ok(bytes)
    }

    fn simple_python_archive() -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        let mut bytes = Vec::new();
        {
            let encoder = flate2::write::GzEncoder::new(&mut bytes, flate2::Compression::default());
            let mut archive = tar::Builder::new(encoder);
            let mut header = tar::Header::new_gnu();
            header.set_size(2);
            header.set_mode(0o755);
            header.set_cksum();
            archive.append_data(&mut header, "python/bin/python3.14", &b"py"[..])?;
            let mut link = tar::Header::new_gnu();
            link.set_entry_type(tar::EntryType::Symlink);
            link.set_size(0);
            link.set_mode(0o777);
            link.set_cksum();
            archive.append_link(&mut link, "python/bin/python3", "python3.14")?;
            archive.finish()?;
        }
        Ok(bytes)
    }

    #[cfg(unix)]
    #[test]
    fn strict_pinned_uv_install_covers_manifest_and_embedded_errors(
    ) -> Result<(), Box<dyn std::error::Error>> {
        use crate::security::{ArtifactPin, SecurityManifest};
        let root = root("strict-uv-errors")?;
        let mut settings = settings_for(&root)?;
        settings.config.security = crate::config::Security::Runtime;
        fs::create_dir_all(&settings.dist)?;

        let no_uv = SecurityManifest {
            security: "runtime".to_string(),
            uv: None,
            python: None,
        };
        no_uv.write(&settings.dist)?;
        assert!(install_uv(&settings).is_err());

        let release = "uv-aarch64-apple-darwin.tar.gz";
        let missing_embedded = SecurityManifest {
            security: "runtime".to_string(),
            uv: Some(ArtifactPin {
                release: release.to_string(),
                sha256: "a".repeat(64),
                embedded: Some("uv.tar.gz".to_string()),
            }),
            python: None,
        };
        missing_embedded.write(&settings.dist)?;
        assert!(install_uv(&settings).is_err());

        let artifact = security::artifact_path(&settings.dist, "uv.tar.gz")?;
        fs::create_dir_all(artifact.parent().ok_or("missing parent")?)?;
        fs::write(&artifact, b"wrong")?;
        assert!(install_uv(&settings).is_err());

        let uv_only = tar_gz(&[("top/uv", b"uv")])?;
        fs::write(&artifact, &uv_only)?;
        let matching = SecurityManifest {
            security: "runtime".to_string(),
            uv: Some(ArtifactPin {
                release: release.to_string(),
                sha256: format!("{:x}", Sha256::digest(&uv_only)),
                embedded: Some("uv.tar.gz".to_string()),
            }),
            python: None,
        };
        matching.write(&settings.dist)?;
        assert!(install_uv(&settings).is_err());

        let full = tar_gz(&[("top/uv", b"uv"), ("top/uvx", b"uvx")])?;
        fs::write(&artifact, &full)?;
        let matching = SecurityManifest {
            security: "runtime".to_string(),
            uv: Some(ArtifactPin {
                release: release.to_string(),
                sha256: format!("{:x}", Sha256::digest(&full)),
                embedded: Some("uv.tar.gz".to_string()),
            }),
            python: None,
        };
        matching.write(&settings.dist)?;
        install_uv(&settings)?;
        assert!(settings.bin.join("uv").is_file());
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn strict_pinned_python_install_covers_manifest_and_embedded_errors(
    ) -> Result<(), Box<dyn std::error::Error>> {
        use crate::security::{PythonPin, SecurityManifest};
        let root = root("strict-python-errors")?;
        let mut settings = settings_for(&root)?;
        settings.config.security = crate::config::Security::Runtime;
        fs::create_dir_all(&settings.dist)?;
        fs::create_dir_all(&settings.bin)?;
        executable(&settings.uv, "exit 0")?;
        let key = "cpython-3.14.5-macos-aarch64-none";

        // A manifest tier that disagrees with app.security fails closed for Python too.
        settings.config.security = crate::config::Security::Install;
        let mismatched = SecurityManifest {
            security: "runtime".to_string(),
            uv: None,
            python: Some(PythonPin {
                key: key.to_string(),
                url: "https://example.test/python.tar.gz".to_string(),
                sha256: "a".repeat(64),
                embedded: None,
            }),
        };
        mismatched.write(&settings.dist)?;
        assert!(install_python(&mut settings).is_err());
        settings.config.security = crate::config::Security::Runtime;

        let missing = SecurityManifest {
            security: "runtime".to_string(),
            uv: None,
            python: Some(PythonPin {
                key: key.to_string(),
                url: "https://example.test/python.tar.gz".to_string(),
                sha256: "a".repeat(64),
                embedded: Some("python.tar.gz".to_string()),
            }),
        };
        missing.write(&settings.dist)?;
        assert!(install_python(&mut settings).is_err());

        let artifact = security::artifact_path(&settings.dist, "python.tar.gz")?;
        fs::create_dir_all(artifact.parent().ok_or("missing parent")?)?;
        fs::write(&artifact, b"wrong")?;
        assert!(install_python(&mut settings).is_err());

        let archive = simple_python_archive()?;
        fs::write(&artifact, &archive)?;
        let matching = SecurityManifest {
            security: "runtime".to_string(),
            uv: None,
            python: Some(PythonPin {
                key: key.to_string(),
                url: "https://example.test/python.tar.gz".to_string(),
                sha256: format!("{:x}", Sha256::digest(&archive)),
                embedded: Some("python.tar.gz".to_string()),
            }),
        };
        matching.write(&settings.dist)?;
        fs::create_dir_all(settings.bin.join(key).join("bin"))?;
        fs::write(settings.bin.join(key).join("bin/python3"), b"old")?;
        fs::create_dir_all(settings.venv.join("stale"))?;
        install_python(&mut settings)?;
        assert!(!settings.venv.join("stale").exists());

        executable(&settings.uv, "exit 2")?;
        assert!(install_python(&mut settings).is_err());
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn install_uv_into_covers_existing_download_and_missing_executables(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let root = root("uv-into")?;
        let release = resolve_release()?;
        let archive = tar_gz(&[("top/uv", b"uv")])?;
        let digest = format!("{:x}", Sha256::digest(&archive));
        let base = serve_sequence(vec![
            (format!("/1.0/{release}.sha256"), digest.into_bytes()),
            (format!("/1.0/{release}"), archive),
        ])?;
        let app_dir = root.join("app");
        let bin_dir = root.join("bin");
        fs::create_dir_all(&app_dir)?;
        fs::write(app_dir.join(&release), b"old")?;
        assert!(install_uv_into(&app_dir, &bin_dir, "1.0", &base, &[]).is_err());
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn extract_python_archive_skips_unsafe_entries_and_locates_fallbacks(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let root = root("python-extract")?;
        let archive_path = root.join("python.tar.gz");
        {
            let file = File::create(&archive_path)?;
            let encoder = flate2::write::GzEncoder::new(file, flate2::Compression::default());
            let mut archive = tar::Builder::new(encoder);
            let mut unsafe_header = tar::Header::new_gnu();
            unsafe_header.set_size(1);
            unsafe_header.set_mode(0o644);
            {
                let gnu = unsafe_header.as_gnu_mut().ok_or("not gnu header")?;
                gnu.name[..12].copy_from_slice(b"../escape\0\0\0");
            }
            unsafe_header.set_cksum();
            archive.append(&unsafe_header, &b"x"[..])?;

            let mut single = tar::Header::new_gnu();
            single.set_size(1);
            single.set_mode(0o644);
            single.set_cksum();
            archive.append_data(&mut single, "python", &b"x"[..])?;

            let mut dir = tar::Header::new_gnu();
            dir.set_entry_type(tar::EntryType::Directory);
            dir.set_size(0);
            dir.set_mode(0o755);
            dir.set_cksum();
            archive.append_data(&mut dir, "python/bin", std::io::empty())?;

            let mut unsafe_link = tar::Header::new_gnu();
            unsafe_link.set_entry_type(tar::EntryType::Symlink);
            unsafe_link.set_size(0);
            unsafe_link.set_mode(0o777);
            unsafe_link.set_cksum();
            archive.append_link(&mut unsafe_link, "python/bin/badlink", "../outside")?;

            let mut hardlink = tar::Header::new_gnu();
            hardlink.set_entry_type(tar::EntryType::Link);
            hardlink.set_size(0);
            hardlink.set_mode(0o644);
            hardlink.set_cksum();
            archive.append_link(&mut hardlink, "python/bin/hardlink", "python/bin/python")?;

            let mut python = tar::Header::new_gnu();
            python.set_size(2);
            python.set_mode(0o755);
            python.set_cksum();
            archive.append_data(&mut python, "python/bin/python", &b"py"[..])?;
            archive.finish()?;
        }
        let destination = root.join("extracted");
        extract_python_archive(&archive_path, &destination)?;
        assert!(!root.join("escape").exists());
        assert!(!destination.join("bin/badlink").exists());
        assert_eq!(
            locate_extracted_python(&destination)?,
            destination.join("bin/python")
        );
        assert!(locate_extracted_python_for(&root.join("empty"), true).is_err());
        fs::create_dir_all(root.join("windows"))?;
        fs::write(root.join("windows/python.exe"), b"")?;
        assert_eq!(
            locate_extracted_python_for(&root.join("windows"), true)?,
            root.join("windows/python.exe")
        );
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn uv_environment_skips_tls_overrides_when_hardened() -> Result<(), Box<dyn std::error::Error>>
    {
        let root = root("env-hardened")?;
        let mut settings = settings_for(&root)?;
        settings.config.security = crate::config::Security::Install;
        std::env::set_var("UV_INSECURE_HOST", "evil");
        let env = uv_environment(&settings);
        std::env::remove_var("UV_INSECURE_HOST");
        assert!(!env.iter().any(|(key, _)| key == "UV_INSECURE_HOST"));
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn secure_project_install_scrubs_tls_env_and_strict_reports_failure(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let root = root("project-security")?;
        let mut settings = settings_for(&root)?;
        settings.config.security = crate::config::Security::Install;
        let dist = settings.dist.clone();
        fs::create_dir_all(&dist)?;
        fs::create_dir_all(&settings.bin)?;
        fs::write(dist.join("demo-1.0-py3-none-any.whl"), b"wheel")?;
        fs::write(dist.join(".ivaldi-wheel"), "demo-1.0-py3-none-any.whl")?;
        let env_file = root.join("env.txt");
        executable(
            &settings.uv,
            &format!(
                "printf '%s' \"${{UV_INSECURE_HOST:-missing}}\" > '{}'\nexit 0",
                env_file.display()
            ),
        )?;
        std::env::set_var("UV_INSECURE_HOST", "evil");
        let result = install_project(&settings);
        std::env::remove_var("UV_INSECURE_HOST");
        result?;
        assert_eq!(fs::read_to_string(&env_file)?, "missing");

        settings.config.security = crate::config::Security::Runtime;
        fs::write(dist.join(REQUIREMENTS_FILE), "demo==1.0 --hash=sha256:00\n")?;
        executable(&settings.uv, "exit 1")?;
        assert!(install_project(&settings).is_err());
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[test]
    fn command_name_and_remove_command_handle_windows_branches(
    ) -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(command_name_for("app", true)?, "app.exe");
        assert_eq!(command_name_for("app.exe", true)?, "app.exe");
        assert_eq!(command_name_for("app", false)?, "app");
        let root = root("windows-remove")?;
        let dir = root.join("dir");
        fs::create_dir_all(&dir)?;
        remove_command_for(&dir, true)?;
        assert!(dir.exists());
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn alias_and_config_edge_cases_cover_fish_and_unterminated_blocks(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let root = root("alias-extra")?;
        let mut settings = settings_for(&root)?;
        let launcher = root.join("launcher");
        fs::write(&launcher, b"launcher")?;
        settings.config.platform.add_to_path = true;
        assert!(install_alias(&settings, None)?.is_none());

        settings.exec = root.join("exec");
        fs::create_dir_all(&settings.exec)?;
        let installed = settings.exec.join("app");
        fs::write(&installed, b"launcher")?;
        install_alias(&settings, Some(&installed))?;

        let home = root.join("home");
        fs::create_dir_all(home.join(".config/fish"))?;
        let fish_config = home.join(".config/fish/config.fish");
        fs::write(&fish_config, "set -gx KEEP 1")?;
        install_shell_alias("app", &launcher, &fish_config, "fish")?;
        install_shell_path(&settings.exec, &fish_config, "fish")?;
        let fish = fs::read_to_string(&fish_config)?;
        assert!(fish.contains("alias app '"), "{fish}");
        assert!(fish.contains("contains -- "), "{fish}");

        let zshrc = home.join(".zshrc");
        fs::write(&zshrc, "# start\npartial")?;
        upsert_managed_block(&zshrc, "# start", "# end", "# start\nbody\n# end\n")?;
        let content = fs::read_to_string(&zshrc)?;
        assert!(content.contains("# end"));
        assert!(content.ends_with('\n'));
        fs::write(
            &zshrc,
            "# >>> ivaldi alias: app >>>\nalias app=x\n# <<< ivaldi alias: app <<<\nexport KEEP=1\n",
        )?;
        remove_shell_alias_in(&home, "app")?;
        assert!(fs::read_to_string(&zshrc)?.contains("export KEEP=1"));

        let dir_config = root.join("config-dir");
        fs::create_dir_all(&dir_config)?;
        assert!(write_config_atomic(&dir_config, "x").is_err());

        settings.config.platform.add_to_path = true;
        settings.config.platform.alias = None;
        settings.app = root.join("missing-app");
        uninstall(&settings)?;
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[test]
    fn install_display_name_prefers_alias_then_name_then_location(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let root = root("display-name")?;
        let mut settings = settings_for(&root)?;
        settings.config.platform.alias = Some("tool".to_string());
        settings.config.platform.name = Some("Friendly".to_string());
        assert_eq!(install_display_name(&settings), "tool");
        settings.config.platform.alias = None;
        assert_eq!(install_display_name(&settings), "Friendly");
        settings.config.platform.name = None;
        assert_eq!(install_display_name(&settings), "app");
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn run_captured_hides_output_and_reports_failure_details(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let root = root("capture")?;
        let quiet = root.join("quiet");
        executable(&quiet, "echo raw-package-list\nexit 0")?;
        run_captured(&mut Command::new(&quiet), "could not run quiet", "Install")?;

        let noisy = root.join("noisy");
        executable(
            &noisy,
            "echo raw-package-list\necho the-real-problem >&2\nexit 4",
        )?;
        let error = run_captured(&mut Command::new(&noisy), "could not run noisy", "Install")
            .err()
            .ok_or("expected captured failure")?
            .to_string();
        assert!(
            error.contains("Install failed - exited with code 4"),
            "{error}"
        );
        assert!(error.contains("the-real-problem"), "{error}");
        assert!(!error.contains("raw-package-list"), "{error}");

        let silent = root.join("silent");
        executable(&silent, "exit 5")?;
        let error = run_captured(
            &mut Command::new(&silent),
            "could not run silent",
            "Install",
        )
        .err()
        .ok_or("expected silent failure")?
        .to_string();
        assert!(
            error.contains("Install failed - exited with code 5"),
            "{error}"
        );

        let missing = root.join("missing");
        let error = run_captured(
            &mut Command::new(&missing),
            "could not run missing",
            "Install",
        )
        .err()
        .ok_or("expected spawn failure")?
        .to_string();
        assert!(error.contains("could not run missing"), "{error}");
        fs::remove_dir_all(root).ok();
        Ok(())
    }
}
