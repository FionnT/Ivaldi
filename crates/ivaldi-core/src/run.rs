use anyhow::{anyhow, bail, Context, Result};
use std::ffi::CString;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::config::Mode;
use crate::paths::Settings;

pub const ENTRYPOINT_RUNNER: &str = r#"
import importlib
import sys

module_name, callable_name, *args = sys.argv[1:]
sys.argv = [module_name, *args]
entrypoint = importlib.import_module(module_name)
for attribute in callable_name.split("."):
    entrypoint = getattr(entrypoint, attribute)
raise SystemExit(entrypoint())
"#;

pub fn entrypoint_command(entrypoint: &str, python: &Path, args: &[String]) -> Vec<String> {
    if !entrypoint.contains(':') {
        let mut command = vec![entrypoint.to_string()];
        command.extend(args.iter().cloned());
        return command;
    }
    let (module_name, callable_name) = entrypoint.split_once(':').unwrap_or((entrypoint, ""));
    let mut command = vec![
        python.to_string_lossy().into_owned(),
        "-c".to_string(),
        ENTRYPOINT_RUNNER.to_string(),
        module_name.to_string(),
        callable_name.to_string(),
    ];
    command.extend(args.iter().cloned());
    command
}

pub fn run(settings: &Settings, args: &[String], executable: &Path) -> Result<i32> {
    match settings.config.mode {
        Mode::Proxy => run_proxy(settings, args),
        Mode::Executor => run_executor(settings, args, executable),
    }
}

pub fn run_proxy(settings: &Settings, args: &[String]) -> Result<i32> {
    let python = settings.python.clone();
    let uv = settings.uv.canonicalize().unwrap_or_else(|_| settings.uv.clone());
    let cache = settings.uv_cache.canonicalize().unwrap_or_else(|_| settings.uv_cache.clone());
    let mut command = Command::new(uv);
    command
        .arg("run")
        .arg("--no-project")
        .arg("--python")
        .arg(&python)
        .arg("--no-python-downloads")
        .arg("--no-config")
        .arg("--cache-dir")
        .arg(&cache)
        .arg("--");
    for argument in entrypoint_command(&settings.config.app.entrypoint, &python, args) {
        command.arg(argument);
    }
    command.current_dir(&settings.app);
    let status = command.status().context("could not launch application")?;
    Ok(status.code().unwrap_or(1))
}

fn version_parts(version: &str) -> (String, String) {
    let trimmed = version.trim().trim_start_matches('v');
    let mut parts = trimmed.split('.');
    let major = parts.next().unwrap_or("3").to_string();
    let minor = parts.next().unwrap_or("14").to_string();
    (major, minor)
}

fn venv_site_packages(settings: &Settings, major: &str, minor: &str) -> PathBuf {
    if cfg!(target_os = "windows") {
        settings.venv.join("Lib").join("site-packages")
    } else {
        settings
            .venv
            .join("lib")
            .join(format!("python{major}.{minor}"))
            .join("site-packages")
    }
}

fn candidate_base_roots(settings: &Settings, major: &str, minor: &str) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let pyvenv = settings.venv.join("pyvenv.cfg");
    if let Ok(content) = std::fs::read_to_string(&pyvenv) {
        for line in content.lines() {
            if let Some((key, value)) = line.split_once('=') {
                if key.trim() == "home" {
                    let home = PathBuf::from(value.trim());
                    if home.join("bin").is_dir() || home.join("Scripts").is_dir() {
                        if let Some(parent) = home.parent() {
                            roots.push(parent.to_path_buf());
                        }
                    }
                    roots.push(home);
                }
            }
        }
    }
    if let Ok(entries) = std::fs::read_dir(&settings.bin) {
        let prefix = format!("cpython-{major}.{minor}");
        let mut dirs: Vec<PathBuf> = entries
            .flatten()
            .map(|entry| entry.path())
            .filter(|path| path.is_dir())
            .filter(|path| {
                path.file_name()
                    .and_then(|name| name.to_str())
                    .map(|name| name.starts_with(&prefix))
                    .unwrap_or(false)
            })
            .collect();
        dirs.sort();
        roots.extend(dirs);
    }
    roots
}

fn find_libpython(settings: &Settings, major: &str, minor: &str) -> Result<(PathBuf, PathBuf)> {
    let mut candidates = Vec::new();
    for root in candidate_base_roots(settings, major, minor) {
        let mut files = Vec::new();
        if cfg!(target_os = "windows") {
            files.push(root.join(format!("python{major}{minor}.dll")));
            files.push(root.join(format!("python{major}{minor}t.dll")));
            files.push(root.join("python3.dll"));
        } else if cfg!(target_os = "macos") {
            files.push(root.join("lib").join(format!("libpython{major}.{minor}.dylib")));
            files.push(root.join("lib").join(format!("libpython{major}.{minor}t.dylib")));
        } else {
            files.push(root.join("lib").join(format!("libpython{major}.{minor}.so.1.0")));
            files.push(root.join("lib").join(format!("libpython{major}.{minor}.so")));
            files.push(root.join("lib").join(format!("libpython{major}.{minor}t.so.1.0")));
        }
        for file in files {
            if file.is_file() {
                candidates.push((root.clone(), file));
            }
        }
    }
    candidates
        .into_iter()
        .next()
        .ok_or_else(|| anyhow!("could not locate libpython for Python {major}.{minor} in the managed runtime"))
}

fn run_executor(settings: &Settings, args: &[String], executable: &Path) -> Result<i32> {
    let (major, minor) = version_parts(&settings.config.python.version);
    let (base_root, libpython) = find_libpython(settings, &major, &minor)?;
    let site_packages = venv_site_packages(settings, &major, &minor);
    if !site_packages.is_dir() {
        bail!("The application virtual environment is missing: {}", site_packages.display());
    }

    let launcher = executable.canonicalize().unwrap_or_else(|_| executable.to_path_buf());
    let base_root = base_root.canonicalize().unwrap_or(base_root);
    let venv_root = settings.venv.canonicalize().unwrap_or_else(|_| settings.venv.clone());
    let app_root = settings.app.canonicalize().unwrap_or_else(|_| settings.app.clone());
    let site_packages = site_packages.canonicalize().unwrap_or(site_packages);

    let script = build_bootstrap_script(
        &launcher,
        &venv_root,
        &base_root,
        &site_packages,
        &app_root,
        &settings.config.app.entrypoint,
        args,
    )?;
    let script = CString::new(script).map_err(|_| anyhow!("bootstrap script contains a NUL byte"))?;

    // CPython uses PYTHONHOME during initialization to locate the base stdlib.
    std::env::set_var("PYTHONHOME", &base_root);

    #[cfg(unix)]
    let library = unsafe {
        libloading::os::unix::Library::open(Some(&libpython), libc::RTLD_NOW | libc::RTLD_GLOBAL)
            .with_context(|| format!("could not load libpython from {}", libpython.display()))?
    };
    #[cfg(windows)]
    let library = unsafe {
        libloading::Library::new(&libpython)
            .with_context(|| format!("could not load libpython from {}", libpython.display()))?
    };

    unsafe {
        if let Ok(py_initialize) = library.get::<unsafe extern "C" fn()>(b"Py_Initialize\0") {
            py_initialize();
        } else {
            let py_initialize_ex = library
                .get::<unsafe extern "C" fn(i32)>(b"Py_InitializeEx\0")
                .context("libpython does not export Py_Initialize or Py_InitializeEx")?;
            py_initialize_ex(1);
        }
        std::env::remove_var("PYTHONHOME");

        let py_run = library.get::<unsafe extern "C" fn(*const std::ffi::c_char, *mut std::ffi::c_void) -> i32>(b"PyRun_SimpleStringFlags\0")?;
        let py_err_print = library.get::<unsafe extern "C" fn()>(b"PyErr_Print\0")?;
        let py_finalize = library.get::<unsafe extern "C" fn() -> i32>(b"Py_FinalizeEx\0")?;

        let result = py_run(script.as_ptr(), std::ptr::null_mut());
        if result != 0 {
            py_err_print();
            return Ok(1);
        }
        let _ = py_finalize();
        Ok(0)
    }
}

fn build_bootstrap_script(
    launcher: &Path,
    venv: &Path,
    base: &Path,
    site_packages: &Path,
    app_dir: &Path,
    entrypoint: &str,
    args: &[String],
) -> Result<String> {
    let literal = |value: &str| -> Result<String> { Ok(serde_json::to_string(value)?) };
    let launcher = literal(&launcher.to_string_lossy())?;
    let venv = literal(&venv.to_string_lossy())?;
    let base = literal(&base.to_string_lossy())?;
    let site_packages = literal(&site_packages.to_string_lossy())?;
    let app_dir = literal(&app_dir.to_string_lossy())?;
    let entrypoint = literal(entrypoint)?;
    let args = serde_json::to_string(args)?;

    Ok(format!(
        r#"
import os
import sys
import importlib

sys.executable = {launcher}
sys.prefix = {venv}
sys.exec_prefix = {venv}
sys.base_prefix = {base}
sys.base_exec_prefix = {base}
site_packages = {site_packages}
if site_packages not in sys.path:
    sys.path.append(site_packages)
app_dir = {app_dir}
os.chdir(app_dir)
if app_dir not in sys.path:
    sys.path.insert(0, app_dir)
os.environ.pop("PYTHONHOME", None)

entrypoint = {entrypoint}
args = {args}
if ":" in entrypoint:
    module_name, callable_name = entrypoint.split(":", 1)
    sys.argv = [module_name, *args]
    entrypoint_object = importlib.import_module(module_name)
    for attribute in callable_name.split("."):
        entrypoint_object = getattr(entrypoint_object, attribute)
else:
    import importlib.metadata as metadata
    matches = [ep for ep in metadata.entry_points(group="console_scripts") if ep.name == entrypoint]
    if not matches:
        raise SystemExit(f"Could not resolve console script entrypoint: {{entrypoint}}")
    if len(matches) > 1:
        raise SystemExit(f"Ambiguous console script entrypoint: {{entrypoint}}")
    selected = matches[0]
    sys.argv = [entrypoint, *args]
    entrypoint_object = importlib.import_module(selected.module)
    for attribute in selected.attr.split("."):
        entrypoint_object = getattr(entrypoint_object, attribute)

raise SystemExit(entrypoint_object())
"#
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::parse_config;

    #[test]
    fn builds_entrypoint_commands_and_bootstrap_script() {
        let python = Path::new("/venv/bin/python");
        assert_eq!(entrypoint_command("script", python, &["a".to_string()]), vec!["script", "a"]);
        let command = entrypoint_command("pkg:main", python, &["a".to_string()]);
        assert_eq!(command[0], "/venv/bin/python");
        assert!(command.contains(&"pkg".to_string()));
        let script = build_bootstrap_script(
            Path::new("/launcher"),
            Path::new("/venv"),
            Path::new("/base"),
            Path::new("/venv/lib/site-packages"),
            Path::new("/app"),
            "pkg:main",
            &["arg".to_string()],
        )
        .unwrap();
        assert!(script.contains("sys.executable = \"/launcher\""));
        assert!(script.contains("entrypoint = \"pkg:main\""));
        assert_eq!(version_parts("3.14.5"), ("3".to_string(), "14".to_string()));
    }

    #[cfg(unix)]
    #[test]
    fn runs_proxy_with_fake_uv_and_finds_python_roots() {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("ivaldi-run-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        let venv = root.join("venv");
        let app = root.join("app");
        std::fs::create_dir_all(&bin).unwrap();
        std::fs::create_dir_all(venv.join("bin")).unwrap();
        std::fs::create_dir_all(&app).unwrap();
        let uv = bin.join("uv");
        std::fs::write(&uv, "#!/bin/sh\nexit 7\n").unwrap();
        std::fs::set_permissions(&uv, std::fs::Permissions::from_mode(0o755)).unwrap();
        let python = venv.join("bin/python");
        std::fs::write(&python, "").unwrap();
        std::fs::write(
            venv.join("pyvenv.cfg"),
            format!("home = {}\n", bin.join("cpython-3.14.5/bin").display()),
        )
        .unwrap();
        let config = parse_config(
            "mode = \"proxy\"\n[app]\nentrypoint = \"pkg:main\"\n[python]\nversion = \"3.14.5\"\n[darwin]\nlocation = \"app\"\nalias = \"app\"\n[linux]\nlocation = \"app\"\nalias = \"app\"\n[windows]\nlocation = \"app\"\nalias = \"app\"\n",
        )
        .unwrap();
        let settings = crate::paths::set_platform_home(config).unwrap();
        let settings = Settings {
            app,
            bin,
            venv,
            uv_cache: root.join("cache"),
            uv,
            python,
            ..settings
        };
        assert_eq!(run_proxy(&settings, &[]).unwrap(), 7);
        let roots = candidate_base_roots(&settings, "3", "14");
        assert!(!roots.is_empty());
        assert_eq!(venv_site_packages(&settings, "3", "14"), settings.venv.join("lib/python3.14/site-packages"));
        assert!(find_libpython(&settings, "3", "14").is_err());
        std::fs::remove_dir_all(root).ok();
    }
}
