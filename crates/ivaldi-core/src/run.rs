use anyhow::{anyhow, bail, Context, Result};
use std::ffi::CString;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::config::Mode;
use crate::paths::Settings;
use crate::security;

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

/// Build the argv for an entrypoint: a `module:callable` spec is run through an embedded Python
/// `-c` runner, while anything else is invoked directly with `args` appended.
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

/// Run the application, dispatching on the configured mode (proxy or in-process executor) and
/// returning the application's exit code.
pub fn run(settings: &Settings, args: &[String], executable: &Path) -> Result<i32> {
    match settings.config.mode {
        Mode::Proxy => run_proxy(settings, args),
        Mode::Executor => run_executor(settings, args, executable),
    }
}

/// Run the application by spawning `uv run` with the pinned interpreter in the app directory,
/// scrubbing `PYTHON*` variables in runtime mode and verifying the installed runtime first.
///
/// Returns the child's exit code (or 1 when it was terminated by a signal).
pub fn run_proxy(settings: &Settings, args: &[String]) -> Result<i32> {
    let python = settings.python.clone();
    let uv = settings
        .uv
        .canonicalize()
        .unwrap_or_else(|_| settings.uv.clone());
    let cache = settings
        .uv_cache
        .canonicalize()
        .unwrap_or_else(|_| settings.uv_cache.clone());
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
    if settings.config.security.is_runtime() {
        for key in security::python_env_keys() {
            command.env_remove(key);
        }
    }
    command.current_dir(&settings.app);
    security::verify_runtime(settings)?;
    let status = command.status().context("could not launch application")?;
    Ok(status.code().unwrap_or(1))
}

/// Split a version string into `(major, minor)`, stripping a leading `v` and defaulting missing
/// parts to `3` and `14`.
fn version_parts(version: &str) -> (String, String) {
    let trimmed = version.trim().trim_start_matches('v');
    let mut parts = trimmed.split('.');
    let major = parts.next().unwrap_or("3").to_string();
    let minor = parts.next().unwrap_or("14").to_string();
    (major, minor)
}

/// Path to the virtual environment's `site-packages` for the host platform.
fn venv_site_packages(settings: &Settings, major: &str, minor: &str) -> PathBuf {
    venv_site_packages_for(settings, major, minor, cfg!(target_os = "windows"))
}

/// Platform-aware `site-packages` path: `Lib/site-packages` on Windows, `lib/pythonX.Y/...`
/// elsewhere.
fn venv_site_packages_for(settings: &Settings, major: &str, minor: &str, windows: bool) -> PathBuf {
    if windows {
        settings.venv.join("Lib").join("site-packages")
    } else {
        settings
            .venv
            .join("lib")
            .join(format!("python{major}.{minor}"))
            .join("site-packages")
    }
}

enum PythonTarget<'a> {
    Code(&'a str),
    Module(&'a str),
    Script(&'a str),
    Stdin,
}

struct PythonInvocation<'a> {
    isolated: bool,
    target: PythonTarget<'a>,
    args: &'a [String],
}

/// Recognise a Python interpreter invocation (`-c`, `-m`, `-` or a script path).
///
/// In executor mode `sys.executable` is the launcher so child processes keep the application's
/// process identity (macOS keychain, TCC, code signing). The launcher therefore has to behave like
/// the Python interpreter that `sys.executable` is expected to be.
fn parse_python_invocation(args: &[String]) -> Option<PythonInvocation<'_>> {
    let mut isolated = false;
    let mut index = 0;
    while index < args.len() {
        let arg = args[index].as_str();
        if let Some((target, consumed)) = python_target(args, index) {
            return Some(PythonInvocation {
                isolated,
                target,
                args: &args[index + consumed..],
            });
        }
        match arg {
            "-I" => {
                isolated = true;
                index += 1;
            }
            "-X" | "-W" => {
                if index + 1 >= args.len() {
                    return None;
                }
                index += 2;
            }
            "-E" | "-s" | "-S" | "-u" | "-B" | "-O" | "-OO" | "-b" | "-bb" | "-d" | "-i" | "-q"
            | "-v" | "-P" | "-R" | "-t" | "-tt" | "-x" => index += 1,
            _ if arg.starts_with("-X") || arg.starts_with("-W") => index += 1,
            _ => return None,
        }
    }
    None
}

/// Match an interpreter target (`-c`, `-m`, `-` or a script path) at `index`, returning the target
/// and how many argv entries it consumed; `None` when `index` is not a target.
fn python_target<'a>(args: &'a [String], index: usize) -> Option<(PythonTarget<'a>, usize)> {
    let arg = args.get(index)?.as_str();
    if arg == "-c" {
        return Some((PythonTarget::Code(args.get(index + 1)?), 2));
    }
    if let Some(code) = arg.strip_prefix("-c").filter(|code| !code.is_empty()) {
        return Some((PythonTarget::Code(code), 1));
    }
    if arg == "-m" {
        return Some((PythonTarget::Module(args.get(index + 1)?), 2));
    }
    if let Some(module) = arg.strip_prefix("-m").filter(|module| !module.is_empty()) {
        return Some((PythonTarget::Module(module), 1));
    }
    if arg == "-" {
        return Some((PythonTarget::Stdin, 1));
    }
    if arg.starts_with('-') {
        return None;
    }
    if arg.ends_with(".py") || Path::new(arg).is_file() {
        return Some((PythonTarget::Script(arg), 1));
    }
    None
}

/// Candidate base-runtime roots for `major`/`minor`: the `home` recorded in `pyvenv.cfg` (and its
/// parent) plus matching `cpython-X.Y*` directories under the managed `bin`.
fn candidate_base_roots(settings: &Settings, major: &str, minor: &str) -> Vec<PathBuf> {
    let mut roots = Vec::new();
    let pyvenv = settings.venv.join("pyvenv.cfg");
    if let Ok(content) = std::fs::read_to_string(&pyvenv) {
        for line in content.lines() {
            if let Some((key, value)) = line.split_once('=') {
                if key.trim() == "home" {
                    let home = PathBuf::from(value.trim());
                    let home_name = home
                        .file_name()
                        .and_then(|name| name.to_str())
                        .unwrap_or("");
                    if home_name == "bin" || home_name == "Scripts" {
                        if let Some(parent) = home.parent() {
                            roots.push(parent.to_path_buf());
                        }
                    }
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

#[cfg(target_os = "windows")]
fn platform_os() -> &'static str {
    "windows"
}

#[cfg(target_os = "macos")]
fn platform_os() -> &'static str {
    "macos"
}

#[cfg(not(any(target_os = "windows", target_os = "macos")))]
fn platform_os() -> &'static str {
    "linux"
}

/// Candidate libpython paths (shared library file names) for a base root, platform-dependent.
fn libpython_candidates(root: &Path, major: &str, minor: &str, os: &str) -> Vec<PathBuf> {
    if os == "windows" {
        vec![
            root.join(format!("python{major}{minor}.dll")),
            root.join(format!("python{major}{minor}t.dll")),
            root.join("python3.dll"),
        ]
    } else if os == "macos" {
        vec![
            root.join("lib")
                .join(format!("libpython{major}.{minor}.dylib")),
            root.join("lib")
                .join(format!("libpython{major}.{minor}t.dylib")),
        ]
    } else {
        vec![
            root.join("lib")
                .join(format!("libpython{major}.{minor}.so.1.0")),
            root.join("lib")
                .join(format!("libpython{major}.{minor}.so")),
            root.join("lib")
                .join(format!("libpython{major}.{minor}t.so.1.0")),
        ]
    }
}

/// Locate libpython in the managed runtime, returning the base root and library path; errors when
/// no candidate exists for the requested version.
fn find_libpython(settings: &Settings, major: &str, minor: &str) -> Result<(PathBuf, PathBuf)> {
    let mut candidates = Vec::new();
    for root in candidate_base_roots(settings, major, minor) {
        for file in libpython_candidates(&root, major, minor, platform_os()) {
            if file.is_file() {
                candidates.push((root.clone(), file));
            }
        }
    }
    candidates.into_iter().next().ok_or_else(|| {
        anyhow!("could not locate libpython for Python {major}.{minor} in the managed runtime")
    })
}

/// Run the application in-process: load the managed libpython, initialize CPython with the
/// launcher as `sys.executable`, execute a generated bootstrap script, and return the exit code.
///
/// Side effects: scrubs `PYTHON*` variables in runtime mode, sets `PYTHONHOME` during
/// initialization, verifies the installed runtime, and deliberately never unloads libpython.
fn run_executor(settings: &Settings, args: &[String], executable: &Path) -> Result<i32> {
    if settings.config.security.is_runtime() {
        security::scrub_process_python_env();
    }
    let (major, minor) = version_parts(&settings.config.python.version);
    let (base_root, libpython) = find_libpython(settings, &major, &minor)?;
    let site_packages = venv_site_packages(settings, &major, &minor);
    if !site_packages.is_dir() {
        bail!(
            "The application virtual environment is missing: {}",
            site_packages.display()
        );
    }

    let launcher = executable
        .canonicalize()
        .unwrap_or_else(|_| executable.to_path_buf());
    let base_root = base_root.canonicalize().unwrap_or(base_root);
    let venv_root = settings
        .venv
        .canonicalize()
        .unwrap_or_else(|_| settings.venv.clone());
    let app_root = settings
        .app
        .canonicalize()
        .unwrap_or_else(|_| settings.app.clone());
    let site_packages = site_packages.canonicalize().unwrap_or(site_packages);
    let layout = BootstrapLayout {
        launcher: &launcher,
        venv: &venv_root,
        base: &base_root,
        site_packages: &site_packages,
        app_dir: &app_root,
        scrub_python_env: settings.config.security.is_runtime(),
    };

    let script = match parse_python_invocation(args) {
        Some(invocation) => build_python_bootstrap_script(&layout, &invocation)?,
        None => build_bootstrap_script(&layout, &settings.config.app.entrypoint, args)?,
    };
    let script =
        CString::new(script).map_err(|_| anyhow!("bootstrap script contains a NUL byte"))?;

    // CPython uses PYTHONHOME during initialization to locate the base stdlib.
    std::env::set_var("PYTHONHOME", &base_root);
    security::verify_runtime(settings)?;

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

    let code = unsafe {
        if let Ok(py_initialize) = library.get::<unsafe extern "C" fn()>(b"Py_Initialize\0") {
            py_initialize();
        } else {
            let py_initialize_ex = library
                .get::<unsafe extern "C" fn(i32)>(b"Py_InitializeEx\0")
                .context("libpython does not export Py_Initialize or Py_InitializeEx")?;
            py_initialize_ex(1);
        }
        std::env::remove_var("PYTHONHOME");

        let py_run = library
            .get::<unsafe extern "C" fn(*const std::ffi::c_char, *mut std::ffi::c_void) -> i32>(
                b"PyRun_SimpleStringFlags\0",
            )?;
        let py_err_print = library.get::<unsafe extern "C" fn()>(b"PyErr_Print\0")?;
        let py_finalize = library.get::<unsafe extern "C" fn() -> i32>(b"Py_FinalizeEx\0")?;

        let result = py_run(script.as_ptr(), std::ptr::null_mut());
        if result != 0 {
            py_err_print();
            let _ = py_finalize();
            1
        } else {
            let code = std::env::var("IVALDI_EXIT_CODE")
                .ok()
                .and_then(|value| value.parse::<i32>().ok())
                .unwrap_or(0);
            std::env::remove_var("IVALDI_EXIT_CODE");
            let _ = py_finalize();
            code
        }
    };
    // Keep libpython loaded: CPython registers thread-local destructors that point into it, so
    // unloading it makes thread teardown jump into unmapped memory.
    std::mem::forget(library);
    Ok(code)
}

struct BootstrapLayout<'a> {
    launcher: &'a Path,
    venv: &'a Path,
    base: &'a Path,
    site_packages: &'a Path,
    app_dir: &'a Path,
    scrub_python_env: bool,
}

/// Python lines shared by the application and interpreter bootstrap scripts.
///
/// `sys.executable` stays the launcher: it carries the signed application identity that macOS
/// keychain and TCC prompts are attributed to, including in child processes.
fn bootstrap_preamble(layout: &BootstrapLayout) -> Result<String> {
    let literal = |value: &str| -> Result<String> { Ok(serde_json::to_string(value)?) };
    let launcher = literal(&layout.launcher.to_string_lossy())?;
    let venv = literal(&layout.venv.to_string_lossy())?;
    let base = literal(&layout.base.to_string_lossy())?;
    let site_packages = literal(&layout.site_packages.to_string_lossy())?;
    let scrub = if layout.scrub_python_env {
        "for _ivaldi_key in [key for key in os.environ if key.startswith(\"PYTHON\")]:\n    os.environ.pop(_ivaldi_key, None)\n".to_string()
    } else {
        "os.environ.pop(\"PYTHONHOME\", None)\n".to_string()
    };

    Ok(format!(
        r#"import os
import sys

sys.executable = {launcher}
sys._base_executable = {launcher}
sys.prefix = {venv}
sys.exec_prefix = {venv}
sys.base_prefix = {base}
sys.base_exec_prefix = {base}
site_packages = {site_packages}
if site_packages not in sys.path:
    sys.path.append(site_packages)
{scrub}"#
    ))
}

/// Generate the bootstrap script for a normal application run: resolve the entrypoint (a
/// `module:callable` spec or a `console_scripts` name), invoke it, and record the exit code in
/// `IVALDI_EXIT_CODE`.
fn build_bootstrap_script(
    layout: &BootstrapLayout,
    entrypoint: &str,
    args: &[String],
) -> Result<String> {
    let literal = |value: &str| -> Result<String> { Ok(serde_json::to_string(value)?) };
    let preamble = bootstrap_preamble(layout)?;
    let app_dir = literal(&layout.app_dir.to_string_lossy())?;
    let entrypoint = literal(entrypoint)?;
    let args = serde_json::to_string(args)?;

    Ok(format!(
        r#"
{preamble}
import importlib

app_dir = {app_dir}
os.chdir(app_dir)
if app_dir not in sys.path:
    sys.path.insert(0, app_dir)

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

try:
    result = entrypoint_object()
    exit_code = 0 if result is None else result
except SystemExit as error:
    exit_code = error.code
if exit_code is None:
    exit_code = 0
if not isinstance(exit_code, int):
    print(exit_code, file=sys.stderr)
    exit_code = 1
os.environ["IVALDI_EXIT_CODE"] = str(exit_code)
"#
    ))
}

/// Generate the bootstrap script that emulates a Python interpreter invocation (`-c`, `-m`, a
/// script path or stdin), recording the resulting exit code in `IVALDI_EXIT_CODE`.
fn build_python_bootstrap_script(
    layout: &BootstrapLayout,
    invocation: &PythonInvocation,
) -> Result<String> {
    let literal = |value: &str| -> Result<String> { Ok(serde_json::to_string(value)?) };
    let preamble = bootstrap_preamble(layout)?;
    let args = serde_json::to_string(invocation.args)?;
    let cwd_path = if invocation.isolated {
        ""
    } else {
        "sys.path.insert(0, \"\")\n"
    };
    let script_path = if invocation.isolated {
        ""
    } else {
        "sys.path.insert(0, os.path.dirname(os.path.abspath(_ivaldi_script)))\n"
    };
    let body = match invocation.target {
        PythonTarget::Code(code) => format!(
            r#"sys.argv = ["-c", *{args}]
{cwd_path}exec(compile({code}, "<string>", "exec"))"#,
            code = literal(code)?,
        ),
        PythonTarget::Module(module) => format!(
            r#"import runpy

sys.argv = [{module}, *{args}]
{cwd_path}runpy.run_module({module}, run_name="__main__", alter_sys=True)"#,
            module = literal(module)?,
        ),
        PythonTarget::Script(script) => format!(
            r#"import runpy

_ivaldi_script = {script}
sys.argv = [_ivaldi_script, *{args}]
{script_path}runpy.run_path(_ivaldi_script, run_name="__main__")"#,
            script = literal(script)?,
        ),
        PythonTarget::Stdin => format!(
            r#"sys.argv = ["-", *{args}]
{cwd_path}exec(compile(sys.stdin.read(), "<stdin>", "exec"))"#,
        ),
    };
    let body = body
        .lines()
        .map(|line| format!("    {line}"))
        .collect::<Vec<_>>()
        .join("\n");

    Ok(format!(
        r#"
{preamble}
try:
{body}
    _ivaldi_exit_code = 0
except SystemExit as _ivaldi_error:
    _ivaldi_exit_code = _ivaldi_error.code
if _ivaldi_exit_code is None:
    _ivaldi_exit_code = 0
if not isinstance(_ivaldi_exit_code, int):
    print(_ivaldi_exit_code, file=sys.stderr)
    _ivaldi_exit_code = 1
os.environ["IVALDI_EXIT_CODE"] = str(_ivaldi_exit_code)
"#
    ))
}

#[cfg(test)]
pub(crate) static ENV_TEST_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::config::parse_config;

    #[test]
    fn builds_entrypoint_commands_and_bootstrap_script() -> Result<(), Box<dyn std::error::Error>> {
        let python = Path::new("/venv/bin/python");
        assert_eq!(
            entrypoint_command("script", python, &["a".to_string()]),
            vec!["script", "a"]
        );
        let command = entrypoint_command("pkg:main", python, &["a".to_string()]);
        assert_eq!(command[0], "/venv/bin/python");
        assert!(command.contains(&"pkg".to_string()));
        let layout = BootstrapLayout {
            launcher: Path::new("/launcher"),
            venv: Path::new("/venv"),
            base: Path::new("/base"),
            site_packages: Path::new("/venv/lib/site-packages"),
            app_dir: Path::new("/app"),
            scrub_python_env: false,
        };
        let script = build_bootstrap_script(&layout, "pkg:main", &["arg".to_string()])?;
        assert!(script.contains("sys.executable = \"/launcher\""));
        assert!(script.contains("entrypoint = \"pkg:main\""));
        assert_eq!(version_parts("3.14.5"), ("3".to_string(), "14".to_string()));

        let args = |values: &[&str]| {
            values
                .iter()
                .map(|value| value.to_string())
                .collect::<Vec<_>>()
        };
        let code_args = args(&["-c", "print(1)", "a"]);
        let invocation = parse_python_invocation(&code_args).ok_or("missing code invocation")?;
        assert!(matches!(invocation.target, PythonTarget::Code("print(1)")));
        assert_eq!(invocation.args, ["a".to_string()]);
        let isolated_args = args(&["-I", "-c", "pass"]);
        assert!(
            parse_python_invocation(&isolated_args)
                .ok_or("missing isolated invocation")?
                .isolated
        );
        let module_args = args(&["-m", "pkg.mod", "a"]);
        let invocation =
            parse_python_invocation(&module_args).ok_or("missing module invocation")?;
        assert!(matches!(invocation.target, PythonTarget::Module("pkg.mod")));
        let script_args = args(&["/tmp/script.py", "a"]);
        let script_invocation =
            parse_python_invocation(&script_args).ok_or("missing script invocation")?;
        assert!(matches!(
            script_invocation.target,
            PythonTarget::Script("/tmp/script.py")
        ));
        let stdin_args = args(&["-"]);
        assert!(matches!(
            parse_python_invocation(&stdin_args)
                .ok_or("missing stdin invocation")?
                .target,
            PythonTarget::Stdin
        ));
        let app_args = args(&["aura", "me@example.com"]);
        assert!(parse_python_invocation(&app_args).is_none());
        let help_args = args(&["--help"]);
        assert!(parse_python_invocation(&help_args).is_none());
        assert!(parse_python_invocation(&[]).is_none());

        let python_script = build_python_bootstrap_script(&layout, &script_invocation)?;
        assert!(python_script.contains("sys.executable = \"/launcher\""));
        assert!(python_script.contains("runpy.run_path(_ivaldi_script, run_name=\"__main__\")"));
        let root = Path::new("/base");
        assert_eq!(
            libpython_candidates(root, "3", "14", "windows"),
            vec![
                PathBuf::from("/base/python314.dll"),
                PathBuf::from("/base/python314t.dll"),
                PathBuf::from("/base/python3.dll"),
            ]
        );
        assert_eq!(
            libpython_candidates(root, "3", "14", "macos"),
            vec![
                PathBuf::from("/base/lib/libpython3.14.dylib"),
                PathBuf::from("/base/lib/libpython3.14t.dylib"),
            ]
        );
        assert_eq!(
            libpython_candidates(root, "3", "14", "linux"),
            vec![
                PathBuf::from("/base/lib/libpython3.14.so.1.0"),
                PathBuf::from("/base/lib/libpython3.14.so"),
                PathBuf::from("/base/lib/libpython3.14t.so.1.0"),
            ]
        );
        Ok(())
    }

    #[test]
    fn parses_interpreter_flags_and_attached_targets() -> Result<(), Box<dyn std::error::Error>> {
        let args = |values: &[&str]| {
            values
                .iter()
                .map(|value| value.to_string())
                .collect::<Vec<_>>()
        };
        let flagged = args(&[
            "-v", "-E", "-s", "-S", "-u", "-B", "-O", "-OO", "-b", "-bb", "-d", "-i", "-q", "-P",
            "-R", "-t", "-tt", "-x", "-X", "dev", "-W", "error", "-Xutf8", "-Wignore", "-c",
            "pass",
        ]);
        let invocation = parse_python_invocation(&flagged).ok_or("missing flagged invocation")?;
        assert!(matches!(invocation.target, PythonTarget::Code("pass")));
        let attached_code = args(&["-cpass"]);
        assert!(matches!(
            parse_python_invocation(&attached_code)
                .ok_or("missing attached code")?
                .target,
            PythonTarget::Code("pass")
        ));
        let attached_module = args(&["-mpkg.mod"]);
        assert!(matches!(
            parse_python_invocation(&attached_module)
                .ok_or("missing attached module")?
                .target,
            PythonTarget::Module("pkg.mod")
        ));
        let missing_x = args(&["-X"]);
        assert!(parse_python_invocation(&missing_x).is_none());
        let missing_w = args(&["-W"]);
        assert!(parse_python_invocation(&missing_w).is_none());

        let layout = BootstrapLayout {
            launcher: Path::new("/launcher"),
            venv: Path::new("/venv"),
            base: Path::new("/base"),
            site_packages: Path::new("/venv/lib/site-packages"),
            app_dir: Path::new("/app"),
            scrub_python_env: false,
        };
        let stdin_args = args(&["-"]);
        let stdin = parse_python_invocation(&stdin_args).ok_or("missing stdin invocation")?;
        let python_script = build_python_bootstrap_script(&layout, &stdin)?;
        assert!(python_script.contains("sys.stdin.read()"));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn runs_proxy_with_fake_uv_and_finds_python_roots() -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("ivaldi-run-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        let venv = root.join("venv");
        let app = root.join("app");
        std::fs::create_dir_all(&bin)?;
        std::fs::create_dir_all(venv.join("bin"))?;
        std::fs::create_dir_all(&app)?;
        let uv = bin.join("uv");
        std::fs::write(&uv, "#!/bin/sh\nexit 7\n")?;
        std::fs::set_permissions(&uv, std::fs::Permissions::from_mode(0o755))?;
        crate::settle_script();
        let python = venv.join("bin/python");
        std::fs::write(&python, "")?;
        std::fs::write(
            venv.join("pyvenv.cfg"),
            format!("home = {}\n", bin.join("cpython-3.14.5/bin").display()),
        )?;
        let config = parse_config(
            "[app]\nmode = \"proxy\"\nentrypoint = \"pkg:main\"\n[python]\nversion = \"3.14.5\"\n[darwin]\nlocation = \"app\"\nalias = \"app\"\n[linux]\nlocation = \"app\"\nalias = \"app\"\n[windows]\nlocation = \"app\"\nalias = \"app\"\n",
        )
        ?;
        let settings = crate::paths::set_platform_home(config)?;
        let settings = Settings {
            app,
            bin,
            venv,
            uv_cache: root.join("cache"),
            uv,
            python,
            ..settings
        };
        assert_eq!(run_proxy(&settings, &[])?, 7);
        std::fs::create_dir_all(settings.bin.join("cpython-3.14.5/bin"))?;
        let roots = candidate_base_roots(&settings, "3", "14");
        assert!(!roots.is_empty());
        std::fs::write(
            settings.venv.join("pyvenv.cfg"),
            format!("home = {}\n", settings.bin.join("cpython-3.14.5").display()),
        )?;
        std::fs::create_dir_all(settings.bin.join("cpython-3.14.5/bin"))?;
        let _ = candidate_base_roots(&settings, "3", "14");
        assert_eq!(
            venv_site_packages(&settings, "3", "14"),
            settings.venv.join("lib/python3.14/site-packages")
        );
        assert!(find_libpython(&settings, "3", "14").is_err());
        std::fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[test]
    fn strict_bootstrap_preamble_scrubs_python_env() -> Result<(), Box<dyn std::error::Error>> {
        let strict = BootstrapLayout {
            launcher: Path::new("/launcher"),
            venv: Path::new("/venv"),
            base: Path::new("/base"),
            site_packages: Path::new("/venv/lib/site-packages"),
            app_dir: Path::new("/app"),
            scrub_python_env: true,
        };
        let script = bootstrap_preamble(&strict)?;
        assert!(script.contains("key.startswith(\"PYTHON\")"));
        assert!(!script.contains("os.environ.pop(\"PYTHONHOME\", None)"));

        let default = BootstrapLayout {
            scrub_python_env: false,
            ..strict
        };
        let script = bootstrap_preamble(&default)?;
        assert!(script.contains("os.environ.pop(\"PYTHONHOME\", None)"));
        assert!(!script.contains("key.startswith(\"PYTHON\")"));
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn strict_proxy_removes_python_env_vars() -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt;
        let _guard = super::ENV_TEST_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let root = std::env::temp_dir().join(format!("ivaldi-run-env-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        let venv = root.join("venv");
        let app = root.join("app");
        std::fs::create_dir_all(&bin)?;
        std::fs::create_dir_all(venv.join("bin"))?;
        std::fs::create_dir_all(&app)?;
        let uv = bin.join("uv");
        std::fs::write(
            &uv,
            "#!/bin/sh\nif [ -n \"$PYTHONPATH\" ]; then exit 42; fi\nexit 0\n",
        )?;
        std::fs::set_permissions(&uv, std::fs::Permissions::from_mode(0o755))?;
        crate::settle_script();
        let python = venv.join("bin/python");
        std::fs::write(&python, "")?;
        let config = parse_config(
            "[app]\nsecurity = \"runtime\"\nmode = \"proxy\"\nentrypoint = \"pkg:main\"\n[python]\nversion = \"3.14.5\"\n[darwin]\nlocation = \"app\"\nalias = \"app\"\n[linux]\nlocation = \"app\"\nalias = \"app\"\n[windows]\nlocation = \"app\"\nalias = \"app\"\n",
        )?;
        let settings = crate::paths::set_platform_home(config)?;
        let location = root.join("location");
        let installed_dist = app.join("dist");
        let trusted_dist = location.join("dist");
        std::fs::create_dir_all(&installed_dist)?;
        std::fs::create_dir_all(&trusted_dist)?;
        std::fs::write(installed_dist.join("ivaldi.toml"), "config")?;
        crate::security::write_dist_manifest(&installed_dist)?;
        std::fs::copy(
            installed_dist.join(crate::security::DIST_MANIFEST),
            trusted_dist.join(crate::security::DIST_MANIFEST),
        )?;
        let mut settings = Settings {
            location,
            app,
            bin,
            venv,
            uv_cache: root.join("cache"),
            dist: installed_dist,
            uv,
            python,
            ..settings
        };
        crate::security::write_runtime_manifest(&settings.app)?;
        std::env::set_var("PYTHONPATH", "/tmp/ivaldi-polluted");
        assert_eq!(run_proxy(&settings, &[])?, 0);
        // Default tier passes the parent environment through unchanged.
        settings.config.security = crate::config::Security::Default;
        assert_eq!(run_proxy(&settings, &[])?, 42);
        std::env::remove_var("PYTHONPATH");
        std::fs::remove_dir_all(root).ok();
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod executor_tests {
    use super::*;
    use crate::config::parse_config;

    fn find_managed_python() -> Option<PathBuf> {
        let output = std::process::Command::new("uv")
            .args(["python", "find", "3.14.5", "--managed-python"])
            .output()
            .ok()?;
        if !output.status.success() {
            return None;
        }
        let path = PathBuf::from(String::from_utf8_lossy(&output.stdout).trim());
        if path.is_file() {
            Some(path)
        } else {
            None
        }
    }

    #[test]
    fn runs_executor_in_process_with_real_libpython() -> Result<(), Box<dyn std::error::Error>> {
        let _guard = super::ENV_TEST_LOCK
            .lock()
            .unwrap_or_else(|error| error.into_inner());
        let Some(managed_python) = find_managed_python() else {
            return Ok(());
        };
        let root =
            std::env::temp_dir().join(format!("ivaldi-executor-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let app = root.join("app");
        let venv = root.join("venv");
        let site = venv.join("lib/python3.14/site-packages");
        std::fs::create_dir_all(&site)?;
        std::fs::create_dir_all(&app)?;
        std::fs::create_dir_all(venv.join("bin"))?;
        let venv_python = venv.join("bin/python3.14");
        std::os::unix::fs::symlink(&managed_python, &venv_python)?;
        let executable = root.join("launcher");
        std::fs::write(&executable, "")?;
        let expected_executable = executable.canonicalize()?;
        let identity = format!(
            "import sys\nassert sys.executable == {executable:?}\n",
            executable = expected_executable.to_string_lossy(),
        );
        std::fs::write(
            site.join("demo_mod.py"),
            format!("{identity}\ndef main():\n    return 7\n"),
        )?;
        std::fs::write(
            site.join("demo_module.py"),
            format!("{identity}raise SystemExit(12)\n"),
        )?;
        let script = app.join("demo_script.py");
        std::fs::write(&script, format!("{identity}raise SystemExit(11)\n"))?;
        std::fs::write(
            venv.join("pyvenv.cfg"),
            format!(
                "home = {}\n",
                managed_python.parent().ok_or("missing parent")?.display()
            ),
        )?;
        let config = parse_config(
            "[app]\nmode = \"executor\"\nsecurity = \"runtime\"\nentrypoint = \"demo_mod:main\"\n[python]\nversion = \"3.14.5\"\n[darwin]\nlocation = \"app\"\nalias = \"app\"\n[linux]\nlocation = \"app\"\nalias = \"app\"\n[windows]\nlocation = \"app\"\nalias = \"app\"\n",
        )
        ?;
        let mut settings = crate::paths::set_platform_home(config)?;
        settings.app = app;
        settings.venv = venv;
        settings.bin = root.join("bin");
        settings.python = settings.venv.join("bin/python");
        let location = root.join("location");
        let installed_dist = settings.app.join("dist");
        let trusted_dist = location.join("dist");
        std::fs::create_dir_all(&installed_dist)?;
        std::fs::create_dir_all(&trusted_dist)?;
        std::fs::write(installed_dist.join("ivaldi.toml"), "config")?;
        crate::security::write_dist_manifest(&installed_dist)?;
        std::fs::copy(
            installed_dist.join(crate::security::DIST_MANIFEST),
            trusted_dist.join(crate::security::DIST_MANIFEST),
        )?;
        settings.location = location;
        settings.dist = installed_dist;
        crate::security::write_runtime_manifest(&settings.app)?;
        let code = run_executor(&settings, &["a".to_string()], &executable)?;
        assert_eq!(code, 7);

        let code = run_executor(
            &settings,
            &[
                "-I".to_string(),
                "-c".to_string(),
                format!("{identity}assert sys.argv == ['-c', 'x']\nraise SystemExit(13)\n"),
                "x".to_string(),
            ],
            &executable,
        )?;
        assert_eq!(code, 13);
        let code = run_executor(
            &settings,
            &[script.to_string_lossy().into_owned()],
            &executable,
        )?;
        assert_eq!(code, 11);
        let code = run_executor(
            &settings,
            &["-m".to_string(), "demo_module".to_string()],
            &executable,
        )?;
        assert_eq!(code, 12);
        let code = run_executor(
            &settings,
            &["-c".to_string(), "raise RuntimeError('boom')".to_string()],
            &executable,
        )?;
        assert_eq!(code, 1);
        let _ = std::fs::remove_dir_all(root);
        Ok(())
    }
}

#[cfg(all(test, unix))]
mod coverage_tests {
    use super::*;
    use crate::config::parse_config;

    #[cfg(unix)]
    #[test]
    fn dispatches_run_and_handles_missing_venv_and_candidates(
    ) -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt;
        let root = std::env::temp_dir().join(format!("ivaldi-run-cov-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let bin = root.join("bin");
        let venv = root.join("venv");
        let app = root.join("app");
        std::fs::create_dir_all(&bin)?;
        std::fs::create_dir_all(venv.join("bin"))?;
        std::fs::create_dir_all(&app)?;
        let uv = bin.join("uv");
        std::fs::write(&uv, "#!/bin/sh\nexit 3\n")?;
        std::fs::set_permissions(&uv, std::fs::Permissions::from_mode(0o755))?;
        crate::settle_script();
        let python = venv.join("bin/python");
        std::fs::write(&python, "")?;
        let config = parse_config(
            "[app]\nmode = \"proxy\"\nentrypoint = \"pkg:main\"\n[python]\nversion = \"3.14.5\"\n[darwin]\nlocation = \"app\"\nalias = \"app\"\n[linux]\nlocation = \"app\"\nalias = \"app\"\n[windows]\nlocation = \"app\"\nalias = \"app\"\n",
        )
        ?;
        let settings = crate::paths::set_platform_home(config)?;
        let mut settings = Settings {
            app,
            bin,
            venv,
            uv_cache: root.join("cache"),
            uv,
            python,
            ..settings
        };
        assert_eq!(run(&settings, &[], &root.join("launcher"))?, 3);
        settings.config.mode = Mode::Executor;
        assert!(run(&settings, &[], &root.join("launcher")).is_err());
        std::fs::create_dir_all(settings.venv.join("lib/python3.14/site-packages"))?;
        let base = root.join("base");
        std::fs::create_dir_all(base.join("bin"))?;
        std::fs::write(
            settings.venv.join("pyvenv.cfg"),
            format!("home = {}\n", base.join("bin").display()),
        )?;
        std::fs::create_dir_all(base.join("lib"))?;
        #[cfg(target_os = "macos")]
        std::fs::write(base.join("lib/libpython3.14.dylib"), "")?;
        #[cfg(target_os = "linux")]
        std::fs::write(base.join("lib/libpython3.14.so.1.0"), "")?;
        assert_eq!(
            venv_site_packages_for(&settings, "3", "14", true),
            settings.venv.join("Lib/site-packages")
        );
        let site_packages = settings.venv.join("lib/python3.14/site-packages");
        std::fs::remove_dir_all(&site_packages)?;
        let error = run_executor(&settings, &[], &root.join("launcher"))
            .err()
            .ok_or("expected missing site-packages error")?
            .to_string();
        assert!(error.contains("virtual environment is missing"), "{error}");
        std::fs::create_dir_all(&site_packages)?;
        let original_app = settings.app.clone();
        settings.app = root.join("missing-app");
        let error = run_executor(&settings, &[], &root.join("missing-launcher"))
            .err()
            .ok_or("expected libpython load error")?
            .to_string();
        assert!(error.contains("could not load libpython"), "{error}");
        settings.app = original_app;
        let (found_base, found_lib) = find_libpython(&settings, "3", "14")?;
        assert_eq!(found_base, base);
        assert!(found_lib.is_file());
        std::fs::remove_dir_all(root).ok();
        Ok(())
    }
}
