use anyhow::{bail, Context, Result};
use flate2::{Compression, GzBuilder};
use sha2::{Digest, Sha256};
use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};

use crate::payload::{build_footer, dist_manifest_checksum};

/// Assemble a launcher executable by appending a payload archive and footer to `host`.
///
/// The host binary is copied to a temporary file, given native metadata, then the gzip tar payload
/// (with optional metadata JSON) and footer are appended before an atomic rename to `output`. The
/// unix executable bit is set. Errors when `host` or `dist` is missing or the metadata is invalid.
pub fn assemble_launcher(
    host: &Path,
    dist: &Path,
    output: &Path,
    metadata_json: Option<&str>,
) -> Result<()> {
    if !host.is_file() {
        bail!("launcher host does not exist: {}", host.display());
    }
    if !dist.is_dir() {
        bail!(
            "launcher payload directory does not exist: {}",
            dist.display()
        );
    }
    let payload = create_payload_archive(dist, metadata_json)?;
    let digest = Sha256::digest(&payload);
    let manifest_checksum = dist_manifest_checksum(dist)?;
    let footer = build_footer(payload.len() as u64, &digest.into(), &manifest_checksum);

    if let Some(parent) = output.parent() {
        fs::create_dir_all(parent)
            .with_context(|| format!("could not create output directory {}", parent.display()))?;
    }
    let temporary = output.with_file_name(format!(
        ".{}.tmp-{}",
        output
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("launcher"),
        std::process::id()
    ));
    {
        let mut target = File::create(&temporary).with_context(|| {
            format!(
                "could not create temporary launcher {}",
                temporary.display()
            )
        })?;
        let mut source =
            File::open(host).with_context(|| format!("could not open host {}", host.display()))?;
        std::io::copy(&mut source, &mut target)?;
        target.flush()?;
    }
    let metadata = crate::metadata::LauncherMetadata::from_json(metadata_json)?;
    crate::metadata::apply_native_metadata(&temporary, &metadata)?;
    {
        let mut target = std::fs::OpenOptions::new()
            .append(true)
            .open(&temporary)
            .with_context(|| format!("could not append to {}", temporary.display()))?;
        target.write_all(&payload)?;
        target.write_all(&footer)?;
        target.flush()?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = fs::metadata(host)?.permissions().mode();
        fs::set_permissions(&temporary, fs::Permissions::from_mode(mode | 0o111))?;
    }
    if output.exists() {
        fs::remove_file(output).ok();
    }
    fs::rename(&temporary, output)
        .with_context(|| format!("could not write launcher to {}", output.display()))?;
    Ok(())
}

/// Build the gzip-compressed tar payload for `dist`.
///
/// Entries are collected and sorted for determinism, timestamps are zeroed, and an optional
/// metadata JSON is appended as `dist/.ivaldi-metadata.json`.
pub fn create_payload_archive(dist: &Path, metadata_json: Option<&str>) -> Result<Vec<u8>> {
    let encoder = GzBuilder::new()
        .mtime(0)
        .write(Vec::new(), Compression::default());
    let mut builder = tar::Builder::new(encoder);
    let mut entries = Vec::new();
    collect_entries(dist, dist, &mut entries)?;
    entries.sort();
    for relative in entries {
        let path = dist.join(&relative);
        let arcname = PathBuf::from("dist").join(&relative);
        let metadata = fs::symlink_metadata(&path)
            .with_context(|| format!("missing entry {}", path.display()))?;
        if metadata.is_dir() {
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Directory);
            header.set_size(0);
            header.set_mode(0o755);
            header.set_mtime(0);
            header.set_cksum();
            builder.append_data(&mut header, &arcname, std::io::empty())?;
        } else if metadata.is_file() {
            let data = fs::read(&path)?;
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Regular);
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_mtime(0);
            header.set_cksum();
            builder.append_data(&mut header, &arcname, data.as_slice())?;
        } else if metadata.file_type().is_symlink() {
            let target = fs::read_link(&path)?;
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Symlink);
            header.set_size(0);
            header.set_mode(0o777);
            header.set_mtime(0);
            builder.append_link(&mut header, &arcname, target)?;
        }
    }
    if let Some(metadata_json) = metadata_json {
        if !metadata_json.is_empty() {
            let data = metadata_json.as_bytes();
            let mut header = tar::Header::new_gnu();
            header.set_entry_type(tar::EntryType::Regular);
            header.set_size(data.len() as u64);
            header.set_mode(0o644);
            header.set_mtime(0);
            header.set_cksum();
            builder.append_data(&mut header, "dist/.ivaldi-metadata.json", data)?;
        }
    }
    let encoder = builder.into_inner()?;
    Ok(encoder.finish()?)
}

/// Recursively collect every path under `directory` relative to `root`, directories included.
fn collect_entries(root: &Path, directory: &Path, output: &mut Vec<PathBuf>) -> Result<()> {
    for entry in fs::read_dir(directory)? {
        let entry = entry?;
        let path = entry.path();
        let relative = path.strip_prefix(root)?.to_path_buf();
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            output.push(relative);
            collect_entries(root, &path, output)?;
        } else {
            output.push(relative);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::payload::{read_payload_info, PAYLOAD_MAGIC};

    #[test]
    fn assembles_and_verifies_payload_with_metadata() -> Result<(), Box<dyn std::error::Error>> {
        let root =
            std::env::temp_dir().join(format!("ivaldi-assemble-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("dist/sub"))?;
        fs::write(root.join("dist/ivaldi.toml"), "[app]\n")?;
        fs::write(root.join("dist/sub/file.txt"), "data")?;
        let host = root.join("host");
        fs::write(&host, b"HOST")?;
        let output = root.join("out/launcher");
        assemble_launcher(
            &host,
            &root.join("dist"),
            &output,
            Some("{\"product_name\":\"Demo\"}"),
        )?;
        let bytes = fs::read(&output)?;
        assert!(bytes.starts_with(b"HOST"));
        let info = read_payload_info(&output)?;
        assert_eq!(
            info.payload_len as usize,
            bytes.len() - 4 - crate::payload::FOOTER_LEN as usize
        );
        assert_eq!(&bytes[bytes.len() - 16..], PAYLOAD_MAGIC);
        assert_eq!(info.manifest_checksum, [0u8; 32]);
        assert!(
            assemble_launcher(&root.join("missing"), &root.join("dist"), &output, None).is_err()
        );
        assert!(assemble_launcher(&host, &root.join("missing"), &output, None).is_err());
        assert!(assemble_launcher(&host, &root.join("dist"), &output, Some("{bad")).is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("ivaldi.toml", root.join("dist/link"))?;
            assemble_launcher(&host, &root.join("dist"), &output, None)?;
        }
        assemble_launcher(&host, &root.join("dist"), &output, None)?;
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[test]
    fn reports_output_errors_and_accepts_empty_metadata() -> Result<(), Box<dyn std::error::Error>>
    {
        let root =
            std::env::temp_dir().join(format!("ivaldi-assemble-errors-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(root.join("dist"))?;
        fs::write(root.join("dist/ivaldi.toml"), "[app]\n")?;
        let host = root.join("host");
        fs::write(&host, b"HOST")?;
        let output = root.join("out/launcher");
        assemble_launcher(&host, &root.join("dist"), &output, Some(""))?;
        assert!(output.is_file());

        let file_parent = root.join("file-parent");
        fs::write(&file_parent, "x")?;
        assert!(assemble_launcher(
            &host,
            &root.join("dist"),
            &file_parent.join("launcher"),
            None
        )
        .is_err());

        let dir_output = root.join("dir-output");
        fs::create_dir_all(&dir_output)?;
        assert!(assemble_launcher(&host, &root.join("dist"), &dir_output, None).is_err());

        let blocked = root.join("blocked");
        fs::create_dir_all(&blocked)?;
        let blocked_output = blocked.join("launcher");
        let temporary = blocked.join(format!(".launcher.tmp-{}", std::process::id()));
        fs::create_dir_all(&temporary)?;
        assert!(assemble_launcher(&host, &root.join("dist"), &blocked_output, None).is_err());
        fs::remove_dir_all(root).ok();
        Ok(())
    }
}
