use anyhow::Result;
use pyo3::exceptions::{PySystemExit, PyValueError};
use pyo3::prelude::*;
use pyo3::types::{PyDict, PyList};
use std::path::Path;

use ivaldi_core::assemble::assemble_launcher as core_assemble_launcher;
use ivaldi_core::build::{
    build_project_wheel as core_build_project_wheel, dependency_wheel_command as core_dependency_wheel_command, get_configured_extras as core_get_configured_extras,
    get_executable_name as core_get_executable_name, prepare_build as core_prepare_build, wheel_requirement as core_wheel_requirement,
};
use ivaldi_core::collect::collect_relative_paths;
use ivaldi_core::config::{load_config, validate_location as core_validate_location, AdminMode};
use ivaldi_core::install::{install_all as core_install_all, is_installed as core_is_installed, uninstall as core_uninstall};
use ivaldi_core::paths::set_platform_home;
use ivaldi_core::settings::{
    check_application_location, extract_pyproject_config_json, format_toml_key as core_format_toml_key, format_toml_value as core_format_toml_value,
    is_installed_paths, parse_settings_json, platform_directories, write_ivaldi_config_json,
};
use ivaldi_core::version::resolve_project_version;

fn to_py_error(error: impl std::fmt::Display) -> PyErr {
    PyValueError::new_err(error.to_string())
}

fn admin_name(admin: AdminMode) -> &'static str {
    match admin {
        AdminMode::False => "false",
        AdminMode::True => "true",
        AdminMode::Install => "install",
        AdminMode::Run => "run",
    }
}

#[pyfunction]
fn assemble_launcher(host: &str, dist: &str, output: &str, metadata_json: Option<&str>) -> PyResult<()> {
    core_assemble_launcher(Path::new(host), Path::new(dist), Path::new(output), metadata_json).map_err(to_py_error)
}

#[pyfunction]
fn validate_location(location: &str) -> PyResult<()> {
    core_validate_location(location).map_err(to_py_error)
}

#[pyfunction]
fn load_config_dict(py: Python<'_>, path: &str) -> PyResult<Py<PyDict>> {
    let config = load_config(Path::new(path)).map_err(to_py_error)?;
    let result = PyDict::new(py);
    result.set_item("mode", match config.mode {
        ivaldi_core::config::Mode::Proxy => "proxy",
        ivaldi_core::config::Mode::Executor => "executor",
    })?;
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

#[pyfunction]
fn is_installed(config_path: &str, bundled_dist: &str) -> PyResult<bool> {
    let config = load_config(Path::new(config_path)).map_err(to_py_error)?;
    let mut settings = set_platform_home(config).map_err(to_py_error)?;
    settings.dist = Path::new(bundled_dist).to_path_buf();
    Ok(core_is_installed(&settings))
}

#[pyfunction]
fn install_runtime(config_path: &str, bundled_dist: &str, executable: Option<&str>) -> PyResult<()> {
    let config = load_config(Path::new(config_path)).map_err(to_py_error)?;
    let mut settings = set_platform_home(config).map_err(to_py_error)?;
    core_install_all(&mut settings, Path::new(bundled_dist), executable.map(Path::new)).map_err(to_py_error)
}

#[pyfunction]
fn uninstall(config_path: &str) -> PyResult<()> {
    let config = load_config(Path::new(config_path)).map_err(to_py_error)?;
    let settings = set_platform_home(config).map_err(to_py_error)?;
    core_uninstall(&settings).map_err(to_py_error)
}

#[pyfunction]
fn project_version(project: &str, dist: &str, fallback: &str) -> PyResult<(String, bool)> {
    resolve_project_version(Path::new(project), Path::new(dist), fallback).map_err(to_py_error)
}

#[pyfunction]
fn collect_files(project: &str, include: Vec<String>, exclude: Vec<String>) -> PyResult<Vec<String>> {
    collect_relative_paths(Path::new(project), &include, &exclude).map_err(to_py_error)
}

#[pyfunction]
fn prepare_build(project: &str, stage: &str, dist: &str) -> PyResult<()> {
    core_prepare_build(Path::new(project), Path::new(stage), Path::new(dist)).map_err(to_py_error)
}

#[pyfunction]
fn build_project_wheel(uv: &str, stage: &str, dist: &str) -> PyResult<String> {
    core_build_project_wheel(Path::new(uv), Path::new(stage), Path::new(dist)).map_err(to_py_error)
}

#[pyfunction]
fn configured_extras(stage: &str, all_extras: bool) -> PyResult<Vec<String>> {
    core_get_configured_extras(Path::new(stage), all_extras).map_err(to_py_error)
}

#[pyfunction]
fn executable_name(alias: Option<&str>, name: Option<&str>, project_name: &str, is_windows: bool) -> String {
    core_get_executable_name(alias, name, project_name, is_windows)
}

#[pyfunction]
fn dependency_wheel_command(
    uv: &str,
    uv_build_args: Vec<String>,
    uvx_build_args: Vec<String>,
    requirement: &str,
    dist: &str,
) -> Vec<String> {
    core_dependency_wheel_command(uv, &uv_build_args, &uvx_build_args, requirement, dist)
}

#[pyfunction]
fn wheel_requirement(wheel: &str, all_extras: bool) -> PyResult<String> {
    core_wheel_requirement(Path::new(wheel), all_extras).map_err(to_py_error)
}

#[pyfunction]
fn format_toml_value(json_value: &str) -> PyResult<String> {
    let value: serde_json::Value = serde_json::from_str(json_value).map_err(to_py_error)?;
    core_format_toml_value(&value).map_err(to_py_error)
}

#[pyfunction]
fn format_toml_key(key: &str) -> String {
    core_format_toml_key(key)
}

#[pyfunction]
fn platform_directories_json(
    system: &str,
    home: &str,
    location: &str,
    env: std::collections::HashMap<String, String>,
) -> PyResult<String> {
    let value = platform_directories(system, Path::new(home), location, &env).map_err(to_py_error)?;
    serde_json::to_string(&value).map_err(to_py_error)
}

#[pyfunction]
fn check_application_location_rs(location: &str) -> PyResult<()> {
    check_application_location(location).map_err(to_py_error)
}

#[pyfunction]
fn is_installed_paths_rs(app: &str, dist: &str) -> bool {
    is_installed_paths(Path::new(app), Path::new(dist))
}

#[pyfunction]
fn parse_settings_json_rs(config_path: &str, system: &str) -> PyResult<String> {
    parse_settings_json(Path::new(config_path), system).map_err(to_py_error)
}

#[pyfunction]
fn write_ivaldi_config_json_rs(json_config: &str, destination: &str, schema_url: &str) -> PyResult<()> {
    write_ivaldi_config_json(json_config, Path::new(destination), schema_url).map_err(to_py_error)
}

#[pyfunction]
fn extract_pyproject_config_json_rs(pyproject: &str, destination: &str, schema_url: &str) -> PyResult<bool> {
    extract_pyproject_config_json(Path::new(pyproject), Path::new(destination), schema_url).map_err(to_py_error)
}

#[pyfunction]
fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

fn module_attr<'py>(py: Python<'py>, name: &str) -> PyResult<Bound<'py, PyAny>> {
    Ok(PyModule::import(py, "ivaldi")?.getattr(name)?)
}

fn ivaldi_location<'py>(py: Python<'py>) -> PyResult<Bound<'py, PyAny>> {
    module_attr(py, "location")
}

fn resolve_launcher<'py>(py: Python<'py>, executable: Option<Py<PyAny>>) -> PyResult<Bound<'py, PyAny>> {
    let raw = match executable {
        Some(value) => value.into_bound(py),
        None => {
            let argv = PyModule::import(py, "sys")?.getattr("argv")?;
            argv.get_item(0)?
        }
    };
    let path = PyModule::import(py, "pathlib")?.getattr("Path")?.call1((raw,))?;
    path.call_method0("resolve")
}

fn is_admin_py(py: Python<'_>) -> PyResult<bool> {
    Ok(module_attr(py, "is_admin")?.call0()?.is_truthy()?)
}

fn needs_admin_py(py: Python<'_>, admin: &Bound<'_, PyAny>, phase: &str) -> PyResult<bool> {
    Ok(module_attr(py, "needs_admin")?.call1((admin.clone(), phase))?.is_truthy()?)
}

fn arguments_from_sys(py: Python<'_>) -> PyResult<Vec<String>> {
    let argv = PyModule::import(py, "sys")?.getattr("argv")?.extract::<Vec<String>>()?;
    Ok(argv.into_iter().skip(1).collect())
}

#[pyfunction]
#[pyo3(signature = (args=None))]
fn main(py: Python<'_>, args: Option<Vec<String>>) -> PyResult<i32> {
    let arguments = match args {
        Some(value) => value,
        None => arguments_from_sys(py)?,
    };
    let usage = module_attr(py, "usage")?.extract::<String>()?;
    if arguments.is_empty() || arguments[0] == "-h" || arguments[0] == "--help" {
        PyModule::import(py, "builtins")?.getattr("print")?.call1((&usage,))?;
        return Ok(0);
    }
    let command = arguments[0].as_str();
    let command_args = arguments[1..].to_vec();
    let location = ivaldi_location(py)?;
    if command == "run" {
        let result = module_attr(py, "_run")?.call1((location, command_args))?;
        return Ok(result.extract::<i32>()?);
    }
    if !command_args.is_empty() {
        return Err(PyErr::new::<PySystemExit, _>(format!("{command} does not accept arguments\n{usage}")));
    }
    if command == "build" {
        module_attr(py, "_build")?.call1((location,))?;
        return Ok(0);
    }
    if command == "install" {
        module_attr(py, "_install")?.call1((location,))?;
        return Ok(0);
    }
    Err(PyErr::new::<PySystemExit, _>(format!("Unknown command: {command}\n{usage}")))
}

#[pyfunction]
fn build(py: Python<'_>) -> PyResult<()> {
    let location = ivaldi_location(py)?;
    module_attr(py, "_build")?.call1((location,))?;
    Ok(())
}

#[pyfunction]
fn install(py: Python<'_>) -> PyResult<()> {
    let location = ivaldi_location(py)?;
    module_attr(py, "_install")?.call1((location,))?;
    Ok(())
}

#[pyfunction]
fn run(py: Python<'_>) -> PyResult<i32> {
    let location = ivaldi_location(py)?;
    let result = module_attr(py, "_run")?.call1((location,))?;
    Ok(result.extract::<i32>()?)
}

#[pyfunction]
#[pyo3(signature = (args=None, executable=None))]
fn application(py: Python<'_>, args: Option<Vec<String>>, executable: Option<Py<PyAny>>) -> PyResult<Py<PyAny>> {
    let arguments = match args {
        Some(value) => value,
        None => arguments_from_sys(py)?,
    };
    let launcher = resolve_launcher(py, executable)?;
    let location = ivaldi_location(py)?;

    let kwargs = PyDict::new(py);
    kwargs.set_item("location", &location)?;
    kwargs.set_item("build", false)?;
    let settings = module_attr(py, "load_settings")?.call((), Some(&kwargs))?;
    let admin = settings.getattr("platform")?.getattr("admin")?;
    let administrator = is_admin_py(py)?;

    if arguments.iter().any(|argument| argument == "--uninstall") {
        if arguments != ["--uninstall"] {
            return Err(PyErr::new::<PySystemExit, _>("--uninstall does not accept other arguments"));
        }
        if needs_admin_py(py, &admin, "install")? && !administrator {
            let result = module_attr(py, "run_elevated")?.call1((launcher, arguments))?;
            return Ok(result.unbind());
        }
        module_attr(py, "_uninstall")?.call1((location,))?;
        return Ok(0i32.into_pyobject(py)?.into_any().unbind());
    }

    let installed = module_attr(py, "is_installed")?.call1((settings.clone(),))?.is_truthy()?;
    let install_kwargs = PyDict::new(py);
    install_kwargs.set_item("executable", &launcher)?;
    if !installed && needs_admin_py(py, &admin, "install")? {
        if !administrator {
            let result = module_attr(py, "run_elevated")?.call1((launcher, arguments))?;
            return Ok(result.unbind());
        }
        module_attr(py, "_install")?.call((location.clone(),), Some(&install_kwargs))?;
        if admin.extract::<String>().map(|value| value == "install").unwrap_or(false) {
            return Ok(0i32.into_pyobject(py)?.into_any().unbind());
        }
    } else if !installed {
        module_attr(py, "_install")?.call((location.clone(),), Some(&install_kwargs))?;
    }

    if needs_admin_py(py, &admin, "run")? && !administrator {
        let result = module_attr(py, "run_elevated")?.call1((launcher, arguments))?;
        return Ok(result.unbind());
    }

    let argument_list = PyList::new(py, arguments.iter())?;
    let result = module_attr(py, "_run")?.call1((location, argument_list))?;
    Ok(result.unbind())
}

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
