use anyhow::{anyhow, bail, Context, Result};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::process::Command;

use crate::config::Security;
use crate::target::BuildTarget;

pub const SECURITY_MANIFEST: &str = ".ivaldi-security.json";
pub const DIST_MANIFEST: &str = ".ivaldi-dist-manifest.json";
pub const RUNTIME_MANIFEST: &str = ".ivaldi-runtime-manifest.json";
pub const RUNTIME_CACHE_DIR: &str = "cache";
pub const REQUIREMENTS_FILE: &str = ".ivaldi-requirements.txt";
pub const ARTIFACTS_DIR: &str = ".ivaldi-artifacts";
/// Added to the payload archive by assembly (native metadata), not part of the built dist.
pub const METADATA_FILE: &str = ".ivaldi-metadata.json";

const FORBIDDEN_ARG_PREFIXES: &[&str] = &[
    "--allow-insecure-host",
    "--native-tls",
    "--no-verify",
    "--insecure",
    "--trusted-host",
    "--no-check-certificate",
    "--disable-tls",
];

/// Environment variables that can disable TLS verification or override the trust store for uv/pip.
pub const TLS_ENV_VARS: &[&str] = &[
    "UV_INSECURE_HOST",
    "UV_NATIVE_TLS",
    "PIP_TRUSTED_HOST",
    "PIP_CERT",
    "PIP_CLIENT_CERT",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "REQUESTS_CA_BUNDLE",
    "CURL_CA_BUNDLE",
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ArtifactPin {
    pub release: String,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedded: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct PythonPin {
    pub key: String,
    pub url: String,
    pub sha256: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedded: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct SecurityManifest {
    pub security: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uv: Option<ArtifactPin>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub python: Option<PythonPin>,
}

impl SecurityManifest {
    /// Read and validate the security manifest at `dist`, failing when it is absent or malformed.
    pub fn load(dist: &Path) -> Result<Self> {
        let path = dist.join(SECURITY_MANIFEST);
        let content = fs::read_to_string(&path).with_context(|| {
            format!(
                "app.security requires a pinned security manifest at {}",
                path.display()
            )
        })?;
        let manifest: Self = serde_json::from_str(&content)
            .with_context(|| format!("invalid security manifest at {}", path.display()))?;
        manifest.validate()?;
        Ok(manifest)
    }

    /// Validate and write the security manifest into `dist`, creating the directory if needed.
    pub fn write(&self, dist: &Path) -> Result<()> {
        self.validate()?;
        fs::create_dir_all(dist)?;
        let content = serde_json::to_string_pretty(self)?;
        fs::write(dist.join(SECURITY_MANIFEST), format!("{content}\n"))?;
        Ok(())
    }

    /// Validate the security tier and every pinned artifact, rejecting path-like names and
    /// malformed checksums.
    pub fn validate(&self) -> Result<()> {
        if !matches!(self.security.as_str(), "default" | "install" | "runtime") {
            bail!(
                "invalid app.security value in manifest: {:?}",
                self.security
            );
        }
        if let Some(uv) = &self.uv {
            validate_checksum(&uv.sha256, "uv")?;
            if uv.release.is_empty() || Path::new(&uv.release).components().count() != 1 {
                bail!("invalid pinned UV release name: {:?}", uv.release);
            }
            if let Some(embedded) = &uv.embedded {
                validate_embedded_name(embedded)?;
            }
        }
        if let Some(python) = &self.python {
            validate_checksum(&python.sha256, "python")?;
            if python.url.is_empty() || python.key.is_empty() {
                bail!("invalid pinned Python entry in security manifest");
            }
            if Path::new(&python.key).components().count() != 1 {
                bail!("invalid pinned Python key: {:?}", python.key);
            }
            if let Some(embedded) = &python.embedded {
                validate_embedded_name(embedded)?;
            }
        }
        Ok(())
    }
}

/// Reject anything that is not exactly 64 hexadecimal digits, naming `label` in the error.
fn validate_checksum(value: &str, label: &str) -> Result<()> {
    if value.len() != 64 || !value.chars().all(|character| character.is_ascii_hexdigit()) {
        bail!("malformed pinned {label} checksum in security manifest");
    }
    Ok(())
}

/// Require a single normal path component so embedded artifact names cannot traverse directories.
fn validate_embedded_name(name: &str) -> Result<()> {
    let path = Path::new(name);
    if name.is_empty()
        || path.components().count() != 1
        || path
            .components()
            .any(|component| !matches!(component, Component::Normal(_)))
    {
        bail!("invalid embedded artifact name in security manifest: {name:?}");
    }
    Ok(())
}

/// Resolve an embedded artifact under `dist/.ivaldi-artifacts`, rejecting unsafe names.
pub fn artifact_path(dist: &Path, name: &str) -> Result<PathBuf> {
    validate_embedded_name(name)?;
    Ok(dist.join(ARTIFACTS_DIR).join(name))
}

/// Case-insensitively test whether `arg` starts with a known TLS-weakening CLI flag.
pub fn is_forbidden_arg(arg: &str) -> bool {
    let normalized = arg.to_ascii_lowercase();
    FORBIDDEN_ARG_PREFIXES
        .iter()
        .any(|prefix| normalized.starts_with(prefix))
}

/// Case-insensitively test whether `key` names an environment variable that can weaken TLS
/// verification for uv/pip.
pub fn is_tls_env_var(key: &str) -> bool {
    let upper = key.to_ascii_uppercase();
    TLS_ENV_VARS.contains(&upper.as_str())
}

/// Sorted names of the current process's TLS-related environment variables.
pub fn tls_env_keys() -> Vec<String> {
    let mut keys: Vec<String> = std::env::vars_os()
        .filter_map(|(key, _)| key.into_string().ok())
        .filter(|key| is_tls_env_var(key))
        .collect();
    keys.sort();
    keys
}

/// Remove caller environment variables that could weaken TLS verification from a uv/pip command.
pub fn scrub_tls_env(command: &mut std::process::Command) {
    for key in tls_env_keys() {
        command.env_remove(key);
    }
}

/// Reject insecure options in `args` when `security` is hardened; a no-op otherwise.
pub fn validate_security_args(security: Security, args: &[String], scope: &str) -> Result<()> {
    if !security.is_hardened() {
        return Ok(());
    }
    for arg in args {
        if is_forbidden_arg(arg) {
            bail!(
                "app.security = {:?} rejects insecure option {:?} in {scope}",
                security.as_str(),
                arg
            );
        }
    }
    Ok(())
}

/// Print a warning to stderr for each insecure option that install-time validation will reject.
pub fn warn_security_args(security: Security, args: &[String], scope: &str) {
    if !security.is_hardened() {
        return;
    }
    for arg in args {
        if is_forbidden_arg(arg) {
            eprintln!(
                "warning: app.security = {:?} will reject insecure option {:?} in {scope} at install time",
                security.as_str(),
                arg
            );
        }
    }
}

pub fn sha256_bytes(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

/// Hash the file at `path`, returning its lowercase hexadecimal SHA-256 digest.
pub fn sha256_file(path: &Path) -> Result<String> {
    let bytes = fs::read(path).with_context(|| format!("could not read {}", path.display()))?;
    Ok(sha256_bytes(&bytes))
}

/// Extract the leading whitespace-delimited token of `text` as a checksum, naming `source` in
/// errors.
pub fn parse_checksum(text: &str, source: &str) -> Result<String> {
    let token = text.split_whitespace().next().unwrap_or("");
    if token.len() != 64 || !token.chars().all(|character| character.is_ascii_hexdigit()) {
        bail!("The checksum published at {source} is malformed");
    }
    Ok(token.to_ascii_lowercase())
}

/// Fetch a `.sha256` sidecar over the network and parse its checksum.
pub fn fetch_sha256_sidecar(url: &str) -> Result<String> {
    let response = ureq::get(url)
        .call()
        .map_err(|error| anyhow!("Could not fetch the checksum from {url}: {error}"))?;
    let mut text = String::new();
    response.into_reader().read_to_string(&mut text)?;
    parse_checksum(&text, url)
}

/// Download `url` to `destination`, streaming into a temporary file that is renamed into place
/// only once its SHA-256 matches `expected_sha256`.
pub fn download_verified(url: &str, destination: &Path, expected_sha256: &str) -> Result<()> {
    validate_checksum(expected_sha256, "download")?;
    let response = ureq::get(url)
        .call()
        .map_err(|error| anyhow!("Download of {url} failed: {error}"))?;
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)?;
    }
    let name = destination
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("download");
    let temporary = destination.with_file_name(format!(".{name}.tmp-{}", std::process::id()));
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
        bail!("Downloaded an empty file from {url}");
    }
    let actual = format!("{:x}", digest.finalize());
    if actual != expected_sha256 {
        fs::remove_file(&temporary).ok();
        bail!("Checksum mismatch for {url}: expected {expected_sha256}, got {actual}");
    }
    if destination.exists() {
        fs::remove_file(destination).ok();
    }
    fs::rename(&temporary, destination)?;
    Ok(())
}

/// Returns the `SHA256SUMS` URL for the python-build-standalone release containing `url`.
///
/// Current releases publish a single `SHA256SUMS` manifest per release instead of per-asset
/// `.sha256` files.
pub fn python_checksum_url(url: &str) -> String {
    let mapped = url.replacen(
        "https://releases.astral.sh/github/",
        "https://github.com/astral-sh/",
        1,
    );
    match mapped.rfind('/') {
        Some(index) => format!("{}/SHA256SUMS", &mapped[..index]),
        None => mapped,
    }
}

/// Look up the checksum for `filename` in a `SHA256SUMS`-style listing, naming `source` in errors.
pub fn parse_checksum_sums(text: &str, filename: &str, source: &str) -> Result<String> {
    for line in text.lines() {
        let mut fields = line.split_whitespace();
        let (Some(hash), Some(name)) = (fields.next(), fields.next()) else {
            continue;
        };
        let name = name.trim_start_matches('*').trim_start_matches("./");
        if name != filename {
            continue;
        }
        if hash.len() != 64 || !hash.chars().all(|character| character.is_ascii_hexdigit()) {
            bail!("The checksum published at {source} is malformed");
        }
        return Ok(hash.to_ascii_lowercase());
    }
    bail!("No checksum for {filename} found in {source}")
}

/// Fetch the release `SHA256SUMS` for a python-build-standalone archive and select its checksum.
pub fn fetch_python_checksum(archive_url: &str) -> Result<String> {
    let filename = python_archive_name(archive_url);
    let source = python_checksum_url(archive_url);
    let response = ureq::get(&source)
        .call()
        .map_err(|error| anyhow!("Could not fetch the checksum from {source}: {error}"))?;
    let mut text = String::new();
    response.into_reader().read_to_string(&mut text)?;
    parse_checksum_sums(&text, &filename, &source)
}

/// Extract the archive file name from `url`, ignoring any query string and decoding `%2B` to `+`.
pub fn python_archive_name(url: &str) -> String {
    let last = url
        .split('?')
        .next()
        .unwrap_or(url)
        .rsplit('/')
        .next()
        .unwrap_or("python.tar.gz");
    last.replace("%2B", "+").replace("%2b", "+")
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PythonDownload {
    pub key: String,
    pub url: String,
}

/// Match a uv `libc` field against the expected C library for `os`/`arch`/`musl`.
fn uv_libc_matches_for(entry: &str, os: &str, arch: &str, musl: bool) -> bool {
    if os == "linux" {
        if musl {
            entry == "musl"
        } else if arch == "arm" {
            entry == "gnueabihf" || entry == "gnueabi"
        } else {
            entry == "gnu"
        }
    } else {
        entry == "none"
    }
}

/// Human-readable libc label used in error messages for `os`/`arch`/`musl`.
fn uv_libc_description_for(os: &str, arch: &str, musl: bool) -> &'static str {
    if os == "linux" {
        if musl {
            "musl"
        } else if arch == "arm" {
            "gnueabihf"
        } else {
            "gnu"
        }
    } else {
        "none"
    }
}

fn uv_libc_matches_target(entry: &str, target: &BuildTarget) -> bool {
    uv_libc_matches_for(entry, target.uv_os_name(), target.arch, target.is_musl())
}

fn uv_libc_description_target(target: &BuildTarget) -> &'static str {
    uv_libc_description_for(target.uv_os_name(), target.arch, target.is_musl())
}

/// Order candidate versions, preferring `version_parts` and falling back to parsing `version`.
fn version_rank(entry: &serde_json::Value, version: &str) -> u64 {
    let parts = &entry["version_parts"];
    let major = parts["major"].as_u64();
    let minor = parts["minor"].as_u64();
    let patch = parts["patch"].as_u64();
    if let (Some(major), Some(minor), Some(patch)) = (major, minor, patch) {
        return major * 1_000_000 + minor * 1_000 + patch;
    }
    let mut numbers = version
        .split(['.', '-', '+'])
        .map(|part| part.parse::<u64>().unwrap_or(0));
    numbers.next().unwrap_or(0) * 1_000_000
        + numbers.next().unwrap_or(0) * 1_000
        + numbers.next().unwrap_or(0)
}

/// Choose the exact `requested` Python build or, failing that, the highest matching version,
/// constrained by `os`, `arch` and the `libc_matches` predicate.
fn select_python_download(
    entries: &[serde_json::Value],
    requested: &str,
    os: &str,
    arch: &str,
    libc_matches: &dyn Fn(&str) -> bool,
) -> Option<PythonDownload> {
    let mut best: Option<(u64, PythonDownload)> = None;
    for entry in entries {
        let Some(version) = entry["version"].as_str() else {
            continue;
        };
        let exact = version == requested;
        let prefix_match = version
            .strip_prefix(requested)
            .is_some_and(|rest| rest.starts_with('.'));
        if !exact && !prefix_match {
            continue;
        }
        if entry["os"].as_str() != Some(os) || entry["arch"].as_str() != Some(arch) {
            continue;
        }
        if entry["implementation"].as_str() != Some("cpython")
            || entry["variant"].as_str() != Some("default")
        {
            continue;
        }
        if !entry["libc"].as_str().is_some_and(libc_matches) {
            continue;
        }
        let (Some(key), Some(url)) = (entry["key"].as_str(), entry["url"].as_str()) else {
            continue;
        };
        if url.is_empty() {
            continue;
        }
        let download = PythonDownload {
            key: key.to_string(),
            url: url.to_string(),
        };
        if exact {
            return Some(download);
        }
        let rank = version_rank(entry, version);
        if best.as_ref().is_none_or(|(best_rank, _)| rank > *best_rank) {
            best = Some((rank, download));
        }
    }
    best.map(|(_, download)| download)
}

/// Resolve a pinned Python download for the current build target by invoking `uv python list`.
pub fn resolve_python_download(uv: &Path, version: &str) -> Result<PythonDownload> {
    resolve_python_download_for(uv, version, BuildTarget::current()?)
}

/// As [`resolve_python_download`], but for an explicit `target`; runs `uv` as a subprocess.
pub fn resolve_python_download_for(
    uv: &Path,
    version: &str,
    target: &BuildTarget,
) -> Result<PythonDownload> {
    let output = Command::new(uv)
        .args([
            "python",
            "list",
            "--only-downloads",
            "--all-versions",
            "--show-urls",
            "--output-format",
            "json",
            "--no-config",
        ])
        .output()
        .context("could not run uv python list")?;
    if !output.status.success() {
        bail!(
            "uv python list failed - exited with code {:?}",
            output.status.code().unwrap_or(1)
        );
    }
    let entries: Vec<serde_json::Value> =
        serde_json::from_slice(&output.stdout).context("could not parse uv python list output")?;
    let requested = version.trim().trim_start_matches('v');
    let os = target.uv_os_name();
    let arch = target.uv_arch_name();
    select_python_download(&entries, requested, os, arch, &|entry| {
        uv_libc_matches_target(entry, target)
    })
    .ok_or_else(|| {
        anyhow!(
            "could not resolve a pinned Python download for {requested} on {os}/{arch}/{}",
            uv_libc_description_target(target)
        )
    })
}

/// Restrict `path` to owner-only access (`0700`) on Unix; a no-op elsewhere.
pub fn harden_directory(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if path.exists() {
            fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
        }
    }
    let _ = path;
    Ok(())
}

/// Strip group and other write bits from `path` on Unix; a no-op elsewhere.
pub fn harden_file(path: &Path) -> Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(path)?.permissions().mode();
        fs::set_permissions(path, fs::Permissions::from_mode(mode & !0o022))?;
    }
    let _ = path;
    Ok(())
}

pub const PYTHON_ENV_VARS: &[&str] = &[
    "PYTHONPATH",
    "PYTHONHOME",
    "PYTHONSTARTUP",
    "PYTHONUSERBASE",
    "PYTHONINSPECT",
    "PYTHONEXECUTABLE",
    "PYTHONNOUSERSITE",
    "PYTHONSAFEPATH",
    "PYTHONWARNINGS",
];

/// Sorted names of the current process's `PYTHON*` environment variables.
pub fn python_env_keys() -> Vec<String> {
    let mut keys: Vec<String> = std::env::vars_os()
        .filter_map(|(key, _)| key.into_string().ok())
        .filter(|key| key.starts_with("PYTHON"))
        .collect();
    keys.sort();
    keys
}

/// Remove every `PYTHON*` variable from the current process environment so child interpreters
/// start from a clean state.
pub fn scrub_process_python_env() {
    for key in python_env_keys() {
        std::env::remove_var(key);
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct DistManifest {
    pub files: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub symlinks: BTreeMap<String, String>,
}

impl DistManifest {
    /// Read and parse the dist integrity manifest at `dist`.
    pub fn load(dist: &Path) -> Result<Self> {
        let path = dist.join(DIST_MANIFEST);
        let content = fs::read_to_string(&path)
            .with_context(|| format!("could not read dist manifest at {}", path.display()))?;
        let manifest: Self = serde_json::from_str(&content)
            .with_context(|| format!("invalid dist manifest at {}", path.display()))?;
        Ok(manifest)
    }

    /// Read and parse the runtime integrity manifest recorded inside `app`.
    pub fn load_runtime(app: &Path) -> Result<Self> {
        let path = app.join(RUNTIME_MANIFEST);
        let content = fs::read_to_string(&path)
            .with_context(|| format!("could not read runtime manifest at {}", path.display()))?;
        let manifest: Self = serde_json::from_str(&content)
            .with_context(|| format!("invalid runtime manifest at {}", path.display()))?;
        Ok(manifest)
    }

    /// Serialize the manifest into `dist`.
    pub fn write(&self, dist: &Path) -> Result<()> {
        let content = serde_json::to_string_pretty(self)?;
        fs::write(dist.join(DIST_MANIFEST), format!("{content}\n"))?;
        Ok(())
    }

    /// Serialize the manifest into `app` as the runtime manifest.
    pub fn write_runtime(&self, app: &Path) -> Result<()> {
        let content = serde_json::to_string_pretty(self)?;
        fs::write(app.join(RUNTIME_MANIFEST), format!("{content}\n"))?;
        Ok(())
    }
}

/// Whether `relative` is Python bytecode (a `__pycache__` path, `.pyc` or `.pyo`).
fn is_bytecode_path(relative: &str) -> bool {
    relative.split('/').any(|part| part == "__pycache__")
        || relative.to_ascii_lowercase().ends_with(".pyc")
        || relative.to_ascii_lowercase().ends_with(".pyo")
}

/// Whether `relative` equals one of `ignore_prefixes` or sits beneath it as a directory.
fn path_ignored(relative: &str, ignore_prefixes: &[&str]) -> bool {
    ignore_prefixes.iter().any(|prefix| {
        relative == *prefix
            || relative
                .strip_prefix(prefix)
                .is_some_and(|rest| rest.starts_with('/'))
    })
}

/// Hash every file beneath `directory` (relative to `root`) and collect its symlinks, honouring
/// the ignore prefixes and optional bytecode skipping.
fn relative_entries(
    root: &Path,
    directory: &Path,
    ignore_prefixes: &[&str],
    ignore_bytecode: bool,
) -> Result<(BTreeMap<String, String>, BTreeMap<String, String>)> {
    let mut paths = Vec::new();
    let mut symlinks = BTreeMap::new();
    collect_entries(
        root,
        directory,
        &mut paths,
        &mut symlinks,
        ignore_prefixes,
        ignore_bytecode,
    )?;
    Ok((hash_entries(&paths)?, symlinks))
}

/// Recursively walk `directory`, recording regular files and symlinks (relative to `root`) while
/// skipping ignored paths; errors on other file types.
fn collect_entries(
    root: &Path,
    directory: &Path,
    paths: &mut Vec<(String, PathBuf)>,
    symlinks: &mut BTreeMap<String, String>,
    ignore_prefixes: &[&str],
    ignore_bytecode: bool,
) -> Result<()> {
    let mut entries: Vec<_> = fs::read_dir(directory)
        .with_context(|| format!("could not read {}", directory.display()))?
        .collect::<std::result::Result<Vec<_>, _>>()?;
    entries.sort_by_key(|entry| entry.file_name());
    for entry in entries {
        let path = entry.path();
        let relative = path
            .strip_prefix(root)
            .map_err(|_| anyhow!("could not relativize {}", path.display()))?
            .to_string_lossy()
            .replace('\\', "/");
        if path_ignored(&relative, ignore_prefixes)
            || (ignore_bytecode && is_bytecode_path(&relative))
        {
            continue;
        }
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            collect_entries(
                root,
                &path,
                paths,
                symlinks,
                ignore_prefixes,
                ignore_bytecode,
            )?;
        } else if file_type.is_symlink() {
            let target = fs::read_link(&path)?;
            symlinks.insert(relative, target.to_string_lossy().into_owned());
        } else if file_type.is_file() {
            paths.push((relative, path));
        } else {
            bail!("unsupported file type in {}: {relative}", root.display());
        }
    }
    Ok(())
}

/// SHA-256 hash the given files, hashing in parallel above a small threshold to speed up large
/// trees.
fn hash_entries(paths: &[(String, PathBuf)]) -> Result<BTreeMap<String, String>> {
    if paths.len() < 8 {
        let mut hashed = BTreeMap::new();
        for (relative, path) in paths {
            hashed.insert(relative.clone(), sha256_file(path)?);
        }
        return Ok(hashed);
    }
    let workers = std::thread::available_parallelism()
        .map(std::num::NonZeroUsize::get)
        .unwrap_or(1)
        .min(paths.len());
    let next = std::sync::atomic::AtomicUsize::new(0);
    let mut results = std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(workers);
        for _ in 0..workers {
            handles.push(scope.spawn(|| {
                let mut local: Vec<(usize, Result<String>)> = Vec::new();
                loop {
                    let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some((_, path)) = paths.get(index) else {
                        break;
                    };
                    local.push((index, sha256_file(path)));
                }
                local
            }));
        }
        let mut collected: Vec<(usize, Result<String>)> = Vec::with_capacity(paths.len());
        for handle in handles {
            match handle.join() {
                Ok(local) => collected.extend(local),
                Err(_) => return Err(anyhow!("file hashing worker thread panicked")),
            }
        }
        Ok::<_, anyhow::Error>(collected)
    })?;
    results.sort_by_key(|(index, _)| *index);
    let mut hashed = BTreeMap::new();
    for (index, result) in results {
        let hash = result?;
        if let Some((relative, _)) = paths.get(index) {
            hashed.insert(relative.clone(), hash);
        }
    }
    Ok(hashed)
}

/// Hash the built dist and write `.ivaldi-dist-manifest.json` into it, returning the manifest.
pub fn write_dist_manifest(dist: &Path) -> Result<DistManifest> {
    let (files, symlinks) = relative_entries(dist, dist, &[DIST_MANIFEST, METADATA_FILE], false)?;
    let manifest = DistManifest { files, symlinks };
    manifest.write(dist)?;
    Ok(manifest)
}

/// Hash the installed runtime (skipping the runtime cache and bytecode) and write
/// `.ivaldi-runtime-manifest.json` into `app`, returning the manifest.
pub fn write_runtime_manifest(app: &Path) -> Result<DistManifest> {
    let (files, symlinks) =
        relative_entries(app, app, &[RUNTIME_MANIFEST, RUNTIME_CACHE_DIR], true)?;
    let manifest = DistManifest { files, symlinks };
    manifest.write_runtime(app)?;
    Ok(manifest)
}

/// Verify the installed tree at `installed` against `manifest`, rejecting missing, modified or
/// unexpected files and symlinks.
pub fn verify_dist_manifest(installed: &Path, manifest: &DistManifest) -> Result<()> {
    verify_dist_manifest_excluding(installed, manifest, &[])
}

/// As [`verify_dist_manifest`], but tolerating paths under `ignore_prefixes` (used to skip
/// embedded archives that are verified separately at install time).
pub fn verify_dist_manifest_excluding(
    installed: &Path,
    manifest: &DistManifest,
    ignore_prefixes: &[&str],
) -> Result<()> {
    verify_tree(
        installed,
        manifest,
        &[DIST_MANIFEST, METADATA_FILE],
        ignore_prefixes,
        false,
    )
}

/// Compare a scanned tree against `manifest`, failing on any modified, missing or extra file or
/// symlink outside the ignore sets.
fn verify_tree(
    root: &Path,
    manifest: &DistManifest,
    scan_ignore: &[&str],
    compare_ignore: &[&str],
    ignore_bytecode: bool,
) -> Result<()> {
    let (files, symlinks) = relative_entries(root, root, scan_ignore, ignore_bytecode)?;
    let ignored = |relative: &str| {
        path_ignored(relative, compare_ignore) || (ignore_bytecode && is_bytecode_path(relative))
    };
    for (relative, expected) in &manifest.files {
        if ignored(relative) {
            continue;
        }
        match files.get(relative) {
            Some(found) if found == expected => {}
            Some(_) => bail!("installed application file has been modified: {relative}"),
            None => bail!("installed application file is missing: {relative}"),
        }
    }
    for relative in files.keys() {
        if ignored(relative) {
            continue;
        }
        if !manifest.files.contains_key(relative) {
            bail!("installed application contains an unexpected file: {relative}");
        }
    }
    for (relative, expected) in &manifest.symlinks {
        if ignored(relative) {
            continue;
        }
        match symlinks.get(relative) {
            Some(found) if found == expected => {}
            Some(_) => bail!("installed application symlink has been modified: {relative}"),
            None => bail!("installed application symlink is missing: {relative}"),
        }
    }
    for relative in symlinks.keys() {
        if ignored(relative) {
            continue;
        }
        if !manifest.symlinks.contains_key(relative) {
            bail!("installed application contains an unexpected symlink: {relative}");
        }
    }
    Ok(())
}

/// Load the trusted manifest and require the installed dist manifest to be byte-identical to it.
fn verify_manifest_pair(installed: &Path, trusted: &Path) -> Result<DistManifest> {
    let trusted_manifest = DistManifest::load(trusted)?;
    let installed_manifest = installed.join(DIST_MANIFEST);
    let trusted_manifest_path = trusted.join(DIST_MANIFEST);
    if !installed_manifest.is_file() {
        bail!("installed application is missing its integrity manifest");
    }
    if fs::read(&installed_manifest)? != fs::read(&trusted_manifest_path)? {
        bail!("installed application integrity manifest does not match the launcher payload");
    }
    Ok(trusted_manifest)
}

/// Verify an installed dist against the trusted launcher payload manifest.
pub fn verify_installed_dist(installed: &Path, trusted: &Path) -> Result<()> {
    let manifest = verify_manifest_pair(installed, trusted)?;
    verify_dist_manifest(installed, &manifest)
}

/// Runtime verification skips embedded UV/Python archives: they are verified individually at
/// install time and are not used again once the application is installed.
pub fn verify_installed_runtime(installed: &Path, trusted: &Path) -> Result<()> {
    let manifest = verify_manifest_pair(installed, trusted)?;
    verify_dist_manifest_excluding(installed, &manifest, &[ARTIFACTS_DIR])
}

/// Verify the installed runtime against the install-time runtime manifest, covering the
/// virtual environment, managed Python, uv binaries, and the installed dist.
pub fn verify_runtime_manifest(app: &Path) -> Result<()> {
    let manifest = DistManifest::load_runtime(app)?;
    verify_tree(
        app,
        &manifest,
        &[RUNTIME_MANIFEST, RUNTIME_CACHE_DIR],
        &[RUNTIME_MANIFEST, RUNTIME_CACHE_DIR],
        true,
    )
}

/// Full strict-mode verification of the installed application: the installed dist must match
/// the launcher payload manifest, and every installed runtime file must match the install-time
/// runtime manifest.
pub fn verify_installed_application(
    app: &Path,
    installed_dist: &Path,
    trusted_dist: &Path,
) -> Result<()> {
    verify_installed_runtime(installed_dist, trusted_dist)?;
    verify_runtime_manifest(app)
}

/// Verify the installed runtime for runtime mode, using the bundled dist at
/// `<settings.location>/dist` as the trusted reference.
pub fn verify_runtime(settings: &crate::paths::Settings) -> Result<()> {
    if !settings.config.security.is_runtime() {
        return Ok(());
    }
    verify_installed_application(
        &settings.app,
        &settings.dist,
        &settings.location.join("dist"),
    )
}

/// Write `bytes` to `path`, creating any missing parent directories first.
pub fn write_bytes_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let mut file = File::create(path)?;
    file.write_all(bytes)?;
    file.flush()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(name: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
        let root =
            std::env::temp_dir().join(format!("ivaldi-security-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root)?;
        Ok(root)
    }

    #[test]
    fn parallel_runtime_manifest_verification_detects_tampering(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_root("parallel")?;
        let app = root.join("app");
        fs::create_dir_all(app.join("venv/pkg"))?;
        for index in 0..16 {
            fs::write(
                app.join(format!("venv/pkg/mod{index}.py")),
                format!("value = {index}"),
            )?;
        }
        let manifest = write_runtime_manifest(&app)?;
        assert_eq!(manifest.files.len(), 16);
        verify_runtime_manifest(&app)?;
        fs::write(app.join("venv/pkg/mod7.py"), "tampered")?;
        assert!(verify_runtime_manifest(&app).is_err());
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[test]
    fn runtime_manifest_covers_installed_runtime() -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_root("runtime-manifest")?;
        let app = root.join("app");
        fs::create_dir_all(app.join("dist"))?;
        fs::create_dir_all(app.join("venv/bin"))?;
        fs::create_dir_all(app.join("bin"))?;
        fs::create_dir_all(app.join("cache"))?;
        fs::write(app.join("dist/ivaldi.toml"), "config")?;
        fs::write(app.join("venv/lib.py"), "print('app')")?;
        fs::write(app.join("bin/uv"), "uv")?;
        fs::write(app.join("cache/transient"), "cache")?;
        #[cfg(unix)]
        std::os::unix::fs::symlink("../bin/uv", app.join("venv/bin/python"))?;

        fs::create_dir_all(app.join("venv/__pycache__"))?;
        fs::write(app.join("venv/__pycache__/lib.cpython-315.pyc"), "bytecode")?;
        fs::write(app.join("venv/stale.pyo"), "bytecode")?;
        let manifest = write_runtime_manifest(&app)?;
        assert!(!manifest.files.contains_key(RUNTIME_MANIFEST));
        assert!(!manifest.files.keys().any(|key| key.starts_with("cache/")));
        assert!(!manifest.files.keys().any(|key| is_bytecode_path(key)));
        #[cfg(unix)]
        assert!(manifest.symlinks.contains_key("venv/bin/python"));
        verify_runtime_manifest(&app)?;

        // Runtime cache writes and bytecode do not invalidate the manifest.
        fs::write(app.join("cache/transient"), "changed")?;
        fs::write(app.join("cache/new-entry"), "new")?;
        fs::write(
            app.join("venv/__pycache__/lib.cpython-315.pyc"),
            "new bytecode",
        )?;
        fs::write(app.join("venv/__pycache__/other.pyc"), "more bytecode")?;
        verify_runtime_manifest(&app)?;

        fs::write(app.join("venv/lib.py"), "print('tampered')")?;
        assert!(verify_runtime_manifest(&app).is_err());
        fs::write(app.join("venv/lib.py"), "print('app')")?;
        verify_runtime_manifest(&app)?;

        fs::write(app.join("venv/extra.py"), "print('extra')")?;
        assert!(verify_runtime_manifest(&app).is_err());
        fs::remove_file(app.join("venv/extra.py"))?;
        verify_runtime_manifest(&app)?;

        #[cfg(unix)]
        {
            fs::remove_file(app.join("venv/bin/python"))?;
            assert!(verify_runtime_manifest(&app).is_err());
            std::os::unix::fs::symlink("../lib.py", app.join("venv/bin/python"))?;
            assert!(verify_runtime_manifest(&app).is_err());
            fs::remove_file(app.join("venv/bin/python"))?;
            std::os::unix::fs::symlink("../bin/uv", app.join("venv/bin/python"))?;
            std::os::unix::fs::symlink("lib.py", app.join("venv/extra-link.py"))?;
            assert!(verify_runtime_manifest(&app).is_err());
            fs::remove_file(app.join("venv/extra-link.py"))?;
            verify_runtime_manifest(&app)?;
        }

        fs::remove_file(app.join(RUNTIME_MANIFEST))?;
        assert!(verify_runtime_manifest(&app).is_err());
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[test]
    fn rejects_insecure_flags_only_when_hardened() -> Result<(), Box<dyn std::error::Error>> {
        let args = vec!["--allow-insecure-host=example.com".to_string()];
        assert!(validate_security_args(Security::Default, &args, "uv.install_args").is_ok());
        assert!(validate_security_args(Security::Install, &args, "uv.install_args").is_err());
        assert!(validate_security_args(Security::Runtime, &args, "uv.install_args").is_err());
        let native = vec!["--native-tls".to_string()];
        assert!(validate_security_args(Security::Install, &native, "uv.build_args").is_err());
        for bypass in ["--no-verify-hashes", "--no-verify-hashes=true"] {
            let args = vec![bypass.to_string()];
            assert!(
                validate_security_args(Security::Runtime, &args, "uv.install_args").is_err(),
                "expected {bypass:?} to be rejected"
            );
        }
        let safe = vec!["--compile-bytecode".to_string(), "-q".to_string()];
        assert!(validate_security_args(Security::Runtime, &safe, "uv.install_args").is_ok());
        warn_security_args(Security::Install, &args, "uv.install_args");
        assert!(is_tls_env_var("UV_INSECURE_HOST"));
        assert!(is_tls_env_var("pip_trusted_host"));
        assert!(!is_tls_env_var("PATH"));
        Ok(())
    }

    #[test]
    fn validates_checksums_and_python_urls() -> Result<(), Box<dyn std::error::Error>> {
        let checksum = "a".repeat(64);
        assert_eq!(
            parse_checksum(&format!("{checksum}  file.tar.gz\n"), "test")?,
            checksum
        );
        assert!(parse_checksum("nonsense", "test").is_err());
        let url = "https://releases.astral.sh/github/python-build-standalone/releases/download/20260602/cpython-3.14.5%2B20260602-aarch64-apple-darwin-install_only_stripped.tar.gz";
        assert_eq!(
            python_checksum_url_for_test(url),
            "https://github.com/astral-sh/python-build-standalone/releases/download/20260602/SHA256SUMS"
        );
        assert_eq!(
            python_archive_name(url),
            "cpython-3.14.5+20260602-aarch64-apple-darwin-install_only_stripped.tar.gz"
        );
        let sums = format!(
            "{checksum}  cpython-3.14.5+20260602-aarch64-apple-darwin-install_only_stripped.tar.gz\n{}  other.tar.gz\n",
            "b".repeat(64)
        );
        assert_eq!(
            parse_checksum_sums(
                &sums,
                "cpython-3.14.5+20260602-aarch64-apple-darwin-install_only_stripped.tar.gz",
                "test"
            )?,
            checksum
        );
        assert!(parse_checksum_sums(&sums, "missing.tar.gz", "test").is_err());
        assert!(parse_checksum_sums("nonsense", "file.tar.gz", "test").is_err());
        assert!(artifact_path(Path::new("/dist"), "../escape").is_err());
        assert!(artifact_path(Path::new("/dist"), "uv.tar.gz").is_ok());
        Ok(())
    }

    fn python_checksum_url_for_test(url: &str) -> String {
        python_checksum_url(url)
    }

    #[test]
    fn selects_exact_or_latest_matching_python_download() -> Result<(), Box<dyn std::error::Error>>
    {
        let entries = vec![
            serde_json::json!({
                "version": "3.14.5", "version_parts": {"major": 3, "minor": 14, "patch": 5},
                "os": "linux", "arch": "armv7", "libc": "gnueabihf",
                "implementation": "cpython", "variant": "default",
                "key": "cpython-3.14.5-arm", "url": "https://example.test/3.14.5.tar.gz"
            }),
            serde_json::json!({
                "version": "3.14.7", "version_parts": {"major": 3, "minor": 14, "patch": 7},
                "os": "linux", "arch": "armv7", "libc": "gnueabihf",
                "implementation": "cpython", "variant": "default",
                "key": "cpython-3.14.7-arm", "url": "https://example.test/3.14.7.tar.gz"
            }),
            serde_json::json!({
                "version": "3.13.1", "version_parts": {"major": 3, "minor": 13, "patch": 1},
                "os": "linux", "arch": "armv7", "libc": "gnueabihf",
                "implementation": "cpython", "variant": "default",
                "key": "cpython-3.13.1-arm", "url": "https://example.test/3.13.1.tar.gz"
            }),
        ];
        let arm = |libc: &str| libc == "gnueabihf" || libc == "gnueabi";
        let exact = select_python_download(&entries, "3.14.5", "linux", "armv7", &arm)
            .ok_or("missing exact match")?;
        assert_eq!(exact.key, "cpython-3.14.5-arm");
        let partial = select_python_download(&entries, "3.14", "linux", "armv7", &arm)
            .ok_or("missing partial match")?;
        assert_eq!(partial.key, "cpython-3.14.7-arm");
        assert!(select_python_download(&entries, "3.15", "linux", "armv7", &arm).is_none());
        assert!(select_python_download(&entries, "3.14", "linux", "armv7", &|_| false).is_none());
        Ok(())
    }

    #[test]
    fn round_trips_manifests_and_detects_tampering() -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_root("manifest")?;
        let dist = root.join("dist");
        fs::create_dir_all(dist.join("sub"))?;
        fs::write(dist.join("a.txt"), b"alpha")?;
        fs::write(dist.join("sub/b.txt"), b"beta")?;
        // Assembly injects this into the payload after the manifest is written; it must not be
        // treated as an unexpected installed file.
        fs::write(dist.join(METADATA_FILE), b"{}")?;
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("a.txt", dist.join("link.txt"))?;
        }

        let manifest = write_dist_manifest(&dist)?;
        assert_eq!(manifest.files.len(), 2);
        assert!(!manifest.files.contains_key(METADATA_FILE));
        assert!(!manifest.files.contains_key("link.txt"));
        #[cfg(unix)]
        assert_eq!(
            manifest.symlinks.get("link.txt").map(String::as_str),
            Some("a.txt")
        );
        verify_dist_manifest(&dist, &manifest)?;

        let installed = root.join("installed");
        fs::create_dir_all(&installed)?;
        fs::copy(dist.join("a.txt"), installed.join("a.txt"))?;
        fs::create_dir_all(installed.join("sub"))?;
        fs::copy(dist.join("sub/b.txt"), installed.join("sub/b.txt"))?;
        fs::copy(dist.join(DIST_MANIFEST), installed.join(DIST_MANIFEST))?;
        fs::copy(dist.join(METADATA_FILE), installed.join(METADATA_FILE))?;
        #[cfg(unix)]
        std::os::unix::fs::symlink("a.txt", installed.join("link.txt"))?;
        verify_installed_dist(&installed, &dist)?;

        #[cfg(unix)]
        {
            fs::remove_file(installed.join("link.txt"))?;
            assert!(verify_installed_dist(&installed, &dist).is_err());
            std::os::unix::fs::symlink("sub/b.txt", installed.join("link.txt"))?;
            assert!(verify_installed_dist(&installed, &dist).is_err());
            std::os::unix::fs::symlink("extra.txt", installed.join("extra-link.txt"))?;
            assert!(verify_installed_dist(&installed, &dist).is_err());
            fs::remove_file(installed.join("extra-link.txt"))?;
            fs::remove_file(installed.join("link.txt"))?;
            std::os::unix::fs::symlink("a.txt", installed.join("link.txt"))?;
            verify_installed_dist(&installed, &dist)?;
        }

        fs::write(installed.join("a.txt"), b"tampered")?;
        assert!(verify_installed_dist(&installed, &dist).is_err());
        fs::write(installed.join("a.txt"), b"alpha")?;
        fs::write(installed.join("extra.txt"), b"extra")?;
        assert!(verify_installed_dist(&installed, &dist).is_err());
        fs::remove_file(installed.join("extra.txt"))?;
        verify_installed_dist(&installed, &dist)?;

        // Runtime verification skips embedded archives (verified individually at install time).
        let artifact_dir = dist.join(ARTIFACTS_DIR);
        fs::create_dir_all(&artifact_dir)?;
        fs::write(artifact_dir.join("uv.tar.gz"), b"artifact")?;
        let manifest = write_dist_manifest(&dist)?;
        fs::create_dir_all(installed.join(ARTIFACTS_DIR))?;
        fs::copy(
            artifact_dir.join("uv.tar.gz"),
            installed.join(ARTIFACTS_DIR).join("uv.tar.gz"),
        )?;
        fs::copy(dist.join(DIST_MANIFEST), installed.join(DIST_MANIFEST))?;
        verify_installed_dist(&installed, &dist)?;
        fs::write(installed.join(ARTIFACTS_DIR).join("uv.tar.gz"), b"tampered")?;
        assert!(verify_installed_dist(&installed, &dist).is_err());
        verify_installed_runtime(&installed, &dist)?;
        assert!(manifest.files.contains_key(".ivaldi-artifacts/uv.tar.gz"));

        let security = SecurityManifest {
            security: "install".to_string(),
            uv: Some(ArtifactPin {
                release: "uv.tar.gz".to_string(),
                sha256: "b".repeat(64),
                embedded: None,
            }),
            python: Some(PythonPin {
                key: "cpython-3.14.5-macos-aarch64-none".to_string(),
                url: "https://example.test/python.tar.gz".to_string(),
                sha256: "c".repeat(64),
                embedded: Some("python.tar.gz".to_string()),
            }),
        };
        security.write(&dist)?;
        let loaded = SecurityManifest::load(&dist)?;
        assert_eq!(loaded, security);
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    fn serve(responses: Vec<Vec<u8>>) -> Result<String, Box<dyn std::error::Error>> {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        std::thread::spawn(move || {
            for body in responses {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut buffer = [0u8; 2048];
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

    #[test]
    fn validates_manifest_fields_and_load_errors() -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_root("manifest-errors")?;
        let missing = root.join("missing");
        assert!(SecurityManifest::load(&missing).is_err());
        fs::create_dir_all(&missing)?;
        fs::write(missing.join(SECURITY_MANIFEST), "{not json")?;
        assert!(SecurityManifest::load(&missing).is_err());

        let valid = SecurityManifest {
            security: "install".to_string(),
            uv: None,
            python: None,
        };
        valid.write(&missing)?;
        assert_eq!(SecurityManifest::load(&missing)?, valid);

        let invalid_tier = SecurityManifest {
            security: "paranoid".to_string(),
            ..valid.clone()
        };
        assert!(invalid_tier.validate().is_err());

        let bad_release = SecurityManifest {
            uv: Some(ArtifactPin {
                release: "nested/uv.tar.gz".to_string(),
                sha256: "a".repeat(64),
                embedded: None,
            }),
            ..valid.clone()
        };
        assert!(bad_release.validate().is_err());

        let bad_uv_checksum = SecurityManifest {
            uv: Some(ArtifactPin {
                release: "uv.tar.gz".to_string(),
                sha256: "nope".to_string(),
                embedded: None,
            }),
            ..valid.clone()
        };
        assert!(bad_uv_checksum.validate().is_err());

        let bad_uv_embedded = SecurityManifest {
            uv: Some(ArtifactPin {
                release: "uv.tar.gz".to_string(),
                sha256: "a".repeat(64),
                embedded: Some("../uv.tar.gz".to_string()),
            }),
            ..valid.clone()
        };
        assert!(bad_uv_embedded.validate().is_err());

        let empty_embedded = SecurityManifest {
            uv: Some(ArtifactPin {
                release: "uv.tar.gz".to_string(),
                sha256: "a".repeat(64),
                embedded: Some(String::new()),
            }),
            ..valid.clone()
        };
        assert!(empty_embedded.validate().is_err());

        let missing_python_fields = SecurityManifest {
            python: Some(PythonPin {
                key: String::new(),
                url: String::new(),
                sha256: "c".repeat(64),
                embedded: None,
            }),
            ..valid.clone()
        };
        assert!(missing_python_fields.validate().is_err());

        let bad_python_key = SecurityManifest {
            python: Some(PythonPin {
                key: "nested/key".to_string(),
                url: "https://example.test/python.tar.gz".to_string(),
                sha256: "c".repeat(64),
                embedded: None,
            }),
            ..valid
        };
        assert!(bad_python_key.validate().is_err());

        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[test]
    fn downloads_and_checksum_errors_are_reported() -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_root("downloads")?;
        assert_eq!(python_checksum_url("noslash"), "noslash");
        let malformed = format!("{}  file.tar.gz\n", "g".repeat(64));
        assert!(parse_checksum_sums(&malformed, "file.tar.gz", "test").is_err());
        assert!(fetch_sha256_sidecar("http://127.0.0.1:1/checksum").is_err());
        assert!(fetch_python_checksum("http://127.0.0.1:1/archive.tar.gz").is_err());
        assert!(download_verified(
            "http://127.0.0.1:1/archive",
            &root.join("nested/archive"),
            &"a".repeat(64)
        )
        .is_err());

        let base = serve(vec![Vec::new(), b"abc".to_vec(), b"abc".to_vec()])?;
        let destination = root.join("empty/file");
        assert!(
            download_verified(&format!("{base}/empty"), &destination, &"a".repeat(64)).is_err()
        );
        let destination = root.join("mismatch/file");
        assert!(
            download_verified(&format!("{base}/mismatch"), &destination, &"0".repeat(64)).is_err()
        );
        let destination = root.join("valid/file");
        fs::create_dir_all(destination.parent().ok_or("missing parent")?)?;
        fs::write(&destination, b"old")?;
        let expected = sha256_bytes(b"abc");
        download_verified(&format!("{base}/valid"), &destination, &expected)?;
        assert_eq!(fs::read(&destination)?, b"abc");

        warn_security_args(Security::Default, &["--insecure".to_string()], "scope");
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[test]
    fn selects_downloads_skipping_unrelated_and_ranked_entries(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let fallback = serde_json::json!({"version": "3.14.7"});
        assert_eq!(version_rank(&fallback, "3.14.7"), 3_014_007);
        let entries = vec![
            serde_json::json!({}),
            serde_json::json!({
                "version": "3.14.9", "os": "other", "arch": "aarch64", "libc": "none",
                "implementation": "cpython", "variant": "default", "key": "x",
                "url": "https://example.test/other.tar.gz"
            }),
            serde_json::json!({
                "version": "3.14.9", "os": "linux", "arch": "aarch64", "libc": "gnu",
                "implementation": "pypy", "variant": "default", "key": "x",
                "url": "https://example.test/pypy.tar.gz"
            }),
            serde_json::json!({
                "version": "3.14.9", "os": "linux", "arch": "aarch64", "libc": "gnu",
                "implementation": "cpython", "variant": "freethreaded", "key": "x",
                "url": "https://example.test/free.tar.gz"
            }),
            serde_json::json!({
                "version": "3.14.9", "os": "linux", "arch": "aarch64", "libc": "musl",
                "implementation": "cpython", "variant": "default", "key": "x",
                "url": "https://example.test/musl.tar.gz"
            }),
            serde_json::json!({
                "version": "3.14.9", "os": "linux", "arch": "aarch64", "libc": "gnu",
                "implementation": "cpython", "variant": "default", "key": "x"
            }),
            serde_json::json!({
                "version": "3.14.9", "os": "linux", "arch": "aarch64", "libc": "gnu",
                "implementation": "cpython", "variant": "default", "key": "x", "url": ""
            }),
            serde_json::json!({
                "version": "3.14.7", "version_parts": {"major": 3, "minor": 14, "patch": 7},
                "os": "linux", "arch": "aarch64", "libc": "gnu",
                "implementation": "cpython", "variant": "default",
                "key": "latest", "url": "https://example.test/latest.tar.gz"
            }),
            serde_json::json!({
                "version": "3.14.6", "version_parts": {"major": 3, "minor": 14, "patch": 6},
                "os": "linux", "arch": "aarch64", "libc": "gnu",
                "implementation": "cpython", "variant": "default",
                "key": "older", "url": "https://example.test/older.tar.gz"
            }),
        ];
        let gnu = |entry: &str| entry == "gnu";
        let selected = select_python_download(&entries, "3.14", "linux", "aarch64", &gnu)
            .ok_or("missing selection")?;
        assert_eq!(selected.key, "latest");
        assert!(select_python_download(&entries, "3.15", "linux", "aarch64", &gnu).is_none());
        assert!(select_python_download(&entries, "3.14", "macos", "aarch64", &gnu).is_none());
        assert!(uv_libc_matches_for("none", "macos", "aarch64", false));
        assert!(uv_libc_matches_for("musl", "linux", "aarch64", true));
        assert!(uv_libc_matches_for("gnueabihf", "linux", "arm", false));
        assert!(uv_libc_matches_for("gnueabi", "linux", "arm", false));
        assert!(uv_libc_matches_for("gnu", "linux", "aarch64", false));
        assert_eq!(uv_libc_description_for("linux", "aarch64", true), "musl");
        assert_eq!(uv_libc_description_for("linux", "arm", false), "gnueabihf");
        assert_eq!(uv_libc_description_for("linux", "aarch64", false), "gnu");
        assert_eq!(uv_libc_description_for("macos", "aarch64", false), "none");
        let host = BuildTarget::current()?;
        assert!(matches!(
            uv_libc_description_target(host),
            "none" | "gnu" | "musl" | "gnueabihf"
        ));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn resolve_python_download_reports_uv_failures() -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt;
        let root = temp_root("resolve")?;
        let uv = root.join("uv");
        fs::write(&uv, "#!/bin/sh\nexit 3\n")?;
        fs::set_permissions(&uv, fs::Permissions::from_mode(0o755))?;
        crate::settle_script();
        assert!(resolve_python_download(&uv, "3.14").is_err());
        fs::write(&uv, "#!/bin/sh\necho '[]'\n")?;
        fs::set_permissions(&uv, fs::Permissions::from_mode(0o755))?;
        crate::settle_script();
        assert!(resolve_python_download(&uv, "3.14").is_err());
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn resolve_python_download_for_selects_target_architecture_and_libc(
    ) -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt;
        let root = temp_root("resolve-target")?;
        let uv = root.join("uv");
        fs::write(
            &uv,
            "#!/bin/sh\ncat <<'JSON'\n[{\"version\":\"3.14.5\",\"os\":\"linux\",\"arch\":\"aarch64\",\"libc\":\"gnu\",\"implementation\":\"cpython\",\"variant\":\"default\",\"key\":\"gnu-key\",\"url\":\"https://example.test/gnu.tar.gz\"},{\"version\":\"3.14.5\",\"os\":\"linux\",\"arch\":\"aarch64\",\"libc\":\"musl\",\"implementation\":\"cpython\",\"variant\":\"default\",\"key\":\"musl-key\",\"url\":\"https://example.test/musl.tar.gz\"},{\"version\":\"3.14.5\",\"os\":\"macos\",\"arch\":\"aarch64\",\"libc\":\"none\",\"implementation\":\"cpython\",\"variant\":\"default\",\"key\":\"mac-key\",\"url\":\"https://example.test/mac.tar.gz\"}]\nJSON\n",
        )?;
        fs::set_permissions(&uv, fs::Permissions::from_mode(0o755))?;
        crate::settle_script();

        let gnu = BuildTarget::parse("linux", "aarch64-unknown-linux-gnu")?;
        let selected = resolve_python_download_for(&uv, "3.14", gnu)?;
        assert_eq!(selected.key, "gnu-key");
        assert_eq!(selected.url, "https://example.test/gnu.tar.gz");

        let musl = BuildTarget::parse("linux", "aarch64-unknown-linux-musl")?;
        let selected = resolve_python_download_for(&uv, "3.14", musl)?;
        assert_eq!(selected.key, "musl-key");

        let mac = BuildTarget::parse("darwin", "aarch64-apple-darwin")?;
        let selected = resolve_python_download_for(&uv, "3.14", mac)?;
        assert_eq!(selected.key, "mac-key");

        let windows = BuildTarget::parse("windows", "x86_64-pc-windows-msvc")?;
        assert!(resolve_python_download_for(&uv, "3.14", windows).is_err());
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[test]
    fn scrubs_python_environment_and_writes_atomic_bytes() -> Result<(), Box<dyn std::error::Error>>
    {
        let _guard = crate::run::ENV_TEST_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let root = temp_root("scrub")?;
        std::env::set_var("PYTHON_IVALDI_COVERAGE_TEST", "1");
        scrub_process_python_env();
        assert!(std::env::var_os("PYTHON_IVALDI_COVERAGE_TEST").is_none());
        let path = root.join("nested/file.txt");
        write_bytes_atomic(&path, b"data")?;
        assert_eq!(fs::read(&path)?, b"data");
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[test]
    fn manifest_pair_and_missing_file_errors() -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_root("manifest-pair")?;
        let dist = root.join("dist");
        fs::create_dir_all(&dist)?;
        fs::write(dist.join("a.txt"), b"alpha")?;
        let manifest = write_dist_manifest(&dist)?;

        assert!(DistManifest::load(&root.join("missing")).is_err());
        fs::write(root.join(DIST_MANIFEST), "{bad")?;
        assert!(DistManifest::load(&root).is_err());

        let installed = root.join("installed");
        fs::create_dir_all(&installed)?;
        fs::copy(dist.join("a.txt"), installed.join("a.txt"))?;
        assert!(verify_installed_dist(&installed, &dist).is_err());

        fs::copy(dist.join(DIST_MANIFEST), installed.join(DIST_MANIFEST))?;
        let manifest_path = installed.join(DIST_MANIFEST);
        let mut changed = fs::read_to_string(&manifest_path)?;
        changed.push(' ');
        fs::write(&manifest_path, changed)?;
        assert!(verify_installed_dist(&installed, &dist).is_err());

        fs::copy(dist.join(DIST_MANIFEST), &manifest_path)?;
        fs::remove_file(installed.join("a.txt"))?;
        assert!(verify_installed_dist(&installed, &dist).is_err());
        assert!(manifest.files.contains_key("a.txt"));
        fs::remove_dir_all(root).ok();
        Ok(())
    }
}
