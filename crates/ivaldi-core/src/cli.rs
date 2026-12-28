use anyhow::{anyhow, bail, Context, Result};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};

use crate::assemble::assemble_launcher;
use crate::build::{
    build_project_wheel, dependency_wheel_command, get_configured_extras, get_executable_name,
    prepare_build, wheel_requirement,
};
use crate::collect::collect_relative_paths;
use crate::commands::{
    admin_mode_name, application_command, build_command, install_command, run_command,
};
use crate::config::{load_config, validate_location};
use crate::install::{install_all, is_installed as is_installed_settings, uninstall};
use crate::paths::set_platform_home;
use crate::settings::{
    check_application_location, extract_pyproject_config_json, format_toml_key,
    format_toml_value as format_toml_value_text, is_installed_paths, parse_settings_json,
    platform_directories, write_ivaldi_config_json,
};
use crate::version::resolve_project_version;

/// Usage text printed by the `ivaldi` command-line interface.
pub const USAGE: &str = "Usage: ivaldi {build,install,run} [args ...]";

/// Runs the command-line interface for `location` and returns its exit code.
///
/// Hidden `__api` and `__application` commands provide the JSON bridge used by the
/// pure-Python package shim.
pub fn run(location: &Path, args: &[String]) -> Result<i32> {
    match args.first().map(String::as_str) {
        Some("__api") => run_api(&args[1..]),
        Some("__application") => run_hidden_application(location, &args[1..]),
        Some("--version") => {
            println!("{}", env!("CARGO_PKG_VERSION"));
            Ok(0)
        }
        _ => run_command_line(location, args),
    }
}

/// Dispatches normal CLI commands (`build`, `install`, `run`, and help).
fn run_command_line(location: &Path, args: &[String]) -> Result<i32> {
    if args.is_empty() || args[0] == "-h" || args[0] == "--help" {
        println!("{USAGE}");
        return Ok(0);
    }
    let command = args[0].as_str();
    let command_args = &args[1..];
    if command == "run" {
        return run_command(location, command_args);
    }
    if !command_args.is_empty() {
        bail!("{command} does not accept arguments\n{USAGE}");
    }
    if command == "build" {
        build_command(location)?;
        return Ok(0);
    }
    if command == "install" {
        install_command(location)?;
        return Ok(0);
    }
    bail!("Unknown command: {command}\n{USAGE}")
}

/// Runs the hidden `__application` command, forwarding application arguments and an optional
/// executable override to [`application_command`].
fn run_hidden_application(location: &Path, args: &[String]) -> Result<i32> {
    let mut executable: Option<PathBuf> = None;
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--" => {
                index += 1;
                break;
            }
            "--executable" => {
                let value = args
                    .get(index + 1)
                    .ok_or_else(|| anyhow!("missing value for --executable"))?;
                executable = Some(PathBuf::from(value));
                index += 2;
            }
            other => bail!("unexpected __application argument: {other}"),
        }
    }
    application_command(location, &args[index..], executable.as_deref())
}

/// Reads a JSON argument array from stdin, dispatches the requested API function, and prints a
/// JSON response envelope. Returns 0 on success and 1 on an API error.
fn run_api(args: &[String]) -> Result<i32> {
    let function = args
        .first()
        .map(String::as_str)
        .ok_or_else(|| anyhow!("missing API function name"))?;
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .context("could not read API request from stdin")?;
    let (code, response) = api_response(function, &input);
    println!("{response}");
    Ok(code)
}

/// Builds a JSON response envelope for an API request without reading from or writing to stdio.
fn api_response(function: &str, input: &str) -> (i32, String) {
    let result = serde_json::from_str::<Vec<Value>>(input)
        .map_err(anyhow::Error::from)
        .and_then(|args| dispatch_api(function, &args));
    match result {
        Ok(result) => (0, json!({ "ok": true, "result": result }).to_string()),
        Err(error) => (
            1,
            json!({ "ok": false, "error": error.to_string() }).to_string(),
        ),
    }
}

/// Dispatches one JSON-backed API function to the Rust core.
fn dispatch_api(function: &str, args: &[Value]) -> Result<Value> {
    match function {
        "assemble_launcher" => {
            let host = string_arg(args, 0, "host")?;
            let dist = string_arg(args, 1, "dist")?;
            let output = string_arg(args, 2, "output")?;
            let metadata_json = optional_string_arg(args, 3, "metadata_json")?;
            assemble_launcher(
                Path::new(&host),
                Path::new(&dist),
                Path::new(&output),
                metadata_json.as_deref(),
            )?;
            Ok(Value::Null)
        }
        "validate_location" => {
            validate_location(&string_arg(args, 0, "location")?)?;
            Ok(Value::Null)
        }
        "load_config_dict" => load_config_dict(&string_arg(args, 0, "path")?),
        "platform_paths" => platform_paths(&string_arg(args, 0, "config_path")?),
        "is_installed" => {
            let config_path = string_arg(args, 0, "config_path")?;
            let bundled_dist = string_arg(args, 1, "bundled_dist")?;
            let config = load_config(Path::new(&config_path))?;
            let mut settings = set_platform_home(config)?;
            settings.dist = PathBuf::from(bundled_dist);
            Ok(json!(is_installed_settings(&settings)))
        }
        "install_runtime" => {
            let config_path = string_arg(args, 0, "config_path")?;
            let bundled_dist = string_arg(args, 1, "bundled_dist")?;
            let executable = optional_string_arg(args, 2, "executable")?;
            let config = load_config(Path::new(&config_path))?;
            let mut settings = set_platform_home(config)?;
            install_all(
                &mut settings,
                Path::new(&bundled_dist),
                executable.as_deref().map(Path::new),
            )?;
            Ok(Value::Null)
        }
        "uninstall" => {
            let config_path = string_arg(args, 0, "config_path")?;
            let config = load_config(Path::new(&config_path))?;
            let settings = set_platform_home(config)?;
            uninstall(&settings)?;
            Ok(Value::Null)
        }
        "project_version" => {
            let project = string_arg(args, 0, "project")?;
            let dist = string_arg(args, 1, "dist")?;
            let fallback = string_arg(args, 2, "fallback")?;
            let (version, used_fallback) =
                resolve_project_version(Path::new(&project), Path::new(&dist), &fallback)?;
            Ok(json!([version, used_fallback]))
        }
        "collect_files" => {
            let project = string_arg(args, 0, "project")?;
            let include = string_vec_arg(args, 1, "include")?;
            let exclude = string_vec_arg(args, 2, "exclude")?;
            let files = collect_relative_paths(Path::new(&project), &include, &exclude)?;
            Ok(json!(files))
        }
        "prepare_build" => {
            let project = string_arg(args, 0, "project")?;
            let stage = string_arg(args, 1, "stage")?;
            let dist = string_arg(args, 2, "dist")?;
            prepare_build(Path::new(&project), Path::new(&stage), Path::new(&dist))?;
            Ok(Value::Null)
        }
        "build_project_wheel" => {
            let uv = string_arg(args, 0, "uv")?;
            let stage = string_arg(args, 1, "stage")?;
            let dist = string_arg(args, 2, "dist")?;
            let wheel = build_project_wheel(Path::new(&uv), Path::new(&stage), Path::new(&dist))?;
            Ok(json!(wheel))
        }
        "configured_extras" => {
            let stage = string_arg(args, 0, "stage")?;
            let all_extras = bool_arg(args, 1, "all_extras")?;
            let extras = get_configured_extras(Path::new(&stage), all_extras)?;
            Ok(json!(extras))
        }
        "executable_name" => {
            let alias = optional_string_arg(args, 0, "alias")?;
            let name = optional_string_arg(args, 1, "name")?;
            let project_name = string_arg(args, 2, "project_name")?;
            let is_windows = bool_arg(args, 3, "is_windows")?;
            Ok(json!(get_executable_name(
                alias.as_deref(),
                name.as_deref(),
                &project_name,
                is_windows
            )))
        }
        "dependency_wheel_command" => {
            let uv = string_arg(args, 0, "uv")?;
            let uv_build_args = string_vec_arg(args, 1, "uv_build_args")?;
            let uvx_build_args = string_vec_arg(args, 2, "uvx_build_args")?;
            let requirement = string_arg(args, 3, "requirement")?;
            let dist = string_arg(args, 4, "dist")?;
            let python_version = optional_string_arg(args, 5, "python_version")?;
            let command = dependency_wheel_command(
                &uv,
                &uv_build_args,
                &uvx_build_args,
                python_version.as_deref(),
                &requirement,
                &dist,
            );
            Ok(json!(command))
        }
        "wheel_requirement" => {
            let wheel = string_arg(args, 0, "wheel")?;
            let all_extras = bool_arg(args, 1, "all_extras")?;
            let requirement = wheel_requirement(Path::new(&wheel), all_extras)?;
            Ok(json!(requirement))
        }
        "format_toml_value" => {
            let json_value = string_arg(args, 0, "json_value")?;
            let value: Value = serde_json::from_str(&json_value)?;
            Ok(json!(format_toml_value_text(&value)?))
        }
        "format_toml_key" => {
            let key = string_arg(args, 0, "key")?;
            Ok(json!(format_toml_key(&key)))
        }
        "platform_directories_json" => {
            let system = string_arg(args, 0, "system")?;
            let home = string_arg(args, 1, "home")?;
            let location = string_arg(args, 2, "location")?;
            let env = map_arg(args, 3, "env")?;
            let directories = platform_directories(&system, Path::new(&home), &location, &env)?;
            Ok(json!(serde_json::to_string(&directories)?))
        }
        "check_application_location_rs" => {
            check_application_location(&string_arg(args, 0, "location")?)?;
            Ok(Value::Null)
        }
        "is_installed_paths_rs" => {
            let app = string_arg(args, 0, "app")?;
            let dist = string_arg(args, 1, "dist")?;
            Ok(json!(is_installed_paths(Path::new(&app), Path::new(&dist))))
        }
        "parse_settings_json_rs" => {
            let config_path = string_arg(args, 0, "config_path")?;
            let system = string_arg(args, 1, "system")?;
            Ok(json!(parse_settings_json(
                Path::new(&config_path),
                &system
            )?))
        }
        "write_ivaldi_config_json_rs" => {
            let json_config = string_arg(args, 0, "json_config")?;
            let destination = string_arg(args, 1, "destination")?;
            let schema_url = string_arg(args, 2, "schema_url")?;
            write_ivaldi_config_json(&json_config, Path::new(&destination), &schema_url)?;
            Ok(Value::Null)
        }
        "extract_pyproject_config_json_rs" => {
            let pyproject = string_arg(args, 0, "pyproject")?;
            let destination = string_arg(args, 1, "destination")?;
            let schema_url = string_arg(args, 2, "schema_url")?;
            Ok(json!(extract_pyproject_config_json(
                Path::new(&pyproject),
                Path::new(&destination),
                &schema_url
            )?))
        }
        "version" => Ok(json!(env!("CARGO_PKG_VERSION"))),
        other => bail!("Unknown API function: {other}"),
    }
}

/// Builds the configuration dictionary exposed by `ivaldi._ivaldi.load_config_dict`.
fn load_config_dict(path: &str) -> Result<Value> {
    let config = load_config(Path::new(path))?;
    Ok(json!({
        "mode": match config.mode {
            crate::config::Mode::Proxy => "proxy",
            crate::config::Mode::Executor => "executor",
        },
        "security": config.security.as_str(),
        "entrypoint": config.app.entrypoint,
        "app_version": config.app.version,
        "include_wheels": config.app.include_wheels,
        "all_extras": config.app.all_extras,
        "python_version": config.python.version,
        "python_install_args": config.python.install_args,
        "uv_version": config.uv.version,
        "uv_repo": config.uv.repo,
        "uv_install_args": config.uv.install_args,
        "platform_name": config.platform.name,
        "platform_location": config.platform.location,
        "platform_alias": config.platform.alias,
        "platform_add_to_path": config.platform.add_to_path,
        "platform_admin": admin_mode_name(config.platform.admin),
        "platform_skip_broken": config.platform.skip_broken,
    }))
}

/// Builds the platform paths dictionary exposed by `ivaldi._ivaldi.platform_paths`.
fn platform_paths(config_path: &str) -> Result<Value> {
    let config = load_config(Path::new(config_path))?;
    let settings = set_platform_home(config)?;
    Ok(json!({
        "app": settings.app.to_string_lossy().into_owned(),
        "exec": settings.exec.to_string_lossy().into_owned(),
        "bin": settings.bin.to_string_lossy().into_owned(),
        "venv": settings.venv.to_string_lossy().into_owned(),
        "uv_cache": settings.uv_cache.to_string_lossy().into_owned(),
        "dist": settings.dist.to_string_lossy().into_owned(),
        "uv": settings.uv.to_string_lossy().into_owned(),
        "uvx": settings.uvx.to_string_lossy().into_owned(),
        "python": settings.python.to_string_lossy().into_owned(),
    }))
}

/// Extracts a required string argument at `index`.
fn string_arg(args: &[Value], index: usize, name: &str) -> Result<String> {
    args.get(index)
        .and_then(Value::as_str)
        .map(str::to_string)
        .ok_or_else(|| anyhow!("missing or invalid {name} argument"))
}

/// Extracts an optional string argument at `index`; `null` and missing values become `None`.
fn optional_string_arg(args: &[Value], index: usize, name: &str) -> Result<Option<String>> {
    match args.get(index) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => bail!("invalid {name} argument"),
    }
}

/// Extracts a required boolean argument at `index`.
fn bool_arg(args: &[Value], index: usize, name: &str) -> Result<bool> {
    args.get(index)
        .and_then(Value::as_bool)
        .ok_or_else(|| anyhow!("missing or invalid {name} argument"))
}

/// Extracts a required string-array argument at `index`.
fn string_vec_arg(args: &[Value], index: usize, name: &str) -> Result<Vec<String>> {
    let value = args
        .get(index)
        .ok_or_else(|| anyhow!("missing {name} argument"))?;
    serde_json::from_value(value.clone()).with_context(|| format!("invalid {name} argument"))
}

/// Extracts a required string-map argument at `index`.
fn map_arg(args: &[Value], index: usize, name: &str) -> Result<HashMap<String, String>> {
    let value = args
        .get(index)
        .ok_or_else(|| anyhow!("missing {name} argument"))?;
    serde_json::from_value(value.clone()).with_context(|| format!("invalid {name} argument"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::ffi::OsString;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::{MutexGuard, OnceLock};

    struct TestEnvironment {
        old_home: Option<OsString>,
        old_userprofile: Option<OsString>,
        _guard: MutexGuard<'static, ()>,
    }

    impl TestEnvironment {
        fn new(root: &Path) -> Self {
            let guard = crate::run::ENV_TEST_LOCK
                .lock()
                .unwrap_or_else(|error| error.into_inner());
            let home = root.join("home");
            let _ = fs::create_dir_all(&home);
            let old_home = std::env::var_os("HOME");
            let old_userprofile = std::env::var_os("USERPROFILE");
            std::env::set_var("HOME", &home);
            std::env::set_var("USERPROFILE", &home);
            Self {
                old_home,
                old_userprofile,
                _guard: guard,
            }
        }
    }

    impl Drop for TestEnvironment {
        fn drop(&mut self) {
            match &self.old_home {
                Some(value) => std::env::set_var("HOME", value),
                None => std::env::remove_var("HOME"),
            }
            match &self.old_userprofile {
                Some(value) => std::env::set_var("USERPROFILE", value),
                None => std::env::remove_var("USERPROFILE"),
            }
        }
    }

    fn test_root() -> PathBuf {
        static ROOT: OnceLock<PathBuf> = OnceLock::new();
        ROOT.get_or_init(|| {
            let root =
                std::env::temp_dir().join(format!("ivaldi-cli-tests-{}", std::process::id()));
            let _ = fs::remove_dir_all(&root);
            root
        })
        .clone()
    }

    fn setup() -> (PathBuf, TestEnvironment) {
        let root = test_root();
        let environment = TestEnvironment::new(&root);
        (root, environment)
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

    fn api(function: &str, args: Value) -> Result<Value> {
        let (code, response) = api_response(function, &args.to_string());
        let parsed: Value = serde_json::from_str(&response)?;
        if code == 0 {
            Ok(parsed["result"].clone())
        } else {
            bail!(parsed["error"].as_str().unwrap_or("API error").to_string())
        }
    }

    #[test]
    fn reports_usage_version_and_command_errors() -> Result<(), Box<dyn std::error::Error>> {
        let (root, _environment) = setup();
        assert_eq!(run(&root, &[])?, 0);
        assert_eq!(run(&root, &["-h".to_string()])?, 0);
        assert_eq!(run(&root, &["--help".to_string()])?, 0);
        assert_eq!(run(&root, &["--version".to_string()])?, 0);
        assert!(run(&root, &["unknown".to_string()]).is_err());
        assert!(run(&root, &["build".to_string(), "extra".to_string()]).is_err());
        assert!(run(&root, &["install".to_string(), "extra".to_string()]).is_err());
        assert!(run(&root, &["build".to_string()]).is_err());
        assert!(run(&root, &["install".to_string()]).is_err());
        assert!(run(&root, &["run".to_string()]).is_err());
        assert!(run(&root, &["__api".to_string()]).is_err());
        assert!(run(
            &root,
            &["__application".to_string(), "--executable".to_string()]
        )
        .is_err());
        assert!(run(&root, &["__application".to_string(), "--bad".to_string()]).is_err());
        assert!(run(
            &root,
            &[
                "__application".to_string(),
                "--executable".to_string(),
                "/tmp/launcher".to_string(),
                "--".to_string()
            ]
        )
        .is_err());
        Ok(())
    }

    #[test]
    fn wraps_core_api_functions() -> Result<(), Box<dyn std::error::Error>> {
        let (root, _environment) = setup();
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

        let proxy_path = proxy.to_string_lossy().into_owned();
        let executor_path = executor.to_string_lossy().into_owned();
        let project_path = project.to_string_lossy().into_owned();
        let dest_path = dest.to_string_lossy().into_owned();

        assert_eq!(
            api("load_config_dict", json!([proxy_path]))?["mode"],
            "proxy"
        );
        assert_eq!(
            api("load_config_dict", json!([executor_path]))?["mode"],
            "executor"
        );
        assert!(api("load_config_dict", json!(["/missing/ivaldi.toml"])).is_err());

        let paths = api("platform_paths", json!([proxy_path]))?;
        assert!(paths["app"]
            .as_str()
            .is_some_and(|value| value.ends_with("ivaldi.wrap")));
        assert!(api("platform_paths", json!(["/missing/ivaldi.toml"])).is_err());

        let missing = root.join("missing-dist");
        let missing_path = missing.to_string_lossy().into_owned();
        assert_eq!(
            api("is_installed", json!([proxy_path, missing_path]))?,
            false
        );
        assert!(api("is_installed", json!(["/missing/ivaldi.toml", "/missing"])).is_err());
        assert!(api("install_runtime", json!([proxy_path, missing_path, null])).is_err());
        assert!(api(
            "install_runtime",
            json!(["/missing/ivaldi.toml", "/missing", "/bin/true"])
        )
        .is_err());
        api("uninstall", json!([proxy_path]))?;
        assert!(api("uninstall", json!(["/missing/ivaldi.toml"])).is_err());

        assert_eq!(
            api("project_version", json!([project_path, "/missing", "9.9"]))?,
            json!(["1.0", false])
        );
        assert_eq!(
            api("project_version", json!(["/missing", "/missing", "1.0"]))?,
            json!(["1.0", true])
        );
        let files = api("collect_files", json!([project_path, ["**/*.py"], []]))?;
        assert!(!files.as_array().map(Vec::is_empty).unwrap_or(true));
        assert!(api("collect_files", json!(["/missing", [], []])).is_err());

        let stage = root.join("stage");
        let dist = root.join("dist");
        let stage_path = stage.to_string_lossy().into_owned();
        let dist_path = dist.to_string_lossy().into_owned();
        assert!(api(
            "prepare_build",
            json!([project_path, stage_path, dist_path])
        )
        .is_err());
        assert!(api(
            "build_project_wheel",
            json!(["/missing-uv", stage_path, dist_path])
        )
        .is_err());
        assert!(api("configured_extras", json!([stage_path, false])).is_ok());
        assert_eq!(
            api("executable_name", json!(["alias", null, "demo", false]))?,
            "alias"
        );
        let command = api(
            "dependency_wheel_command",
            json!(["uv", ["--build"], ["--from"], "demo", "/tmp/dist", "3.14"]),
        )?;
        assert!(!command.as_array().map(Vec::is_empty).unwrap_or(true));
        assert!(api("wheel_requirement", json!(["/missing.whl", false])).is_ok());
        assert_eq!(api("format_toml_value", json!(["\"value\""]))?, "\"value\"");
        assert!(api("format_toml_value", json!(["{not json"])).is_err());
        assert_eq!(api("format_toml_key", json!(["valid-key"]))?, "valid-key");
        assert_eq!(
            api("format_toml_key", json!(["needs quoting"]))?,
            "\"needs quoting\""
        );
        let dirs = api(
            "platform_directories_json",
            json!(["Linux", "/home/user", "ivaldi", {}]),
        )?;
        assert!(dirs.as_str().is_some_and(|value| value.contains("ivaldi")));
        assert!(api(
            "platform_directories_json",
            json!(["Plan9", "/home/user", "ivaldi", {}])
        )
        .is_err());
        api("check_application_location_rs", json!(["ivaldi.app"]))?;
        assert!(api("check_application_location_rs", json!(["../escape"])).is_err());
        assert_eq!(
            api(
                "is_installed_paths_rs",
                json!([
                    root.join("absent").to_string_lossy(),
                    root.join("absent-dist").to_string_lossy()
                ])
            )?,
            false
        );
        assert!(
            !api("parse_settings_json_rs", json!([proxy_path, "Linux"]))?
                .as_str()
                .unwrap_or_default()
                .is_empty()
        );
        assert!(api(
            "parse_settings_json_rs",
            json!(["/missing/ivaldi.toml", "Linux"])
        )
        .is_err());
        api(
            "write_ivaldi_config_json_rs",
            json!([
                "{\"app\":{\"entrypoint\":\"pkg:main\"}}",
                dest_path,
                "https://example.invalid/schema.json"
            ]),
        )?;
        assert!(api(
            "write_ivaldi_config_json_rs",
            json!(["[]", dest_path, "schema"])
        )
        .is_err());
        assert_eq!(
            api(
                "extract_pyproject_config_json_rs",
                json!([
                    root.join("absent-pyproject.toml").to_string_lossy(),
                    dest_path,
                    "schema"
                ])
            )?,
            false
        );
        assert!(api(
            "assemble_launcher",
            json!(["/missing-host", "/missing-dist", dest_path, null])
        )
        .is_err());
        api("validate_location", json!(["ivaldi.app"]))?;
        assert!(api("validate_location", json!(["../escape"])).is_err());
        assert_eq!(api("version", json!([]))?, env!("CARGO_PKG_VERSION"));
        assert!(api("missing_function", json!([])).is_err());
        assert!(api("load_config_dict", json!([])).is_err());
        assert!(api("load_config_dict", json!([123])).is_err());
        assert!(api("is_installed", json!([proxy_path])).is_err());
        assert!(api("configured_extras", json!([stage_path, "not-bool"])).is_err());
        assert!(api("collect_files", json!([project_path, "not-array", []])).is_err());
        assert!(api(
            "platform_directories_json",
            json!(["Linux", "/home", "ivaldi", "not-map"])
        )
        .is_err());
        Ok(())
    }

    #[test]
    fn handles_invalid_api_requests() {
        let (code, response) = api_response("version", "not json");
        assert_eq!(code, 1);
        assert!(response.contains("ok\":false"));
        assert_eq!(api_response("version", "[]").0, 0);
    }

    #[cfg(unix)]
    #[test]
    fn dispatches_application_and_run_commands() -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt;
        let (root, _environment) = setup();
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
        let uv = settings.uv.clone();
        fs::write(&uv, "#!/bin/sh\nexit 3\n")?;
        fs::set_permissions(&uv, fs::Permissions::from_mode(0o755))?;
        assert_eq!(
            run(
                &location,
                &[
                    "__application".to_string(),
                    "--".to_string(),
                    "--uninstall".to_string()
                ]
            )?,
            0
        );
        fs::create_dir_all(settings.app.join("bin"))?;
        fs::write(settings.app.join(".ivaldi-installed"), "")?;
        fs::write(&uv, "#!/bin/sh\nexit 3\n")?;
        fs::set_permissions(&uv, fs::Permissions::from_mode(0o755))?;
        assert_eq!(run(&location, &["run".to_string()])?, 3);
        assert_eq!(
            run(&location, &["__application".to_string(), "--".to_string()])?,
            3
        );
        Ok(())
    }
}
