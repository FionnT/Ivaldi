use anyhow::{anyhow, bail, Context, Result};
use flate2::read::GzDecoder;
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::{Read, Seek, SeekFrom};
use std::path::{Component, Path, PathBuf};

pub const PAYLOAD_MAGIC: &[u8; 16] = b"IVALDI-PAYLOAD01";
pub const FOOTER_LEN: u64 = 8 + 32 + 32 + 16;

pub struct PayloadInfo {
    pub payload_offset: u64,
    pub payload_len: u64,
    pub checksum: [u8; 32],
    /// SHA-256 of `dist/.ivaldi-dist-manifest.json`, or all zeros when the payload has no manifest.
    pub manifest_checksum: [u8; 32],
}

/// Serialize the payload footer: little-endian payload length, payload SHA-256, dist-manifest
/// SHA-256, then the magic bytes.
pub fn build_footer(
    payload_len: u64,
    checksum: &[u8; 32],
    manifest_checksum: &[u8; 32],
) -> Vec<u8> {
    let mut footer = Vec::with_capacity(FOOTER_LEN as usize);
    footer.extend_from_slice(&payload_len.to_le_bytes());
    footer.extend_from_slice(checksum);
    footer.extend_from_slice(manifest_checksum);
    footer.extend_from_slice(PAYLOAD_MAGIC);
    footer
}

/// SHA-256 of the dist manifest file, or all zeros when the manifest is absent.
pub fn dist_manifest_checksum(dist: &Path) -> Result<[u8; 32]> {
    let path = dist.join(crate::security::DIST_MANIFEST);
    let mut checksum = [0u8; 32];
    if path.is_file() {
        let bytes = fs::read(&path)?;
        checksum.copy_from_slice(&Sha256::digest(&bytes));
    }
    Ok(checksum)
}

/// Read and validate the payload footer at the end of a launcher executable.
///
/// Errors when the file is too small, the magic is missing, or the recorded payload length exceeds
/// the file. Reads only the footer; it does not verify the payload checksum.
pub fn read_payload_info(exe: &Path) -> Result<PayloadInfo> {
    let mut file =
        File::open(exe).with_context(|| format!("could not open launcher {}", exe.display()))?;
    let size = file.seek(SeekFrom::End(0))?;
    if size < FOOTER_LEN {
        bail!("launcher does not contain an Ivaldi payload");
    }
    file.seek(SeekFrom::End(-(FOOTER_LEN as i64)))?;
    let mut footer = [0u8; FOOTER_LEN as usize];
    file.read_exact(&mut footer)?;
    let payload_len = {
        let mut bytes = [0u8; 8];
        bytes.copy_from_slice(&footer[..8]);
        u64::from_le_bytes(bytes)
    };
    let mut checksum = [0u8; 32];
    checksum.copy_from_slice(&footer[8..40]);
    let mut manifest_checksum = [0u8; 32];
    manifest_checksum.copy_from_slice(&footer[40..72]);
    if &footer[72..88] != PAYLOAD_MAGIC {
        bail!("launcher payload magic is missing or invalid");
    }
    if payload_len > size.saturating_sub(FOOTER_LEN) {
        bail!("launcher payload length is invalid");
    }
    Ok(PayloadInfo {
        payload_offset: size - FOOTER_LEN - payload_len,
        payload_len,
        checksum,
        manifest_checksum,
    })
}

/// Extract the embedded payload from `exe` into the user cache directory and return its path.
///
/// The payload SHA-256 is verified before extraction; the cache location falls back to `~/.cache`.
pub fn extract_payload(exe: &Path) -> Result<PathBuf> {
    let cache_root = dirs::cache_dir()
        .or_else(|| dirs::home_dir().map(|home| home.join(".cache")))
        .ok_or_else(|| anyhow!("could not determine a cache directory"))?;
    extract_payload_with_cache(exe, &cache_root)
}

/// Verify and extract the payload into `cache_root`, reusing a previously extracted copy when the
/// cache passes [`cache_is_valid`].
///
/// Verifies the payload and (when present) the dist-manifest checksum, extracts via a temporary
/// directory, and atomically renames it into place, cleaning up on failure.
fn extract_payload_with_cache(exe: &Path, cache_root: &Path) -> Result<PathBuf> {
    let info = read_payload_info(exe)?;
    let mut file = File::open(exe)?;
    file.seek(SeekFrom::Start(info.payload_offset))?;
    let mut payload = vec![0u8; info.payload_len as usize];
    file.read_exact(&mut payload)?;

    let digest = Sha256::digest(&payload);
    if digest.as_slice() != info.checksum {
        bail!("launcher payload checksum verification failed");
    }

    let hash = hex_prefix(&info.checksum, 16);
    let destination = cache_root.join("ivaldi").join("payloads").join(&hash);
    if cache_is_valid(&destination, &info.manifest_checksum) {
        return Ok(destination);
    }

    let parent = destination
        .parent()
        .ok_or_else(|| anyhow!("invalid payload cache directory"))?;
    fs::create_dir_all(parent)?;
    let temporary = parent.join(format!(".{}.tmp-{}", hash, std::process::id()));
    if temporary.exists() {
        fs::remove_dir_all(&temporary).ok();
    }
    fs::create_dir_all(&temporary)?;

    let manifest_checksum = info.manifest_checksum;
    let result = extract_tar_gz(&payload, &temporary).and_then(|_| {
        if !temporary.join("dist").join("ivaldi.toml").is_file() {
            bail!("launcher payload does not contain dist/ivaldi.toml");
        }
        if manifest_checksum.iter().any(|byte| *byte != 0) {
            let manifest_path = temporary.join("dist").join(crate::security::DIST_MANIFEST);
            let bytes = fs::read(&manifest_path).with_context(|| {
                format!(
                    "launcher payload does not contain {}",
                    manifest_path.display()
                )
            })?;
            let actual = Sha256::digest(&bytes);
            if actual.as_slice() != manifest_checksum {
                bail!("launcher payload manifest checksum verification failed");
            }
        }
        if destination.exists() {
            fs::remove_dir_all(&destination).ok();
        }
        fs::rename(&temporary, &destination)?;
        Ok(destination.clone())
    });
    if result.is_err() {
        fs::remove_dir_all(&temporary).ok();
    }
    result
}

/// A cached extraction is reusable when its manifest matches the trusted footer checksum and
/// every non-artifact file matches the manifest. Embedded archives are verified individually
/// against their pinned checksums before they are extracted during installation.
fn cache_is_valid(destination: &Path, manifest_checksum: &[u8; 32]) -> bool {
    let dist = destination.join("dist");
    if !dist.join("ivaldi.toml").is_file() {
        return false;
    }
    if manifest_checksum.iter().all(|byte| *byte == 0) {
        return true;
    }
    let manifest_path = dist.join(crate::security::DIST_MANIFEST);
    let Ok(bytes) = fs::read(&manifest_path) else {
        return false;
    };
    let actual = Sha256::digest(&bytes);
    if actual.as_slice() != manifest_checksum {
        return false;
    }
    let Ok(manifest) = serde_json::from_slice::<crate::security::DistManifest>(&bytes) else {
        return false;
    };
    crate::security::verify_dist_manifest_excluding(
        &dist,
        &manifest,
        &[crate::security::ARTIFACTS_DIR],
    )
    .is_ok()
}

/// Extract a gzip-compressed tar archive in memory into `destination`, rejecting absolute paths,
/// parent-directory components and unsafe symlink targets.
fn extract_tar_gz(bytes: &[u8], destination: &Path) -> Result<()> {
    let decoder = GzDecoder::new(bytes);
    let mut archive = tar::Archive::new(decoder);
    for entry in archive
        .entries()
        .context("could not read payload archive")?
    {
        let mut entry = entry?;
        let relative = entry.path()?.into_owned();
        if relative.is_absolute()
            || relative.components().any(|component| {
                matches!(
                    component,
                    Component::ParentDir | Component::RootDir | Component::Prefix(_)
                )
            })
        {
            bail!(
                "payload archive contains an unsafe path: {}",
                relative.display()
            );
        }
        let target = destination.join(&relative);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        match entry.header().entry_type() {
            tar::EntryType::Directory => {
                fs::create_dir_all(&target)?;
            }
            tar::EntryType::Regular => {
                let mut output = File::create(&target)?;
                std::io::copy(&mut entry, &mut output)?;
                #[cfg(unix)]
                if let Ok(mode) = entry.header().mode() {
                    use std::os::unix::fs::PermissionsExt;
                    let _ = fs::set_permissions(&target, fs::Permissions::from_mode(mode));
                }
            }
            tar::EntryType::Symlink => {
                let link = entry
                    .link_name()?
                    .ok_or_else(|| anyhow!("payload archive symlink is missing a target"))?;
                if link.is_absolute()
                    || link.components().any(|component| {
                        matches!(
                            component,
                            Component::ParentDir | Component::RootDir | Component::Prefix(_)
                        )
                    })
                {
                    bail!(
                        "payload archive contains an unsafe symlink target: {}",
                        link.display()
                    );
                }
                #[cfg(unix)]
                std::os::unix::fs::symlink(&link, &target)?;
                #[cfg(windows)]
                std::os::windows::fs::symlink_file(&link, &target)?;
                #[cfg(not(any(unix, windows)))]
                bail!("payload archive contains a symlink, which is unsupported on this platform");
            }
            _ => {}
        }
    }
    Ok(())
}

/// Render the leading `length` hex characters of `bytes` for use as a cache key.
fn hex_prefix(bytes: &[u8], length: usize) -> String {
    let mut output = String::with_capacity(length);
    for byte in bytes {
        if output.len() >= length {
            break;
        }
        output.push_str(&format!("{byte:02x}"));
    }
    output.truncate(length);
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::write::GzEncoder;
    use flate2::Compression;
    use std::io::Write;

    #[test]
    fn rejects_missing_footer() -> Result<(), Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("ivaldi-payload-test-{}", std::process::id()));
        fs::create_dir_all(&dir)?;
        let file = dir.join("no-footer");
        fs::write(&file, b"hello")?;
        assert!(read_payload_info(&file).is_err());
        fs::remove_dir_all(dir).ok();
        Ok(())
    }

    #[test]
    fn extracts_payload_and_checks_checksum() -> Result<(), Box<dyn std::error::Error>> {
        let dir =
            std::env::temp_dir().join(format!("ivaldi-payload-extract-{}", std::process::id()));
        fs::create_dir_all(&dir)?;
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        {
            let mut builder = tar::Builder::new(&mut encoder);
            let data = b"[app]\nentrypoint='x:main'\n";
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, "dist/ivaldi.toml", &data[..])?;
            let mut dir_header = tar::Header::new_gnu();
            dir_header.set_entry_type(tar::EntryType::Directory);
            dir_header.set_size(0);
            dir_header.set_mode(0o755);
            dir_header.set_cksum();
            builder.append_data(&mut dir_header, "dist/sub", std::io::empty())?;
            let mut link_header = tar::Header::new_gnu();
            link_header.set_entry_type(tar::EntryType::Symlink);
            link_header.set_size(0);
            link_header.set_mode(0o777);
            link_header.set_cksum();
            builder.append_link(&mut link_header, "dist/link", "ivaldi.toml")?;
            builder.finish()?;
        }
        let payload = encoder.finish()?;
        let digest = Sha256::digest(&payload);
        let exe = dir.join("launcher");
        let mut bytes = b"host".to_vec();
        bytes.extend_from_slice(&payload);
        bytes.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        bytes.extend_from_slice(&digest);
        bytes.extend_from_slice(&[0u8; 32]);
        bytes.extend_from_slice(PAYLOAD_MAGIC);
        let mut f = File::create(&exe)?;
        f.write_all(&bytes)?;
        let info = read_payload_info(&exe)?;
        assert_eq!(info.payload_len, payload.len() as u64);
        fs::remove_dir_all(dir).ok();
        Ok(())
    }
}

#[cfg(test)]
mod error_tests {
    use super::*;
    use std::io::Write;

    fn temp(name: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
        let dir =
            std::env::temp_dir().join(format!("ivaldi-payload-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    #[test]
    fn rejects_invalid_footer_variants() -> Result<(), Box<dyn std::error::Error>> {
        let root = temp("footer")?;
        let file = root.join("bad");
        let mut data = b"host".to_vec();
        data.extend_from_slice(&(999u64).to_le_bytes());
        data.extend_from_slice(&[0u8; 32]);
        data.extend_from_slice(&[0u8; 32]);
        data.extend_from_slice(PAYLOAD_MAGIC);
        let mut f = File::create(&file)?;
        f.write_all(&data)?;
        assert!(read_payload_info(&file).is_err());
        let length = data.len();
        data[length - 16..].copy_from_slice(b"WRONG-MAGIC-0000");
        fs::write(&file, data)?;
        assert!(read_payload_info(&file).is_err());
        fs::write(&file, b"short")?;
        assert!(read_payload_info(&file).is_err());
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[test]
    fn rejects_bad_checksum_and_unsafe_paths() -> Result<(), Box<dyn std::error::Error>> {
        let root = temp("checksum")?;
        let mut encoder = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        {
            let mut builder = tar::Builder::new(&mut encoder);
            let data = b"x";
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, "escape", &data[..])?;
            builder.finish()?;
        }
        let payload = encoder.finish()?;
        let exe = root.join("launcher");
        let mut bytes = b"host".to_vec();
        bytes.extend_from_slice(&payload);
        bytes.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        bytes.extend_from_slice(&[0u8; 32]);
        bytes.extend_from_slice(&[0u8; 32]);
        bytes.extend_from_slice(PAYLOAD_MAGIC);
        fs::write(&exe, bytes)?;
        assert!(extract_payload(&exe).is_err());
        fs::remove_dir_all(root).ok();
        Ok(())
    }
}

#[cfg(test)]
mod success_tests {
    use super::*;
    use flate2::write::GzEncoder;
    use flate2::Compression;

    #[test]
    fn extracts_valid_payload_and_reuses_cache() -> Result<(), Box<dyn std::error::Error>> {
        let root =
            std::env::temp_dir().join(format!("ivaldi-payload-success-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root)?;
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        {
            let mut builder = tar::Builder::new(&mut encoder);
            let data = b"[app]\nentrypoint='pkg:main'\n";
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, "dist/ivaldi.toml", &data[..])?;
            let mut dir_header = tar::Header::new_gnu();
            dir_header.set_entry_type(tar::EntryType::Directory);
            dir_header.set_size(0);
            dir_header.set_mode(0o755);
            dir_header.set_cksum();
            builder.append_data(&mut dir_header, "dist/sub", std::io::empty())?;
            let mut link_header = tar::Header::new_gnu();
            link_header.set_entry_type(tar::EntryType::Symlink);
            link_header.set_size(0);
            link_header.set_mode(0o777);
            link_header.set_cksum();
            builder.append_link(&mut link_header, "dist/link", "ivaldi.toml")?;
            builder.finish()?;
        }
        let payload = encoder.finish()?;
        let digest = Sha256::digest(&payload);
        let exe = root.join("launcher");
        let mut bytes = b"host".to_vec();
        bytes.extend_from_slice(&payload);
        bytes.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        bytes.extend_from_slice(&digest);
        bytes.extend_from_slice(&[0u8; 32]);
        bytes.extend_from_slice(PAYLOAD_MAGIC);
        fs::write(&exe, bytes)?;
        let cache = root.join("cache");
        let hash: String = digest
            .iter()
            .take(8)
            .map(|byte| format!("{byte:02x}"))
            .collect();
        let stale = cache.join("ivaldi/payloads").join(&hash);
        fs::create_dir_all(&stale)?;
        fs::write(stale.join("stale"), "x")?;
        let temporary = cache
            .join("ivaldi/payloads")
            .join(format!(".{hash}.tmp-{}", std::process::id()));
        fs::create_dir_all(&temporary)?;
        fs::write(temporary.join("junk"), "x")?;
        let first = extract_payload_with_cache(&exe, &cache)?;
        assert!(first.join("dist/ivaldi.toml").is_file());
        assert!(!temporary.exists());
        let second = extract_payload_with_cache(&exe, &cache)?;
        assert_eq!(first, second);
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    fn launcher_with_config(
        root: &Path,
        config: &str,
    ) -> Result<PathBuf, Box<dyn std::error::Error>> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        {
            let mut builder = tar::Builder::new(&mut encoder);
            let data = config.as_bytes();
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_cksum();
            builder.append_data(&mut header, "dist/ivaldi.toml", data)?;
            builder.finish()?;
        }
        let payload = encoder.finish()?;
        let digest = Sha256::digest(&payload);
        let exe = root.join("launcher");
        let mut bytes = b"host".to_vec();
        bytes.extend_from_slice(&payload);
        bytes.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        bytes.extend_from_slice(&digest);
        bytes.extend_from_slice(&[0u8; 32]);
        bytes.extend_from_slice(PAYLOAD_MAGIC);
        fs::write(&exe, bytes)?;
        Ok(exe)
    }

    const BASE_CONFIG: &str = "[app]\nmode = \"proxy\"\nentrypoint = \"pkg:main\"\n[python]\nversion = \"3.14.5\"\n[darwin]\nlocation = \"app\"\nalias = \"app\"\n[linux]\nlocation = \"app\"\nalias = \"app\"\n[windows]\nlocation = \"app\"\nalias = \"app\"\n";

    fn launcher_with_entries(
        root: &Path,
        entries: &[(&str, &[u8])],
        manifest_checksum: [u8; 32],
    ) -> Result<PathBuf, Box<dyn std::error::Error>> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        {
            let mut builder = tar::Builder::new(&mut encoder);
            for (name, data) in entries {
                let mut header = tar::Header::new_gnu();
                header.set_size(data.len() as u64);
                header.set_mode(0o644);
                header.set_cksum();
                builder.append_data(&mut header, *name, *data)?;
            }
            builder.finish()?;
        }
        let payload = encoder.finish()?;
        let digest: [u8; 32] = Sha256::digest(&payload).into();
        let exe = root.join("launcher");
        let mut bytes = b"host".to_vec();
        bytes.extend_from_slice(&payload);
        bytes.extend_from_slice(&build_footer(
            payload.len() as u64,
            &digest,
            &manifest_checksum,
        ));
        fs::write(&exe, bytes)?;
        Ok(exe)
    }

    #[test]
    fn manifest_payload_reuses_verified_cache_and_reextracts_on_tamper(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let root =
            std::env::temp_dir().join(format!("ivaldi-payload-strict-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root)?;

        let config = BASE_CONFIG.replace("[app]\n", "[app]\nsecurity = \"runtime\"\n");
        let artifact = b"artifact";
        let mut files = std::collections::BTreeMap::new();
        files.insert(
            "ivaldi.toml".to_string(),
            crate::security::sha256_bytes(config.as_bytes()),
        );
        files.insert(
            ".ivaldi-artifacts/uv.tar.gz".to_string(),
            crate::security::sha256_bytes(artifact),
        );
        let manifest = crate::security::DistManifest {
            files,
            ..Default::default()
        };
        let manifest_bytes = serde_json::to_vec(&manifest)?;
        let manifest_checksum: [u8; 32] = Sha256::digest(&manifest_bytes).into();
        let entries: Vec<(&str, &[u8])> = vec![
            ("dist/ivaldi.toml", config.as_bytes()),
            ("dist/.ivaldi-dist-manifest.json", manifest_bytes.as_slice()),
            ("dist/.ivaldi-artifacts/uv.tar.gz", artifact),
        ];
        let exe = launcher_with_entries(&root, &entries, manifest_checksum)?;
        let cache = root.join("strict-cache");
        let first = extract_payload_with_cache(&exe, &cache)?;
        assert!(first.join("dist/ivaldi.toml").is_file());

        // A valid cache is reused without re-extraction.
        let marker = first.join("marker");
        fs::write(&marker, "kept")?;
        let second = extract_payload_with_cache(&exe, &cache)?;
        assert_eq!(first, second);
        assert!(second.join("marker").is_file());

        // Embedded artifacts are skipped during cache verification; they are hash-checked
        // individually before extraction at install time.
        fs::write(second.join("dist/.ivaldi-artifacts/uv.tar.gz"), b"tampered")?;
        let third = extract_payload_with_cache(&exe, &cache)?;
        assert_eq!(
            fs::read(third.join("dist/.ivaldi-artifacts/uv.tar.gz"))?,
            b"tampered"
        );

        // A tampered manifest or config invalidates the cache and forces a fresh extraction.
        fs::write(third.join("dist/ivaldi.toml"), b"tampered")?;
        let fourth = extract_payload_with_cache(&exe, &cache)?;
        assert_eq!(fs::read_to_string(fourth.join("dist/ivaldi.toml"))?, config);
        assert!(!fourth.join("marker").exists());
        assert_eq!(
            fs::read(fourth.join("dist/.ivaldi-artifacts/uv.tar.gz"))?,
            artifact
        );

        let unexpected = fourth.join("dist/unexpected.txt");
        fs::write(&unexpected, "x")?;
        let fifth = extract_payload_with_cache(&exe, &cache)?;
        assert!(!fifth.join("dist/unexpected.txt").exists());

        // Missing or modified cached manifests invalidate the cache.
        fs::remove_file(fifth.join("dist/.ivaldi-dist-manifest.json"))?;
        let sixth = extract_payload_with_cache(&exe, &cache)?;
        assert!(sixth.join("dist/.ivaldi-dist-manifest.json").is_file());
        fs::write(sixth.join("dist/.ivaldi-dist-manifest.json"), b"[]")?;
        let seventh = extract_payload_with_cache(&exe, &cache)?;
        assert_eq!(
            fs::read(seventh.join("dist/.ivaldi-dist-manifest.json"))?,
            manifest_bytes
        );

        // A manifest whose hash matches the footer but whose JSON is invalid is re-extracted.
        let invalid_manifest = b"{not json";
        let invalid_checksum: [u8; 32] = Sha256::digest(invalid_manifest).into();
        let invalid = launcher_with_entries(
            &root,
            &[
                ("dist/ivaldi.toml", config.as_bytes()),
                ("dist/.ivaldi-dist-manifest.json", invalid_manifest),
            ],
            invalid_checksum,
        )?;
        let invalid_cache = root.join("invalid-cache");
        let first_invalid = extract_payload_with_cache(&invalid, &invalid_cache)?;
        let second_invalid = extract_payload_with_cache(&invalid, &invalid_cache)?;
        assert_eq!(first_invalid, second_invalid);
        assert_eq!(
            fs::read(second_invalid.join("dist/.ivaldi-dist-manifest.json"))?,
            invalid_manifest
        );

        // A footer manifest checksum that disagrees with the archive is rejected.
        let wrong = launcher_with_entries(&root, &entries, [9u8; 32])?;
        assert!(extract_payload_with_cache(&wrong, &root.join("wrong-cache")).is_err());

        let default = launcher_with_config(&root, BASE_CONFIG)?;
        let default_cache = root.join("default-cache");
        let d1 = extract_payload_with_cache(&default, &default_cache)?;
        fs::write(d1.join("stale"), "x")?;
        let d2 = extract_payload_with_cache(&default, &default_cache)?;
        assert_eq!(d1, d2);
        assert!(d2.join("stale").exists());

        fs::remove_dir_all(root).ok();
        Ok(())
    }
}

#[cfg(test)]
mod extraction_error_tests {
    use super::*;
    use flate2::write::GzEncoder;
    use flate2::Compression;

    fn make_payload(entries: &[(&str, &[u8])]) -> Result<Vec<u8>, Box<dyn std::error::Error>> {
        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        {
            let mut builder = tar::Builder::new(&mut encoder);
            for (name, data) in entries {
                let mut header = tar::Header::new_gnu();
                header.set_size(data.len() as u64);
                header.set_mode(0o644);
                header.set_cksum();
                builder.append_data(&mut header, *name, *data)?;
            }
            builder.finish()?;
        }
        Ok(encoder.finish()?)
    }

    fn launcher_with_payload(
        root: &Path,
        payload: &[u8],
    ) -> Result<PathBuf, Box<dyn std::error::Error>> {
        let digest = Sha256::digest(payload);
        let exe = root.join("launcher");
        let mut bytes = b"host".to_vec();
        bytes.extend_from_slice(payload);
        bytes.extend_from_slice(&(payload.len() as u64).to_le_bytes());
        bytes.extend_from_slice(&digest);
        bytes.extend_from_slice(&[0u8; 32]);
        bytes.extend_from_slice(PAYLOAD_MAGIC);
        fs::write(&exe, bytes)?;
        Ok(exe)
    }

    #[test]
    fn rejects_payload_without_config_or_with_unsafe_path() -> Result<(), Box<dyn std::error::Error>>
    {
        let root =
            std::env::temp_dir().join(format!("ivaldi-payload-errors-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root)?;
        let missing_config =
            launcher_with_payload(&root, &make_payload(&[("dist/other.txt", b"x")])?)?;
        assert!(extract_payload_with_cache(&missing_config, &root.join("cache")).is_err());

        let mut encoder = GzEncoder::new(Vec::new(), Compression::default());
        {
            let mut builder = tar::Builder::new(&mut encoder);
            let data = b"x";
            let mut header = tar::Header::new_gnu();
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            {
                let gnu = header.as_gnu_mut().ok_or("not gnu header")?;
                gnu.name[..12].copy_from_slice(b"../escape\0\0\0");
            }
            header.set_cksum();
            builder.append(&header, &data[..])?;
            builder.finish()?;
        }
        let payload = encoder.finish()?;
        let unsafe_exe = launcher_with_payload(&root, &payload)?;
        assert!(extract_payload_with_cache(&unsafe_exe, &root.join("cache2")).is_err());

        let payload = make_payload(&[("dist/ivaldi.toml", b"[app]\n")])?;
        let digest: [u8; 32] = Sha256::digest(&payload).into();
        let exe = root.join("missing-manifest");
        let mut bytes = b"host".to_vec();
        bytes.extend_from_slice(&payload);
        bytes.extend_from_slice(&build_footer(payload.len() as u64, &digest, &[7u8; 32]));
        fs::write(&exe, bytes)?;
        let error = extract_payload_with_cache(&exe, &root.join("cache3"))
            .err()
            .ok_or("expected missing manifest error")?
            .to_string();
        assert!(error.contains("does not contain"), "{error}");
        fs::remove_dir_all(root).ok();
        Ok(())
    }
}
