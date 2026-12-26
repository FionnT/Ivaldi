use anyhow::{Context, Result};
use std::fs;
use std::path::Path;

pub fn prepare_build(project: &Path, stage: &Path, dist: &Path) -> Result<()> {
    for directory in [stage, dist] {
        if directory.exists() {
            fs::remove_dir_all(directory)?;
        }
        fs::create_dir_all(directory)?;
    }
    fs::write(stage.join(".gitkeep"), b"")?;
    let config = project.join("ivaldi.toml");
    fs::copy(&config, dist.join("ivaldi.toml")).with_context(|| format!("could not copy {}", config.display()))?;
    Ok(())
}

pub fn get_configured_extras(stage: &Path, all_extras: bool) -> Result<Vec<String>> {
    if !all_extras {
        return Ok(Vec::new());
    }
    let pyproject = stage.join("pyproject.toml");
    let content = fs::read_to_string(&pyproject)?;
    let parsed: toml::Value = toml::from_str(&content)?;
    let mut extras: Vec<String> = parsed
        .get("project")
        .and_then(|value| value.get("optional-dependencies"))
        .and_then(|value| value.as_table())
        .map(|table| table.keys().cloned().collect())
        .unwrap_or_default();
    extras.sort();
    Ok(extras)
}

pub fn get_executable_name(alias: Option<&str>, name: Option<&str>, project_name: &str, is_windows: bool) -> String {
    let mut result = alias
        .filter(|value| !value.is_empty())
        .or_else(|| name.filter(|value| !value.is_empty()))
        .unwrap_or(project_name)
        .to_string();
    if is_windows && !result.to_ascii_lowercase().ends_with(".exe") {
        result.push_str(".exe");
    }
    result
}

pub fn dependency_wheel_command(
    uv: &str,
    uv_build_args: &[String],
    uvx_build_args: &[String],
    requirement: &str,
    dist: &str,
) -> Vec<String> {
    let mut command = vec![uv.to_string()];
    command.extend(uv_build_args.iter().cloned());
    command.extend(["tool".to_string(), "run".to_string()]);
    command.extend(uvx_build_args.iter().cloned());
    command.extend([
        "--from".to_string(),
        "pip".to_string(),
        "pip".to_string(),
        "wheel".to_string(),
        requirement.to_string(),
        "--wheel-dir".to_string(),
        dist.to_string(),
    ]);
    command
}

pub fn wheel_requirement(wheel: &Path, all_extras: bool) -> Result<String> {
    let resolved = wheel.canonicalize().unwrap_or_else(|_| wheel.to_path_buf());
    let mut requirement = resolved.to_string_lossy().into_owned();
    if !all_extras {
        return Ok(requirement);
    }
    let file = fs::File::open(wheel)?;
    let mut archive = zip::ZipArchive::new(file)?;
    let mut metadata_files = Vec::new();
    for index in 0..archive.len() {
        let name = archive.by_index(index)?.name().to_string();
        if name.ends_with(".dist-info/METADATA") {
            metadata_files.push(index);
        }
    }
    if metadata_files.len() != 1 {
        anyhow::bail!("Could not identify metadata in the bundled wheel: {}", wheel.file_name().and_then(|name| name.to_str()).unwrap_or("wheel"));
    }
    use std::io::Read;
    let mut metadata = String::new();
    archive.by_index(metadata_files[0])?.read_to_string(&mut metadata)?;
    let mut extras: Vec<String> = metadata
        .lines()
        .filter_map(|line| line.strip_prefix("Provides-Extra:"))
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty())
        .collect();
    extras.sort();
    extras.dedup();
    if !extras.is_empty() {
        requirement.push_str(&format!("[{}]", extras.join(",")));
    }
    Ok(requirement)
}


pub fn build_project_wheel(uv: &Path, stage: &Path, dist: &Path) -> Result<String> {
    fs::create_dir_all(dist)?;
    let output = std::process::Command::new(uv)
        .arg("build")
        .arg("--wheel")
        .arg("--out-dir")
        .arg(dist)
        .arg(stage)
        .output()
        .with_context(|| format!("could not run {}", uv.display()))?;
    if !output.status.success() {
        anyhow::bail!(
            "Project wheel build failed - exited with code {}",
            output.status.code().unwrap_or(1)
        );
    }
    let mut wheels: Vec<std::path::PathBuf> = fs::read_dir(dist)?
        .flatten()
        .map(|entry| entry.path())
        .filter(|path| path.extension().and_then(|value| value.to_str()) == Some("whl"))
        .collect();
    wheels.sort();
    let wheel = wheels.last().cloned().ok_or_else(|| anyhow::anyhow!("Project wheel build produced no wheel"))?;
    let wheel_name = wheel.file_name().and_then(|name| name.to_str()).unwrap_or_default().to_string();
    fs::write(dist.join(".ivaldi-wheel"), &wheel_name)?;
    Ok(wheel_name)
}
