use anyhow::{Context, Result};
use std::fs;
use std::path::Path;

use crate::target::BuildTarget;

/// Resets `stage` and `dist` (deleting existing contents) and copies the project's
/// `ivaldi.toml` into `dist`. Errors if the config is missing.
pub fn prepare_build(project: &Path, stage: &Path, dist: &Path) -> Result<()> {
    for directory in [stage, dist] {
        if directory.exists() {
            fs::remove_dir_all(directory)?;
        }
        fs::create_dir_all(directory)?;
    }
    fs::write(stage.join(".gitkeep"), b"")?;
    let config = project.join("ivaldi.toml");
    fs::copy(&config, dist.join("ivaldi.toml"))
        .with_context(|| format!("could not copy {}", config.display()))?;
    Ok(())
}

/// Returns the sorted optional-dependency names from the staged `pyproject.toml`.
/// Returns an empty list unless `all_extras` is set.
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

/// Chooses the executable name: `alias`, then `name`, then `project_name`, appending
/// `.exe` on Windows when absent.
pub fn get_executable_name(
    alias: Option<&str>,
    name: Option<&str>,
    project_name: &str,
    is_windows: bool,
) -> String {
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

/// Builds the `uv` command that collects dependency wheels for the host platform.
pub fn dependency_wheel_command(
    uv: &str,
    uv_build_args: &[String],
    uvx_build_args: &[String],
    python_version: Option<&str>,
    requirement: &str,
    dist: &str,
) -> Vec<String> {
    dependency_wheel_command_for_target(
        uv,
        uv_build_args,
        uvx_build_args,
        python_version,
        requirement,
        dist,
        None,
    )
}

/// Builds the `uv`/`pip wheel` command that collects dependency wheels.
///
/// When `target` is set, emits cross-platform `--platform`, `--python-version`, `--abi`,
/// and `--only-binary=:all:` flags for that target.
pub fn dependency_wheel_command_for_target(
    uv: &str,
    uv_build_args: &[String],
    uvx_build_args: &[String],
    python_version: Option<&str>,
    requirement: &str,
    dist: &str,
    target: Option<&BuildTarget>,
) -> Vec<String> {
    let mut command = vec![uv.to_string()];
    command.extend(uv_build_args.iter().cloned());
    command.extend(["tool".to_string(), "run".to_string()]);
    if let Some(version) = python_version.filter(|value| !value.is_empty()) {
        command.push("--python".to_string());
        command.push(version.to_string());
    }
    command.extend(uvx_build_args.iter().cloned());
    command.extend([
        "--from".to_string(),
        "pip".to_string(),
        "pip".to_string(),
        "wheel".to_string(),
        requirement.to_string(),
    ]);
    if let Some(target) = target {
        let requested = python_version
            .unwrap_or_default()
            .trim()
            .trim_start_matches('v');
        let (base, free_threaded) = match requested.strip_suffix('t') {
            Some(base) => (base, true),
            None => (requested, false),
        };
        let version = base.split('.').take(2).collect::<Vec<_>>().join(".");
        let mut abi = format!("cp{}", version.replace('.', ""));
        if free_threaded {
            abi.push('t');
        }
        for platform in target.pip_platforms() {
            command.push("--platform".to_string());
            command.push(platform);
        }
        command.extend([
            "--python-version".to_string(),
            version,
            "--implementation".to_string(),
            "cp".to_string(),
            "--abi".to_string(),
            abi,
            "--only-binary=:all:".to_string(),
        ]);
    }
    command.extend(["--wheel-dir".to_string(), dist.to_string()]);
    command
}

/// Returns the canonicalized wheel path as a requirement string.
///
/// With `all_extras`, reads the wheel metadata and appends its `Provides-Extra` names;
/// errors when the wheel has no single identifiable metadata.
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
        anyhow::bail!(
            "Could not identify metadata in the bundled wheel: {}",
            wheel
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or("wheel")
        );
    }
    use std::io::Read;
    let mut metadata = String::new();
    archive
        .by_index(metadata_files[0])?
        .read_to_string(&mut metadata)?;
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

/// Errors unless the wheel contains at least one non-`.dist-info` package file.
pub fn validate_wheel_contents(wheel: &Path) -> Result<()> {
    let file = fs::File::open(wheel)?;
    let mut archive = zip::ZipArchive::new(file)?;
    let mut has_package_file = false;
    for index in 0..archive.len() {
        let name = archive.by_index(index)?.name().to_string();
        if name.ends_with('/') {
            continue;
        }
        let top_level_is_metadata = name
            .split('/')
            .next()
            .is_some_and(|component| component.ends_with(".dist-info"));
        if !top_level_is_metadata {
            has_package_file = true;
            break;
        }
    }
    if !has_package_file {
        anyhow::bail!(
            "Project wheel contains no package files: {}",
            wheel.display()
        );
    }
    Ok(())
}

/// Builds the project wheel into `dist` via `uv build` (external process).
///
/// Returns the wheel filename, writes a `.ivaldi-wheel` marker, and errors if the build
/// fails or produces no wheel.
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
    let wheel = wheels
        .last()
        .cloned()
        .ok_or_else(|| anyhow::anyhow!("Project wheel build produced no wheel"))?;
    validate_wheel_contents(&wheel)?;
    let wheel_name = wheel
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_string();
    fs::write(dist.join(".ivaldi-wheel"), &wheel_name)?;
    Ok(wheel_name)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::write::SimpleFileOptions;

    fn temp_dir(name: &str) -> Result<std::path::PathBuf, Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!("ivaldi-build-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    #[test]
    fn prepares_build_and_collects_extras() -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_dir("prepare")?;
        let project = root.join("project");
        let stage = root.join("stage");
        let dist = root.join("dist");
        fs::create_dir_all(&project)?;
        fs::create_dir_all(&stage)?;
        fs::create_dir_all(&dist)?;
        fs::write(project.join("ivaldi.toml"), "[app]\n")?;
        fs::write(stage.join("stale"), "x")?;
        fs::write(dist.join("stale"), "x")?;
        prepare_build(&project, &stage, &dist)?;
        assert!(stage.join(".gitkeep").is_file());
        assert!(dist.join("ivaldi.toml").is_file());
        assert!(!stage.join("stale").exists());

        let pyproject = stage.join("pyproject.toml");
        fs::write(
            &pyproject,
            "[project.optional-dependencies]\nserver=[]\nreports=[]\n",
        )?;
        assert_eq!(get_configured_extras(&stage, false)?, Vec::<String>::new());
        assert_eq!(
            get_configured_extras(&stage, true)?,
            vec!["reports".to_string(), "server".to_string()]
        );
        let missing_project = root.join("missing-project");
        fs::create_dir_all(&missing_project)?;
        assert!(prepare_build(&missing_project, &stage, &dist).is_err());
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[test]
    fn computes_executable_names_and_commands() -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(
            get_executable_name(Some("app"), Some("App"), "project", false),
            "app"
        );
        assert_eq!(
            get_executable_name(None, Some("App"), "project", false),
            "App"
        );
        assert_eq!(
            get_executable_name(None, None, "project", true),
            "project.exe"
        );
        assert_eq!(
            get_executable_name(Some("app.exe"), None, "project", true),
            "app.exe"
        );
        let command = dependency_wheel_command(
            "uv",
            &["--native-tls".into()],
            &["--isolated".into()],
            Some("3.15.3"),
            "req",
            "dist",
        );
        assert_eq!(command[0], "uv");
        assert_eq!(command[1], "--native-tls");
        let python_flag = command
            .iter()
            .position(|arg| arg == "--python")
            .ok_or("missing --python")?;
        assert_eq!(
            command.get(python_flag + 1).map(String::as_str),
            Some("3.15.3")
        );
        assert!(command.contains(&"--isolated".to_string()));
        assert!(command.contains(&"req".to_string()));
        assert_eq!(command.last().map(String::as_str), Some("dist"));
        let without_python = dependency_wheel_command("uv", &[], &[], None, "req", "dist");
        assert!(!without_python.contains(&"--python".to_string()));

        let target = BuildTarget::parse("linux", "aarch64-unknown-linux-gnu")?;
        let targeted = dependency_wheel_command_for_target(
            "uv",
            &[],
            &[],
            Some("3.14.5"),
            "req",
            "dist",
            Some(target),
        );
        let joined = targeted.join(" ");
        assert!(
            joined.contains("--platform manylinux_2_28_aarch64"),
            "{joined}"
        );
        assert!(joined.contains("--python-version 3.14"), "{joined}");
        assert!(joined.contains("--implementation cp"), "{joined}");
        assert!(joined.contains("--abi cp314"), "{joined}");
        assert!(joined.contains("--only-binary=:all:"), "{joined}");

        let free_threaded = dependency_wheel_command_for_target(
            "uv",
            &[],
            &[],
            Some("3.15t"),
            "req",
            "dist",
            Some(target),
        )
        .join(" ");
        assert!(
            free_threaded.contains("--python-version 3.15"),
            "{free_threaded}"
        );
        assert!(free_threaded.contains("--abi cp315t"), "{free_threaded}");
        Ok(())
    }

    #[test]
    fn resolves_wheel_requirements_and_extras() -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_dir("wheel")?;
        let wheel = root.join("demo-1.0-py3-none-any.whl");
        let mut archive = zip::ZipWriter::new(fs::File::create(&wheel)?);
        archive.start_file("demo-1.0.dist-info/METADATA", SimpleFileOptions::default())?;
        archive.write_all(
            b"Metadata-Version: 2.5\nProvides-Extra: reports\nProvides-Extra: server\n",
        )?;
        archive.finish()?;
        let plain = wheel_requirement(&wheel, false)?;
        assert_eq!(plain, wheel.canonicalize()?.to_string_lossy());
        let extras = wheel_requirement(&wheel, true)?;
        assert!(extras.ends_with("[reports,server]"));

        let no_extras = root.join("plain.whl");
        let mut archive = zip::ZipWriter::new(fs::File::create(&no_extras)?);
        archive.start_file("plain.dist-info/METADATA", SimpleFileOptions::default())?;
        archive.write_all(b"Metadata-Version: 2.5\nName: plain\n")?;
        archive.finish()?;
        assert_eq!(
            wheel_requirement(&no_extras, true)?,
            no_extras.canonicalize()?.to_string_lossy()
        );

        let ambiguous = root.join("ambiguous.whl");
        let mut archive = zip::ZipWriter::new(fs::File::create(&ambiguous)?);
        archive.start_file("one.dist-info/METADATA", SimpleFileOptions::default())?;
        archive.write_all(b"Name: one\n")?;
        archive.start_file("two.dist-info/METADATA", SimpleFileOptions::default())?;
        archive.write_all(b"Name: two\n")?;
        archive.finish()?;
        assert!(wheel_requirement(&ambiguous, true).is_err());
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn builds_wheel_using_external_command() -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt;
        let root = temp_dir("uv")?;
        let stage = root.join("stage");
        let dist = root.join("dist");
        fs::create_dir_all(&stage)?;
        fs::create_dir_all(&dist)?;
        let valid_wheel = root.join("valid.whl");
        let mut archive = zip::ZipWriter::new(fs::File::create(&valid_wheel)?);
        archive.start_file("demo/__init__.py", SimpleFileOptions::default())?;
        archive.write_all(b"x")?;
        archive.finish()?;
        let script = root.join("uv");
        fs::write(
            &script,
            format!(
                "#!/bin/sh\ncp '{}' '{}'\n",
                valid_wheel.display(),
                dist.join("demo-1.0-py3-none-any.whl").display()
            ),
        )?;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;
        crate::settle_script();
        let wheel = build_project_wheel(&script, &stage, &dist)?;
        assert_eq!(wheel, "demo-1.0-py3-none-any.whl");
        assert_eq!(fs::read_to_string(dist.join(".ivaldi-wheel"))?, wheel);

        let empty = root.join("empty");
        fs::create_dir_all(&empty)?;
        let empty_script = root.join("uv-empty");
        fs::write(
            &empty_script,
            format!(
                "#!/bin/sh\ntouch '{}'\n",
                empty.join("demo-1.0-py3-none-any.whl").display()
            ),
        )?;
        fs::set_permissions(&empty_script, fs::Permissions::from_mode(0o755))?;
        crate::settle_script();
        assert!(build_project_wheel(&empty_script, &stage, &empty).is_err());

        let failing = root.join("uv-fail");
        fs::write(&failing, "#!/bin/sh\nexit 3\n")?;
        fs::set_permissions(&failing, fs::Permissions::from_mode(0o755))?;
        crate::settle_script();
        assert!(build_project_wheel(&failing, &stage, &dist).is_err());
        assert!(build_project_wheel(&root.join("missing-uv"), &stage, &dist).is_err());
        let silent = root.join("uv-silent");
        fs::write(&silent, "#!/bin/sh\nexit 0\n")?;
        fs::set_permissions(&silent, fs::Permissions::from_mode(0o755))?;
        crate::settle_script();
        assert!(build_project_wheel(&silent, &stage, &root.join("no-wheel")).is_err());
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[test]
    fn rejects_wheels_without_package_files() -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_dir("empty-wheel")?;
        let wheel = root.join("empty-1.0-py3-none-any.whl");
        let mut archive = zip::ZipWriter::new(fs::File::create(&wheel)?);
        archive.start_file("empty-1.0.dist-info/METADATA", SimpleFileOptions::default())?;
        archive.write_all(b"Name: empty\n")?;
        archive.finish()?;
        assert!(validate_wheel_contents(&wheel).is_err());

        let populated = root.join("populated-1.0-py3-none-any.whl");
        let mut archive = zip::ZipWriter::new(fs::File::create(&populated)?);
        archive.add_directory("populated/dir", SimpleFileOptions::default())?;
        archive.start_file("populated/__init__.py", SimpleFileOptions::default())?;
        archive.write_all(b"x")?;
        archive.finish()?;
        assert!(validate_wheel_contents(&populated).is_ok());
        fs::remove_dir_all(root).ok();
        Ok(())
    }
}
