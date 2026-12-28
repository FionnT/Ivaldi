use anyhow::{anyhow, bail, Context, Result};
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};

use crate::target::BuildTarget;

/// Locates the launcher host binary for `target`.
///
/// Resolution order: `IVALDI_LAUNCHER_HOST` (host target only), a target-specific
/// `_bin/<triple>/` copy, a local `_bin/` or Cargo `target/{release,debug}` build, the
/// user cache, and finally a download from PyPI.
pub fn find_launcher_host(location: &Path, target: &BuildTarget) -> Result<PathBuf> {
    if target.is_host() {
        if let Some(configured) = std::env::var_os("IVALDI_LAUNCHER_HOST") {
            let path = PathBuf::from(configured);
            if path.is_file() {
                return Ok(path);
            }
            bail!(
                "Configured launcher host does not exist: {}",
                path.display()
            );
        }
    }

    let name = target.launcher_host_name();
    let target_specific = location.join("_bin").join(target.triple).join(name);
    if target_specific.is_file() {
        return Ok(target_specific);
    }
    if target.is_host() {
        let local = location.join("_bin").join(name);
        if local.is_file() {
            return Ok(local);
        }
        let candidates = [
            location
                .parent()
                .unwrap_or(location)
                .join("target")
                .join("release")
                .join(name),
            location
                .parent()
                .unwrap_or(location)
                .join("target")
                .join("debug")
                .join(name),
        ];
        for candidate in candidates {
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }

    let cached = launcher_host_cache(target)?;
    if cached.is_file() {
        return Ok(cached);
    }
    fetch_launcher_host(target, &cached)
}

/// Converts Cargo's dev version (`X.Y.Z-dev.N`) to the PEP 440 form used on PyPI.
fn normalize_package_version(version: &str) -> String {
    match version.split_once("-dev.") {
        Some((base, dev)) => format!("{base}.dev{dev}"),
        None => version.to_string(),
    }
}

/// The crate version normalized to PEP 440 (used as the PyPI package version).
fn package_version() -> String {
    normalize_package_version(env!("CARGO_PKG_VERSION"))
}

/// Returns the cached launcher-host path for `target`, honoring
/// `IVALDI_LAUNCHER_HOST_CACHE`.
fn launcher_host_cache(target: &BuildTarget) -> Result<PathBuf> {
    let root = if let Some(configured) = std::env::var_os("IVALDI_LAUNCHER_HOST_CACHE") {
        PathBuf::from(configured)
    } else {
        dirs::cache_dir()
            .ok_or_else(|| anyhow!("Could not determine the user cache directory"))?
            .join("ivaldi")
            .join("launcher-hosts")
    };
    Ok(root
        .join(package_version())
        .join(target.triple)
        .join(target.launcher_host_name()))
}

/// Fetches the PyPI JSON metadata for the given `ivaldi` version, trying the test index
/// if the primary index fails (network access).
fn fetch_package_metadata(version: &str) -> Result<serde_json::Value> {
    let mut last_error = None;
    for base in [
        "https://pypi.org/pypi/ivaldi",
        "https://test.pypi.org/pypi/ivaldi",
    ] {
        let metadata_url = format!("{base}/{version}/json");
        match ureq::get(&metadata_url).call() {
            Ok(response) => {
                let text = response
                    .into_string()
                    .context("could not read Ivaldi package metadata")?;
                return serde_json::from_str(&text)
                    .context("could not parse Ivaldi package metadata");
            }
            Err(error) => last_error = Some(format!("{metadata_url}: {error}")),
        }
    }
    bail!(
        "could not fetch Ivaldi {version} package metadata: {}",
        last_error.unwrap_or_else(|| "no package index available".to_string())
    )
}

/// Selects the published wheel whose filename matches `target`'s wheel platform.
/// Errors when no compatible wheel is published for the target.
fn select_wheel_file<'a>(
    metadata: &'a serde_json::Value,
    target: &BuildTarget,
    version: &str,
) -> Result<&'a serde_json::Value> {
    let suffix = format!("-{}.whl", target.wheel_platform);
    metadata["urls"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|file| {
            file["filename"]
                .as_str()
                .is_some_and(|name| name.starts_with("ivaldi-") && name.ends_with(&suffix))
        })
        .ok_or_else(|| {
            anyhow!(
                "Ivaldi {version} has no published wheel for target {} ({}); install that platform's Ivaldi wheel or set IVALDI_LAUNCHER_HOST_CACHE with a prebuilt launcher host",
                target.triple,
                target.wheel_platform
            )
        })
}

/// Downloads the `ivaldi` wheel for `target` from PyPI, verifies its SHA-256, and extracts
/// the launcher host binary to `destination` (network and filesystem writes).
fn fetch_launcher_host(target: &BuildTarget, destination: &Path) -> Result<PathBuf> {
    let version = package_version();
    let metadata = fetch_package_metadata(&version)?;
    let file = select_wheel_file(&metadata, target, &version)?;
    let url = file["url"]
        .as_str()
        .ok_or_else(|| anyhow!("Ivaldi wheel metadata is missing a download URL"))?;
    let expected = file["digests"]["sha256"]
        .as_str()
        .ok_or_else(|| anyhow!("Ivaldi wheel metadata is missing a SHA-256 digest"))?;
    let mut bytes = Vec::new();
    ureq::get(url)
        .call()
        .with_context(|| format!("could not download {url}"))?
        .into_reader()
        .read_to_end(&mut bytes)
        .context("could not read Ivaldi wheel")?;
    let actual = format!("{:x}", Sha256::digest(&bytes));
    if actual != expected {
        bail!("Ivaldi wheel checksum mismatch: expected {expected}, got {actual}");
    }

    let mut archive = zip::ZipArchive::new(Cursor::new(bytes)).context("invalid Ivaldi wheel")?;
    let member = format!("ivaldi/_bin/{}", target.launcher_host_name());
    let mut host = archive
        .by_name(&member)
        .with_context(|| format!("Ivaldi wheel does not contain {member}"))?;
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = destination.with_extension(format!("tmp-{}", std::process::id()));
    let mut output = fs::File::create(&temporary)?;
    std::io::copy(&mut host, &mut output)?;
    output.sync_all()?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&temporary, fs::Permissions::from_mode(0o755))?;
    }
    if destination.exists() {
        fs::remove_file(destination).ok();
    }
    fs::rename(&temporary, destination)?;
    Ok(destination.to_path_buf())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dev_versions_map_to_pep440() {
        assert_eq!(normalize_package_version("1.2.3"), "1.2.3");
        assert_eq!(normalize_package_version("1.2.3-dev.4"), "1.2.3.dev4");
        let version = package_version();
        assert!(!version.contains("-dev."), "{version}");
    }

    #[test]
    fn selects_target_wheel_from_metadata() -> Result<(), Box<dyn std::error::Error>> {
        let metadata = serde_json::json!({
            "urls": [
                {"filename": "ivaldi-1.0.0-cp311-abi3-manylinux_2_28_x86_64.whl"},
                {"filename": "ivaldi-1.0.0-cp311-abi3-manylinux_2_28_aarch64.whl", "url": "https://example.test/aarch64.whl", "digests": {"sha256": "abc"}},
                {"filename": "ivaldi-1.0.0.tar.gz"}
            ]
        });
        let target = BuildTarget::parse("linux", "aarch64-unknown-linux-gnu")?;
        let file = select_wheel_file(&metadata, target, "1.0.0")?;
        assert_eq!(file["url"], "https://example.test/aarch64.whl");

        let windows = BuildTarget::parse("windows", "x86_64-pc-windows-msvc")?;
        let error = select_wheel_file(&metadata, windows, "1.0.0")
            .err()
            .ok_or("expected missing wheel error")?
            .to_string();
        assert!(error.contains("has no published wheel for target x86_64-pc-windows-msvc"));
        Ok(())
    }

    #[test]
    fn prefers_target_specific_local_launcher_hosts() -> Result<(), Box<dyn std::error::Error>> {
        let root =
            std::env::temp_dir().join(format!("ivaldi-launcher-hosts-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let target = BuildTarget::current()?;
        let location = root.join("location");
        let host = location
            .join("_bin")
            .join(target.triple)
            .join(target.launcher_host_name());
        fs::create_dir_all(host.parent().ok_or("missing parent")?)?;
        fs::write(&host, b"HOST")?;
        assert_eq!(find_launcher_host(&location, target)?, host);
        fs::remove_dir_all(root).ok();
        Ok(())
    }
}
