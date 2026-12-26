use anyhow::Result;
use pyo3::exceptions::PyValueError;
use pyo3::prelude::*;
use pyo3::types::PyDict;
use std::path::Path;

use ivaldi_core::assemble::assemble_launcher as core_assemble_launcher;
use ivaldi_core::config::{load_config, validate_location as core_validate_location, AdminMode};
use ivaldi_core::install::{install_all as core_install_all, is_installed as core_is_installed, uninstall as core_uninstall};
use ivaldi_core::paths::set_platform_home;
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
fn install(config_path: &str, bundled_dist: &str, executable: Option<&str>) -> PyResult<()> {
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
fn version() -> &'static str {
    env!("CARGO_PKG_VERSION")
}

#[pymodule]
fn _ivaldi(m: &Bound<'_, PyModule>) -> PyResult<()> {
    m.add_function(wrap_pyfunction!(assemble_launcher, m)?)?;
    m.add_function(wrap_pyfunction!(validate_location, m)?)?;
    m.add_function(wrap_pyfunction!(load_config_dict, m)?)?;
    m.add_function(wrap_pyfunction!(platform_paths, m)?)?;
    m.add_function(wrap_pyfunction!(is_installed, m)?)?;
    m.add_function(wrap_pyfunction!(install, m)?)?;
    m.add_function(wrap_pyfunction!(uninstall, m)?)?;
    m.add_function(wrap_pyfunction!(project_version, m)?)?;
    m.add_function(wrap_pyfunction!(version, m)?)?;
    Ok(())
}

#[allow(dead_code)]
fn _unused(_: Result<()>) {}
