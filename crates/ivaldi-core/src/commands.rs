use anyhow::{anyhow, bail, Context, Result};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use crate::assemble::assemble_launcher;
use crate::build::{
    build_project_wheel, dependency_wheel_command, get_executable_name, prepare_build,
    wheel_requirement,
};
use crate::collect::collect_relative_paths;
use crate::config::{current_platform_name, load_config, validate_location, AdminMode};
use crate::install::{install_uv_into, install_with_ownership, is_installed, uninstall};
use crate::metadata::{parse_windows_version, LauncherMetadata};
use crate::run::run_proxy;
use crate::settings::{extract_pyproject_config_json, parse_settings_json};
use crate::version::resolve_project_version;

const SCHEMA_URL: &str = "https://raw.githubusercontent.com/FionnT/Ivaldi/main/ivaldi.schema.json";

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
    let version = settings_json["uv"]["version"].as_str().unwrap_or("latest");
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

fn find_uv_in(
    settings_json: &serde_json::Value,
    path_env: Option<&std::ffi::OsStr>,
    tools_root: Option<&Path>,
) -> Result<PathBuf> {
    if let Some(path) = path_env {
        let name = if cfg!(target_os = "windows") {
            "uv.exe"
        } else {
            "uv"
        };
        for directory in std::env::split_paths(&path) {
            let candidate = directory.join(name);
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }
    let version = settings_json["uv"]["version"].as_str().unwrap_or("latest");
    if let Some(root) = tools_root {
        let directory = root.join(".tools").join(version).join("bin");
        let name = if cfg!(target_os = "windows") {
            "uv.exe"
        } else {
            "uv"
        };
        let candidate = directory.join(name);
        if candidate.is_file() {
            return Ok(candidate);
        }
    }
    bail!("Could not find uv on PATH; install uv or configure Ivaldi build tools")
}

fn validate_launcher(settings_json: &serde_json::Value, project: &Path) -> Result<()> {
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
    if cfg!(target_os = "windows") && launcher["company_name"].as_str().is_some() {
        settings_json["app"]["version"]
            .as_str()
            .map(parse_windows_version)
            .transpose()?;
    }
    Ok(())
}

fn find_launcher_host(location: &Path) -> Result<PathBuf> {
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
    let name = if cfg!(target_os = "windows") {
        "ivaldi-launcher.exe"
    } else {
        "ivaldi-launcher"
    };
    let candidates = [
        location.join("_bin").join(name),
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
    bail!("Could not find the Ivaldi launcher host. Build it with `cargo build --release` or install a packaged Ivaldi wheel.")
}

pub fn build_command(location: &Path) -> Result<PathBuf> {
    let cwd = std::env::current_dir()?;
    build_command_with(location, &cwd, None)
}

struct BuildStage {
    path: PathBuf,
}

impl BuildStage {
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

fn build_command_with(location: &Path, cwd: &Path, uv_override: Option<&Path>) -> Result<PathBuf> {
    let config_file = find_config_file(cwd)?;
    let project = config_file
        .parent()
        .ok_or_else(|| anyhow!("invalid config path"))?
        .to_path_buf();
    let settings_json: serde_json::Value = serde_json::from_str(&parse_settings_json(
        &config_file,
        &current_platform_name().to_ascii_lowercase(),
    )?)?;
    validate_launcher(&settings_json, &project)?;
    let output_dir = project.join("dist");
    let dist = location.join("dist");
    let stage = BuildStage::create();
    fs::create_dir_all(&dist)?;
    prepare_build(&project, stage.path(), &dist)?;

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

    let uv = match uv_override {
        Some(path) => path.to_path_buf(),
        None => find_uv(&settings_json, Some(location))?,
    };
    let wheel_name = build_project_wheel(&uv, stage.path(), &dist)?;
    let wheel = dist.join(&wheel_name);
    let include_wheels = settings_json["app"]["build"]["include_wheels"]
        .as_bool()
        .unwrap_or(false);
    let all_extras = settings_json["app"]["build"]["all_extras"]
        .as_bool()
        .unwrap_or(false);
    if include_wheels {
        let requirement = wheel_requirement(&wheel, all_extras)?;
        let uv_build_args: Vec<String> = settings_json["uv"]["build_args"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|value| value.as_str().map(str::to_string))
            .collect();
        let uvx_build_args: Vec<String> = settings_json["uvx"]["build_args"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|value| value.as_str().map(str::to_string))
            .collect();
        let command = dependency_wheel_command(
            &uv.to_string_lossy(),
            &uv_build_args,
            &uvx_build_args,
            &requirement,
            &dist.to_string_lossy(),
        );
        let status = Command::new(&command[0])
            .args(&command[1..])
            .current_dir(&project)
            .status()
            .context("could not collect dependency wheels")?;
        if !status.success() {
            bail!(
                "Dependency wheel collection failed - exited with code {:?}",
                status.code().unwrap_or(1)
            );
        }
    }

    let host = find_launcher_host(location)?;
    let platform = &settings_json["platform"];
    let alias = platform["alias"].as_str();
    let name = platform["name"].as_str();
    let project_name = project
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or("app");
    let executable_name =
        get_executable_name(alias, name, project_name, cfg!(target_os = "windows"));
    let app_version = settings_json["app"]["version"].as_str().unwrap_or("0.0.1");
    let version = resolve_project_version(&project, &dist, app_version)?.0;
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
    let metadata = LauncherMetadata {
        company_name: launcher["company_name"].as_str().map(str::to_string),
        product_name: launcher["product_name"].as_str().map(str::to_string),
        file_description: launcher["file_description"].as_str().map(str::to_string),
        icon,
        version: Some(version),
    };
    let metadata_json = serde_json::to_string(&metadata)?;
    let output = output_dir.join(executable_name);
    assemble_launcher(&host, &dist, &output, Some(&metadata_json))?;
    Ok(output)
}

fn runtime_settings(location: &Path) -> Result<crate::paths::Settings> {
    let system = current_platform_name();
    let home = crate::paths::home_dir();
    runtime_settings_for(location, &home, system)
}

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

pub fn install_command(location: &Path) -> Result<PathBuf> {
    let mut settings = runtime_settings(location)?;
    let bundled = location.join("dist");
    install_with_ownership(&mut settings, &bundled, None)?;
    Ok(settings.app)
}

pub fn uninstall_command(location: &Path) -> Result<()> {
    let settings = runtime_settings(location)?;
    uninstall(&settings)
}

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

fn run_elevated() -> i32 {
    if cfg!(target_os = "windows") {
        eprintln!("Administrator privileges are required; rerun this command as an Administrator");
    } else {
        eprintln!("Sudo privileges are required; rerun this command with sudo");
    }
    1
}

pub fn application_command(
    location: &Path,
    args: &[String],
    executable: Option<&Path>,
) -> Result<i32> {
    let system = current_platform_name();
    let home = crate::paths::home_dir();
    application_command_for(location, args, executable, &home, system)
}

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
        assert!(validate_launcher(&settings, &project).is_ok());
        let missing_icon = serde_json::json!({"app": {}, "launcher": {"icon": "missing.png"}});
        assert!(validate_launcher(&missing_icon, &project).is_err());

        let location = root.join("location");
        fs::create_dir_all(location.join("dist"))?;
        let config = location.join("dist/ivaldi.toml");
        fs::write(
            &config,
            "mode = \"proxy\"\n[app]\nentrypoint = \"pkg:main\"\n[python]\nversion = \"3.14.5\"\n[darwin]\nlocation = \"example.app\"\nalias = \"example\"\n[linux]\nlocation = \"example\"\nalias = \"example\"\n[windows]\nlocation = \"Example\"\nalias = \"example\"\n",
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

    fn write_runtime_config(
        location: &Path,
        admin: &str,
    ) -> Result<(), Box<dyn std::error::Error>> {
        fs::create_dir_all(location.join("dist"))?;
        fs::write(
            location.join("dist/ivaldi.toml"),
            format!(
                "mode = \"proxy\"\n[app]\nentrypoint = \"pkg:main\"\n[python]\nversion = \"3.14.5\"\n[uv]\nversion = \"0.12.3\"\n[darwin]\nlocation = \"cmd-test\"\nalias = \"cmd\"\nadd_to_path = false\nadmin = {admin}\n[linux]\nlocation = \"cmd-test\"\nalias = \"cmd\"\nadd_to_path = false\nadmin = {admin}\n[windows]\nlocation = \"cmd-test\"\nalias = \"cmd\"\nadd_to_path = false\nadmin = {admin}\n"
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
            "mode = \"proxy\"\n[app]\nentrypoint = \"pkg:main\"\ninclude = [\"pkg/**/*\"]\n[app.build]\ninclude_wheels = true\n[launcher]\nicon = \"icon.png\"\n[uv]\nversion = \"0.12.3\"\n[python]\nversion = \"3.14.5\"\n[darwin]\nlocation = \"demo\"\nalias = \"demo\"\nadd_to_path = false\n[linux]\nlocation = \"demo\"\nalias = \"demo\"\nadd_to_path = false\n[windows]\nlocation = \"demo\"\nalias = \"demo\"\nadd_to_path = false\n",
        )
        ?;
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
        let output = build_command_with(&location, &project, Some(&uv))?;
        assert!(output.is_file());
        assert!(output.to_string_lossy().ends_with("demo"));
        assert!(!location.join("stage").exists());
        assert!(location.join("dist/dep-1.0-py3-none-any.whl").is_file());
        fs::write(
            &uv,
            format!(
                "#!/bin/sh\nif [ \"$1\" = \"build\" ]; then\n  while [ $# -gt 0 ]; do if [ \"$1\" = \"--out-dir\" ]; then out=\"$2\"; fi; shift; done\n  cp '{}' \"$out/demo-1.0.0-py3-none-any.whl\"\n  exit 0\nfi\nexit 1\n",
                valid_wheel.display()
            ),
        )?;
        fs::set_permissions(&uv, fs::Permissions::from_mode(0o755))?;
        assert!(build_command_with(&location, &project, Some(&uv)).is_err());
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
        let uv = tools.join(if cfg!(target_os = "windows") {
            "uv.exe"
        } else {
            "uv"
        });
        fs::write(&uv, "")?;
        let settings = serde_json::json!({"uv": {"version": "1.0"}});
        assert_eq!(find_uv_in(&settings, None, Some(&root))?, uv);
        let path = root.join("path");
        fs::create_dir_all(&path)?;
        let path_uv = path.join(if cfg!(target_os = "windows") {
            "uv.exe"
        } else {
            "uv"
        });
        fs::write(&path_uv, "")?;
        assert_eq!(
            find_uv_in(&settings, Some(path.as_os_str()), None)?,
            path_uv
        );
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
            "mode = \"proxy\"\n[app]\nentrypoint = \"pkg:main\"\n[python]\nversion = \"3.14\"\n[darwin]\nlocation = \"x\"\nalias = \"x\"\nadd_to_path = false\nadmin = \"install\"\n[linux]\nlocation = \"x\"\nalias = \"x\"\nadd_to_path = false\nadmin = \"install\"\n[windows]\nlocation = \"x\"\nalias = \"x\"\nadd_to_path = false\nadmin = \"install\"\n",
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
            "mode = \"proxy\"\n[app]\nentrypoint = \"pkg:main\"\n[python]\nversion = \"3.14\"\n[darwin]\nlocation = \"y\"\nalias = \"y\"\nadd_to_path = false\nadmin = false\n[linux]\nlocation = \"y\"\nalias = \"y\"\nadd_to_path = false\nadmin = false\n[windows]\nlocation = \"y\"\nalias = \"y\"\nadd_to_path = false\nadmin = false\n",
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
        std::env::set_var("IVALDI_LAUNCHER_HOST", &missing);
        assert!(find_launcher_host(&root).is_err());
        let host = root.join("host");
        fs::write(&host, b"HOST")?;
        std::env::set_var("IVALDI_LAUNCHER_HOST", &host);
        assert_eq!(find_launcher_host(&root)?, host);
        std::env::remove_var("IVALDI_LAUNCHER_HOST");
        assert!(find_launcher_host(&root).is_err());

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
        assert!(validate_launcher(&settings, &project).is_ok());
        assert!(install_command_for(&root.join("missing"), &root, "Darwin").is_err());
        assert!(uninstall_command(&root.join("missing")).is_err());
        assert!(run_command(&root.join("missing"), &[]).is_err());
        assert!(build_command(&root.join("missing")).is_err());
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
