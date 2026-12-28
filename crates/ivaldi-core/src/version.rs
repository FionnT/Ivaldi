use anyhow::{Context, Result};
use std::fs::File;
use std::io::Read;
use std::path::Path;

/// Resolve the project version and whether the fallback was used.
///
/// Prefers `[project].version` then `[tool.poetry].version` in `pyproject.toml`, then the `Version`
/// from the wheel named in `dist/.ivaldi-wheel`. Returns `(fallback, true)` when none is found.
pub fn resolve_project_version(
    project: &Path,
    dist: &Path,
    fallback: &str,
) -> Result<(String, bool)> {
    let pyproject = project.join("pyproject.toml");
    if pyproject.is_file() {
        let content = std::fs::read_to_string(&pyproject)?;
        let parsed: toml::Value = toml::from_str(&content)?;
        if let Some(version) = parsed
            .get("project")
            .and_then(|value| value.get("version"))
            .and_then(|value| value.as_str())
        {
            return Ok((version.to_string(), false));
        }
        if let Some(version) = parsed
            .get("tool")
            .and_then(|value| value.get("poetry"))
            .and_then(|value| value.get("version"))
            .and_then(|value| value.as_str())
        {
            return Ok((version.to_string(), false));
        }
    }

    let manifest = dist.join(".ivaldi-wheel");
    if manifest.is_file() {
        let wheel_name = std::fs::read_to_string(&manifest)?.trim().to_string();
        let wheel = dist.join(wheel_name);
        if wheel.is_file() {
            if let Some(version) = read_wheel_version(&wheel)? {
                return Ok((version, false));
            }
        }
    }

    Ok((fallback.to_string(), true))
}

/// Read the `Version` field from a wheel's `dist-info/METADATA`, or `None` when absent or empty.
fn read_wheel_version(wheel: &Path) -> Result<Option<String>> {
    let file =
        File::open(wheel).with_context(|| format!("could not open wheel {}", wheel.display()))?;
    let mut archive = zip::ZipArchive::new(file)?;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        let name = entry.name().to_string();
        if !name.ends_with(".dist-info/METADATA") {
            continue;
        }
        let mut metadata = String::new();
        entry.read_to_string(&mut metadata)?;
        for line in metadata.lines() {
            if let Some(version) = line.strip_prefix("Version:") {
                let version = version.trim();
                if !version.is_empty() {
                    return Ok(Some(version.to_string()));
                }
            }
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    #[test]
    fn prefers_pyproject_then_poetry_then_wheel_then_fallback(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("ivaldi-version-test-{}", std::process::id()));
        let project = root.join("project");
        let dist = root.join("dist");
        std::fs::create_dir_all(&project)?;
        std::fs::create_dir_all(&dist)?;

        assert_eq!(
            resolve_project_version(&project, &dist, "9.9.9")?,
            ("9.9.9".to_string(), true)
        );

        std::fs::write(
            project.join("pyproject.toml"),
            "[tool.poetry]\nversion = \"2.0.0\"\n",
        )?;
        assert_eq!(
            resolve_project_version(&project, &dist, "9.9.9")?,
            ("2.0.0".to_string(), false)
        );

        std::fs::write(
            project.join("pyproject.toml"),
            "[project]\nversion = \"1.2.3\"\n",
        )?;
        assert_eq!(
            resolve_project_version(&project, &dist, "9.9.9")?,
            ("1.2.3".to_string(), false)
        );

        std::fs::remove_file(project.join("pyproject.toml"))?;
        let wheel = dist.join("demo.whl");
        let mut archive = zip::ZipWriter::new(std::fs::File::create(&wheel)?);
        archive.start_file("demo/other.txt", SimpleFileOptions::default())?;
        archive.write_all(b"x")?;
        archive.start_file("demo.dist-info/METADATA", SimpleFileOptions::default())?;
        archive.write_all(b"Metadata-Version: 2.5\nVersion: 3.4.5\n")?;
        archive.finish()?;
        std::fs::write(dist.join(".ivaldi-wheel"), "demo.whl")?;
        assert_eq!(
            resolve_project_version(&project, &dist, "9.9.9")?,
            ("3.4.5".to_string(), false)
        );

        std::fs::write(
            project.join("pyproject.toml"),
            "[project]\nname = \"demo\"\n",
        )?;
        assert_eq!(
            resolve_project_version(&project, &dist, "9.9.9")?,
            ("3.4.5".to_string(), false)
        );
        std::fs::remove_file(project.join("pyproject.toml"))?;

        std::fs::write(dist.join(".ivaldi-wheel"), "missing.whl")?;
        assert_eq!(
            resolve_project_version(&project, &dist, "9.9.9")?,
            ("9.9.9".to_string(), true)
        );
        let empty_wheel = dist.join("empty.whl");
        let mut archive = zip::ZipWriter::new(std::fs::File::create(&empty_wheel)?);
        archive.start_file("demo.dist-info/METADATA", SimpleFileOptions::default())?;
        archive.write_all(b"Metadata-Version: 2.5\nVersion:   \n")?;
        archive.finish()?;
        std::fs::write(dist.join(".ivaldi-wheel"), "empty.whl")?;
        assert_eq!(
            resolve_project_version(&project, &dist, "9.9.9")?,
            ("9.9.9".to_string(), true)
        );
        std::fs::remove_dir_all(root).ok();
        Ok(())
    }
}
