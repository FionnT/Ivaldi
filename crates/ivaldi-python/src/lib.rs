use anyhow::Result;
use pyo3::exceptions::{PyRuntimeError, PySystemExit, PyValueError};
use pyo3::prelude::*;
use pyo3::types::PyDict;
use std::path::Path;

use ivaldi_core::assemble::assemble_launcher as core_assemble_launcher;
use ivaldi_core::build::{
    build_project_wheel as core_build_project_wheel,
    dependency_wheel_command as core_dependency_wheel_command,
    get_configured_extras as core_get_configured_extras,
    get_executable_name as core_get_executable_name, prepare_build as core_prepare_build,
    wheel_requirement as core_wheel_requirement,
};
use ivaldi_core::collect::collect_relative_paths;
use ivaldi_core::commands::{application_command, build_command, install_command, run_command};
use ivaldi_core::config::{load_config, validate_location as core_validate_location, AdminMode};
use ivaldi_core::install::{
    install_all as core_install_all, is_installed as core_is_installed, uninstall as core_uninstall,
};
use ivaldi_core::paths::set_platform_home;
use ivaldi_core::settings::{
    check_application_location, extract_pyproject_config_json,
    format_toml_key as core_format_toml_key, format_toml_value as core_format_toml_value,
    is_installed_paths, parse_settings_json, platform_directories, write_ivaldi_config_json,
};
use ivaldi_core::version::resolve_project_version;

/// Converts a core error into a Python `ValueError` carrying its message.
fn to_py_error(error: impl std::fmt::Display) -> PyErr {
    PyValueError::new_err(error.to_string())
}

/// Maps an [`AdminMode`] to the lowercase name exposed to Python (`"false"`, `"true"`, ...).
fn admin_name(admin: AdminMode) -> &'static str {
    match admin {
        AdminMode::False => "false",
        AdminMode::True => "true",
        AdminMode::Install => "install",
        AdminMode::Run => "run",
    }
}

/// Assembles a launcher executable at `output` from the `host` binary and `dist` payload.
///
/// Raises `ValueError` when the host file or payload directory is missing.
#[pyfunction]
fn assemble_launcher(
    host: &str,
    dist: &str,
    output: &str,
    metadata_json: Option<&str>,
) -> PyResult<()> {
    core_assemble_launcher(
        Path::new(host),
        Path::new(dist),
        Path::new(output),
        metadata_json,
    )
    .map_err(to_py_error)
}

/// Validates a `platform.location` value, raising `ValueError` unless it is a safe relative path.
#[pyfunction]
fn validate_location(location: &str) -> PyResult<()> {
    core_validate_location(location).map_err(to_py_error)
}

/// Loads the `ivaldi.toml` at `path` and returns its settings as a Python dict.
#[pyfunction]
fn load_config_dict(py: Python<'_>, path: &str) -> PyResult<Py<PyDict>> {
    let config = load_config(Path::new(path)).map_err(to_py_error)?;
    let result = PyDict::new(py);
    result.set_item(
        "mode",
        match config.mode {
            ivaldi_core::config::Mode::Proxy => "proxy",
            ivaldi_core::config::Mode::Executor => "executor",
        },
    )?;
    result.set_item("security", config.security.as_str())?;
    result.set_item("entrypoint", &config.app.entrypoint)?;
    result.set_item("app_version", &config.app.version)?;
    result.set_item("include_wheels", config.app.include_wheels)?;
    result.set_item("all_extras", config.app.all_extras)?;
    result.set_item("python_version", &config.python.version)?;
    result.set_item("python_install_args", &config.python.install_args)?;
    result.set_item("uv_version", &config.uv.version)?;
    result.set_item("uv_repo", &config.uv.repo)?;
    result.set_item("uv_install_args", &config.uv.install_args)?;
    result.set_item("platform_name", &config.platform.name)?;
    result.set_item("platform_location", &config.platform.location)?;
    result.set_item("platform_alias", &config.platform.alias)?;
    result.set_item("platform_add_to_path", config.platform.add_to_path)?;
    result.set_item("platform_admin", admin_name(config.platform.admin))?;
    Ok(result.unbind())
}

/// Resolves the platform install directories for the config at `config_path` as a Python dict.
#[pyfunction]
fn platform_paths(py: Python<'_>, config_path: &str) -> PyResult<Py<PyDict>> {
    let config = load_config(Path::new(config_path)).map_err(to_py_error)?;
    let settings = set_platform_home(config).map_err(to_py_error)?;
    let result = PyDict::new(py);
    result.set_item("app", settings.app.to_string_lossy().into_owned())?;
    result.set_item("exec", settings.exec.to_string_lossy().into_owned())?;
    result.set_item("bin", settings.bin.to_string_lossy().into_owned())?;
    result.set_item("venv", settings.venv.to_string_lossy().into_owned())?;
    result.set_item("uv_cache", settings.uv_cache.to_string_lossy().into_owned())?;
    result.set_item("dist", settings.dist.to_string_lossy().into_owned())?;
    result.set_item("uv", settings.uv.to_string_lossy().into_owned())?;
    result.set_item("uvx", settings.uvx.to_string_lossy().into_owned())?;
    result.set_item("python", settings.python.to_string_lossy().into_owned())?;
    Ok(result.unbind())
}

/// Reports whether the runtime is already installed for the config at `config_path`.
///
/// `bundled_dist` overrides the dist directory used for the install-marker comparison.
#[pyfunction]
fn is_installed(config_path: &str, bundled_dist: &str) -> PyResult<bool> {
    let config = load_config(Path::new(config_path)).map_err(to_py_error)?;
    let mut settings = set_platform_home(config).map_err(to_py_error)?;
    settings.dist = Path::new(bundled_dist).to_path_buf();
    Ok(core_is_installed(&settings))
}

/// Installs the bundled runtime, using `executable` as the launcher path when provided.
#[pyfunction]
fn install_runtime(
    config_path: &str,
    bundled_dist: &str,
    executable: Option<&str>,
) -> PyResult<()> {
    let config = load_config(Path::new(config_path)).map_err(to_py_error)?;
    let mut settings = set_platform_home(config).map_err(to_py_error)?;
    core_install_all(
        &mut settings,
        Path::new(bundled_dist),
        executable.map(Path::new),
    )
    .map_err(to_py_error)
}

/// Removes the installed runtime for the config at `config_path`.
#[pyfunction]
fn uninstall(config_path: &str) -> PyResult<()> {
    let config = load_config(Path::new(config_path)).map_err(to_py_error)?;
    let settings = set_platform_home(config).map_err(to_py_error)?;
    core_uninstall(&settings).map_err(to_py_error)
}

/// Resolves the project version, returning `(version, used_fallback)`.
///
/// The flag is `true` when no version could be found and `fallback` was used.
#[pyfunction]
fn project_version(project: &str, dist: &str, fallback: &str) -> PyResult<(String, bool)> {
    resolve_project_version(Path::new(project), Path::new(dist), fallback).map_err(to_py_error)
}

/// Returns project-relative paths matching the `include` globs, minus any `exclude` matches.
#[pyfunction]
fn collect_files(
    project: &str,
    include: Vec<String>,
    exclude: Vec<String>,
) -> PyResult<Vec<String>> {
    collect_relative_paths(Path::new(project), &include, &exclude).map_err(to_py_error)
}

/// Recreates the `stage` and `dist` directories and copies the project config into `dist`.
#[pyfunction]
fn prepare_build(project: &str, stage: &str, dist: &str) -> PyResult<()> {
    core_prepare_build(Path::new(project), Path::new(stage), Path::new(dist)).map_err(to_py_error)
}

/// Builds the project wheel with `uv` into `dist`, returning the wheel filename.
///
/// Records the built wheel name in `dist/.ivaldi-wheel` as a side effect.
#[pyfunction]
fn build_project_wheel(uv: &str, stage: &str, dist: &str) -> PyResult<String> {
    core_build_project_wheel(Path::new(uv), Path::new(stage), Path::new(dist)).map_err(to_py_error)
}

/// Returns the extras configured for the staged project, or all extras when `all_extras` is set.
#[pyfunction]
fn configured_extras(stage: &str, all_extras: bool) -> PyResult<Vec<String>> {
    core_get_configured_extras(Path::new(stage), all_extras).map_err(to_py_error)
}

/// Derives the executable name from `alias`, then `name`, then `project_name`, adding `.exe` on Windows.
#[pyfunction]
fn executable_name(
    alias: Option<&str>,
    name: Option<&str>,
    project_name: &str,
    is_windows: bool,
) -> String {
    core_get_executable_name(alias, name, project_name, is_windows)
}

/// Builds the argument list for the command that produces a dependency wheel.
#[pyfunction]
#[pyo3(signature = (uv, uv_build_args, uvx_build_args, requirement, dist, python_version = None))]
fn dependency_wheel_command(
    uv: &str,
    uv_build_args: Vec<String>,
    uvx_build_args: Vec<String>,
    requirement: &str,
    dist: &str,
    python_version: Option<&str>,
) -> Vec<String> {
    core_dependency_wheel_command(
        uv,
        &uv_build_args,
        &uvx_build_args,
        python_version,
        requirement,
        dist,
    )
}

/// Builds the requirement string for the wheel at `wheel`, appending its extras when requested.
#[pyfunction]
fn wheel_requirement(wheel: &str, all_extras: bool) -> PyResult<String> {
    core_wheel_requirement(Path::new(wheel), all_extras).map_err(to_py_error)
}

/// Formats a JSON-encoded value as TOML, raising `ValueError` on invalid JSON.
#[pyfunction]
fn format_toml_value(json_value: &str) -> PyResult<String> {
    let value: serde_json::Value = serde_json::from_str(json_value).map_err(to_py_error)?;
    core_format_toml_value(&value).map_err(to_py_error)
}

/// Formats a key as TOML, quoting it when required.
#[pyfunction]
fn format_toml_key(key: &str) -> String {
    core_format_toml_key(key)
}

/// Returns the platform install directories for `system` and `home` as a JSON string.
///
/// Raises `ValueError` for an unsupported platform.
#[pyfunction]
fn platform_directories_json(
    system: &str,
    home: &str,
    location: &str,
    env: std::collections::HashMap<String, String>,
) -> PyResult<String> {
    let value =
        platform_directories(system, Path::new(home), location, &env).map_err(to_py_error)?;
    serde_json::to_string(&value).map_err(to_py_error)
}

/// Validates that `location` is a safe relative application subdirectory.
#[pyfunction]
fn check_application_location_rs(location: &str) -> PyResult<()> {
    check_application_location(location).map_err(to_py_error)
}

/// Reports whether the install marker in `app` matches the wheel manifest in `dist`.
#[pyfunction]
fn is_installed_paths_rs(app: &str, dist: &str) -> bool {
    is_installed_paths(Path::new(app), Path::new(dist))
}

/// Parses and validates the config at `config_path` for `system`, returning JSON settings.
#[pyfunction]
fn parse_settings_json_rs(config_path: &str, system: &str) -> PyResult<String> {
    parse_settings_json(Path::new(config_path), system).map_err(to_py_error)
}

/// Writes the JSON config to `destination` as TOML with the given `schema_url` header.
#[pyfunction]
fn write_ivaldi_config_json_rs(
    json_config: &str,
    destination: &str,
    schema_url: &str,
) -> PyResult<()> {
    write_ivaldi_config_json(json_config, Path::new(destination), schema_url).map_err(to_py_error)
}

/// Writes `[tool.ivaldi]` from `pyproject` to `destination`, returning whether it was present.
#[pyfunction]
fn extract_pyproject_config_json_rs(
    pyproject: &str,
    destination: &str,
    schema_url: &str,
) -> PyResult<bool> {
    extract_pyproject_config_json(Path::new(pyproject), Path::new(destination), schema_url)
        .map_err(to_py_error)
}

#[pyfunction]
fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

/// Resolves the installed `ivaldi` package directory from `ivaldi.location` or its `__file__`.
fn package_location(py: Python<'_>) -> PyResult<std::path::PathBuf> {
    let module = PyModule::import(py, "ivaldi")?;
    if let Ok(location) = module.getattr("location") {
        if let Ok(value) = location.extract::<String>() {
            return Ok(std::path::PathBuf::from(value));
        }
    }
    let file = module.getattr("__file__")?.extract::<String>()?;
    Ok(std::path::PathBuf::from(file)
        .parent()
        .unwrap_or_else(|| std::path::Path::new("."))
        .to_path_buf())
}

/// Reads `sys.argv`, dropping the program name, to obtain CLI arguments.
fn arguments_from_sys(py: Python<'_>) -> PyResult<Vec<String>> {
    let argv = PyModule::import(py, "sys")?
        .getattr("argv")?
        .extract::<Vec<String>>()?;
    Ok(argv.into_iter().skip(1).collect())
}

/// CLI dispatcher for the `build`, `install` and `run` subcommands, returning an exit code.
///
/// Prints usage and returns 0 when no arguments or `-h`/`--help` are given; raises `SystemExit`
/// for unknown commands or unexpected arguments, and `RuntimeError` when a command fails.
#[pyfunction]
#[pyo3(signature = (args=None))]
fn main(py: Python<'_>, args: Option<Vec<String>>) -> PyResult<i32> {
    let arguments = match args {
        Some(value) => value,
        None => arguments_from_sys(py)?,
    };
    let usage = "Usage: ivaldi {build,install,run} [args ...]";
    if arguments.is_empty() || arguments[0] == "-h" || arguments[0] == "--help" {
        PyModule::import(py, "builtins")?
            .getattr("print")?
            .call1((usage,))?;
        return Ok(0);
    }
    let command = arguments[0].as_str();
    let command_args = arguments[1..].to_vec();
    let location = package_location(py)?;
    if command == "run" {
        return run_command(&location, &command_args)
            .map_err(|error| PyRuntimeError::new_err(error.to_string()));
    }
    if !command_args.is_empty() {
        return Err(PyErr::new::<PySystemExit, _>(format!(
            "{command} does not accept arguments\n{usage}"
        )));
    }
    if command == "build" {
        build_command(&location).map_err(|error| PyRuntimeError::new_err(error.to_string()))?;
        return Ok(0);
    }
    if command == "install" {
        install_command(&location).map_err(|error| PyRuntimeError::new_err(error.to_string()))?;
        return Ok(0);
    }
    Err(PyErr::new::<PySystemExit, _>(format!(
        "Unknown command: {command}\n{usage}"
    )))
}

/// Builds the package located by [`package_location`], raising `RuntimeError` on failure.
#[pyfunction]
fn build(py: Python<'_>) -> PyResult<()> {
    let location = package_location(py)?;
    build_command(&location).map_err(|error| PyRuntimeError::new_err(error.to_string()))?;
    Ok(())
}

/// Installs the runtime for the package located by [`package_location`], raising `RuntimeError` on failure.
#[pyfunction]
fn install(py: Python<'_>) -> PyResult<()> {
    let location = package_location(py)?;
    install_command(&location).map_err(|error| PyRuntimeError::new_err(error.to_string()))?;
    Ok(())
}

/// Runs the installed application with `sys.argv`, returning its exit code.
#[pyfunction]
fn run(py: Python<'_>) -> PyResult<i32> {
    let location = package_location(py)?;
    run_command(&location, &arguments_from_sys(py)?)
        .map_err(|error| PyRuntimeError::new_err(error.to_string()))
}

/// Runs the application entry point, returning its exit code.
///
/// `executable`, a path-like object, overrides the launcher path used during installation.
#[pyfunction]
#[pyo3(signature = (args=None, executable=None))]
fn application(
    py: Python<'_>,
    args: Option<Vec<String>>,
    executable: Option<Py<PyAny>>,
) -> PyResult<Py<PyAny>> {
    let arguments = match args {
        Some(value) => value,
        None => arguments_from_sys(py)?,
    };
    let executable_path = match executable {
        Some(value) => {
            let path = PyModule::import(py, "os")?
                .getattr("fspath")?
                .call1((value.bind(py),))?;
            Some(std::path::PathBuf::from(path.extract::<String>()?))
        }
        None => None,
    };
    let location = package_location(py)?;
    let code = application_command(&location, &arguments, executable_path.as_deref())
        .map_err(|error| PyRuntimeError::new_err(error.to_string()))?;
    Ok(code.into_pyobject(py)?.into_any().unbind())
}

/// Registers the functions of the `_ivaldi` extension module.
#[pymodule]
fn _ivaldi(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(assemble_launcher, m)?)?;
    m.add_function(wrap_pyfunction!(validate_location, m)?)?;
    m.add_function(wrap_pyfunction!(load_config_dict, m)?)?;
    m.add_function(wrap_pyfunction!(platform_paths, m)?)?;
    m.add_function(wrap_pyfunction!(is_installed, m)?)?;
    m.add_function(wrap_pyfunction!(install_runtime, m)?)?;
    m.add_function(wrap_pyfunction!(uninstall, m)?)?;
    m.add_function(wrap_pyfunction!(project_version, m)?)?;
    m.add_function(wrap_pyfunction!(collect_files, m)?)?;
    m.add_function(wrap_pyfunction!(prepare_build, m)?)?;
    m.add_function(wrap_pyfunction!(build_project_wheel, m)?)?;
    m.add_function(wrap_pyfunction!(configured_extras, m)?)?;
    m.add_function(wrap_pyfunction!(executable_name, m)?)?;
    m.add_function(wrap_pyfunction!(dependency_wheel_command, m)?)?;
    m.add_function(wrap_pyfunction!(wheel_requirement, m)?)?;
    m.add_function(wrap_pyfunction!(format_toml_value, m)?)?;
    m.add_function(wrap_pyfunction!(format_toml_key, m)?)?;
    m.add_function(wrap_pyfunction!(platform_directories_json, m)?)?;
    m.add_function(wrap_pyfunction!(check_application_location_rs, m)?)?;
    m.add_function(wrap_pyfunction!(is_installed_paths_rs, m)?)?;
    m.add_function(wrap_pyfunction!(parse_settings_json_rs, m)?)?;
    m.add_function(wrap_pyfunction!(write_ivaldi_config_json_rs, m)?)?;
    m.add_function(wrap_pyfunction!(extract_pyproject_config_json_rs, m)?)?;
    m.add_function(wrap_pyfunction!(version, m)?)?;
    m.add_function(wrap_pyfunction!(main, m)?)?;
    m.add_function(wrap_pyfunction!(build, m)?)?;
    m.add_function(wrap_pyfunction!(install, m)?)?;
    m.add_function(wrap_pyfunction!(run, m)?)?;
    m.add_function(wrap_pyfunction!(application, m)?)?;
    Ok(())
}

#[allow(dead_code)]
fn _unused(_: Result<()>) {}

#[cfg(test)]
mod tests {
    use super::*;
    use pyo3::types::PyModule;
    use std::collections::HashMap;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::{Mutex, OnceLock};

    fn test_root() -> PathBuf {
        std::env::temp_dir().join(format!("ivaldi-python-tests-{}", std::process::id()))
    }

    fn python_lock() -> &'static Mutex<()> {
        static LOCK: OnceLock<Mutex<()>> = OnceLock::new();
        LOCK.get_or_init(|| Mutex::new(()))
    }

    fn setup() -> PathBuf {
        static INIT: OnceLock<()> = OnceLock::new();
        INIT.get_or_init(|| {
            let root = test_root();
            let _ = fs::remove_dir_all(&root);
            let home = root.join("home");
            let _ = fs::create_dir_all(&home);
            std::env::set_var("HOME", &home);
            std::env::set_var("USERPROFILE", &home);
            Python::initialize();
        });
        test_root()
    }

    fn write_config(root: &Path, name: &str, content: &str) -> Result<PathBuf> {
        let dir = root.join(name);
        fs::create_dir_all(&dir)?;
        let path = dir.join("ivaldi.toml");
        fs::write(&path, content)?;
        Ok(path)
    }

    fn config_toml(mode: &str, location: &str) -> String {
        format!(
            "[app]\nmode = \"{mode}\"\nentrypoint = \"pkg:main\"\n[python]\nversion = \"3.14.5\"\n[uv]\nversion = \"1.0\"\n[darwin]\nlocation = \"{location}\"\nalias = \"pytestapp\"\n[linux]\nlocation = \"{location}\"\nalias = \"pytestapp\"\n[windows]\nlocation = \"{location}\"\nalias = \"pytestapp\"\n"
        )
    }

    #[test]
    fn reports_admin_names_and_version() {
        assert_eq!(admin_name(AdminMode::False), "false");
        assert_eq!(admin_name(AdminMode::True), "true");
        assert_eq!(admin_name(AdminMode::Install), "install");
        assert_eq!(admin_name(AdminMode::Run), "run");
        assert_eq!(version(), env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn wraps_core_functions() -> Result<(), Box<dyn std::error::Error>> {
        let root = setup();
        let proxy = write_config(&root, "wrap", &config_toml("proxy", "ivaldi.wrap"))?;
        let executor = write_config(
            &root,
            "wrap-exec",
            &config_toml("executor", "ivaldi.wrap.exec"),
        )?;
        let project = root.join("project");
        fs::create_dir_all(project.join("pkg"))?;
        fs::write(project.join("pkg/__init__.py"), "")?;
        fs::write(
            project.join("pyproject.toml"),
            "[project]\nname = \"demo\"\nversion = \"1.0\"\n",
        )?;
        let dest = root.join("out.toml");

        let _guard = python_lock().lock()?;
        Python::attach(|py| -> PyResult<()> {
            let proxy_dict = load_config_dict(py, proxy.to_str().unwrap_or_default())?;
            let proxy_dict = proxy_dict.bind(py);
            assert_eq!(
                proxy_dict
                    .get_item("mode")?
                    .and_then(|value| value.extract::<String>().ok()),
                Some("proxy".to_string())
            );
            let executor_dict = load_config_dict(py, executor.to_str().unwrap_or_default())?;
            let executor_dict = executor_dict.bind(py);
            assert_eq!(
                executor_dict
                    .get_item("mode")?
                    .and_then(|value| value.extract::<String>().ok()),
                Some("executor".to_string())
            );
            assert!(load_config_dict(py, "/missing/ivaldi.toml").is_err());

            let paths = platform_paths(py, proxy.to_str().unwrap_or_default())?;
            let paths = paths.bind(py);
            assert!(paths.get_item("app")?.is_some());
            assert!(platform_paths(py, "/missing/ivaldi.toml").is_err());
            Ok(())
        })?;

        Python::attach(|_py| -> PyResult<()> {
            let proxy_str = proxy.to_str().unwrap_or_default();
            let missing = root.join("missing-dist");
            assert!(!is_installed(
                proxy_str,
                missing.to_str().unwrap_or_default()
            )?);
            assert!(is_installed("/missing/ivaldi.toml", "/missing").is_err());
            assert!(
                install_runtime(proxy_str, missing.to_str().unwrap_or_default(), None).is_err()
            );
            assert!(
                install_runtime("/missing/ivaldi.toml", "/missing", Some("/bin/true")).is_err()
            );
            uninstall(proxy_str)?;
            assert!(uninstall("/missing/ivaldi.toml").is_err());

            assert_eq!(
                project_version(project.to_str().unwrap_or_default(), "/missing", "9.9")?,
                ("1.0".to_string(), false)
            );
            assert!(project_version("/missing", "/missing", "1.0").is_ok());
            let files = collect_files(
                project.to_str().unwrap_or_default(),
                vec!["**/*.py".to_string()],
                vec![],
            )?;
            assert!(!files.is_empty());
            assert!(collect_files("/missing", vec![], vec![]).is_err());
            let stage = root.join("stage");
            let dist = root.join("dist");
            assert!(prepare_build(
                project.to_str().unwrap_or_default(),
                stage.to_str().unwrap_or_default(),
                dist.to_str().unwrap_or_default()
            )
            .is_err());
            assert!(build_project_wheel(
                "/missing-uv",
                stage.to_str().unwrap_or_default(),
                dist.to_str().unwrap_or_default()
            )
            .is_err());
            assert!(configured_extras(stage.to_str().unwrap_or_default(), false).is_ok());
            assert_eq!(executable_name(Some("alias"), None, "demo", false), "alias");
            let command = dependency_wheel_command(
                "uv",
                vec!["--build".to_string()],
                vec!["--from".to_string()],
                "demo",
                "/tmp/dist",
                Some("3.14"),
            );
            assert!(!command.is_empty());
            assert!(wheel_requirement("/missing.whl", false).is_ok());
            assert_eq!(format_toml_value("\"value\"")?, "\"value\"");
            assert!(format_toml_value("{not json").is_err());
            assert_eq!(format_toml_key("valid-key"), "valid-key");
            assert_eq!(format_toml_key("needs quoting"), "\"needs quoting\"");
            let dirs = platform_directories_json("Linux", "/home/user", "ivaldi", HashMap::new())?;
            assert!(dirs.contains("ivaldi"));
            assert!(
                platform_directories_json("Plan9", "/home/user", "ivaldi", HashMap::new()).is_err()
            );
            check_application_location_rs("ivaldi.app")?;
            assert!(check_application_location_rs("../escape").is_err());
            assert!(!is_installed_paths_rs(
                root.join("absent").to_str().unwrap_or_default(),
                root.join("absent-dist").to_str().unwrap_or_default()
            ));
            assert!(!parse_settings_json_rs(proxy_str, "Linux")?.is_empty());
            assert!(parse_settings_json_rs("/missing/ivaldi.toml", "Linux").is_err());
            write_ivaldi_config_json_rs(
                "{\"app\":{\"entrypoint\":\"pkg:main\"}}",
                dest.to_str().unwrap_or_default(),
                "https://example.invalid/schema.json",
            )?;
            assert!(
                write_ivaldi_config_json_rs("[]", dest.to_str().unwrap_or_default(), "schema")
                    .is_err()
            );
            assert!(!extract_pyproject_config_json_rs(
                root.join("absent-pyproject.toml")
                    .to_str()
                    .unwrap_or_default(),
                dest.to_str().unwrap_or_default(),
                "schema"
            )?);
            assert!(assemble_launcher(
                "/missing-host",
                "/missing-dist",
                dest.to_str().unwrap_or_default(),
                None
            )
            .is_err());
            validate_location("ivaldi.app")?;
            assert!(validate_location("../escape").is_err());
            Ok(())
        })?;
        Ok(())
    }

    #[test]
    fn dispatches_main_and_python_entrypoints() -> Result<(), Box<dyn std::error::Error>> {
        let root = setup();
        let location = root.join("app-location");
        fs::create_dir_all(location.join("dist"))?;
        fs::write(
            location.join("dist/ivaldi.toml"),
            config_toml("proxy", "ivaldi.entry"),
        )?;
        let _guard = python_lock().lock()?;
        Python::attach(|py| -> PyResult<()> {
            let sys = PyModule::import(py, "sys")?;
            let modules = sys.getattr("modules")?.cast_into::<PyDict>()?;
            let module = PyModule::new(py, "ivaldi")?;
            module.setattr("location", location.to_str().unwrap_or_default())?;
            modules.set_item("ivaldi", &module)?;

            let location_path = package_location(py)?;
            assert_eq!(location_path, location);
            module.delattr("location")?;
            module.setattr("__file__", "/tmp/fake-ivaldi/__init__.py")?;
            assert_eq!(package_location(py)?, PathBuf::from("/tmp/fake-ivaldi"));
            module.setattr("__file__", py.None())?;
            assert!(package_location(py).is_err());
            module.delattr("__file__")?;
            module.setattr("location", location.to_str().unwrap_or_default())?;

            sys.setattr("argv", vec!["ivaldi", "build", "--flag"])?;
            assert_eq!(arguments_from_sys(py)?, vec!["build", "--flag"]);
            sys.setattr("argv", vec!["ivaldi", "--help"])?;
            assert_eq!(main(py, None)?, 0);

            assert_eq!(main(py, Some(vec![]))?, 0);
            assert_eq!(main(py, Some(vec!["-h".to_string()]))?, 0);
            assert_eq!(main(py, Some(vec!["--help".to_string()]))?, 0);
            let system_exit = main(py, Some(vec!["build".to_string(), "extra".to_string()]))
                .err()
                .ok_or_else(|| PyRuntimeError::new_err("arguments should be rejected"))?;
            assert!(system_exit.is_instance_of::<PySystemExit>(py));
            let unknown = main(py, Some(vec!["unknown".to_string()]))
                .err()
                .ok_or_else(|| PyRuntimeError::new_err("unknown command should fail"))?;
            assert!(unknown.is_instance_of::<PySystemExit>(py));
            let code = application(py, Some(vec!["--uninstall".to_string()]), None)?;
            assert_eq!(code.bind(py).extract::<i32>()?, 0);

            module.setattr(
                "location",
                root.join("missing-location").to_str().unwrap_or_default(),
            )?;
            assert!(main(py, Some(vec!["build".to_string()])).is_err());
            assert!(main(py, Some(vec!["install".to_string()])).is_err());
            assert!(main(py, Some(vec!["run".to_string()])).is_err());

            assert!(build(py).is_err());
            assert!(install(py).is_err());
            assert!(run(py).is_err());
            assert!(application(py, Some(vec![]), None).is_err());
            let executable = pyo3::types::PyString::new(py, "/tmp/launcher")
                .into_any()
                .unbind();
            assert!(application(py, Some(vec![]), Some(executable)).is_err());

            let module_bound = PyModule::new(py, "_ivaldi_test")?;
            _ivaldi(&module_bound)?;
            assert!(module_bound.getattr("version").is_ok());
            modules.del_item("ivaldi")?;
            Ok(())
        })?;
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn application_succeeds_with_installed_runtime() -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt;
        let root = setup();
        let location = root.join("app-installed");
        fs::create_dir_all(location.join("dist"))?;
        fs::write(
            location.join("dist/ivaldi.toml"),
            config_toml("proxy", "ivaldi.installed"),
        )?;
        let config = load_config(&location.join("dist/ivaldi.toml"))?;
        let settings = set_platform_home(config)?;
        fs::create_dir_all(settings.app.join("bin"))?;
        fs::write(settings.app.join(".ivaldi-installed"), "")?;
        let uv = settings.uv;
        fs::write(&uv, "#!/bin/sh\nexit 3\n")?;
        fs::set_permissions(&uv, fs::Permissions::from_mode(0o755))?;

        let _guard = python_lock().lock()?;
        Python::attach(|py| -> PyResult<()> {
            let sys = PyModule::import(py, "sys")?;
            let modules = sys.getattr("modules")?.cast_into::<PyDict>()?;
            let module = PyModule::new(py, "ivaldi")?;
            module.setattr("location", location.to_str().unwrap_or_default())?;
            modules.set_item("ivaldi", &module)?;
            sys.setattr("argv", vec!["ivaldi"])?;
            let code = application(py, Some(vec![]), None)?;
            assert_eq!(code.bind(py).extract::<i32>()?, 3);
            assert_eq!(run(py)?, 3);
            assert_eq!(main(py, Some(vec!["run".to_string()]))?, 3);
            modules.del_item("ivaldi")?;
            Ok(())
        })?;
        Ok(())
    }
}
