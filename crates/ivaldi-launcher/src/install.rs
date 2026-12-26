use anyhow::{anyhow, bail, Context, Result};
use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::paths::{ensure_install_directories, Settings};

const UV_INSTALL_MARKER: &str = ".ivaldi-installed";
const WHEEL_MANIFEST: &str = ".ivaldi-wheel";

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

pub fn install_all(settings: &mut Settings, bundled_dist: &Path, executable: Option<&Path>) -> Result<()> {
    let clean_result = (|| -> Result<()> {
        ensure_install_directories(settings, bundled_dist, true)?;
        install_uv(settings)?;
        install_python(settings)?;
        install_project(settings)?;
        install_alias(settings, executable)?;
        mark_installed(settings)?;
        Ok(())
    })();
    clean_result
}

fn absolute_path(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().map(|cwd| cwd.join(path)).unwrap_or_else(|_| path.to_path_buf())
    }
}

pub fn install_uv(settings: &Settings) -> Result<()> {
    let release = resolve_release()?;
    let url = format!("{}/{}/{}", settings.config.uv.repo, settings.config.uv.version, release);
    let expected_checksum = fetch_expected_checksum(&format!("{url}.sha256"))?;
    let downloaded = download_with_retries(&url, &settings.app, expected_checksum.as_deref())?;
    let destination = settings.app.join(&release);
    if destination.exists() {
        fs::remove_file(&destination).ok();
    }
    fs::rename(&downloaded, &destination)?;
    extract_uv_archive(&destination, &settings.bin)?;
    fs::remove_file(&destination).ok();
    if !settings.uv.is_file() || !settings.uvx.is_file() {
        bail!("UV archive did not contain the expected executable(s): uv, uvx");
    }
    Ok(())
}

fn resolve_release() -> Result<String> {
    let os = std::env::consts::OS;
    let arch = std::env::consts::ARCH;
    let artifact = match (os, arch) {
        ("macos", "aarch64") => "uv-aarch64-apple-darwin.tar.gz",
        ("macos", "x86_64") => "uv-x86_64-apple-darwin.tar.gz",
        ("windows", "aarch64") => "uv-aarch64-pc-windows-msvc.zip",
        ("windows", "x86") => "uv-i686-pc-windows-msvc.zip",
        ("windows", "x86_64") => "uv-x86_64-pc-windows-msvc.zip",
        ("linux", "aarch64") => {
            if is_musl() {
                "uv-aarch64-unknown-linux-musl.tar.gz"
            } else {
                "uv-aarch64-unknown-linux-gnu.tar.gz"
            }
        }
        ("linux", "x86_64") => {
            if is_musl() {
                "uv-x86_64-unknown-linux-musl.tar.gz"
            } else {
                "uv-x86_64-unknown-linux-gnu.tar.gz"
            }
        }
        ("linux", "x86") => {
            if is_musl() {
                "uv-i686-unknown-linux-musl.tar.gz"
            } else {
                "uv-i686-unknown-linux-gnu.tar.gz"
            }
        }
        ("linux", "arm") => {
            if is_musl() {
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

fn is_musl() -> bool {
    Path::new("/etc/alpine-release").exists()
        || std::process::Command::new("ldd")
            .arg("--version")
            .output()
            .ok()
            .map(|output| String::from_utf8_lossy(&output.stdout).to_lowercase().contains("musl"))
            .unwrap_or(false)
}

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
        Err(error) => Err(anyhow!("Could not fetch the UV checksum from {url}: {error}")),
    }
}

fn download_with_retries(url: &str, directory: &Path, expected_checksum: Option<&str>) -> Result<PathBuf> {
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

fn download_file(url: &str, directory: &Path, expected_checksum: Option<&str>) -> Result<PathBuf> {
    let temporary = directory.join(format!(".uv-download-{}", std::process::id()));
    let response = ureq::get(url).call().map_err(|error| anyhow!("Download of {url} failed: {error}"))?;
    let expected_length = response.header("content-length").and_then(|value| value.parse::<u64>().ok());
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
            bail!("Download from {url} was truncated: received {written} of {expected_length} bytes");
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

fn extract_uv_archive(archive: &Path, destination: &Path) -> Result<()> {
    fs::create_dir_all(destination)?;
    let name = archive.file_name().and_then(|value| value.to_str()).unwrap_or_default();
    if name.ends_with(".tar.gz") || name.ends_with(".tgz") {
        let file = File::open(archive)?;
        let mut tar = tar::Archive::new(GzDecoder::new(file));
        for entry in tar.entries()? {
            let mut entry = entry?;
            let path = entry.path()?.into_owned();
            let components: Vec<_> = path.components().collect();
            if components.len() < 2 {
                continue;
            }
            let stripped: PathBuf = components[1..].iter().collect();
            if stripped.components().count() != 1 {
                continue;
            }
            let target = destination.join(&stripped);
            let mut output = File::create(&target)?;
            std::io::copy(&mut entry, &mut output)?;
            #[cfg(unix)]
            if let Ok(mode) = entry.header().mode() {
                use std::os::unix::fs::PermissionsExt;
                let _ = fs::set_permissions(&target, fs::Permissions::from_mode(mode));
            }
        }
    } else if name.ends_with(".zip") {
        let file = File::open(archive)?;
        let mut zip = zip::ZipArchive::new(file)?;
        for index in 0..zip.len() {
            let mut entry = zip.by_index(index)?;
            let path = entry.mangled_name();
            let components: Vec<_> = path.components().collect();
            if components.len() < 2 {
                continue;
            }
            let stripped: PathBuf = components[1..].iter().collect();
            if stripped.components().count() != 1 || entry.is_dir() {
                continue;
            }
            let target = destination.join(&stripped);
            let mut output = File::create(&target)?;
            std::io::copy(&mut entry, &mut output)?;
        }
    } else {
        bail!("Unsupported archive format: {}", archive.display());
    }
    Ok(())
}

fn uv_environment(settings: &Settings) -> Vec<(String, String)> {
    let mut env = Vec::new();
    for (key, value) in std::env::vars() {
        if matches!(key.as_str(), "CONDA_PREFIX" | "PYENV_VERSION" | "VIRTUAL_ENV") {
            continue;
        }
        env.push((key, value));
    }
    env.push((
        "UV_PYTHON_INSTALL_DIR".to_string(),
        settings.bin.canonicalize().unwrap_or_else(|_| settings.bin.clone()).to_string_lossy().into_owned(),
    ));
    env.push(("UV_MANAGED_PYTHON".to_string(), "1".to_string()));
    env
}

pub fn install_python(settings: &mut Settings) -> Result<()> {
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
    let status = command.status().context("could not run uv python install")?;
    if !status.success() {
        bail!("Python install failed - exited with code {:?}", status.code().unwrap_or(1));
    }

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
        bail!("Python lookup failed - exited with code {:?}", output.status.code().unwrap_or(1));
    }
    let managed_python = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
    let managed_python = managed_python.canonicalize().unwrap_or(managed_python);
    let bin_root = settings.bin.canonicalize().unwrap_or_else(|_| settings.bin.clone());
    if !managed_python.starts_with(&bin_root) {
        bail!(
            "uv selected a Python outside its managed install directory: {}",
            managed_python.display()
        );
    }

    if settings.venv.exists() {
        fs::remove_dir_all(&settings.venv)?;
    }
    let status = Command::new(&settings.uv)
        .arg("venv")
        .arg(settings.venv.canonicalize().unwrap_or_else(|_| settings.venv.clone()))
        .arg("--python")
        .arg(managed_python.canonicalize().unwrap_or(managed_python))
        .arg("--managed-python")
        .arg("--no-python-downloads")
        .arg("--no-config")
        .arg("--cache-dir")
        .arg(&settings.uv_cache)
        .env_clear()
        .envs(env)
        .status()
        .context("could not run uv venv")?;
    if !status.success() {
        bail!("Virtual environment creation failed - exited with code {:?}", status.code().unwrap_or(1));
    }
    Ok(())
}

fn handle_wheel(settings: &Settings) -> Result<PathBuf> {
    let manifest = settings.dist.join(WHEEL_MANIFEST);
    if manifest.is_file() {
        let wheel_name = fs::read_to_string(&manifest)?.trim().to_string();
        if wheel_name.is_empty() || Path::new(&wheel_name).file_name().and_then(|v| v.to_str()) != Some(wheel_name.as_str()) {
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
        if entry.path().extension().and_then(|v| v.to_str()) == Some("whl") && entry.path().is_file() {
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

fn wheel_extras(wheel: &Path) -> Result<Vec<String>> {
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

pub fn install_project(settings: &Settings) -> Result<()> {
    let wheel = handle_wheel(settings)?;
    let mut requirement = wheel.canonicalize().unwrap_or(wheel.clone()).to_string_lossy().into_owned();
    if settings.config.app.all_extras {
        let extras = wheel_extras(&wheel)?;
        if !extras.is_empty() {
            requirement.push_str(&format!("[{}]", extras.join(",")));
        }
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
    command.arg("--find-links").arg(&settings.dist).arg("--directory").arg(&settings.dist);
    let status = command.status().context("could not run uv pip install")?;
    if !status.success() {
        bail!("Project install failed - exited with code {:?}", status.code().unwrap_or(1));
    }
    Ok(())
}

pub fn mark_installed(settings: &Settings) -> Result<()> {
    let manifest = settings.dist.join(WHEEL_MANIFEST);
    if !manifest.is_file() {
        bail!("The installed payload does not contain a wheel manifest");
    }
    let wheel_name = fs::read_to_string(manifest)?.trim().to_string();
    fs::write(settings.app.join(UV_INSTALL_MARKER), wheel_name)?;
    Ok(())
}

fn command_name(alias: &str) -> Result<String> {
    if alias.is_empty() || alias == "." || alias == ".." || alias.contains('/') || alias.contains('\\') {
        bail!("platform.alias must be a command name without path components");
    }
    if cfg!(target_os = "windows") && !alias.to_ascii_lowercase().ends_with(".exe") {
        return Ok(format!("{alias}.exe"));
    }
    Ok(alias.to_string())
}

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
    let source = executable.canonicalize().unwrap_or_else(|_| executable.to_path_buf());
    if !source.is_file() {
        bail!("Could not find the launcher executable: {}", source.display());
    }
    let destination = settings.exec.join(&alias);
    if source != destination.canonicalize().unwrap_or_else(|_| destination.clone()) {
        fs::create_dir_all(&settings.exec).ok();
        let temporary = settings.exec.join(format!(".{}.{}", alias, std::process::id()));
        fs::copy(&source, &temporary)?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(&temporary)?.permissions().mode();
            fs::set_permissions(&temporary, fs::Permissions::from_mode(mode | 0o111))?;
        }
        if destination.exists() {
            fs::remove_file(&destination).ok();
        }
        fs::rename(&temporary, &destination)?;
    }
    if !cfg!(target_os = "windows") {
        install_shell_alias(alias.as_str(), &destination)?;
        install_shell_path(&settings.exec)?;
    }
    Ok(Some(destination))
}

#[cfg(unix)]
fn shell_config() -> (PathBuf, &'static str) {
    let home = crate::paths::home_dir();
    let shell = std::env::var("SHELL").unwrap_or_default();
    let name = Path::new(&shell).file_name().and_then(|v| v.to_str()).unwrap_or("");
    match name {
        "zsh" => (home.join(".zshrc"), "posix"),
        "bash" => (
            if cfg!(target_os = "macos") {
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

fn shell_quote(value: &str) -> String {
    format!("'{}'", value.replace('\'', "'\\''"))
}

fn upsert_managed_block(config: &Path, start_marker: &str, end_marker: &str, block: &str) -> Result<()> {
    let mut content = if config.is_file() {
        fs::read_to_string(config)?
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
    if let Some(parent) = config.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(config, content)?;
    Ok(())
}

#[cfg(unix)]
fn install_shell_alias(alias: &str, source: &Path) -> Result<()> {
    let (config, syntax) = shell_config();
    let quoted = shell_quote(&source.to_string_lossy());
    let command = if syntax == "fish" {
        format!("alias {alias} {quoted}")
    } else {
        format!("alias {alias}={quoted}")
    };
    let start = format!("# >>> ivaldi alias: {alias} >>>");
    let end = format!("# <<< ivaldi alias: {alias} <<<");
    upsert_managed_block(&config, &start, &end, &format!("{start}\n{command}\n{end}\n"))
}

#[cfg(not(unix))]
fn install_shell_alias(_alias: &str, _source: &Path) -> Result<()> {
    Ok(())
}

#[cfg(unix)]
fn install_shell_path(directory: &Path) -> Result<()> {
    let (config, syntax) = shell_config();
    let quoted = shell_quote(&directory.to_string_lossy());
    let command = if syntax == "fish" {
        format!("contains -- {quoted} $PATH; or set -gx PATH $PATH {quoted}")
    } else {
        format!("case \":$PATH:\" in *:{quoted}:*) ;; *) export PATH=\"$PATH:\"{quoted} ;; esac")
    };
    let start = format!("# >>> ivaldi path: {} >>>", directory.display());
    let end = format!("# <<< ivaldi path: {} <<<", directory.display());
    upsert_managed_block(&config, &start, &end, &format!("{start}\n{command}\n{end}\n"))
}

#[cfg(not(unix))]
fn install_shell_path(_directory: &Path) -> Result<()> {
    Ok(())
}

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
                remove_shell_alias(alias)?;
            }
        }
    }
    Ok(())
}

fn remove_command(destination: &Path) -> Result<()> {
    if destination.exists() {
        match fs::remove_file(destination) {
            Ok(()) => {}
            Err(error) if cfg!(target_os = "windows") => {
                let _ = error;
            }
            Err(error) => return Err(error.into()),
        }
    }
    Ok(())
}

#[cfg(unix)]
fn remove_shell_alias(alias: &str) -> Result<()> {
    let home = crate::paths::home_dir();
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
            fs::write(&config, content)?;
        }
    }
    Ok(())
}

#[cfg(not(unix))]
fn remove_shell_alias(_alias: &str) -> Result<()> {
    Ok(())
}
