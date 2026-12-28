use anyhow::{anyhow, bail, Context, Result};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::assemble::assemble_launcher;
use crate::build::{
    build_project_wheel, dependency_wheel_command_for_target, get_executable_name,
    wheel_requirement,
};
use crate::collect::collect_relative_paths;
use crate::config::{current_platform_name, load_config, validate_location, AdminMode, Security};
use crate::install::{install_uv_into, install_with_ownership, is_installed, uninstall};
use crate::launcher_hosts::find_launcher_host;
use crate::metadata::{parse_windows_version, LauncherMetadata};
use crate::run::run_proxy;
use crate::security;
use crate::settings::{extract_pyproject_config_json, parse_settings_json};
use crate::status::{output_detail, Status};
use crate::target::BuildTarget;
use crate::version::resolve_project_version;

const SCHEMA_URL: &str = "https://raw.githubusercontent.com/FionnT/Ivaldi/main/ivaldi.schema.json";

/// Locates the nearest `ivaldi.toml`, walking up from `start`.
///
/// When a parent `pyproject.toml` contains `[tool.ivaldi]`, regenerates and returns the
/// corresponding `ivaldi.toml` (writing it to disk). Errors when neither is found.
pub fn find_config_file(start: &Path) -> Result<PathBuf> {
    let mut directory = start.to_path_buf();
    loop {
        let candidate = directory.join("ivaldi.toml");
        if candidate.is_file() {
            let header = fs::read_to_string(&candidate)
                .unwrap_or_default()
                .lines()
                .take(2)
                .collect::<Vec<_>>()
                .join("\n");
            if header.contains("# Generated from [tool.ivaldi] in pyproject.toml") {
                let generated = extract_pyproject_config_json(
                    &directory.join("pyproject.toml"),
                    &candidate,
                    SCHEMA_URL,
                )?;
                if generated {
                    return Ok(candidate);
                }
            }
            return Ok(candidate);
        }
        let pyproject = directory.join("pyproject.toml");
        if pyproject.is_file() && extract_pyproject_config_json(&pyproject, &candidate, SCHEMA_URL)?
        {
            return Ok(candidate);
        }
        if !directory.pop() {
            break;
        }
    }
    bail!("Could not find ivaldi.toml or [tool.ivaldi] in pyproject.toml in {} or any parent directory", start.display())
}

/// Copies the selected project files into the build stage directory.
///
/// Synthesizes a minimal `pyproject.toml` and `readme.md` when the project has no build
/// configuration, then returns the absolute staged source paths.
fn collect_to_stage(
    project: &Path,
    stage: &Path,
    include: &[String],
    exclude: &[String],
) -> Result<Vec<PathBuf>> {
    let mut relatives: Vec<PathBuf> = collect_relative_paths(project, include, exclude)?
        .into_iter()
        .map(PathBuf::from)
        .collect();

    let pyproject = project.join("pyproject.toml");
    let requirements = project.join("requirements.txt");
    let readme = fs::read_dir(project)
        .ok()
        .into_iter()
        .flatten()
        .flatten()
        .map(|entry| entry.path())
        .find(|path| {
            path.is_file()
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .map(|name| name.eq_ignore_ascii_case("readme.md"))
                    .unwrap_or(false)
        })
        .unwrap_or_else(|| project.join("readme.md"));
    let configuration = if pyproject.is_file() {
        Some(pyproject.clone())
    } else if requirements.is_file() {
        Some(requirements.clone())
    } else {
        None
    };
    if configuration.is_none() {
        let project_name = project
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("ivaldi-project")
            .chars()
            .map(|character| {
                if character.is_ascii_alphanumeric() {
                    character.to_ascii_lowercase()
                } else {
                    '-'
                }
            })
            .collect::<String>();
        let project_name = project_name
            .split('-')
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("-");
        let project_name = if project_name.is_empty() {
            "ivaldi-project".to_string()
        } else {
            project_name
        };
        let readme_name = readme
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("readme.md")
            .to_string();
        fs::write(
            project.join("pyproject.toml"),
            format!(
                "[build-system]\nrequires = [\"setuptools\"]\nbuild-backend = \"setuptools.build_meta\"\n\n[project]\nname = \"{project_name}\"\nversion = \"0.0.0\"\nreadme = \"{readme_name}\"\n"
            ),
        )?;
        if !readme.is_file() {
            fs::write(
                &readme,
                format!(
                    "# {}\n",
                    project
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("project")
                ),
            )?;
        }
    }
    let configuration = if pyproject.is_file() {
        pyproject
    } else {
        requirements
    };
    for required in [configuration, readme] {
        if required.is_file() {
            let relative = required.strip_prefix(project)?.to_path_buf();
            if !relatives.contains(&relative) {
                relatives.push(relative);
            }
        }
    }
    relatives.sort();

    for relative in &relatives {
        let source = project.join(relative);
        let target = stage.join(relative);
        if source.is_dir() {
            fs::create_dir_all(&target)?;
        } else if source.is_file() {
            if let Some(parent) = target.parent() {
                fs::create_dir_all(parent)?;
            }
            fs::copy(&source, &target)?;
        }
    }
    Ok(relatives
        .into_iter()
        .map(|relative| project.join(relative))
        .collect())
}

fn find_uv(settings_json: &serde_json::Value, tools_root: Option<&Path>) -> Result<PathBuf> {
    find_uv_with(
        settings_json,
        std::env::var_os("PATH").as_deref(),
        tools_root,
    )
}

/// Resolves `uv`, preferring `path_env`/`tools_root`, otherwise downloading the configured
/// release into `tools_root/.tools` (network and filesystem side effects).
fn find_uv_with(
    settings_json: &serde_json::Value,
    path_env: Option<&std::ffi::OsStr>,
    tools_root: Option<&Path>,
) -> Result<PathBuf> {
    if let Ok(found) = find_uv_in(settings_json, path_env, tools_root) {
        return Ok(found);
    }
    let Some(root) = tools_root else {
        bail!("Could not find uv on PATH; install uv or configure Ivaldi build tools");
    };
    let version = settings_json["uv"]["version"].as_str().unwrap_or("0.14.0");
    let repo = settings_json["uv"]["repo"]
        .as_str()
        .unwrap_or("https://releases.astral.sh/github/uv/releases/download");
    let install_args: Vec<String> = settings_json["uv"]["install_args"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|value| value.as_str().map(str::to_string))
        .collect();
    let tools_app = root.join(".tools").join(version);
    let bin = tools_app.join("bin");
    let (uv, _) = install_uv_into(&tools_app, &bin, version, repo, &install_args)?;
    Ok(uv)
}

/// Searches `path_env` for a version-matching `uv`, then the `tools_root` tool cache.
/// Errors when no matching `uv` is found and no tools root is available.
fn find_uv_in(
    settings_json: &serde_json::Value,
    path_env: Option<&std::ffi::OsStr>,
    tools_root: Option<&Path>,
) -> Result<PathBuf> {
    let version = settings_json["uv"]["version"].as_str().unwrap_or("0.14.0");
    let name = format!("uv{}", crate::install::executable_suffix());
    if let Some(path) = path_env {
        for directory in std::env::split_paths(&path) {
            let candidate = directory.join(&name);
            if candidate.is_file() && uv_version_matches(&candidate, version) {
                return Ok(candidate);
            }
        }
    }
    if let Some(root) = tools_root {
        let candidate = root.join(".tools").join(version).join("bin").join(&name);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    bail!(
        "Could not find uv {version} on PATH or in the local tool cache; install uv {version} or configure Ivaldi build tools"
    )
}

/// Validates launcher settings before building: the configured icon must exist and, for
/// Windows with a `company_name`, `app.version` must parse as a Windows version.
fn validate_launcher_for(
    settings_json: &serde_json::Value,
    project: &Path,
    windows: bool,
) -> Result<()> {
    let launcher = &settings_json["launcher"];
    if let Some(icon) = launcher["icon"].as_str() {
        let icon_path = if Path::new(icon).is_absolute() {
            PathBuf::from(icon)
        } else {
            project.join(icon)
        };
        if !icon_path.is_file() {
            bail!(
                "Could not find the configured launcher icon: {}",
                icon_path.display()
            );
        }
    }
    if windows && launcher["company_name"].as_str().is_some() {
        settings_json["app"]["version"]
            .as_str()
            .map(parse_windows_version)
            .transpose()?;
    }
    Ok(())
}

/// Builds the launcher for every configured target, returning the output paths.
/// Uses the current working directory to locate the project.
pub fn build_command(location: &Path) -> Result<Vec<PathBuf>> {
    let cwd = std::env::current_dir()?;
    build_command_with(location, &cwd, None)
}

struct BuildStage {
    path: PathBuf,
}

impl BuildStage {
    /// Creates a unique temporary staging directory, removed when the guard is dropped.
    fn create() -> Self {
        static NEXT_ID: AtomicU64 = AtomicU64::new(0);
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        let path =
            std::env::temp_dir().join(format!("ivaldi-build-stage-{}-{id}", std::process::id()));
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for BuildStage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
    }
}

/// Collects the string entries of `settings_json[table][key]`, silently skipping
/// non-string elements.
fn setting_string_array(settings_json: &serde_json::Value, table: &str, key: &str) -> Vec<String> {
    settings_json[table][key]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|value| value.as_str().map(str::to_string))
        .collect()
}

/// Parses the `app.security` tier from the settings, defaulting to `default`.
fn security_tier(settings_json: &serde_json::Value) -> Result<Security> {
    Security::parse(settings_json["app"]["security"].as_str())
}

/// Normalizes the configured Python version for `uv pip compile --python-version`.
///
/// Pass the full configured version (for example `3.15.3`) rather than `major.minor`, so
/// dependency metadata such as `Requires-Python: >3.15,<3.16` resolves against the pinned
/// interpreter version.
fn python_version_for_compile(version: &str) -> Option<String> {
    let trimmed = version.trim().trim_start_matches('v');
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

/// Builds the relative requirement line written to the runtime compile input file.
fn strict_requirement_spec(wheel_name: &str, extras: &[String]) -> String {
    if extras.is_empty() {
        format!("./{wheel_name}")
    } else {
        format!("./{wheel_name}[{}]", extras.join(","))
    }
}

/// Writes the security manifest and, for runtime, embeds the exact pinned archives.
fn write_security_pins(
    security: Security,
    dist: &Path,
    uv_url: &str,
    uv_release: &str,
    uv_sha256: &str,
    python: &security::PythonDownload,
    python_sha256: &str,
) -> Result<()> {
    let uv_embedded = if security.is_runtime() {
        let destination = security::artifact_path(dist, uv_release)?;
        security::download_verified(uv_url, &destination, uv_sha256)?;
        Some(uv_release.to_string())
    } else {
        None
    };
    let python_name = security::python_archive_name(&python.url);
    let python_embedded = if security.is_runtime() {
        let destination = security::artifact_path(dist, &python_name)?;
        security::download_verified(&python.url, &destination, python_sha256)?;
        Some(python_name)
    } else {
        None
    };
    let manifest = security::SecurityManifest {
        security: security.as_str().to_string(),
        uv: Some(security::ArtifactPin {
            release: uv_release.to_string(),
            sha256: uv_sha256.to_string(),
            embedded: uv_embedded,
        }),
        python: Some(security::PythonPin {
            key: python.key.clone(),
            url: python.url.clone(),
            sha256: python_sha256.to_string(),
            embedded: python_embedded,
        }),
    };
    manifest.write(dist)
}

/// Generates the hash-pinned dependency requirements file for runtime builds.
fn write_strict_requirements(
    uv: &Path,
    dist: &Path,
    wheel_name: &str,
    extras: &[String],
    include_wheels: bool,
    python_version: Option<&str>,
    target: &BuildTarget,
) -> Result<()> {
    let input_name = ".ivaldi-requirements.in";
    let input = dist.join(input_name);
    fs::write(
        &input,
        format!("{}\n", strict_requirement_spec(wheel_name, extras)),
    )
    .with_context(|| format!("could not write {}", input.display()))?;
    let mut command = Command::new(uv);
    command
        .arg("pip")
        .arg("compile")
        .arg(input_name)
        .arg("--generate-hashes");
    if include_wheels {
        command.arg("--no-index").arg("--find-links").arg(".");
    }
    if let Some(version) = python_version {
        command.arg("--python-version").arg(version);
    }
    if !target.is_host() {
        match target.uv_platform() {
            Some(platform) => {
                command.arg("--python-platform").arg(platform);
            }
            None => {
                command.arg("--universal");
            }
        }
    }
    command
        .arg("-o")
        .arg(security::REQUIREMENTS_FILE)
        .arg("--no-config")
        .current_dir(dist);
    let output = command
        .output()
        .with_context(|| format!("could not run {}", uv.display()))?;
    let _ = fs::remove_file(&input);
    if !output.status.success() {
        if !output.stdout.is_empty() {
            print!("{}", String::from_utf8_lossy(&output.stdout));
        }
        let stderr = String::from_utf8_lossy(&output.stderr);
        if !stderr.is_empty() {
            eprint!("{stderr}");
        }
        bail!(
            "app.security = runtime could not generate hash-pinned requirements: uv pip compile failed - exited with code {:?}",
            output.status.code().unwrap_or(1)
        );
    }
    Ok(())
}

/// Runs `uv --version` and reports whether its version matches `expected`.
fn uv_version_matches(uv: &Path, expected: &str) -> bool {
    Command::new(uv)
        .arg("--version")
        .output()
        .ok()
        .filter(|output| output.status.success())
        .and_then(|output| {
            String::from_utf8_lossy(&output.stdout)
                .split_whitespace()
                .nth(1)
                .map(str::to_string)
        })
        .is_some_and(|version| version.trim_start_matches('v') == expected.trim_start_matches('v'))
}

/// Returns the UV binary matching the configured `uv.version`.
///
/// Pinning Python downloads and compiling runtime requirements needs the configured UV release's
/// embedded Python metadata; an older ambient `uv` from `PATH` may not know the configured
/// `python.version`.
fn configured_uv(settings_json: &serde_json::Value, uv: &Path, location: &Path) -> Result<PathBuf> {
    let version = settings_json["uv"]["version"].as_str().unwrap_or("0.14.0");
    if uv_version_matches(uv, version) {
        return Ok(uv.to_path_buf());
    }
    let name = format!("uv{}", crate::install::executable_suffix());
    let cached = location.join(".tools").join(version).join("bin").join(name);
    if cached.is_file() {
        return Ok(cached);
    }
    let repo = settings_json["uv"]["repo"]
        .as_str()
        .unwrap_or("https://releases.astral.sh/github/uv/releases/download");
    let install_args = setting_string_array(settings_json, "uv", "install_args");
    let tools_app = location.join(".tools").join(version);
    let bin = tools_app.join("bin");
    let (uv_path, _) =
        crate::install::install_uv_into(&tools_app, &bin, version, repo, &install_args)?;
    Ok(uv_path)
}

/// Applies hardened (`install`/`runtime`) build-time behavior. Default is a no-op.
fn prepare_security(
    settings_json: &serde_json::Value,
    security: Security,
    uv: &Path,
    location: &Path,
    dist: &Path,
    wheel: &Path,
    target: &crate::target::BuildTarget,
) -> Result<()> {
    if !security.is_hardened() {
        return Ok(());
    }
    let include_wheels = settings_json["app"]["build"]["include_wheels"]
        .as_bool()
        .unwrap_or(false);
    let all_extras = settings_json["app"]["build"]["all_extras"]
        .as_bool()
        .unwrap_or(false);
    let wheel_name = wheel
        .file_name()
        .and_then(|name| name.to_str())
        .ok_or_else(|| anyhow!("invalid wheel file name: {}", wheel.display()))?;
    security::warn_security_args(
        security,
        &setting_string_array(settings_json, "uv", "install_args"),
        "uv.install_args",
    );
    security::warn_security_args(
        security,
        &setting_string_array(settings_json, "python", "install_args"),
        "python.install_args",
    );
    security::warn_security_args(
        security,
        &setting_string_array(settings_json, "uv", "build_args"),
        "uv.build_args",
    );
    security::warn_security_args(
        security,
        &setting_string_array(settings_json, "uvx", "build_args"),
        "uvx.build_args",
    );

    let release = crate::install::resolve_release_for_target(target)?;
    let repo = settings_json["uv"]["repo"]
        .as_str()
        .unwrap_or("https://releases.astral.sh/github/uv/releases/download");
    let uv_version = settings_json["uv"]["version"].as_str().unwrap_or("0.14.0");
    let uv_url = format!("{repo}/{uv_version}/{release}");
    let uv_sha256 = security::fetch_sha256_sidecar(&format!("{uv_url}.sha256"))?;

    let python_version = settings_json["python"]["version"]
        .as_str()
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            anyhow!(
                "app.security = {:?} requires python.version",
                security.as_str()
            )
        })?;
    let pin_uv = configured_uv(settings_json, uv, location)?;
    let download = security::resolve_python_download_for(&pin_uv, python_version, target)?;
    let python_sha256 = security::fetch_python_checksum(&download.url)?;

    write_security_pins(
        security,
        dist,
        &uv_url,
        &release,
        &uv_sha256,
        &download,
        &python_sha256,
    )?;

    if security.is_runtime() {
        let extras = if all_extras {
            crate::install::wheel_extras(wheel)?
        } else {
            Vec::new()
        };
        let compile_version = python_version_for_compile(python_version);
        write_strict_requirements(
            &pin_uv,
            dist,
            wheel_name,
            &extras,
            include_wheels,
            compile_version.as_deref(),
            target,
        )?;
        // The integrity manifest is written last, once every artifact is in place.
        security::write_dist_manifest(dist)?;
    }
    Ok(())
}

/// Clears and recreates `dist`, then copies the project's `ivaldi.toml` into it.
fn prepare_target_dist(project: &Path, dist: &Path) -> Result<()> {
    if dist.exists() {
        fs::remove_dir_all(dist)?;
    }
    fs::create_dir_all(dist)?;
    let config = project.join("ivaldi.toml");
    fs::copy(&config, dist.join("ivaldi.toml"))
        .with_context(|| format!("could not copy {}", config.display()))?;
    Ok(())
}

/// Appends the target triple (before `.exe` on Windows) to disambiguate outputs.
fn target_executable_name(executable_name: String, target: &BuildTarget) -> String {
    if target.is_windows() {
        let stem = executable_name
            .strip_suffix(".exe")
            .unwrap_or(&executable_name);
        format!("{stem}-{}.exe", target.triple)
    } else {
        format!("{executable_name}-{}", target.triple)
    }
}

/// Builds launcher outputs for all configured targets using `cwd` to find the project.
///
/// Runs `uv` (an external process) and performs extensive filesystem writes: it stages
/// sources, builds the project wheel, collects dependency wheels, and assembles each
/// launcher. `uv_override` bypasses `uv` discovery, mainly for tests.
fn build_command_with(
    location: &Path,
    cwd: &Path,
    uv_override: Option<&Path>,
) -> Result<Vec<PathBuf>> {
    let config_file = find_config_file(cwd)?;
    let project = config_file
        .parent()
        .ok_or_else(|| anyhow!("invalid config path"))?
        .to_path_buf();
    let system = current_platform_name().to_ascii_lowercase();
    let settings_json: serde_json::Value =
        serde_json::from_str(&parse_settings_json(&config_file, &system)?)?;
    let targets: Vec<&BuildTarget> = settings_json["platform"]["targets"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|value| value.as_str())
        .map(|name| BuildTarget::parse(&system, name))
        .collect::<Result<_>>()?;
    if targets.is_empty() {
        bail!("No build targets are configured");
    }
    for target in &targets {
        validate_launcher_for(&settings_json, &project, target.is_windows())?;
    }

    let project_name = project
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("app")
        .to_string();
    let mut status = Status::stderr(3 + targets.len());
    status.heading(&format!("Building {project_name}"));
    status.step(
        "Getting your project ready",
        Some("Collecting the files that will go into your launcher."),
    );

    let output_root = project.join("dist");
    let stage = BuildStage::create();
    prepare_target_dist(&project, stage.path())?;
    let include: Vec<String> = settings_json["app"]["include"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|value| value.as_str().map(str::to_string))
        .collect();
    let exclude: Vec<String> = settings_json["app"]["exclude"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|value| value.as_str().map(str::to_string))
        .collect();
    collect_to_stage(&project, stage.path(), &include, &exclude)?;

    status.step(
        "Packaging your Python project",
        Some("Finding the build tools and wrapping your project into one bundle."),
    );
    let uv = match uv_override {
        Some(path) => path.to_path_buf(),
        None => find_uv(&settings_json, Some(location))?,
    };
    let wheel_house = BuildStage::create();
    fs::create_dir_all(wheel_house.path())?;
    let wheel_name = build_project_wheel(&uv, stage.path(), wheel_house.path())?;
    let wheel = wheel_house.path().join(&wheel_name);
    let universal_wheel = wheel_name.ends_with("-none-any.whl");
    let include_wheels = settings_json["app"]["build"]["include_wheels"]
        .as_bool()
        .unwrap_or(false);
    let all_extras = settings_json["app"]["build"]["all_extras"]
        .as_bool()
        .unwrap_or(false);
    let uv_build_args = setting_string_array(&settings_json, "uv", "build_args");
    let uvx_build_args = setting_string_array(&settings_json, "uvx", "build_args");
    let security = security_tier(&settings_json)?;
    let app_version = settings_json["app"]["version"].as_str().unwrap_or("0.0.1");
    let platform = &settings_json["platform"];
    let alias = platform["alias"].as_str();
    let name = platform["name"].as_str();
    let skip_broken = platform["skip_broken"].as_bool().unwrap_or(false);
    let launcher = &settings_json["launcher"];
    let icon = launcher["icon"]
        .as_str()
        .map(|value| {
            let path = Path::new(value);
            if path.is_absolute() {
                path.to_path_buf()
            } else {
                project.join(path)
            }
        })
        .map(|path| path.to_string_lossy().into_owned());

    let output_stage = BuildStage::create();
    fs::create_dir_all(output_stage.path())?;
    let mut staged_outputs = Vec::new();
    let mut skipped_targets = 0usize;
    for target in targets {
        let platform_label = target.display_name();
        let target_step = format!("Building the launcher for {platform_label}");
        status.step(
            &target_step,
            Some("Gathering everything this version of the app needs to run."),
        );
        let result = (|| -> Result<(PathBuf, String, String, bool)> {
            if !universal_wheel && !target.is_host() {
                bail!(
                    "Project wheel {wheel_name} is platform-specific; this host can only build the host target {}. Remove {} from [{}].targets or build on each target host.",
                    BuildTarget::current()?.triple,
                    target.triple,
                    system
                );
            }
            let dist = location.join("dist").join(target.triple);
            prepare_target_dist(&project, &dist)?;
            fs::copy(&wheel, dist.join(&wheel_name))?;
            fs::write(dist.join(".ivaldi-wheel"), &wheel_name)?;
            let wheel = dist.join(&wheel_name);
            if include_wheels {
                status.detail("Collecting the Python packages your project depends on...");
                let requirement = wheel_requirement(&wheel, all_extras)?;
                let python_version = settings_json["python"]["version"]
                    .as_str()
                    .filter(|value| !value.is_empty())
                    .ok_or_else(|| anyhow!("Missing required Ivaldi setting: python.version"))?;
                let command = dependency_wheel_command_for_target(
                    &uv.to_string_lossy(),
                    &uv_build_args,
                    &uvx_build_args,
                    Some(python_version),
                    &requirement,
                    &dist.to_string_lossy(),
                    (!target.is_host()).then_some(target),
                );
                let output = Command::new(&command[0])
                    .args(&command[1..])
                    .current_dir(&project)
                    .output()
                    .context("could not collect dependency wheels")?;
                if !output.status.success() {
                    let detail = output_detail(&output);
                    let detail = if detail.is_empty() {
                        String::new()
                    } else {
                        format!("\n{detail}")
                    };
                    if target.is_host() {
                        bail!(
                            "Dependency wheel collection failed for {} - exited with code {:?}{detail}",
                            target.triple,
                            output.status.code().unwrap_or(1)
                        );
                    }
                    bail!(
                        "Dependency wheel collection failed for {} - exited with code {:?}. Only prebuilt wheels can be embedded for a non-host target; packages without target wheels must be supplied as wheels or built on that target.{detail}",
                        target.triple,
                        output.status.code().unwrap_or(1)
                    );
                }
            }
            if security.is_hardened() {
                status.detail("Preparing the extra security checks for this build...");
            }
            prepare_security(
                &settings_json,
                security,
                &uv,
                location,
                &dist,
                &wheel,
                target,
            )?;
            status.detail("Assembling the launcher...");
            let host = find_launcher_host(location, target)?;
            let legacy_name = get_executable_name(alias, name, &project_name, target.is_windows());
            let executable_name = target_executable_name(legacy_name.clone(), target);
            let version = resolve_project_version(&project, &dist, app_version)?.0;
            let metadata = LauncherMetadata {
                company_name: launcher["company_name"].as_str().map(str::to_string),
                product_name: launcher["product_name"].as_str().map(str::to_string),
                file_description: launcher["file_description"].as_str().map(str::to_string),
                icon: icon.clone(),
                version: Some(version),
            };
            let metadata_json = serde_json::to_string(&metadata)?;
            let staged = output_stage.path().join(&executable_name);
            assemble_launcher(&host, &dist, &staged, Some(&metadata_json))?;
            Ok((staged, executable_name, legacy_name, target.is_host()))
        })();
        match result {
            Ok(staged) => staged_outputs.push(staged),
            Err(error) if skip_broken => {
                skipped_targets += 1;
                let reason = error.to_string().replace('\n', " ");
                status.warning(&format!("Skipped {platform_label}: {reason}"));
            }
            Err(error) => return Err(error),
        }
    }

    // Publish only after every target succeeds so a failed build does not leave partial artifacts.
    status.step(
        "Finishing up",
        Some("Saving your finished launchers to the dist folder."),
    );
    fs::create_dir_all(&output_root)?;
    let mut outputs = Vec::new();
    for (staged, executable_name, legacy_name, is_host) in staged_outputs {
        let target_output = output_root.join(&executable_name);
        fs::copy(&staged, &target_output)
            .with_context(|| format!("could not write launcher to {}", target_output.display()))?;
        if is_host {
            let legacy_output = output_root.join(&legacy_name);
            fs::copy(&staged, &legacy_output).with_context(|| {
                format!("could not write launcher to {}", legacy_output.display())
            })?;
        }
        outputs.push(target_output);
    }
    if outputs.is_empty() {
        status.success(&format!(
            "Build finished for {project_name}, but no launchers were built."
        ));
    } else {
        status.success(&format!("Build complete! {project_name} is ready to run."));
        for output in &outputs {
            let shown = output.strip_prefix(&project).unwrap_or(output);
            status.line(&shown.to_string_lossy());
        }
    }
    if skipped_targets > 0 {
        let label = if skipped_targets == 1 {
            "target"
        } else {
            "targets"
        };
        status.line(&format!(
            "Skipped {skipped_targets} {label}; see the warnings above."
        ));
    }
    Ok(outputs)
}

/// Loads runtime settings for a built `location` using the current home and platform.
fn runtime_settings(location: &Path) -> Result<crate::paths::Settings> {
    let system = current_platform_name();
    let home = crate::paths::home_dir();
    runtime_settings_for(location, &home, system)
}

/// Loads and validates `location/dist/ivaldi.toml`, deriving per-platform paths.
fn runtime_settings_for(
    location: &Path,
    home: &Path,
    system: &str,
) -> Result<crate::paths::Settings> {
    let config_file = location.join("dist").join("ivaldi.toml");
    let config = load_config(&config_file)?;
    validate_location(&config.platform.location)?;
    let env = |key: &str| std::env::var_os(key);
    let mut settings = crate::paths::set_platform_home_for(config, system, home, &env)?;
    settings.location = location.to_path_buf();
    settings.dist = settings.app.join("dist");
    Ok(settings)
}

/// Installs the application from the built `location` into its platform home, returning
/// the install root. Performs filesystem writes.
pub fn install_command(location: &Path) -> Result<PathBuf> {
    let mut settings = runtime_settings(location)?;
    let bundled = location.join("dist");
    install_with_ownership(&mut settings, &bundled, None)?;
    Ok(settings.app)
}

/// Removes an installed application, using the build at `location` to resolve paths.
pub fn uninstall_command(location: &Path) -> Result<()> {
    let settings = runtime_settings(location)?;
    uninstall(&settings)
}

/// Runs the installed application's entrypoint, forwarding `args`, and returns its exit
/// code.
pub fn run_command(location: &Path, args: &[String]) -> Result<i32> {
    let settings = runtime_settings(location)?;
    run_proxy(&settings, args)
}

#[cfg(test)]
fn install_command_for(location: &Path, home: &Path, system: &str) -> Result<PathBuf> {
    let mut settings = runtime_settings_for(location, home, system)?;
    let bundled = location.join("dist");
    install_with_ownership(&mut settings, &bundled, None)?;
    Ok(settings.app)
}

#[cfg(all(test, unix))]
fn uninstall_command_for(location: &Path, home: &Path, system: &str) -> Result<()> {
    let settings = runtime_settings_for(location, home, system)?;
    uninstall(&settings)
}

#[cfg(all(test, unix))]
fn run_command_for(location: &Path, home: &Path, system: &str, args: &[String]) -> Result<i32> {
    let settings = runtime_settings_for(location, home, system)?;
    run_proxy(&settings, args)
}

/// Reports whether the current process has administrator/root privileges.
/// Uses platform-specific checks (`geteuid` on Unix, `IsUserAnAdmin` on Windows).
fn is_admin() -> bool {
    #[cfg(unix)]
    {
        unsafe { libc::geteuid() == 0 }
    }
    #[cfg(windows)]
    {
        #[link(name = "shell32")]
        extern "system" {
            fn IsUserAnAdmin() -> i32;
        }
        unsafe { IsUserAnAdmin() != 0 }
    }
    #[cfg(not(any(unix, windows)))]
    {
        false
    }
}

/// Prints a platform-appropriate elevation hint and returns exit code 1.
fn run_elevated() -> i32 {
    run_elevated_for(cfg!(target_os = "windows"))
}

/// Testable variant of `run_elevated` parameterized by platform.
fn run_elevated_for(windows: bool) -> i32 {
    if windows {
        eprintln!("Administrator privileges are required; rerun this command as an Administrator");
    } else {
        eprintln!("Sudo privileges are required; rerun this command with sudo");
    }
    1
}

/// Entry point for a bundled launcher: installs, uninstalls, or runs the app based on
/// `args`.
pub fn application_command(
    location: &Path,
    args: &[String],
    executable: Option<&Path>,
) -> Result<i32> {
    let system = current_platform_name();
    let home = crate::paths::home_dir();
    application_command_for(location, args, executable, &home, system)
}

/// Testable variant of `application_command` with explicit `home` and `system`.
///
/// Handles `--uninstall`, installs on first run when needed, and enforces the configured
/// `platform.admin` phase by requesting elevation instead of acting.
fn application_command_for(
    location: &Path,
    args: &[String],
    executable: Option<&Path>,
    home: &Path,
    system: &str,
) -> Result<i32> {
    let mut settings = runtime_settings_for(location, home, system)?;
    let bundled = location.join("dist");
    let admin = settings.config.platform.admin;
    if args.iter().any(|argument| argument == "--uninstall") {
        if args != ["--uninstall"] {
            bail!("--uninstall does not accept other arguments");
        }
        if admin.needs("install") && !is_admin() {
            return Ok(run_elevated());
        }
        uninstall(&settings)?;
        return Ok(0);
    }
    settings.dist = bundled.clone();
    let installed = is_installed(&settings);
    if !installed && admin.needs("install") {
        if !is_admin() {
            return Ok(run_elevated());
        }
        install_with_ownership(&mut settings, &bundled, executable)?;
        if admin.is_install_only() {
            return Ok(0);
        }
    } else if !installed {
        install_with_ownership(&mut settings, &bundled, executable)?;
    }
    // Runtime settings point at the installed copy; the run path verifies it against the bundled payload.
    settings.dist = settings.app.join("dist");
    if admin.needs("run") && !is_admin() {
        return Ok(run_elevated());
    }
    run_proxy(&settings, args)
}

pub fn admin_mode_name(admin: AdminMode) -> &'static str {
    match admin {
        AdminMode::False => "false",
        AdminMode::True => "true",
        AdminMode::Install => "install",
        AdminMode::Run => "run",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_root(name: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
        let dir =
            std::env::temp_dir().join(format!("ivaldi-commands-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    #[test]
    fn finds_config_in_parents_and_extracts_pyproject() -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_root("config")?;
        let nested = root.join("one/two");
        fs::create_dir_all(&nested)?;
        assert!(find_config_file(&nested).is_err());
        let config = root.join("ivaldi.toml");
        fs::write(&config, "[app]\nentrypoint = \"pkg:main\"\n")?;
        assert_eq!(find_config_file(&nested)?, config);

        let project = root.join("project");
        fs::create_dir_all(&project)?;
        fs::write(
            project.join("pyproject.toml"),
            "[tool.ivaldi.app]\nentrypoint = \"pkg:main\"\n[tool.ivaldi.python]\nversion = \"3.14.5\"\n[tool.ivaldi.darwin]\n",
        )
        ?;
        let generated = find_config_file(&project)?;
        assert_eq!(generated, project.join("ivaldi.toml"));
        assert!(fs::read_to_string(&generated)?.contains("pkg:main"));
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[test]
    fn collects_files_and_creates_required_project_files() -> Result<(), Box<dyn std::error::Error>>
    {
        let root = temp_root("collect")?;
        let project = root.join("My Example_App");
        let stage = root.join("stage");
        fs::create_dir_all(project.join("pkg"))?;
        fs::write(project.join("pkg/__init__.py"), "x")?;
        fs::write(project.join("pkg/cache.py"), "x")?;
        let collected = collect_to_stage(
            &project,
            &stage,
            &["pkg/**/*".to_string()],
            &["pkg/cache.py".to_string()],
        )?;
        assert!(collected
            .iter()
            .any(|path| path.ends_with("pkg/__init__.py")));
        assert!(!collected.iter().any(|path| path.ends_with("pkg/cache.py")));
        assert!(project.join("pyproject.toml").is_file());
        assert!(project.join("readme.md").is_file());
        assert!(stage.join("pkg/__init__.py").is_file());
        assert!(stage.join("pyproject.toml").is_file());
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[test]
    fn validates_launcher_and_runtime_settings() -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_root("validate")?;
        let project = root.join("project");
        fs::create_dir_all(&project)?;
        let settings = serde_json::json!({
            "app": {"version": "1.2.3"},
            "launcher": {"icon": null, "company_name": "Example"}
        });
        let windows = cfg!(target_os = "windows");
        assert!(validate_launcher_for(&settings, &project, windows).is_ok());
        let missing_icon = serde_json::json!({"app": {}, "launcher": {"icon": "missing.png"}});
        assert!(validate_launcher_for(&missing_icon, &project, windows).is_err());

        let location = root.join("location");
        fs::create_dir_all(location.join("dist"))?;
        let config = location.join("dist/ivaldi.toml");
        fs::write(
            &config,
            "[app]\nmode = \"proxy\"\nentrypoint = \"pkg:main\"\n[python]\nversion = \"3.14.5\"\n[darwin]\nlocation = \"example.app\"\nalias = \"example\"\n[linux]\nlocation = \"example\"\nalias = \"example\"\n[windows]\nlocation = \"Example\"\nalias = \"example\"\n",
        )
        ?;
        let settings = runtime_settings(&location)?;
        assert_eq!(settings.dist, settings.app.join("dist"));
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[test]
    fn helper_commands_and_admin_names() -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_root("helpers")?;
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let script = root.join("uv");
            fs::write(&script, "#!/bin/sh\nexit 0\n")?;
            fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;
            crate::settle_script();
        }
        #[cfg(unix)]
        {
            let settings = serde_json::json!({"uv": {"version": "0.12.3"}});
            let _ = find_uv(&settings, None);
        }
        assert_eq!(admin_mode_name(crate::config::AdminMode::False), "false");
        assert_eq!(admin_mode_name(crate::config::AdminMode::True), "true");
        assert_eq!(
            admin_mode_name(crate::config::AdminMode::Install),
            "install"
        );
        assert_eq!(admin_mode_name(crate::config::AdminMode::Run), "run");
        fs::remove_dir_all(root).ok();
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod command_tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::fs::PermissionsExt;

    fn temp_root(name: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
        let root =
            std::env::temp_dir().join(format!("ivaldi-command-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root)?;
        Ok(root)
    }

    fn pin_host_target(config: &str) -> Result<String, Box<dyn std::error::Error>> {
        let target = BuildTarget::current()?;
        let system = current_platform_name().to_ascii_lowercase();
        Ok(config.replace(
            &format!("[{system}]\n"),
            &format!("[{system}]\ntargets = [\"{}\"]\n", target.triple),
        ))
    }

    fn host_dist(location: &Path) -> Result<PathBuf, Box<dyn std::error::Error>> {
        Ok(location.join("dist").join(BuildTarget::current()?.triple))
    }

    fn write_runtime_config(
        location: &Path,
        admin: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        fs::create_dir_all(location.join("dist"))?;
        fs::write(
            location.join("dist/ivaldi.toml"),
            format!(
                "[app]\nmode = \"proxy\"\nentrypoint = \"pkg:main\"\n[python]\nversion = \"3.14.5\"\n[uv]\nversion = \"0.12.3\"\n[darwin]\nlocation = \"cmd-test\"\nalias = \"cmd\"\nadd_to_path = false\nadmin = {admin}\n[linux]\nlocation = \"cmd-test\"\nalias = \"cmd\"\nadd_to_path = false\nadmin = {admin}\n[windows]\nlocation = \"cmd-test\"\nalias = \"cmd\"\nadd_to_path = false\nadmin = {admin}\n"
            ),
        )?;
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn builds_launcher_through_command() -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_root("build")?;
        let project = root.join("project");
        let location = root.join("location");
        fs::create_dir_all(project.join("pkg"))?;
        fs::write(project.join("pkg/__init__.py"), "x")?;
        fs::write(
            project.join("pyproject.toml"),
            "[build-system]\nrequires=[\"setuptools\"]\nbuild-backend=\"setuptools.build_meta\"\n[project]\nname=\"demo\"\nversion=\"1.0.0\"\n",
        )
        ?;
        fs::write(
            project.join("ivaldi.toml"),
            pin_host_target("[app]\nmode = \"proxy\"\nentrypoint = \"pkg:main\"\ninclude = [\"pkg/**/*\"]\n[app.build]\ninclude_wheels = true\n[launcher]\nicon = \"icon.png\"\n[uv]\nversion = \"0.12.3\"\n[python]\nversion = \"3.14.5\"\n[darwin]\nlocation = \"demo\"\nalias = \"demo\"\nadd_to_path = false\n[linux]\nlocation = \"demo\"\nalias = \"demo\"\nadd_to_path = false\n[windows]\nlocation = \"demo\"\nalias = \"demo\"\nadd_to_path = false\n")?,
        )?;
        let icon = project.join("icon.png");
        fs::write(&icon, b"ICON")?;
        let host = location.join("_bin/ivaldi-launcher");
        fs::create_dir_all(host.parent().ok_or("missing parent")?)?;
        fs::write(&host, b"HOST")?;
        let valid_wheel = root.join("valid.whl");
        let mut archive = zip::ZipWriter::new(fs::File::create(&valid_wheel)?);
        archive.start_file("pkg/__init__.py", zip::write::SimpleFileOptions::default())?;
        use std::io::Write;
        archive.write_all(b"x")?;
        archive.finish()?;
        let uv = root.join("uv");
        fs::write(
            &uv,
            format!(
                "#!/bin/sh\nif [ \"$1\" = \"build\" ]; then\n  while [ $# -gt 0 ]; do if [ \"$1\" = \"--out-dir\" ]; then out=\"$2\"; fi; shift; done\n  cp '{}' \"$out/demo-1.0.0-py3-none-any.whl\"\nelse\n  while [ $# -gt 0 ]; do if [ \"$1\" = \"--wheel-dir\" ]; then out=\"$2\"; fi; shift; done\n  touch \"$out/dep-1.0-py3-none-any.whl\"\nfi\nexit 0\n",
                valid_wheel.display()
            ),
        )?;
        fs::set_permissions(&uv, fs::Permissions::from_mode(0o755))?;
        crate::settle_script();
        let host = BuildTarget::current()?;
        let outputs = build_command_with(&location, &project, Some(&uv))?;
        assert_eq!(outputs.len(), 1);
        let output = &outputs[0];
        assert!(output.is_file());
        let expected_name = if host.is_windows() {
            format!("demo-{}.exe", host.triple)
        } else {
            format!("demo-{}", host.triple)
        };
        assert_eq!(output, &project.join("dist").join(expected_name));
        let legacy_name = if host.is_windows() {
            "demo.exe"
        } else {
            "demo"
        };
        assert!(project.join("dist").join(legacy_name).is_file());
        assert!(!location.join("stage").exists());
        let dist = host_dist(&location)?;
        assert!(dist.join("demo-1.0.0-py3-none-any.whl").is_file());
        assert!(dist.join(".ivaldi-wheel").is_file());
        assert!(dist.join("dep-1.0-py3-none-any.whl").is_file());
        // Default security tier must behave exactly as before: no manifests, no artifacts.
        assert!(!dist.join(".ivaldi-security.json").exists());
        assert!(!dist.join(".ivaldi-dist-manifest.json").exists());
        assert!(!dist.join(".ivaldi-requirements.txt").exists());
        assert!(!dist.join(".ivaldi-artifacts").exists());
        let absolute_icon = icon.canonicalize()?;
        let config = fs::read_to_string(project.join("ivaldi.toml"))?.replace(
            "icon = \"icon.png\"",
            &format!("icon = \"{}\"", absolute_icon.display()),
        );
        fs::write(project.join("ivaldi.toml"), config)?;
        let cached_uv = location.join(".tools/0.12.3/bin/uv");
        fs::create_dir_all(cached_uv.parent().ok_or("missing parent")?)?;
        fs::copy(&uv, &cached_uv)?;
        fs::set_permissions(&cached_uv, fs::Permissions::from_mode(0o755))?;
        crate::settle_script();
        let outputs = build_command_with(&location, &project, None)?;
        assert_eq!(outputs.len(), 1);
        assert!(outputs[0].is_file());
        fs::write(
            &uv,
            format!(
                "#!/bin/sh\nif [ \"$1\" = \"build\" ]; then\n  while [ $# -gt 0 ]; do if [ \"$1\" = \"--out-dir\" ]; then out=\"$2\"; fi; shift; done\n  cp '{}' \"$out/demo-1.0.0-py3-none-any.whl\"\n  exit 0\nfi\nexit 1\n",
                valid_wheel.display()
            ),
        )?;
        fs::set_permissions(&uv, fs::Permissions::from_mode(0o755))?;
        crate::settle_script();
        assert!(build_command_with(&location, &project, Some(&uv)).is_err());
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn builds_each_configured_target_with_target_specific_outputs(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_root("multi-target")?;
        let project = root.join("project");
        let location = root.join("location");
        fs::create_dir_all(project.join("pkg"))?;
        fs::write(project.join("pkg/__init__.py"), "x")?;
        fs::write(
            project.join("pyproject.toml"),
            "[build-system]\nrequires=[\"setuptools\"]\nbuild-backend=\"setuptools.build_meta\"\n[project]\nname=\"demo\"\nversion=\"1.0.0\"\n",
        )?;
        let host = BuildTarget::current()?;
        let system = current_platform_name().to_ascii_lowercase();
        let foreign = BuildTarget::for_os(&system)
            .into_iter()
            .find(|target| !target.is_host())
            .ok_or("no foreign target for this OS")?;
        let base = "[app]\nmode = \"proxy\"\nentrypoint = \"pkg:main\"\ninclude = [\"pkg/**/*\"]\n[app.build]\ninclude_wheels = true\n[uv]\nversion = \"0.12.3\"\n[python]\nversion = \"3.14.5\"\n[darwin]\nlocation = \"demo\"\nalias = \"demo\"\nadd_to_path = false\n[linux]\nlocation = \"demo\"\nalias = \"demo\"\nadd_to_path = false\n[windows]\nlocation = \"demo\"\nalias = \"demo\"\nadd_to_path = false\n";
        let config = base.replace(
            &format!("[{system}]\n"),
            &format!(
                "[{system}]\ntargets = [\"{}\", \"{}\"]\n",
                host.triple, foreign.triple
            ),
        );
        fs::write(project.join("ivaldi.toml"), config)?;

        let host_launcher = location.join("_bin").join(host.launcher_host_name());
        fs::create_dir_all(host_launcher.parent().ok_or("missing parent")?)?;
        fs::write(&host_launcher, b"HOST")?;
        let foreign_launcher = location
            .join("_bin")
            .join(foreign.triple)
            .join(foreign.launcher_host_name());
        fs::create_dir_all(foreign_launcher.parent().ok_or("missing parent")?)?;
        fs::write(&foreign_launcher, b"FOREIGN")?;

        let valid_wheel = root.join("valid.whl");
        let mut archive = zip::ZipWriter::new(fs::File::create(&valid_wheel)?);
        archive.start_file("pkg/__init__.py", zip::write::SimpleFileOptions::default())?;
        use std::io::Write;
        archive.write_all(b"x")?;
        archive.finish()?;
        let args_log = root.join("uv.log");
        let uv = root.join("uv");
        fs::write(
            &uv,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$*\" >> '{}'\ncase \"$1\" in\n  build)\n    while [ $# -gt 0 ]; do if [ \"$1\" = \"--out-dir\" ]; then out=\"$2\"; fi; shift; done\n    cp '{}' \"$out/demo-1.0.0-py3-none-any.whl\"\n    ;;\n  tool)\n    while [ $# -gt 0 ]; do if [ \"$1\" = \"--wheel-dir\" ]; then out=\"$2\"; fi; shift; done\n    touch \"$out/dep-1.0-py3-none-any.whl\"\n    ;;\nesac\nexit 0\n",
                args_log.display(),
                valid_wheel.display()
            ),
        )?;
        fs::set_permissions(&uv, fs::Permissions::from_mode(0o755))?;
        crate::settle_script();

        let outputs = build_command_with(&location, &project, Some(&uv))?;
        assert_eq!(outputs.len(), 2);
        for target in [host, foreign] {
            let expected_name = if target.is_windows() {
                format!("demo-{}.exe", target.triple)
            } else {
                format!("demo-{}", target.triple)
            };
            let expected = project.join("dist").join(expected_name);
            assert!(expected.is_file(), "missing {}", expected.display());
            assert!(outputs.contains(&expected));
            let dist = location.join("dist").join(target.triple);
            assert!(dist.join("demo-1.0.0-py3-none-any.whl").is_file());
            assert!(dist.join(".ivaldi-wheel").is_file());
            assert!(dist.join("dep-1.0-py3-none-any.whl").is_file());
        }
        let legacy_name = if host.is_windows() {
            "demo.exe"
        } else {
            "demo"
        };
        assert!(project.join("dist").join(legacy_name).is_file());
        let args = fs::read_to_string(&args_log)?;
        assert!(
            args.contains(&format!("--platform {}", foreign.wheel_platform)),
            "{args}"
        );
        assert!(args.contains("--only-binary=:all:"), "{args}");
        assert!(args.contains("--python-version 3.14"), "{args}");
        assert!(
            !args.contains(&format!("--platform {}", host.wheel_platform)),
            "{args}"
        );
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn rejects_platform_specific_project_wheels_for_foreign_targets(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_root("native-wheel")?;
        let project = root.join("project");
        let location = root.join("location");
        fs::create_dir_all(project.join("pkg"))?;
        fs::write(project.join("pkg/__init__.py"), "x")?;
        fs::write(
            project.join("pyproject.toml"),
            "[build-system]\nrequires=[\"setuptools\"]\nbuild-backend=\"setuptools.build_meta\"\n[project]\nname=\"demo\"\nversion=\"1.0.0\"\n",
        )?;
        let host = BuildTarget::current()?;
        let system = current_platform_name().to_ascii_lowercase();
        let foreign = BuildTarget::for_os(&system)
            .into_iter()
            .find(|target| !target.is_host())
            .ok_or("no foreign target for this OS")?;
        let base = "[app]\nmode = \"proxy\"\nentrypoint = \"pkg:main\"\ninclude = [\"pkg/**/*\"]\n[uv]\nversion = \"0.12.3\"\n[python]\nversion = \"3.14.5\"\n[darwin]\nlocation = \"demo\"\nalias = \"demo\"\nadd_to_path = false\n[linux]\nlocation = \"demo\"\nalias = \"demo\"\nadd_to_path = false\n[windows]\nlocation = \"demo\"\nalias = \"demo\"\nadd_to_path = false\n";
        fs::write(
            project.join("ivaldi.toml"),
            base.replace(
                &format!("[{system}]\n"),
                &format!(
                    "[{system}]\ntargets = [\"{}\", \"{}\"]\n",
                    host.triple, foreign.triple
                ),
            ),
        )?;
        let host_binary = location.join("_bin").join(host.launcher_host_name());
        fs::create_dir_all(host_binary.parent().ok_or("missing parent")?)?;
        fs::write(&host_binary, b"HOST")?;

        let valid_wheel = root.join("valid.whl");
        let mut archive = zip::ZipWriter::new(fs::File::create(&valid_wheel)?);
        archive.start_file("pkg/__init__.py", zip::write::SimpleFileOptions::default())?;
        use std::io::Write;
        archive.write_all(b"x")?;
        archive.finish()?;
        let uv = root.join("uv");
        fs::write(
            &uv,
            format!(
                "#!/bin/sh\nif [ \"$1\" = \"build\" ]; then\n  while [ $# -gt 0 ]; do if [ \"$1\" = \"--out-dir\" ]; then out=\"$2\"; fi; shift; done\n  cp '{}' \"$out/demo-1.0.0-cp314-cp314-macosx_11_0_arm64.whl\"\nfi\nexit 0\n",
                valid_wheel.display()
            ),
        )?;
        fs::set_permissions(&uv, fs::Permissions::from_mode(0o755))?;
        crate::settle_script();

        let error = build_command_with(&location, &project, Some(&uv))
            .err()
            .ok_or("expected platform-specific wheel error")?
            .to_string();
        assert!(error.contains("platform-specific"), "{error}");
        assert!(error.contains(foreign.triple), "{error}");
        assert!(!project.join("dist").exists());
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn skips_broken_targets_when_configured() -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_root("skip-broken")?;
        let project = root.join("project");
        let location = root.join("location");
        fs::create_dir_all(project.join("pkg"))?;
        fs::write(project.join("pkg/__init__.py"), "x")?;
        fs::write(
            project.join("pyproject.toml"),
            "[build-system]\nrequires=[\"setuptools\"]\nbuild-backend=\"setuptools.build_meta\"\n[project]\nname=\"demo\"\nversion=\"1.0.0\"\n",
        )?;
        let host = BuildTarget::current()?;
        let system = current_platform_name().to_ascii_lowercase();
        let foreign = BuildTarget::for_os(&system)
            .into_iter()
            .find(|target| !target.is_host())
            .ok_or("no foreign target for this OS")?;
        let base = "[app]\nmode = \"proxy\"\nentrypoint = \"pkg:main\"\ninclude = [\"pkg/**/*\"]\n[uv]\nversion = \"0.12.3\"\n[python]\nversion = \"3.14.5\"\n[darwin]\nlocation = \"demo\"\nalias = \"demo\"\nadd_to_path = false\n[linux]\nlocation = \"demo\"\nalias = \"demo\"\nadd_to_path = false\n[windows]\nlocation = \"demo\"\nalias = \"demo\"\nadd_to_path = false\n";
        let config = base.replace(
            &format!("[{system}]\n"),
            &format!(
                "[{system}]\ntargets = [\"{}\", \"{}\"]\nskip-broken = true\n",
                host.triple, foreign.triple
            ),
        );
        fs::write(project.join("ivaldi.toml"), &config)?;
        let host_binary = location.join("_bin").join(host.launcher_host_name());
        fs::create_dir_all(host_binary.parent().ok_or("missing parent")?)?;
        fs::write(&host_binary, b"HOST")?;

        let valid_wheel = root.join("valid.whl");
        let mut archive = zip::ZipWriter::new(fs::File::create(&valid_wheel)?);
        archive.start_file("pkg/__init__.py", zip::write::SimpleFileOptions::default())?;
        use std::io::Write;
        archive.write_all(b"x")?;
        archive.finish()?;
        let uv = root.join("uv");
        fs::write(
            &uv,
            format!(
                "#!/bin/sh\nif [ \"$1\" = \"build\" ]; then\n  while [ $# -gt 0 ]; do if [ \"$1\" = \"--out-dir\" ]; then out=\"$2\"; fi; shift; done\n  cp '{}' \"$out/demo-1.0.0-cp314-cp314-macosx_11_0_arm64.whl\"\nfi\nexit 0\n",
                valid_wheel.display()
            ),
        )?;
        fs::set_permissions(&uv, fs::Permissions::from_mode(0o755))?;
        crate::settle_script();

        let outputs = build_command_with(&location, &project, Some(&uv))?;
        assert_eq!(outputs.len(), 1);
        let expected_name = if host.is_windows() {
            format!("demo-{}.exe", host.triple)
        } else {
            format!("demo-{}", host.triple)
        };
        assert_eq!(outputs[0], project.join("dist").join(expected_name));
        let legacy_name = if host.is_windows() {
            "demo.exe"
        } else {
            "demo"
        };
        assert!(project.join("dist").join(legacy_name).is_file());

        let only_broken = base.replace(
            &format!("[{system}]\n"),
            &format!(
                "[{system}]\ntargets = [\"{}\"]\nskip-broken = true\n",
                foreign.triple
            ),
        );
        fs::write(project.join("ivaldi.toml"), only_broken)?;
        let outputs = build_command_with(&location, &project, Some(&uv))?;
        assert!(outputs.is_empty());
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn runs_uninstalls_and_applies_application_command() -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_root("runtime")?;
        let location = root.join("location");
        let home = root.join("home");
        write_runtime_config(&location, "false")?;
        let settings = runtime_settings_for(&location, &home, "Darwin")?;
        fs::create_dir_all(settings.app.join("dist"))?;
        fs::create_dir_all(settings.venv.join("bin"))?;
        fs::create_dir_all(settings.bin)?;
        fs::write(settings.app.join(".ivaldi-installed"), "app.whl")?;
        let uv = settings.uv.clone();
        fs::write(&uv, "#!/bin/sh\nexit 9\n")?;
        fs::set_permissions(&uv, fs::Permissions::from_mode(0o755))?;
        crate::settle_script();
        assert_eq!(run_command_for(&location, &home, "Darwin", &[])?, 9);
        assert_eq!(
            application_command_for(&location, &[], None, &home, "Darwin")?,
            9
        );
        assert!(application_command_for(
            &location,
            &["--uninstall".to_string(), "x".to_string()],
            None,
            &home,
            "Darwin"
        )
        .is_err());
        assert_eq!(
            application_command_for(
                &location,
                &["--uninstall".to_string()],
                None,
                &home,
                "Darwin"
            )?,
            0
        );
        assert!(!settings.app.exists());
        uninstall_command_for(&location, &home, "Darwin")?;

        if !is_admin() {
            write_runtime_config(&location, "\"install\"")?;
            assert_eq!(
                application_command_for(&location, &[], None, &home, "Darwin")?,
                1
            );
            write_runtime_config(&location, "\"run\"")?;
            let settings = runtime_settings_for(&location, &home, "Darwin")?;
            fs::create_dir_all(settings.app.join("dist"))?;
            fs::write(settings.app.join(".ivaldi-installed"), "app.whl")?;
            assert_eq!(
                application_command_for(&location, &[], None, &home, "Darwin")?,
                1
            );
        }
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn application_command_strict_detects_installed_tampering(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_root("strict-tamper")?;
        let location = root.join("location");
        let home = root.join("home");
        fs::create_dir_all(location.join("dist"))?;
        fs::write(
            location.join("dist/ivaldi.toml"),
            "[app]\nmode = \"proxy\"\nsecurity = \"runtime\"\nentrypoint = \"pkg:main\"\n[python]\nversion = \"3.14.5\"\n[uv]\nversion = \"0.12.3\"\n[darwin]\nlocation = \"cmd-strict\"\nalias = \"cmd\"\nadd_to_path = false\n[linux]\nlocation = \"cmd-strict\"\nalias = \"cmd\"\nadd_to_path = false\n[windows]\nlocation = \"cmd-strict\"\nalias = \"cmd\"\nadd_to_path = false\n",
        )?;
        fs::write(location.join("dist/.ivaldi-wheel"), "app.whl")?;
        fs::write(location.join("dist/app.whl"), b"wheel")?;
        security::write_dist_manifest(&location.join("dist"))?;

        let settings = runtime_settings_for(&location, &home, "Darwin")?;
        fs::create_dir_all(settings.app.join("dist"))?;
        fs::create_dir_all(settings.venv.join("bin"))?;
        fs::create_dir_all(settings.bin)?;
        crate::paths::copy_dir_recursive(&location.join("dist"), &settings.app.join("dist"))?;
        fs::write(settings.app.join(".ivaldi-installed"), "app.whl")?;
        let uv = settings.uv.clone();
        fs::write(&uv, "#!/bin/sh\nexit 7\n")?;
        fs::set_permissions(&uv, fs::Permissions::from_mode(0o755))?;
        crate::settle_script();
        fs::write(&settings.python, "")?;
        security::write_runtime_manifest(&settings.app)?;

        assert_eq!(
            application_command_for(&location, &[], None, &home, "Darwin")?,
            7
        );
        fs::write(settings.app.join("dist/app.whl"), b"tampered")?;
        assert!(application_command_for(&location, &[], None, &home, "Darwin").is_err());
        fs::write(settings.app.join("dist/app.whl"), b"wheel")?;
        fs::write(&settings.python, b"tampered runtime")?;
        assert!(application_command_for(&location, &[], None, &home, "Darwin").is_err());
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn public_commands_install_run_and_uninstall_with_environment_home(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let _guard = crate::run::ENV_TEST_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        use sha2::{Digest, Sha256};
        use std::io::{Read, Write};
        use std::net::TcpListener;

        let root = temp_root("public-runtime")?;
        let location = root.join("location");
        let home = root.join("home");
        fs::create_dir_all(location.join("dist"))?;
        let script = "if [ \"$1 $2\" = \"python find\" ]; then mkdir -p \"$UV_PYTHON_INSTALL_DIR/cpython-3.14.5/bin\"; touch \"$UV_PYTHON_INSTALL_DIR/cpython-3.14.5/bin/python\"; echo \"$UV_PYTHON_INSTALL_DIR/cpython-3.14.5/bin/python\"; fi\nexit 0";
        let mut archive = Vec::new();
        {
            let encoder =
                flate2::write::GzEncoder::new(&mut archive, flate2::Compression::default());
            let mut tar = tar::Builder::new(encoder);
            for name in ["uv", "uvx"] {
                let data = format!("#!/bin/sh\n{script}\n").into_bytes();
                let mut header = tar::Header::new_gnu();
                header.set_size(data.len() as u64);
                header.set_mode(0o755);
                header.set_cksum();
                tar.append_data(&mut header, format!("top/{name}"), data.as_slice())?;
            }
            tar.finish()?;
        }
        let digest = format!("{:x}", Sha256::digest(&archive));
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let address = listener.local_addr()?;
        let archive_clone = archive.clone();
        std::thread::spawn(move || {
            for _ in 0..4 {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut buffer = [0u8; 4096];
                let _ = stream.read(&mut buffer);
                let request = String::from_utf8_lossy(&buffer);
                let body = if request.contains(".sha256") {
                    digest.clone().into_bytes()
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
        fs::write(
            location.join("dist/ivaldi.toml"),
            format!(
                "[app]\nmode = \"proxy\"\nentrypoint = \"pkg:main\"\n[uv]\nversion = \"1.0\"\nrepo = \"http://{address}\"\n[python]\nversion = \"3.14.5\"\n[darwin]\nlocation = \"cmd-public\"\nalias = \"cmd\"\nadd_to_path = false\n[linux]\nlocation = \"cmd-public\"\nalias = \"cmd\"\nadd_to_path = false\n[windows]\nlocation = \"cmd-public\"\nalias = \"cmd\"\nadd_to_path = false\n"
            ),
        )?;
        fs::write(location.join("dist/demo-1.0-py3-none-any.whl"), b"wheel")?;
        fs::write(
            location.join("dist/.ivaldi-wheel"),
            "demo-1.0-py3-none-any.whl",
        )?;

        let system = crate::config::current_platform_name();
        let installed = install_command_for(&location, &home, system)?;
        assert!(installed.join(".ivaldi-installed").is_file());
        uninstall_command_for(&location, &home, system)?;
        assert!(!installed.exists());

        let old_home = std::env::var_os("HOME");
        std::env::set_var("HOME", &home);
        let outcome = (|| -> Result<(PathBuf, i32, bool), Box<dyn std::error::Error>> {
            let app = install_command(&location)?;
            let code = run_command(&location, &[])?;
            let marker = app.join(".ivaldi-installed").is_file();
            uninstall_command(&location)?;
            Ok((app, code, marker))
        })();
        match old_home {
            Some(value) => std::env::set_var("HOME", value),
            None => std::env::remove_var("HOME"),
        }
        let (app, code, marker) = outcome?;
        assert_eq!(code, 0);
        assert!(marker);
        assert!(!app.exists());
        fs::remove_dir_all(root).ok();
        Ok(())
    }
}

#[cfg(test)]
mod extra_command_tests {
    use super::*;

    fn root(name: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("ivaldi-extra-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root)?;
        Ok(root)
    }

    #[test]
    fn finds_uv_in_path_and_tools_and_extracts_config() -> Result<(), Box<dyn std::error::Error>> {
        let root = root("uv")?;
        let tools = root.join(".tools/1.0/bin");
        fs::create_dir_all(&tools)?;
        let uv = tools.join(format!("uv{}", crate::install::executable_suffix()));
        fs::write(&uv, "")?;
        let settings = serde_json::json!({"uv": {"version": "1.0"}});
        assert_eq!(find_uv_in(&settings, None, Some(&root))?, uv);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let path = root.join("path");
            fs::create_dir_all(&path)?;
            let path_uv = path.join("uv");
            // A PATH uv with the wrong version is skipped in favour of the configured cache.
            fs::write(&path_uv, "#!/bin/sh\necho \"uv 0.9.0\"\n")?;
            fs::set_permissions(&path_uv, fs::Permissions::from_mode(0o755))?;
            crate::settle_script();
            assert_eq!(
                find_uv_in(&settings, Some(path.as_os_str()), Some(&root))?,
                uv
            );
            // A PATH uv matching the configured version is used.
            fs::write(&path_uv, "#!/bin/sh\necho \"uv 1.0\"\n")?;
            fs::set_permissions(&path_uv, fs::Permissions::from_mode(0o755))?;
            crate::settle_script();
            assert_eq!(
                find_uv_in(&settings, Some(path.as_os_str()), None)?,
                path_uv
            );
        }
        assert!(find_uv_in(&settings, None, None).is_err());
        let project = root.join("project");
        fs::create_dir_all(&project)?;
        fs::write(project.join("pyproject.toml"), "[tool.ivaldi.app]\nentrypoint=\"pkg:main\"\n[tool.ivaldi.python]\nversion=\"3.14\"\n[tool.ivaldi.darwin]\nlocation=\"x\"\nalias=\"x\"\n[tool.ivaldi.linux]\nlocation=\"x\"\nalias=\"x\"\n[tool.ivaldi.windows]\nlocation=\"x\"\nalias=\"x\"\n")?;
        let config = find_config_file(&project)?;
        assert!(find_config_file(&project)? == config);
        let requirements = root.join("reqproj");
        fs::create_dir_all(&requirements)?;
        fs::write(requirements.join("requirements.txt"), "x")?;
        let stage = root.join("stage");
        collect_to_stage(&requirements, &stage, &[], &[])?;
        assert!(stage.join("requirements.txt").is_file());
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[test]
    fn reports_missing_runtime_and_admin_elevation() -> Result<(), Box<dyn std::error::Error>> {
        let root = root("missing")?;
        assert!(application_command(&root, &[], None).is_err());
        let location = root.join("location");
        fs::create_dir_all(location.join("dist"))?;
        fs::write(
            location.join("dist/ivaldi.toml"),
            "[app]\nmode = \"proxy\"\nentrypoint = \"pkg:main\"\n[python]\nversion = \"3.14\"\n[darwin]\nlocation = \"x\"\nalias = \"x\"\nadd_to_path = false\nadmin = \"install\"\n[linux]\nlocation = \"x\"\nalias = \"x\"\nadd_to_path = false\nadmin = \"install\"\n[windows]\nlocation = \"x\"\nalias = \"x\"\nadd_to_path = false\nadmin = \"install\"\n",
        )
        ?;
        let home = root.join("home");
        let uninstall_code = application_command_for(
            &location,
            &["--uninstall".to_string()],
            None,
            &home,
            "Darwin",
        )?;
        assert_eq!(uninstall_code, if is_admin() { 0 } else { 1 });
        let location2 = root.join("location2");
        fs::create_dir_all(location2.join("dist"))?;
        fs::write(
            location2.join("dist/ivaldi.toml"),
            "[app]\nmode = \"proxy\"\nentrypoint = \"pkg:main\"\n[python]\nversion = \"3.14\"\n[darwin]\nlocation = \"y\"\nalias = \"y\"\nadd_to_path = false\nadmin = false\n[linux]\nlocation = \"y\"\nalias = \"y\"\nadd_to_path = false\nadmin = false\n[windows]\nlocation = \"y\"\nalias = \"y\"\nadd_to_path = false\nadmin = false\n",
        )
        ?;
        assert!(application_command_for(&location2, &[], None, &home, "Darwin").is_err());
        fs::remove_dir_all(root).ok();
        Ok(())
    }
}

#[cfg(test)]
mod coverage_tests {
    use super::*;

    fn root(name: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
        let root =
            std::env::temp_dir().join(format!("ivaldi-command-cov-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root)?;
        Ok(root)
    }

    #[test]
    fn covers_host_lookup_icon_validation_and_directory_collection(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let root = root("misc")?;
        let missing = root.join("missing-host");
        let target = BuildTarget::current()?;
        std::env::set_var("IVALDI_LAUNCHER_HOST", &missing);
        assert!(find_launcher_host(&root, target).is_err());
        let host = root.join("host");
        fs::write(&host, b"HOST")?;
        std::env::set_var("IVALDI_LAUNCHER_HOST", &host);
        assert_eq!(find_launcher_host(&root, target)?, host);
        std::env::remove_var("IVALDI_LAUNCHER_HOST");

        let project = root.join("project");
        fs::create_dir_all(project.join("pkg/sub"))?;
        fs::write(project.join("pkg/sub/file.py"), "x")?;
        let stage = root.join("stage");
        collect_to_stage(
            &project,
            &stage,
            &["pkg".to_string(), "pkg/**/*".to_string()],
            &[],
        )?;
        assert!(stage.join("pkg/sub/file.py").is_file());

        let icon = project.join("icon.png");
        fs::write(&icon, "x")?;
        let settings = serde_json::json!({
            "app": {"version": "1.2.3"},
            "launcher": {"icon": "icon.png", "company_name": null}
        });
        assert!(validate_launcher_for(&settings, &project, cfg!(target_os = "windows")).is_ok());
        assert!(install_command_for(&root.join("missing"), &root, "Darwin").is_err());
        assert!(uninstall_command(&root.join("missing")).is_err());
        assert!(run_command(&root.join("missing"), &[]).is_err());
        assert!(build_command(&root.join("missing")).is_err());
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[test]
    fn covers_setting_arrays_project_names_config_fallback_and_validation(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let root = root("helpers-extra")?;
        let mixed = serde_json::json!({"uv": {"install_args": [1, "a", true, "b"]}});
        assert_eq!(
            setting_string_array(&mixed, "uv", "install_args"),
            vec!["a".to_string(), "b".to_string()]
        );

        let project = root.join("___");
        fs::create_dir_all(&project)?;
        let stage = root.join("stage");
        collect_to_stage(&project, &stage, &[], &[])?;
        let generated = fs::read_to_string(stage.join("pyproject.toml"))?;
        assert!(
            generated.contains("name = \"ivaldi-project\""),
            "{generated}"
        );

        let with_pyproject = root.join("with-pyproject");
        fs::create_dir_all(&with_pyproject)?;
        fs::write(
            with_pyproject.join("pyproject.toml"),
            "[project]\nname=\"x\"\n",
        )?;
        let stage2 = root.join("stage2");
        collect_to_stage(
            &with_pyproject,
            &stage2,
            &["pyproject.toml".to_string()],
            &[],
        )?;
        assert!(stage2.join("pyproject.toml").is_file());

        let generated_dir = root.join("generated");
        fs::create_dir_all(&generated_dir)?;
        fs::write(
            generated_dir.join("ivaldi.toml"),
            "# Generated from [tool.ivaldi] in pyproject.toml\n[app]\nentrypoint=\"pkg:main\"\n",
        )?;
        fs::write(
            generated_dir.join("pyproject.toml"),
            "[project]\nname=\"x\"\n",
        )?;
        assert_eq!(
            find_config_file(&generated_dir)?,
            generated_dir.join("ivaldi.toml")
        );

        let absolute_icon = root.join("absolute.png");
        fs::write(&absolute_icon, "x")?;
        let absolute_settings = serde_json::json!({
            "app": {"version": "1.2.3"},
            "launcher": {"icon": absolute_icon.to_string_lossy(), "company_name": null}
        });
        validate_launcher_for(&absolute_settings, &root, false)?;
        let missing_absolute = serde_json::json!({
            "app": {"version": "1.2.3"},
            "launcher": {"icon": root.join("missing.png").to_string_lossy()}
        });
        assert!(validate_launcher_for(&missing_absolute, &root, false).is_err());
        let windows_settings = serde_json::json!({
            "app": {"version": "1.2.beta"},
            "launcher": {"icon": null, "company_name": "Example"}
        });
        assert!(validate_launcher_for(&windows_settings, &root, true).is_err());
        let valid_windows = serde_json::json!({
            "app": {"version": "1.2.3"},
            "launcher": {"icon": null, "company_name": "Example"}
        });
        validate_launcher_for(&valid_windows, &root, true)?;
        assert_eq!(run_elevated_for(true), 1);
        assert_eq!(run_elevated_for(false), 1);
        fs::remove_dir_all(root).ok();
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod uv_fallback_tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;

    #[cfg(unix)]
    #[test]
    fn downloads_configured_uv_when_missing_from_path() -> Result<(), Box<dyn std::error::Error>> {
        use sha2::{Digest, Sha256};
        let root = std::env::temp_dir().join(format!("ivaldi-uv-fallback-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root)?;
        let mut archive = Vec::new();
        {
            let encoder =
                flate2::write::GzEncoder::new(&mut archive, flate2::Compression::default());
            let mut tar = tar::Builder::new(encoder);
            for name in ["uv", "uvx"] {
                let data = b"#!/bin/sh\nexit 0\n";
                let mut header = tar::Header::new_gnu();
                header.set_size(data.len() as u64);
                header.set_mode(0o755);
                header.set_cksum();
                tar.append_data(&mut header, format!("top/{name}"), &data[..])?;
            }
            tar.finish()?;
        }
        let digest = format!("{:x}", Sha256::digest(&archive));
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let archive_clone = archive.clone();
        std::thread::spawn(move || {
            for _ in 0..2 {
                let Ok((mut stream, _)) = listener.accept() else {
                    continue;
                };
                let mut buffer = [0u8; 4096];
                let _ = stream.read(&mut buffer);
                let request = String::from_utf8_lossy(&buffer);
                let body = if request.contains(".sha256") {
                    digest.clone().into_bytes()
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
        let settings =
            serde_json::json!({"uv": {"version": "1.0", "repo": format!("http://{addr}")}});
        let uv = find_uv_with(&settings, None, Some(&root))?;
        assert!(uv.is_file());
        assert!(uv.to_string_lossy().contains(".tools/1.0/bin"));
        let _ = find_uv(&settings, None);
        fs::remove_dir_all(root).ok();
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod security_build_tests {
    use super::*;
    use std::io::{Read, Write};
    use std::net::TcpListener;
    use std::os::unix::fs::PermissionsExt;

    fn temp_root(name: &str) -> Result<PathBuf, Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!(
            "ivaldi-security-build-{name}-{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&root);
        fs::create_dir_all(&root)?;
        Ok(root)
    }

    fn pin_host_target(config: &str) -> Result<String, Box<dyn std::error::Error>> {
        let target = BuildTarget::current()?;
        let system = current_platform_name().to_ascii_lowercase();
        Ok(config.replace(
            &format!("[{system}]\n"),
            &format!("[{system}]\ntargets = [\"{}\"]\n", target.triple),
        ))
    }

    fn host_dist(location: &Path) -> Result<PathBuf, Box<dyn std::error::Error>> {
        Ok(location.join("dist").join(BuildTarget::current()?.triple))
    }

    #[cfg(target_arch = "arm")]
    fn test_uv_arch() -> &'static str {
        "armv7"
    }

    #[cfg(target_arch = "powerpc64")]
    fn test_uv_arch() -> &'static str {
        "powerpc64le"
    }

    #[cfg(not(any(target_arch = "arm", target_arch = "powerpc64")))]
    fn test_uv_arch() -> &'static str {
        std::env::consts::ARCH
    }

    #[cfg(all(target_os = "linux", target_arch = "arm"))]
    fn test_uv_libcs() -> Vec<&'static str> {
        vec!["gnueabihf", "gnueabi"]
    }

    #[cfg(all(target_os = "linux", not(target_arch = "arm")))]
    fn test_uv_libcs() -> Vec<&'static str> {
        vec!["gnu", "musl"]
    }

    #[cfg(not(target_os = "linux"))]
    fn test_uv_libcs() -> Vec<&'static str> {
        vec!["none"]
    }

    #[cfg(target_os = "macos")]
    fn test_os() -> &'static str {
        "macos"
    }

    #[cfg(target_os = "windows")]
    fn test_os() -> &'static str {
        "windows"
    }

    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    fn test_os() -> &'static str {
        "linux"
    }

    /// Serves `body` for archive requests, `SHA256SUMS` for Python checksum lookups, and the
    /// digest for UV `*.sha256` requests.
    fn serve_artifacts(
        body: Vec<u8>,
        requests: usize,
    ) -> Result<String, Box<dyn std::error::Error>> {
        let digest = security::sha256_bytes(&body);
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        std::thread::spawn(move || {
            for _ in 0..requests {
                let Ok((mut stream, _)) = listener.accept() else {
                    break;
                };
                let mut buffer = [0u8; 8192];
                let _ = stream.read(&mut buffer);
                let request = String::from_utf8_lossy(&buffer);
                let first_line = request.lines().next().unwrap_or_default();
                let payload = if first_line.contains("SHA256SUMS") {
                    format!("{digest}  python.tar.gz\n").into_bytes()
                } else if first_line.contains(".sha256") {
                    digest.clone().into_bytes()
                } else {
                    body.clone()
                };
                let header = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload.len()
                );
                let _ = stream.write_all(header.as_bytes());
                let _ = stream.write_all(&payload);
            }
        });
        Ok(format!("http://{addr}"))
    }

    #[test]
    fn parses_security_tier_from_settings_json() -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(
            security_tier(&serde_json::json!({"app": {}}))?,
            Security::Default
        );
        assert_eq!(
            security_tier(&serde_json::json!({"app": {"security": "install"}}))?,
            Security::Install
        );
        assert_eq!(
            security_tier(&serde_json::json!({"app": {"security": "runtime"}}))?,
            Security::Runtime
        );
        assert!(security_tier(&serde_json::json!({"app": {"security": "paranoid"}})).is_err());
        Ok(())
    }

    #[test]
    fn formats_strict_requirement_specs_and_python_versions() {
        assert_eq!(strict_requirement_spec("demo.whl", &[]), "./demo.whl");
        assert_eq!(
            strict_requirement_spec("demo.whl", &["server".to_string(), "reports".to_string()]),
            "./demo.whl[server,reports]"
        );
        assert_eq!(
            python_version_for_compile("3.14.5"),
            Some("3.14.5".to_string())
        );
        assert_eq!(
            python_version_for_compile("v3.14"),
            Some("3.14".to_string())
        );
        assert_eq!(python_version_for_compile("3"), Some("3".to_string()));
        assert_eq!(python_version_for_compile(""), None);
    }

    #[test]
    fn secure_pins_checksums_without_embedding() -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_root("install")?;
        let dist = root.join("dist");
        fs::create_dir_all(&dist)?;
        let sha = "a".repeat(64);
        let download = security::PythonDownload {
            key: "cpython-3.14.5-macos-aarch64-none".to_string(),
            url: "https://example.test/python.tar.gz".to_string(),
        };
        write_security_pins(
            Security::Install,
            &dist,
            "https://example.test/uv.tar.gz",
            "uv.tar.gz",
            &sha,
            &download,
            &sha,
        )?;
        let manifest = security::SecurityManifest::load(&dist)?;
        assert_eq!(manifest.security, "install");
        let uv = manifest.uv.as_ref().ok_or("missing uv pin")?;
        assert_eq!(uv.sha256, sha);
        assert!(uv.embedded.is_none());
        let python = manifest.python.as_ref().ok_or("missing python pin")?;
        assert_eq!(python.sha256, sha);
        assert!(python.embedded.is_none());
        assert!(!dist.join(security::ARTIFACTS_DIR).exists());
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[test]
    fn strict_embeds_archives_and_writes_manifest() -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_root("runtime")?;
        let dist = root.join("dist");
        fs::create_dir_all(&dist)?;
        let base = serve_artifacts(b"ARTIFACT".to_vec(), 2)?;
        let sha = security::sha256_bytes(b"ARTIFACT");
        let download = security::PythonDownload {
            key: "cpython-3.14.5".to_string(),
            url: format!("{base}/python.tar.gz"),
        };
        write_security_pins(
            Security::Runtime,
            &dist,
            &format!("{base}/uv.tar.gz"),
            "uv.tar.gz",
            &sha,
            &download,
            &sha,
        )?;
        let manifest = security::SecurityManifest::load(&dist)?;
        assert_eq!(manifest.security, "runtime");
        let uv = manifest.uv.as_ref().ok_or("missing uv pin")?;
        assert_eq!(uv.embedded.as_deref(), Some("uv.tar.gz"));
        let python = manifest.python.as_ref().ok_or("missing python pin")?;
        assert_eq!(python.embedded.as_deref(), Some("python.tar.gz"));
        assert_eq!(
            fs::read(dist.join(security::ARTIFACTS_DIR).join("uv.tar.gz"))?,
            b"ARTIFACT"
        );
        assert_eq!(
            fs::read(dist.join(security::ARTIFACTS_DIR).join("python.tar.gz"))?,
            b"ARTIFACT"
        );
        let dist_manifest = security::write_dist_manifest(&dist)?;
        assert!(dist_manifest
            .files
            .contains_key(&format!("{}/uv.tar.gz", security::ARTIFACTS_DIR)));
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[test]
    fn strict_requirements_invokes_uv_pip_compile() -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_root("requirements")?;
        let dist = root.join("dist");
        fs::create_dir_all(&dist)?;
        let args_log = root.join("args.log");
        let input_log = root.join("input.log");
        let uv = root.join("uv");
        fs::write(
            &uv,
            format!(
                "#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\ncat \"$3\" > '{}'\nout=\"\"\nwhile [ $# -gt 0 ]; do if [ \"$1\" = \"-o\" ]; then out=\"$2\"; fi; shift; done\nprintf 'demo==1.0.0 --hash=sha256:%s\\n' '{}' > \"$out\"\nexit 0\n",
                args_log.display(),
                input_log.display(),
                "a".repeat(64)
            ),
        )?;
        fs::set_permissions(&uv, fs::Permissions::from_mode(0o755))?;
        crate::settle_script();
        write_strict_requirements(
            &uv,
            &dist,
            "demo-1.0.0-py3-none-any.whl",
            &["server".to_string()],
            true,
            Some("3.14"),
            BuildTarget::current()?,
        )?;
        let args = fs::read_to_string(&args_log)?;
        for expected in [
            "compile",
            "--generate-hashes",
            "--no-index",
            "--find-links",
            "--python-version",
            "3.14",
            "--no-config",
        ] {
            assert!(args.contains(expected), "missing argument {expected:?}");
        }
        assert!(!args.contains("--only-binary"), "{args}");
        assert_eq!(
            fs::read_to_string(&input_log)?,
            "./demo-1.0.0-py3-none-any.whl[server]\n"
        );
        assert!(dist.join(security::REQUIREMENTS_FILE).is_file());
        assert!(!dist.join(".ivaldi-requirements.in").exists());

        let foreign = BuildTarget::parse("windows", "x86_64-pc-windows-msvc")?;
        write_strict_requirements(
            &uv,
            &dist,
            "demo-1.0.0-py3-none-any.whl",
            &[],
            false,
            Some("3.14"),
            foreign,
        )?;
        let args = fs::read_to_string(&args_log)?;
        assert!(args.contains("--python-platform"), "{args}");
        assert!(args.contains("x86_64-pc-windows-msvc"), "{args}");

        let aarch64 = BuildTarget::parse("linux", "aarch64-unknown-linux-gnu")?;
        write_strict_requirements(
            &uv,
            &dist,
            "demo-1.0.0-py3-none-any.whl",
            &[],
            false,
            Some("3.14"),
            aarch64,
        )?;
        let args = fs::read_to_string(&args_log)?;
        assert!(args.contains("--python-platform"), "{args}");
        assert!(args.contains("aarch64-manylinux_2_28"), "{args}");

        let unsupported = BuildTarget::for_os("linux")
            .into_iter()
            .find(|target| !target.is_host() && target.uv_platform().is_none())
            .ok_or("expected a target uv cannot describe")?;
        write_strict_requirements(
            &uv,
            &dist,
            "demo-1.0.0-py3-none-any.whl",
            &[],
            false,
            Some("3.14"),
            unsupported,
        )?;
        let args = fs::read_to_string(&args_log)?;
        assert!(args.contains("--universal"), "{args}");
        assert!(!args.contains("--python-platform"), "{args}");

        let failing = root.join("uv-fail");
        fs::write(&failing, "#!/bin/sh\nexit 3\n")?;
        fs::set_permissions(&failing, fs::Permissions::from_mode(0o755))?;
        crate::settle_script();
        let generic = write_strict_requirements(
            &failing,
            &dist,
            "demo.whl",
            &[],
            false,
            None,
            BuildTarget::current()?,
        )
        .err()
        .ok_or("expected compile failure")?
        .to_string();
        assert!(
            generic.contains("could not generate hash-pinned requirements"),
            "{generic}"
        );
        assert!(!dist.join(".ivaldi-requirements.in").exists());
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[test]
    fn secure_build_pins_without_embedding() -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_root("secure-build")?;
        let project = root.join("project");
        let location = root.join("location");
        fs::create_dir_all(project.join("pkg"))?;
        fs::write(project.join("pkg/__init__.py"), "x")?;
        fs::write(
            project.join("pyproject.toml"),
            "[build-system]\nrequires=[\"setuptools\"]\nbuild-backend=\"setuptools.build_meta\"\n[project]\nname=\"demo\"\nversion=\"1.0.0\"\n",
        )?;
        fs::write(
            project.join("ivaldi.toml"),
            pin_host_target("[app]\nmode = \"proxy\"\nentrypoint = \"pkg:main\"\nsecurity = \"install\"\ninclude = [\"pkg/**/*\"]\n[uv]\nversion = \"0.12.3\"\n[python]\nversion = \"3.14.5\"\n[darwin]\nlocation = \"demo\"\nalias = \"demo\"\nadd_to_path = false\n[linux]\nlocation = \"demo\"\nalias = \"demo\"\nadd_to_path = false\n[windows]\nlocation = \"demo\"\nalias = \"demo\"\nadd_to_path = false\n")?,
        )?;
        let host = location.join("_bin/ivaldi-launcher");
        fs::create_dir_all(host.parent().ok_or("missing parent")?)?;
        fs::write(&host, b"HOST")?;

        let valid_wheel = root.join("valid.whl");
        let mut archive = zip::ZipWriter::new(fs::File::create(&valid_wheel)?);
        archive.start_file("pkg/__init__.py", zip::write::SimpleFileOptions::default())?;
        archive.write_all(b"x")?;
        archive.finish()?;

        // Only the UV checksum sidecar and Python SHA256SUMS are fetched for secure.
        let base = serve_artifacts(b"ARTIFACT".to_vec(), 2)?;

        let os = test_os();
        let libcs = test_uv_libcs();
        let entries: Vec<serde_json::Value> = libcs
            .iter()
            .map(|libc| {
                serde_json::json!({
                    "version": "3.14.5",
                    "os": os,
                    "arch": test_uv_arch(),
                    "libc": libc,
                    "implementation": "cpython",
                    "variant": "default",
                    "key": "cpython-3.14.5",
                    "url": format!("{base}/python.tar.gz"),
                })
            })
            .collect();
        let python_file = root.join("python.json");
        fs::write(&python_file, serde_json::to_string(&entries)?)?;

        let uv = root.join("uv");
        fs::write(
            &uv,
            format!(
                "#!/bin/sh\ncase \"$1\" in\n  --version)\n    echo \"uv 0.12.3\"\n    ;;\n  build)\n    while [ $# -gt 0 ]; do if [ \"$1\" = \"--out-dir\" ]; then out=\"$2\"; fi; shift; done\n    cp '{}' \"$out/demo-1.0.0-py3-none-any.whl\"\n    ;;\n  python)\n    cat '{}'\n    ;;\nesac\nexit 0\n",
                valid_wheel.display(),
                python_file.display(),
            ),
        )?;
        fs::set_permissions(&uv, fs::Permissions::from_mode(0o755))?;
        crate::settle_script();

        let outputs = build_command_with(&location, &project, Some(&uv))?;
        assert_eq!(outputs.len(), 1);
        assert!(outputs[0].is_file());
        let dist = host_dist(&location)?;
        let manifest = security::SecurityManifest::load(&dist)?;
        assert_eq!(manifest.security, "install");
        let uv_pin = manifest.uv.as_ref().ok_or("missing uv pin")?;
        assert!(uv_pin.embedded.is_none());
        let python_pin = manifest.python.as_ref().ok_or("missing python pin")?;
        assert!(python_pin.embedded.is_none());
        assert!(!dist.join(security::ARTIFACTS_DIR).exists());
        assert!(!dist.join(security::REQUIREMENTS_FILE).exists());
        assert!(!dist.join(security::DIST_MANIFEST).exists());
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[test]
    fn strict_build_pins_embeds_and_generates_requirements(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_root("strict-build")?;
        let project = root.join("project");
        let location = root.join("location");
        fs::create_dir_all(project.join("pkg"))?;
        fs::write(project.join("pkg/__init__.py"), "x")?;
        fs::write(
            project.join("pyproject.toml"),
            "[build-system]\nrequires=[\"setuptools\"]\nbuild-backend=\"setuptools.build_meta\"\n[project]\nname=\"demo\"\nversion=\"1.0.0\"\n",
        )?;
        fs::write(
            project.join("ivaldi.toml"),
            pin_host_target("[app]\nmode = \"proxy\"\nentrypoint = \"pkg:main\"\nsecurity = \"runtime\"\ninclude = [\"pkg/**/*\"]\n[app.build]\ninclude_wheels = true\nall_extras = true\n[uv]\nversion = \"0.12.3\"\n[python]\nversion = \"3.14.5\"\n[darwin]\nlocation = \"demo\"\nalias = \"demo\"\nadd_to_path = false\n[linux]\nlocation = \"demo\"\nalias = \"demo\"\nadd_to_path = false\n[windows]\nlocation = \"demo\"\nalias = \"demo\"\nadd_to_path = false\n")?,
        )?;
        let host = location.join("_bin/ivaldi-launcher");
        fs::create_dir_all(host.parent().ok_or("missing parent")?)?;
        fs::write(&host, b"HOST")?;

        let valid_wheel = root.join("valid.whl");
        let mut archive = zip::ZipWriter::new(fs::File::create(&valid_wheel)?);
        archive.start_file("pkg/__init__.py", zip::write::SimpleFileOptions::default())?;
        archive.write_all(b"x")?;
        archive.start_file(
            "demo-1.0.0.dist-info/METADATA",
            zip::write::SimpleFileOptions::default(),
        )?;
        archive.write_all(b"Metadata-Version: 2.5\nProvides-Extra: reports\n")?;
        archive.finish()?;

        let base = serve_artifacts(b"ARTIFACT".to_vec(), 6)?;
        let sha = security::sha256_bytes(b"ARTIFACT");

        let os = test_os();
        let libcs = test_uv_libcs();
        let entries: Vec<serde_json::Value> = libcs
            .iter()
            .map(|libc| {
                serde_json::json!({
                    "version": "3.14.5",
                    "os": os,
                    "arch": test_uv_arch(),
                    "libc": libc,
                    "implementation": "cpython",
                    "variant": "default",
                    "key": "cpython-3.14.5",
                    "url": format!("{base}/python.tar.gz"),
                })
            })
            .collect();
        let python_file = root.join("python.json");
        fs::write(&python_file, serde_json::to_string(&entries)?)?;

        let uv = root.join("uv");
        fs::write(
            &uv,
            format!(
                "#!/bin/sh\ncase \"$1\" in\n  --version)\n    echo \"uv 0.12.3\"\n    ;;\n  build)\n    while [ $# -gt 0 ]; do if [ \"$1\" = \"--out-dir\" ]; then out=\"$2\"; fi; shift; done\n    cp '{}' \"$out/demo-1.0.0-py3-none-any.whl\"\n    ;;\n  python)\n    cat '{}'\n    ;;\n  pip)\n    out=\"\"\n    while [ $# -gt 0 ]; do if [ \"$1\" = \"-o\" ]; then out=\"$2\"; fi; shift; done\n    printf 'demo==1.0.0 --hash=sha256:%s\\n' '{}' > \"$out\"\n    ;;\nesac\nexit 0\n",
                valid_wheel.display(),
                python_file.display(),
                sha
            ),
        )?;
        fs::set_permissions(&uv, fs::Permissions::from_mode(0o755))?;
        crate::settle_script();

        let outputs = build_command_with(&location, &project, Some(&uv))?;
        assert_eq!(outputs.len(), 1);
        assert!(outputs[0].is_file());
        let dist = host_dist(&location)?;
        let manifest = security::SecurityManifest::load(&dist)?;
        assert_eq!(manifest.security, "runtime");
        let release = crate::install::resolve_release()?;
        let uv_pin = manifest.uv.as_ref().ok_or("missing uv pin")?;
        assert_eq!(uv_pin.release, release);
        assert_eq!(uv_pin.embedded.as_deref(), Some(release.as_str()));
        let python_pin = manifest.python.as_ref().ok_or("missing python pin")?;
        assert_eq!(python_pin.embedded.as_deref(), Some("python.tar.gz"));
        assert!(dist.join(security::REQUIREMENTS_FILE).is_file());
        assert!(dist.join(security::DIST_MANIFEST).is_file());
        assert!(!dist.join(".ivaldi-requirements.in").exists());
        assert!(dist.join(security::ARTIFACTS_DIR).join(&release).is_file());
        assert!(dist
            .join(security::ARTIFACTS_DIR)
            .join("python.tar.gz")
            .is_file());
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[test]
    fn write_strict_requirements_reports_write_spawn_and_output_errors(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_root("req-errors")?;
        let dist = root.join("dist");
        fs::create_dir_all(&dist)?;
        let target = BuildTarget::current()?;
        assert!(write_strict_requirements(
            Path::new("/nonexistent-uv"),
            &root.join("missing-dist"),
            "demo.whl",
            &[],
            false,
            None,
            target,
        )
        .is_err());
        assert!(write_strict_requirements(
            &root.join("missing-uv"),
            &dist,
            "demo.whl",
            &[],
            false,
            None,
            target,
        )
        .is_err());
        let noisy = root.join("uv-noisy");
        fs::write(
            &noisy,
            "#!/bin/sh\necho standard-out\necho standard-err >&2\nexit 2\n",
        )?;
        fs::set_permissions(&noisy, fs::Permissions::from_mode(0o755))?;
        crate::settle_script();
        let error = write_strict_requirements(&noisy, &dist, "demo.whl", &[], false, None, target)
            .err()
            .ok_or("expected compile failure")?
            .to_string();
        assert!(error.contains("could not generate hash-pinned requirements"));
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[test]
    fn prepare_security_reports_invalid_wheel_and_missing_python(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_root("prepare-errors")?;
        let dist = root.join("dist");
        fs::create_dir_all(&dist)?;
        let wheel = root.join("demo.whl");
        fs::write(&wheel, b"wheel")?;
        let settings = serde_json::json!({
            "app": {"build": {}},
            "uv": {"version": "1.0"},
            "python": {}
        });
        let target = BuildTarget::current()?;
        assert!(prepare_security(
            &settings,
            Security::Install,
            Path::new("/missing-uv"),
            &root,
            &dist,
            Path::new("/"),
            target
        )
        .is_err());

        let base = serve_artifacts(b"ARTIFACT".to_vec(), 1)?;
        let settings = serde_json::json!({
            "app": {"build": {}},
            "uv": {"version": "1.0", "repo": base},
            "python": {}
        });
        let error = prepare_security(
            &settings,
            Security::Install,
            Path::new("/missing-uv"),
            &root,
            &dist,
            &wheel,
            target,
        )
        .err()
        .ok_or("expected missing python.version error")?
        .to_string();
        assert!(error.contains("requires python.version"), "{error}");
        fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[test]
    fn configured_uv_uses_cached_or_downloads_configured_version(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let root = temp_root("configured-uv")?;
        let location = root.join("location");
        let wrong = root.join("wrong-uv");
        fs::write(&wrong, "#!/bin/sh\necho \"uv 0.9.0\"\n")?;
        fs::set_permissions(&wrong, fs::Permissions::from_mode(0o755))?;
        crate::settle_script();
        let settings = serde_json::json!({"uv": {"version": "1.0"}});
        let cached = location.join(".tools/1.0/bin/uv");
        fs::create_dir_all(cached.parent().ok_or("missing parent")?)?;
        fs::write(&cached, b"cached")?;
        assert_eq!(configured_uv(&settings, &wrong, &location)?, cached);
        fs::remove_file(&cached)?;

        let mut archive = Vec::new();
        {
            let encoder =
                flate2::write::GzEncoder::new(&mut archive, flate2::Compression::default());
            let mut tar = tar::Builder::new(encoder);
            for name in ["uv", "uvx"] {
                let data = b"#!/bin/sh\nexit 0\n";
                let mut header = tar::Header::new_gnu();
                header.set_size(data.len() as u64);
                header.set_mode(0o755);
                header.set_cksum();
                tar.append_data(&mut header, format!("top/{name}"), &data[..])?;
            }
            tar.finish()?;
        }
        let base = serve_artifacts(archive, 2)?;
        let settings = serde_json::json!({"uv": {"version": "1.0", "repo": base}});
        let downloaded = configured_uv(&settings, &wrong, &location)?;
        assert!(downloaded.is_file());
        assert!(downloaded.to_string_lossy().contains(".tools/1.0/bin"));
        fs::remove_dir_all(root).ok();
        Ok(())
    }
}
