use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};
use std::path::Path;

#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct LauncherMetadata {
    pub company_name: Option<String>,
    pub product_name: Option<String>,
    pub file_description: Option<String>,
    pub icon: Option<String>,
    pub version: Option<String>,
}

impl LauncherMetadata {
    /// Parse launcher metadata from optional JSON, falling back to the default (empty) metadata
    /// when the input is absent, blank or `null`.
    pub fn from_json(json: Option<&str>) -> Result<Self> {
        match json {
            Some(json) if !json.trim().is_empty() => Ok(serde_json::from_str(json)?),
            _ => Ok(Self::default()),
        }
    }

    pub fn is_empty(&self) -> bool {
        self.company_name.is_none()
            && self.product_name.is_none()
            && self.file_description.is_none()
            && self.icon.is_none()
            && self.version.is_none()
    }
}

/// Encode metadata as a length-prefixed JSON blob followed by the icon bytes, if any.
///
/// Errors when a configured icon path does not exist.
pub fn encode_native_resource(metadata: &LauncherMetadata) -> Result<Vec<u8>> {
    let metadata_json = serde_json::to_vec(metadata)?;
    let mut resource = (metadata_json.len() as u32).to_le_bytes().to_vec();
    resource.extend_from_slice(&metadata_json);
    if let Some(icon) = &metadata.icon {
        let icon_path = Path::new(icon);
        if !icon_path.is_file() {
            bail!("configured icon does not exist: {}", icon_path.display());
        }
        resource.extend_from_slice(&std::fs::read(icon_path)?);
    }
    Ok(resource)
}

/// Embed metadata and an optional icon into the launcher binary at `path`, dispatching to the PE,
/// Mach-O or ELF patcher based on the file's format.
///
/// A no-op when `metadata` is empty or the file is not a recognised executable; rewrites the file
/// in place otherwise.
pub fn apply_native_metadata(path: &Path, metadata: &LauncherMetadata) -> Result<()> {
    if metadata.is_empty() {
        return Ok(());
    }
    let bytes = std::fs::read(path)
        .with_context(|| format!("could not read launcher {}", path.display()))?;
    if bytes.starts_with(b"MZ") {
        return apply_pe_metadata(path, metadata);
    }
    let resource = encode_native_resource(metadata)?;
    if libsui::utils::is_macho(&bytes) {
        let macho = libsui::Macho::from(bytes)
            .map_err(|error| anyhow::anyhow!("could not parse Mach-O image: {error:?}"))?
            .write_section("__ivaldi", resource)
            .map_err(|error| anyhow::anyhow!("could not add Mach-O section: {error:?}"))?;
        let mut output = Vec::new();
        #[cfg(target_os = "macos")]
        macho
            .build_and_sign(&mut output)
            .map_err(|error| anyhow::anyhow!("could not build Mach-O image: {error:?}"))?;
        #[cfg(not(target_os = "macos"))]
        macho
            .build(&mut output)
            .map_err(|error| anyhow::anyhow!("could not build Mach-O image: {error:?}"))?;
        std::fs::write(path, output)?;
        return Ok(());
    }
    if libsui::utils::is_elf(&bytes) {
        let mut output = Vec::new();
        libsui::Elf::new(&bytes)
            .append(".note.ivaldi", &resource, &mut output)
            .map_err(|error| anyhow::anyhow!("could not add ELF note: {error:?}"))?;
        std::fs::write(path, output)?;
    }
    Ok(())
}

/// Patch Windows PE version-info strings, version numbers and the main icon, then rewrite `path`.
fn apply_pe_metadata(path: &Path, metadata: &LauncherMetadata) -> Result<()> {
    let mut image = editpe::Image::parse_file(path)
        .with_context(|| format!("could not parse PE image {}", path.display()))?;
    let mut resources = image.resource_directory().cloned().unwrap_or_default();

    if metadata.company_name.is_some()
        || metadata.product_name.is_some()
        || metadata.file_description.is_some()
        || metadata.version.is_some()
    {
        let mut info = resources
            .get_version_info()
            .ok()
            .flatten()
            .unwrap_or_default();
        if let Some(version) = metadata.version.as_deref() {
            let parts = parse_windows_version(version)?;
            info.info.file_version = editpe::types::VersionU32 {
                major: ((parts[0] as u32) << 16) | parts[1] as u32,
                minor: ((parts[2] as u32) << 16) | parts[3] as u32,
            };
            info.info.product_version = info.info.file_version;
        }
        if info.strings.is_empty() {
            info.strings.push(editpe::VersionStringTable {
                key: "040904b0".to_string(),
                strings: Default::default(),
            });
        }
        let table = &mut info.strings[0];
        if let Some(value) = &metadata.company_name {
            table
                .strings
                .insert("CompanyName".to_string(), value.clone());
        }
        if let Some(value) = &metadata.product_name {
            table
                .strings
                .insert("ProductName".to_string(), value.clone());
        }
        if let Some(value) = &metadata.file_description {
            table
                .strings
                .insert("FileDescription".to_string(), value.clone());
        }
        if let Some(version) = &metadata.version {
            table
                .strings
                .insert("FileVersion".to_string(), version.clone());
            table
                .strings
                .insert("ProductVersion".to_string(), version.clone());
        }
        if info.vars.is_empty() {
            info.vars.push(editpe::types::VersionU16 {
                major: 0x0409,
                minor: 0x04b0,
            });
        }
        resources
            .set_version_info(&info)
            .context("could not write PE version info")?;
    }

    if let Some(icon) = &metadata.icon {
        let icon_path = Path::new(icon);
        if !icon_path.is_file() {
            bail!("configured icon does not exist: {}", icon_path.display());
        }
        resources
            .set_main_icon_file(icon_path.to_str().context("icon path is not valid UTF-8")?)
            .with_context(|| format!("could not apply icon {}", icon_path.display()))?;
    }

    image
        .set_resource_directory(resources)
        .context("could not update PE resources")?;
    image
        .write_file(path)
        .with_context(|| format!("could not write PE image {}", path.display()))?;
    Ok(())
}

/// Parse a dotted Windows version string into four `u16` components, defaulting missing parts to
/// zero.
///
/// Errors unless every component is a decimal number between 0 and 65535 (one to four parts).
pub fn parse_windows_version(version: &str) -> Result<[u16; 4]> {
    let parts: Vec<&str> = version.split('.').collect();
    if parts.is_empty() || parts.len() > 4 {
        bail!("The application version must contain one to four numbers between 0 and 65535 for Windows builds");
    }
    let mut result = [0u16; 4];
    for (index, part) in parts.iter().enumerate() {
        if part.is_empty() || !part.chars().all(|character| character.is_ascii_digit()) {
            bail!("The application version must contain one to four numbers between 0 and 65535 for Windows builds");
        }
        let value: u32 = part.parse().map_err(|_| anyhow::Error::msg("The application version must contain one to four numbers between 0 and 65535 for Windows builds"))?;
        if value > 65535 {
            bail!("The application version must contain one to four numbers between 0 and 65535 for Windows builds");
        }
        result[index] = value as u16;
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_windows_versions() -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(parse_windows_version("1.2.3.4")?, [1, 2, 3, 4]);
        assert_eq!(parse_windows_version("2")?, [2, 0, 0, 0]);
        assert!(parse_windows_version("1.2.3.4.5").is_err());
        assert!(parse_windows_version("1.2.beta").is_err());
        assert!(parse_windows_version("1.2.65536").is_err());
        Ok(())
    }

    #[test]
    fn encodes_native_resource_with_metadata_and_icon() -> Result<(), Box<dyn std::error::Error>> {
        let root =
            std::env::temp_dir().join(format!("ivaldi-resource-test-{}", std::process::id()));
        std::fs::create_dir_all(&root)?;
        let icon = root.join("icon.ico");
        std::fs::write(&icon, b"ICON")?;
        let metadata = LauncherMetadata {
            product_name: Some("Demo".to_string()),
            icon: Some(icon.to_string_lossy().into_owned()),
            ..Default::default()
        };
        let resource = encode_native_resource(&metadata)?;
        let length = u32::from_le_bytes(resource[..4].try_into()?) as usize;
        let json: LauncherMetadata = serde_json::from_slice(&resource[4..4 + length])?;
        assert_eq!(json.product_name.as_deref(), Some("Demo"));
        assert_eq!(&resource[4 + length..], b"ICON");
        let missing = LauncherMetadata {
            icon: Some(root.join("missing.ico").to_string_lossy().into_owned()),
            ..Default::default()
        };
        assert!(encode_native_resource(&missing).is_err());
        std::fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[test]
    fn ignores_non_pe_files() -> Result<(), Box<dyn std::error::Error>> {
        let path =
            std::env::temp_dir().join(format!("ivaldi-metadata-test-{}", std::process::id()));
        std::fs::write(&path, b"not a pe")?;
        apply_native_metadata(
            &path,
            &LauncherMetadata {
                product_name: Some("Demo".to_string()),
                ..Default::default()
            },
        )?;
        assert_eq!(std::fs::read(&path)?, b"not a pe");
        std::fs::remove_file(path).ok();
        Ok(())
    }
}

#[cfg(test)]
mod patch_tests {
    use super::*;

    fn fixture(name: &str) -> std::path::PathBuf {
        std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures")
            .join(name)
    }

    #[test]
    fn patches_pe_metadata_and_icon() -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("ivaldi-pe-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root)?;
        let target = root.join("demo.exe");
        std::fs::copy(fixture("exec_pe64"), &target)?;
        let metadata = LauncherMetadata {
            company_name: Some("Example".to_string()),
            product_name: Some("Demo".to_string()),
            file_description: Some("Demo CLI".to_string()),
            icon: Some(fixture("test.ico").to_string_lossy().into_owned()),
            version: Some("1.2.3".to_string()),
        };
        apply_native_metadata(&target, &metadata)?;
        let image = editpe::Image::parse_file(&target)?;
        let resources = image.resource_directory().ok_or("missing resources")?;
        let info = resources
            .get_version_info()?
            .ok_or("missing version info")?;
        assert_eq!(
            info.strings[0]
                .strings
                .get("CompanyName")
                .map(String::as_str),
            Some("Example")
        );
        assert_eq!(
            info.strings[0]
                .strings
                .get("ProductName")
                .map(String::as_str),
            Some("Demo")
        );
        assert!(resources.get_main_icon()?.is_some());
        assert!(apply_native_metadata(
            &target,
            &LauncherMetadata {
                icon: Some(root.join("missing.ico").to_string_lossy().into_owned()),
                ..Default::default()
            }
        )
        .is_err());
        std::fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[test]
    fn patches_macho_and_elf_resources() -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("ivaldi-binary-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root)?;
        let macho = root.join("macho");
        let current = std::env::current_exe()?;
        std::fs::copy(&current, &macho)?;
        let metadata = LauncherMetadata {
            product_name: Some("Demo".to_string()),
            ..Default::default()
        };
        if libsui::utils::is_macho(&std::fs::read(&macho)?) {
            apply_native_metadata(&macho, &metadata)?;
            assert_ne!(std::fs::read(&macho)?, std::fs::read(&current)?);
        }
        let elf = root.join("elf");
        std::fs::copy(fixture("exec_elf64"), &elf)?;
        apply_native_metadata(&elf, &metadata)?;
        assert!(std::fs::metadata(&elf)?.len() > 0);
        std::fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[test]
    fn reports_missing_and_malformed_native_images() -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("ivaldi-meta-errors-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root)?;
        let metadata = LauncherMetadata {
            product_name: Some("Demo".to_string()),
            ..Default::default()
        };
        assert!(apply_native_metadata(&root.join("missing"), &metadata).is_err());

        let malformed_macho = root.join("macho");
        std::fs::write(&malformed_macho, [0xcf, 0xfa, 0xed, 0xfe, 0, 0, 0, 0])?;
        assert!(apply_native_metadata(&malformed_macho, &metadata).is_err());

        let malformed_elf = root.join("elf");
        std::fs::write(&malformed_elf, b"\x7fELFnot-an-elf")?;
        assert!(apply_native_metadata(&malformed_elf, &metadata).is_err());

        let malformed_pe = root.join("pe");
        std::fs::write(&malformed_pe, b"MZnot-a-pe")?;
        assert!(apply_native_metadata(&malformed_pe, &metadata).is_err());
        std::fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[test]
    fn patches_pe_partial_metadata_and_rejects_invalid_icon(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("ivaldi-pe-partial-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(&root)?;
        let target = root.join("demo.exe");
        std::fs::copy(fixture("exec_pe64"), &target)?;
        apply_native_metadata(
            &target,
            &LauncherMetadata {
                company_name: Some("Example".to_string()),
                ..Default::default()
            },
        )?;
        let bad_icon = root.join("bad.ico");
        std::fs::write(&bad_icon, b"not an icon")?;
        assert!(apply_native_metadata(
            &target,
            &LauncherMetadata {
                icon: Some(bad_icon.to_string_lossy().into_owned()),
                ..Default::default()
            }
        )
        .is_err());
        std::fs::remove_dir_all(root).ok();
        Ok(())
    }
}
