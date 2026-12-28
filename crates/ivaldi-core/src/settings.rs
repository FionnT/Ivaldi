use anyhow::{bail, Result};
use std::path::Path;

use crate::target::BuildTarget;

/// Formats a JSON scalar or array as a TOML value; errors on objects and null.
pub fn format_toml_value(value: &serde_json::Value) -> Result<String> {
    Ok(match value {
        serde_json::Value::String(value) => serde_json::to_string(value)?,
        serde_json::Value::Bool(value) => value.to_string(),
        serde_json::Value::Number(value) => {
            if let Some(integer) = value.as_i64() {
                integer.to_string()
            } else if let Some(float) = value.as_f64() {
                format!("{float:?}")
            } else {
                bail!("Unsupported Ivaldi configuration value: {value:?}")
            }
        }
        serde_json::Value::Array(values) => {
            let formatted: Result<Vec<String>> = values.iter().map(format_toml_value).collect();
            format!("[{}]", formatted?.join(", "))
        }
        _ => bail!("Unsupported Ivaldi configuration value: {value:?}"),
    })
}

/// Quotes a TOML key only when it contains characters outside `[A-Za-z0-9_-]`.
pub fn format_toml_key(key: &str) -> String {
    if !key.is_empty()
        && key.chars().all(|character| {
            character.is_ascii_alphanumeric() || character == '_' || character == '-'
        })
    {
        key.to_string()
    } else {
        serde_json::to_string(key).unwrap_or_else(|_| "\"\"".to_string())
    }
}

/// Computes the per-platform install directories (app, bin, venv, uv, python, …) as a
/// JSON object, using `env` for `LOCALAPPDATA`/`XDG_DATA_HOME` overrides.
/// Errors on unsupported systems.
pub fn platform_directories(
    system: &str,
    home: &Path,
    location: &str,
    env: &std::collections::HashMap<String, String>,
) -> Result<serde_json::Value> {
    let (app, exec) = if system == "Darwin" {
        (
            home.join("Library")
                .join("Application Support")
                .join(location),
            home.join(".local").join("bin"),
        )
    } else if system == "Windows" {
        let local = env
            .get("LOCALAPPDATA")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Local"));
        (
            local.join("Programs").join(location),
            local.join("Microsoft").join("WindowsApps"),
        )
    } else if system == "Linux" {
        let data = env
            .get("XDG_DATA_HOME")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| home.join(".local").join("share"));
        (data.join(location), home.join(".local").join("bin"))
    } else {
        bail!("Unsupported platform: {system}");
    };
    let bin = app.join("bin");
    let venv = app.join("venv");
    let uv_cache = app.join("cache");
    let suffix = if system == "Windows" { ".exe" } else { "" };
    let uv = bin.join(format!("uv{suffix}"));
    let uvx = bin.join(format!("uvx{suffix}"));
    let python = if system == "Windows" {
        venv.join("Scripts").join("python.exe")
    } else {
        venv.join("bin").join("python")
    };
    Ok(serde_json::json!({
        "app": app.to_string_lossy(),
        "exec": exec.to_string_lossy(),
        "bin": bin.to_string_lossy(),
        "venv": venv.to_string_lossy(),
        "uv": uv_cache.to_string_lossy(),
        "uv_path": uv.to_string_lossy(),
        "uvx": uvx.to_string_lossy(),
        "python": python.to_string_lossy(),
    }))
}

/// Rejects absolute, `.`, or `..`-containing locations so installs stay within the user's
/// application directory.
pub fn check_application_location(location: &str) -> Result<()> {
    let path = Path::new(location);
    if path.is_absolute()
        || location == "."
        || path
            .components()
            .any(|component| component == std::path::Component::ParentDir)
    {
        bail!("platform.location must be a relative application subdirectory");
    }
    Ok(())
}

/// Reports whether `app` holds an installed marker, and (when `dist/.ivaldi-wheel` exists)
/// whether the installed wheel name still matches the bundled one.
pub fn is_installed_paths(app: &Path, dist: &Path) -> bool {
    let marker = app.join(".ivaldi-installed");
    if !marker.is_file() {
        return false;
    }
    let manifest = dist.join(".ivaldi-wheel");
    if manifest.is_file() {
        let marker_wheel = std::fs::read_to_string(&marker).unwrap_or_default();
        let manifest_wheel = std::fs::read_to_string(&manifest).unwrap_or_default();
        return marker_wheel.trim() == manifest_wheel.trim();
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_toml_values_and_keys() -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(format_toml_value(&serde_json::json!("value"))?, "\"value\"");
        assert_eq!(format_toml_value(&serde_json::json!(true))?, "true");
        assert_eq!(format_toml_value(&serde_json::json!(3))?, "3");
        assert_eq!(format_toml_value(&serde_json::json!(1.5))?, "1.5");
        assert_eq!(
            format_toml_value(&serde_json::json!(["one", "two"]))?,
            "[\"one\", \"two\"]"
        );
        assert!(format_toml_value(&serde_json::json!({"a": 1})).is_err());
        assert_eq!(format_toml_key("company-name"), "company-name");
        assert_eq!(format_toml_key("company name"), "\"company name\"");
        assert_eq!(format_toml_key("café"), "\"café\"");
        Ok(())
    }

    fn ends_with_normalized(value: &str, suffix: &str) -> bool {
        value.replace('\\', "/").ends_with(suffix)
    }

    #[test]
    fn builds_platform_directories() -> Result<(), Box<dyn std::error::Error>> {
        let home = Path::new("/home/user");
        let env = std::collections::HashMap::new();
        let darwin = platform_directories("Darwin", home, "example.app", &env)?;
        assert!(darwin["app"]
            .as_str()
            .is_some_and(|value| ends_with_normalized(
                value,
                "Library/Application Support/example.app"
            )));
        assert!(darwin["python"]
            .as_str()
            .is_some_and(|value| ends_with_normalized(value, "venv/bin/python")));
        let mut windows_env = std::collections::HashMap::new();
        windows_env.insert("LOCALAPPDATA".to_string(), "/local".to_string());
        let windows = platform_directories("Windows", home, "example", &windows_env)?;
        assert!(windows["app"]
            .as_str()
            .is_some_and(|value| ends_with_normalized(value, "Programs/example")));
        assert!(windows["python"]
            .as_str()
            .is_some_and(|value| ends_with_normalized(value, "Scripts/python.exe")));
        assert!(platform_directories("Plan9", home, "example", &env).is_err());
        Ok(())
    }

    #[test]
    fn validates_locations_and_install_markers() -> Result<(), Box<dyn std::error::Error>> {
        assert!(check_application_location("com.example.app").is_ok());
        #[cfg(target_os = "windows")]
        let absolute = "C:\\shared";
        #[cfg(not(target_os = "windows"))]
        let absolute = "/shared";
        for location in [".", "../shared", absolute] {
            assert!(check_application_location(location).is_err());
        }
        let root =
            std::env::temp_dir().join(format!("ivaldi-settings-test-{}", std::process::id()));
        let app = root.join("app");
        let dist = root.join("dist");
        std::fs::create_dir_all(&app)?;
        std::fs::create_dir_all(&dist)?;
        assert!(!is_installed_paths(&app, &dist));
        std::fs::write(app.join(".ivaldi-installed"), "app.whl")?;
        assert!(is_installed_paths(&app, &dist));
        std::fs::write(dist.join(".ivaldi-wheel"), "other.whl")?;
        assert!(!is_installed_paths(&app, &dist));
        std::fs::remove_dir_all(root).ok();
        Ok(())
    }
}

use serde::Serialize;
use serde_json::{json, Map, Value};

#[derive(Debug, Serialize)]
pub struct ParsedSettings {
    pub app: AppSettings,
    pub uv: UvSettings,
    pub uvx: UvxSettings,
    pub python: PythonSettings,
    pub poetry: PoetrySettings,
    pub launcher: LauncherSettings,
    pub platform: PlatformSettings,
}

#[derive(Debug, Serialize)]
pub struct AppBuildSettings {
    pub include_wheels: bool,
    pub all_extras: bool,
}

#[derive(Debug, Serialize)]
pub struct AppInstallSettings {
    pub strict: bool,
    pub exact: bool,
    pub compile_bytecode: bool,
}

#[derive(Debug, Serialize)]
pub struct AppSettings {
    pub mode: String,
    pub security: String,
    pub version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entrypoint: Option<String>,
    pub include: Vec<String>,
    pub exclude: Vec<String>,
    pub build: AppBuildSettings,
    pub install: AppInstallSettings,
}

#[derive(Debug, Serialize)]
pub struct UvSettings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub entrypoint: Option<String>,
    pub version: String,
    pub repo: String,
    pub install_args: Vec<String>,
    pub build_args: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct UvxSettings {
    pub build_args: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct PythonSettings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub install_args: Vec<String>,
}

#[derive(Debug, Serialize)]
pub struct PoetrySettings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct LauncherSettings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub company_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub product_name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub file_description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub icon: Option<String>,
}

#[derive(Debug, Serialize)]
pub struct PlatformSettings {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub alias: Option<String>,
    pub targets: Vec<String>,
    pub add_to_path: bool,
    pub admin: serde_json::Value,
    pub skip_broken: bool,
}

/// Reads a string array from `table[key]`, returning `default` when absent and erroring
/// on non-array or non-string values.
fn string_array(table: &toml::Value, key: &str, default: Vec<String>) -> Result<Vec<String>> {
    match table.get(key) {
        None => Ok(default),
        Some(toml::Value::Array(values)) => values
            .iter()
            .map(|value| {
                value
                    .as_str()
                    .map(str::to_string)
                    .ok_or_else(|| anyhow::anyhow!("{key} must contain strings"))
            })
            .collect(),
        Some(_) => bail!("{key} must be an array of strings"),
    }
}

/// Reads an optional string from `table[key]`, erroring on non-string values.
fn optional_string(table: &toml::Value, key: &str) -> Result<Option<String>> {
    match table.get(key) {
        None => Ok(None),
        Some(toml::Value::String(value)) => Ok(Some(value.clone())),
        Some(_) => bail!("{key} must be a string"),
    }
}

/// Reads a boolean from `table[key]`, returning `default` when absent and erroring on
/// non-boolean values.
fn bool_value(table: &toml::Value, key: &str, default: bool) -> Result<bool> {
    match table.get(key) {
        None => Ok(default),
        Some(toml::Value::Boolean(value)) => Ok(*value),
        Some(_) => bail!("{key} must be a boolean"),
    }
}

/// Errors on any key in `table` not listed in `allowed`, mimicking Python keyword
/// argument errors. Non-table values are ignored.
fn check_keys(table: &toml::Value, allowed: &[&str], prefix: &str) -> Result<()> {
    let Some(table) = table.as_table() else {
        return Ok(());
    };
    for key in table.keys() {
        if !allowed.contains(&key.as_str()) {
            bail!("{prefix}.__init__() got an unexpected keyword argument '{key}'");
        }
    }
    Ok(())
}

/// Parses `config_path` into the normalized settings JSON used by the build.
///
/// Validates allowed keys, required settings, security tier, targets, and admin mode for
/// `system`; errors on missing or malformed settings.
pub fn parse_settings_json(config_path: &Path, system: &str) -> Result<String> {
    let content = std::fs::read_to_string(config_path)?;
    let root: toml::Value = toml::from_str(&content)?;
    let empty = toml::Value::Table(toml::map::Map::new());
    let app = root.get("app").unwrap_or(&empty);
    check_keys(
        app,
        &[
            "mode",
            "security",
            "version",
            "entrypoint",
            "include",
            "exclude",
            "build",
            "install",
        ],
        "app",
    )?;
    let app_build = app.get("build").unwrap_or(&empty);
    check_keys(app_build, &["include_wheels", "all_extras"], "app.build")?;
    let app_install = app.get("install").unwrap_or(&empty);
    check_keys(
        app_install,
        &["strict", "exact", "compile_bytecode"],
        "app.install",
    )?;
    let uv = root.get("uv").unwrap_or(&empty);
    check_keys(
        uv,
        &[
            "location",
            "entrypoint",
            "version",
            "repo",
            "install_args",
            "build_args",
        ],
        "uv",
    )?;
    let uvx = root.get("uvx").unwrap_or(&empty);
    check_keys(uvx, &["build_args"], "uvx")?;
    let python = root.get("python").unwrap_or(&empty);
    check_keys(python, &["version", "install_args"], "python")?;
    let poetry = root.get("poetry").unwrap_or(&empty);
    check_keys(poetry, &["version"], "poetry")?;
    let launcher = root.get("launcher").unwrap_or(&empty);
    check_keys(
        launcher,
        &["company-name", "product-name", "file-description", "icon"],
        "launcher",
    )?;
    let platform = root
        .get(system.to_ascii_lowercase().as_str())
        .unwrap_or(&empty);
    check_keys(
        platform,
        &[
            "name",
            "location",
            "alias",
            "targets",
            "add_to_path",
            "admin",
            "skip-broken",
        ],
        "platform",
    )?;

    if root.get("mode").is_some() {
        bail!("mode must be set under [app] (app.mode)");
    }
    let mode = optional_string(app, "mode")?.unwrap_or_else(|| "proxy".to_string());
    if mode != "proxy" && mode != "executor" {
        bail!("app.mode must be 'proxy' or 'executor'");
    }
    let security = optional_string(app, "security")?.unwrap_or_else(|| "default".to_string());
    if !matches!(security.as_str(), "default" | "install" | "runtime") {
        bail!("app.security must be 'default', 'install', or 'runtime'");
    }
    let default_exclude = vec![
        "**/__pycache__/**".to_string(),
        ".venv/**/*".to_string(),
        ".git/**/*".to_string(),
        "**/tests/**".to_string(),
        "**/*.pyc".to_string(),
        "**/*.pyo".to_string(),
        "**/*.pyd".to_string(),
    ];
    let app_settings = AppSettings {
        mode,
        security,
        version: optional_string(app, "version")?.unwrap_or_else(|| "0.0.1".to_string()),
        entrypoint: optional_string(app, "entrypoint")?,
        include: string_array(app, "include", Vec::new())?,
        exclude: string_array(app, "exclude", default_exclude)?,
        build: AppBuildSettings {
            include_wheels: bool_value(app_build, "include_wheels", false)?,
            all_extras: bool_value(app_build, "all_extras", false)?,
        },
        install: AppInstallSettings {
            strict: bool_value(app_install, "strict", false)?,
            exact: bool_value(app_install, "exact", false)?,
            compile_bytecode: bool_value(app_install, "compile_bytecode", true)?,
        },
    };
    let default_uv_install = vec![
        "--no-break-system-packages".to_string(),
        "--no-editable".to_string(),
        "--reinstall".to_string(),
        "--no-sources".to_string(),
        "-q".to_string(),
        "--no-config".to_string(),
        "--no-cache".to_string(),
        "--compile-bytecode".to_string(),
    ];
    let uv_version = optional_string(uv, "version")?
        .unwrap_or_else(|| "0.14.0".to_string())
        .replace('/', "");
    let uv_repo = optional_string(uv, "repo")?
        .unwrap_or_else(|| "https://releases.astral.sh/github/uv/releases/download".to_string());
    let uv_repo = uv_repo.trim_end_matches('/').to_string();
    let python_install_default = vec![
        "--no-registry".to_string(),
        "-q".to_string(),
        "--no-config".to_string(),
        "--no-bin".to_string(),
    ];
    let python_settings = PythonSettings {
        version: optional_string(python, "version")?,
        install_args: string_array(python, "install_args", python_install_default)?,
    };
    let default_targets: Vec<String> = BuildTarget::for_os(system)
        .into_iter()
        .map(|target| target.triple.to_string())
        .collect();
    let requested_targets = string_array(platform, "targets", default_targets.clone())?;
    let requested_targets = if requested_targets.is_empty() {
        default_targets
    } else {
        requested_targets
    };
    let mut targets = Vec::new();
    for target_name in requested_targets {
        let target = BuildTarget::parse(system, &target_name)?;
        if !targets
            .iter()
            .any(|existing: &String| existing == target.triple)
        {
            targets.push(target.triple.to_string());
        }
    }

    let add_to_path = bool_value(platform, "add_to_path", true)?;
    let skip_broken = bool_value(platform, "skip-broken", false)?;
    let admin = match platform.get("admin") {
        None => json!(false),
        Some(toml::Value::Boolean(value)) => json!(*value),
        Some(toml::Value::String(value)) => match value.to_ascii_lowercase().as_str() {
            "true" => json!(true),
            "false" => json!(false),
            "install" => json!("install"),
            "run" => json!("run"),
            _ => bail!("platform.admin must be true, false, 'run', or 'install'"),
        },
        Some(_) => bail!("platform.admin must be true, false, 'run', or 'install'"),
    };
    let parsed = ParsedSettings {
        app: app_settings,
        uv: UvSettings {
            location: optional_string(uv, "location")?,
            entrypoint: optional_string(uv, "entrypoint")?,
            version: uv_version,
            repo: uv_repo,
            install_args: string_array(uv, "install_args", default_uv_install)?,
            build_args: string_array(uv, "build_args", Vec::new())?,
        },
        uvx: UvxSettings {
            build_args: string_array(uvx, "build_args", Vec::new())?,
        },
        python: python_settings,
        poetry: PoetrySettings {
            version: optional_string(poetry, "version")?,
        },
        launcher: LauncherSettings {
            company_name: optional_string(launcher, "company-name")?,
            product_name: optional_string(launcher, "product-name")?,
            file_description: optional_string(launcher, "file-description")?,
            icon: optional_string(launcher, "icon")?,
        },
        platform: PlatformSettings {
            name: optional_string(platform, "name")?,
            location: optional_string(platform, "location")?,
            alias: optional_string(platform, "alias")?,
            targets,
            add_to_path,
            admin,
            skip_broken,
        },
    };

    let mut missing = Vec::new();
    if parsed.app.entrypoint.as_deref().unwrap_or("").is_empty() {
        missing.push("app.entrypoint");
    }
    if parsed.python.version.as_deref().unwrap_or("").is_empty() {
        missing.push("python.version");
    }
    if parsed.platform.location.as_deref().unwrap_or("").is_empty() {
        missing.push("platform.location");
    }
    if parsed.platform.add_to_path && parsed.platform.alias.as_deref().unwrap_or("").is_empty() {
        missing.push("platform.alias");
    }
    if !missing.is_empty() {
        let system_label = system.to_ascii_lowercase();
        let message = missing
            .iter()
            .map(|item| {
                if item.starts_with("platform.") && item != &"platform.location" {
                    format!("{system_label}.alias")
                } else {
                    item.to_string()
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        bail!("Missing required Ivaldi setting(s): {message}");
    }
    serde_json::to_string(&parsed).map_err(Into::into)
}

/// Recursively converts a TOML value into its JSON equivalent.
fn toml_to_json(value: &toml::Value) -> Value {
    match value {
        toml::Value::String(value) => Value::String(value.clone()),
        toml::Value::Integer(value) => json!(value),
        toml::Value::Float(value) => json!(value),
        toml::Value::Boolean(value) => json!(value),
        toml::Value::Datetime(value) => Value::String(value.to_string()),
        toml::Value::Array(values) => Value::Array(values.iter().map(toml_to_json).collect()),
        toml::Value::Table(table) => {
            let mut map = Map::new();
            for (key, value) in table {
                map.insert(key.clone(), toml_to_json(value));
            }
            Value::Object(map)
        }
    }
}

/// Appends `values` as TOML lines under the dotted `path`, recursing into nested tables
/// (used to render generated `ivaldi.toml` files).
fn append_toml_table(
    lines: &mut Vec<String>,
    path: &[String],
    values: &Map<String, Value>,
) -> Result<()> {
    let scalars: Vec<(&String, &Value)> = values
        .iter()
        .filter(|(_, value)| !value.is_object())
        .collect();
    let nested: Vec<(&String, &Value)> = values
        .iter()
        .filter(|(_, value)| value.is_object())
        .collect();
    if !path.is_empty() {
        lines.push(format!(
            "[{}]",
            path.iter()
                .map(|part| format_toml_key(part))
                .collect::<Vec<_>>()
                .join(".")
        ));
    }
    for (key, value) in scalars {
        lines.push(format!(
            "{} = {}",
            format_toml_key(key),
            format_toml_value(value)?
        ));
    }
    for (key, value) in nested {
        if lines.last().is_some_and(|line| !line.is_empty()) {
            lines.push(String::new());
        }
        let mut next = path.to_vec();
        next.push(key.clone());
        let Some(object) = value.as_object() else {
            continue;
        };
        append_toml_table(lines, &next, object)?;
    }
    Ok(())
}

/// Writes `json_config` as an `ivaldi.toml` with a `#:schema` header to `destination`.
/// Errors when the JSON is not an object.
pub fn write_ivaldi_config_json(
    json_config: &str,
    destination: &Path,
    schema_url: &str,
) -> Result<()> {
    let value: Value = serde_json::from_str(json_config)?;
    let object = value
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("configuration must be an object"))?;
    let mut lines = vec![
        format!("#:schema {schema_url}"),
        "# Generated from [tool.ivaldi] in pyproject.toml".to_string(),
        String::new(),
    ];
    append_toml_table(&mut lines, &[], object)?;
    let content = lines.join("\n").trim_end_matches('\n').to_string();
    std::fs::write(destination, format!("{content}\n"))?;
    Ok(())
}

/// Extracts `[tool.ivaldi]` from `pyproject` and writes it as `destination`.
///
/// Returns `false` (without writing) when the file or table is absent; returns `true`
/// after writing the generated config.
pub fn extract_pyproject_config_json(
    pyproject: &Path,
    destination: &Path,
    schema_url: &str,
) -> Result<bool> {
    if !pyproject.is_file() {
        return Ok(false);
    }
    let content = std::fs::read_to_string(pyproject)?;
    let root: toml::Value = toml::from_str(&content)?;
    let Some(config) = root.get("tool").and_then(|value| value.get("ivaldi")) else {
        return Ok(false);
    };
    if !config.is_table() {
        return Ok(false);
    }
    let json_value = toml_to_json(config);
    write_ivaldi_config_json(
        &serde_json::to_string(&json_value)?,
        destination,
        schema_url,
    )?;
    Ok(true)
}

#[cfg(test)]
mod parsing_tests {
    use super::*;

    fn root(name: &str) -> Result<std::path::PathBuf, Box<dyn std::error::Error>> {
        let dir =
            std::env::temp_dir().join(format!("ivaldi-settings-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    fn config(extra: &str) -> String {
        format!(
            "[app]\nmode = \"executor\"\nentrypoint = \"pkg:main\"\ninclude = [\"pkg/**/*\"]\nbuild = {{ include_wheels = true, all_extras = true }}\ninstall = {{ strict = true }}\n[uv]\nversion = \"0.12.3\"\nbuild_args = [\"--native-tls\"]\n[uvx]\nbuild_args = [\"--isolated\"]\n[python]\nversion = \"3.14.5\"\n[launcher]\ncompany-name = \"Example\"\nproduct-name = \"Demo\"\nfile-description = \"Demo CLI\"\nicon = \"icon.png\"\n[darwin]\nlocation = \"example.app\"\nalias = \"example\"\nadmin = \"install\"\n[linux]\nlocation = \"example\"\nalias = \"example\"\n[windows]\nlocation = \"Example\"\nalias = \"example\"\n{extra}"
        )
    }

    #[test]
    fn parses_full_settings_and_writes_config() -> Result<(), Box<dyn std::error::Error>> {
        let dir = root("parse")?;
        let path = dir.join("ivaldi.toml");
        std::fs::write(&path, config(""))?;
        let json = parse_settings_json(&path, "darwin")?;
        let value: Value = serde_json::from_str(&json)?;
        assert_eq!(value["app"]["mode"], "executor");
        assert_eq!(value["app"]["security"], "default");
        assert_eq!(value["app"]["build"]["include_wheels"], true);
        assert_eq!(value["app"]["install"]["compile_bytecode"], true);
        assert_eq!(value["launcher"]["company_name"], "Example");
        assert_eq!(value["platform"]["admin"], "install");
        assert_eq!(value["platform"]["skip_broken"], false);
        assert_eq!(value["python"]["version"], "3.14.5");
        let default_targets: Vec<&str> = BuildTarget::for_os("darwin")
            .into_iter()
            .map(|target| target.triple)
            .collect();
        assert_eq!(
            value["platform"]["targets"],
            serde_json::json!(default_targets)
        );

        let explicit_path = dir.join("explicit.toml");
        let explicit = config("").replace(
            "[darwin]\n",
            "[darwin]\ntargets = [\"aarch64-apple-darwin\", \"aarch64-apple-darwin\"]\n",
        );
        std::fs::write(&explicit_path, explicit)?;
        let explicit_value: Value =
            serde_json::from_str(&parse_settings_json(&explicit_path, "darwin")?)?;
        assert_eq!(
            explicit_value["platform"]["targets"],
            serde_json::json!(["aarch64-apple-darwin"])
        );
        let empty_path = dir.join("empty.toml");
        let empty = config("").replace("[darwin]\n", "[darwin]\ntargets = []\n");
        std::fs::write(&empty_path, empty)?;
        let empty_value: Value =
            serde_json::from_str(&parse_settings_json(&empty_path, "darwin")?)?;
        assert_eq!(
            empty_value["platform"]["targets"],
            serde_json::json!(default_targets)
        );
        let skip_path = dir.join("skip-broken.toml");
        let skip = config("").replace("[darwin]\n", "[darwin]\nskip-broken = true\n");
        std::fs::write(&skip_path, skip)?;
        let skip_value: Value = serde_json::from_str(&parse_settings_json(&skip_path, "darwin")?)?;
        assert_eq!(skip_value["platform"]["skip_broken"], true);

        let destination = dir.join("generated.toml");
        write_ivaldi_config_json(
            &serde_json::to_string(&value)?,
            &destination,
            "https://example.test/schema.json",
        )?;
        let text = std::fs::read_to_string(&destination)?;
        assert!(text.starts_with("#:schema https://example.test/schema.json"));
        assert!(text.contains("entrypoint = \"pkg:main\""));

        let pyproject = dir.join("pyproject.toml");
        std::fs::write(&pyproject, "[tool.ivaldi.app]\nentrypoint = \"pkg:main\"\n[tool.ivaldi.python]\nversion = \"3.14.5\"\n[tool.ivaldi.darwin]\n")?;
        assert!(extract_pyproject_config_json(
            &pyproject,
            &dir.join("extracted.toml"),
            "https://example.test/schema.json"
        )?);
        assert!(!extract_pyproject_config_json(
            &dir.join("missing.toml"),
            &destination,
            "x"
        )?);
        let no_tool = dir.join("no-tool.toml");
        std::fs::write(&no_tool, "[project]\nname = \"x\"\n")?;
        assert!(!extract_pyproject_config_json(&no_tool, &destination, "x")?);
        std::fs::remove_dir_all(dir).ok();
        Ok(())
    }

    #[test]
    fn rejects_invalid_and_incomplete_settings() -> Result<(), Box<dyn std::error::Error>> {
        let dir = root("invalid")?;
        let path = dir.join("ivaldi.toml");
        for content in [
            "[app]\nunknown = true\n".to_string(),
            "[app]\nentrypoint = \"pkg:main\"\n".to_string(),
            config("").replace("mode = \"executor\"", "mode = \"other\""),
            format!("mode = \"executor\"\n{}", config("")),
            config("").replace("admin = \"install\"", "admin = \"sometimes\""),
            config("").replace("include_wheels = true", "include_wheels = \"yes\""),
            config("").replace(
                "mode = \"executor\"",
                "mode = \"executor\"\nsecurity = \"paranoid\"",
            ),
            config("").replace(
                "mode = \"executor\"",
                "mode = \"executor\"\nsecurity = true",
            ),
            config("").replace(
                "[darwin]\n",
                "[darwin]\ntargets = [\"aarch64-unknown-linux-gnu\"]\n",
            ),
            config("").replace(
                "[darwin]\n",
                "[darwin]\ntargets = \"aarch64-apple-darwin\"\n",
            ),
            config("").replace("[darwin]\n", "[darwin]\ntargets = [\"not-a-target\"]\n"),
            config("").replace("[darwin]\n", "[darwin]\nskip-broken = \"yes\"\n"),
        ] {
            std::fs::write(&path, content)?;
            assert!(parse_settings_json(&path, "darwin").is_err());
        }
        std::fs::remove_dir_all(dir).ok();
        Ok(())
    }
}

#[cfg(test)]
mod more_parsing_tests {
    use super::*;

    fn root(name: &str) -> Result<std::path::PathBuf, Box<dyn std::error::Error>> {
        let dir = std::env::temp_dir().join(format!(
            "ivaldi-settings-more-{name}-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        Ok(dir)
    }

    #[test]
    fn handles_defaults_and_field_type_errors() -> Result<(), Box<dyn std::error::Error>> {
        let dir = root("defaults")?;
        let path = dir.join("ivaldi.toml");
        let minimal = "[app]\nentrypoint=\"pkg:main\"\n[python]\nversion=\"3.14\"\n[darwin]\nlocation=\"app\"\nadd_to_path=false\n[linux]\nlocation=\"app\"\nadd_to_path=false\n[windows]\nlocation=\"app\"\nadd_to_path=false\n";
        std::fs::write(&path, minimal)?;
        let value: Value = serde_json::from_str(&parse_settings_json(&path, "darwin")?)?;
        assert_eq!(value["app"]["mode"], "proxy");
        assert_eq!(value["app"]["security"], "default");
        assert_eq!(value["app"]["version"], "0.0.1");
        for tier in ["default", "install", "runtime"] {
            let tiered = minimal.replace(
                "entrypoint=\"pkg:main\"",
                &format!("entrypoint=\"pkg:main\"\nsecurity=\"{tier}\""),
            );
            std::fs::write(&path, tiered)?;
            let parsed: Value = serde_json::from_str(&parse_settings_json(&path, "darwin")?)?;
            assert_eq!(parsed["app"]["security"], tier);
        }
        std::fs::write(&path, minimal)?;
        assert_eq!(value["uv"]["version"], "0.14.0");
        assert_eq!(
            value["uv"]["repo"],
            "https://releases.astral.sh/github/uv/releases/download"
        );
        assert_eq!(value["platform"]["admin"], false);

        for invalid in [
            minimal.replace("entrypoint=\"pkg:main\"", "entrypoint=1"),
            minimal.replace(
                "entrypoint=\"pkg:main\"",
                "entrypoint=\"pkg:main\"\ninclude=\"x\"",
            ),
            minimal.replace(
                "entrypoint=\"pkg:main\"",
                "entrypoint=\"pkg:main\"\ninclude=[1]",
            ),
            minimal.replace(
                "entrypoint=\"pkg:main\"",
                "entrypoint=\"pkg:main\"\nbuild={include_wheels=\"x\"}",
            ),
            minimal.replace("version=\"3.14\"", "version=\"3.14\"\ninstall_args=1"),
            minimal.replace("location=\"app\"", "location=\"app\"\nadd_to_path=\"x\""),
            minimal.replace("location=\"app\"", "location=\"app\"\nadmin=1"),
            minimal.replace("location=\"app\"", "location=\"app\"\nadmin=\"bad\""),
        ] {
            std::fs::write(&path, invalid)?;
            assert!(parse_settings_json(&path, "darwin").is_err());
        }
        assert!(format_toml_value(&serde_json::json!({"a":1})).is_err());
        assert!(format_toml_value(&serde_json::Value::Null).is_err());
        assert!(platform_directories(
            "Plan9",
            std::path::Path::new("/h"),
            "app",
            &std::collections::HashMap::new()
        )
        .is_err());
        assert!(!extract_pyproject_config_json(
            &dir.join("missing.toml"),
            &dir.join("out.toml"),
            "url"
        )?);
        std::fs::remove_dir_all(dir).ok();
        Ok(())
    }
}

#[cfg(test)]
mod final_coverage_tests {
    use super::*;

    #[test]
    fn covers_platform_directory_defaults_and_toml_types() -> Result<(), Box<dyn std::error::Error>>
    {
        let env = std::collections::HashMap::new();
        let windows =
            platform_directories("Windows", std::path::Path::new("/home/u"), "app", &env)?;
        assert!(windows["app"].as_str().is_some_and(|value| value
            .replace('\\', "/")
            .ends_with("AppData/Local/Programs/app")));
        let linux = platform_directories("Linux", std::path::Path::new("/home/u"), "app", &env)?;
        assert!(linux["app"]
            .as_str()
            .is_some_and(|value| value.replace('\\', "/").ends_with(".local/share/app")));
        let dir =
            std::env::temp_dir().join(format!("ivaldi-settings-final-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir)?;
        let pyproject = dir.join("pyproject.toml");
        std::fs::write(
            &pyproject,
            "[tool.ivaldi.app]\nentrypoint=\"pkg:main\"\ncount=2\nratio=1.5\nflag=true\nwhen=2024-01-01\nlist=[1,2]\n[tool.ivaldi.python]\nversion=\"3.14\"\n[tool.ivaldi.darwin]\nlocation=\"app\"\nadd_to_path=false\n[tool.ivaldi.linux]\nlocation=\"app\"\nadd_to_path=false\n[tool.ivaldi.windows]\nlocation=\"app\"\nadd_to_path=false\n",
        )
        ?;
        assert!(extract_pyproject_config_json(
            &pyproject,
            &dir.join("ivaldi.toml"),
            "url"
        )?);
        let nontable = dir.join("nontable.toml");
        std::fs::write(&nontable, "[tool]\nivaldi = 1\n")?;
        assert!(!extract_pyproject_config_json(
            &nontable,
            &dir.join("out.toml"),
            "url"
        )?);
        assert!(write_ivaldi_config_json("[1, 2]", &dir.join("bad.toml"), "url").is_err());
        assert!(check_keys(
            &toml::Value::String("not-a-table".to_string()),
            &[],
            "scope"
        )
        .is_ok());

        let config = dir.join("config.toml");
        let minimal = "[app]\nentrypoint=\"pkg:main\"\n[python]\nversion=\"3.14\"\n[darwin]\nlocation=\"app\"\nadd_to_path=false\nadmin=true\n[linux]\nlocation=\"app\"\nadd_to_path=false\nadmin=\"true\"\n[windows]\nlocation=\"app\"\nadd_to_path=false\nadmin=\"false\"\n";
        std::fs::write(&config, minimal)?;
        let parsed: Value = serde_json::from_str(&parse_settings_json(&config, "darwin")?)?;
        assert_eq!(parsed["platform"]["admin"], true);
        let parsed: Value = serde_json::from_str(&parse_settings_json(&config, "linux")?)?;
        assert_eq!(parsed["platform"]["admin"], true);
        let parsed: Value = serde_json::from_str(&parse_settings_json(&config, "windows")?)?;
        assert_eq!(parsed["platform"]["admin"], false);
        let run_admin = minimal.replace("admin=true", "admin=\"run\"");
        std::fs::write(&config, run_admin)?;
        let parsed: Value = serde_json::from_str(&parse_settings_json(&config, "darwin")?)?;
        assert_eq!(parsed["platform"]["admin"], "run");
        let missing_entry = minimal.replace("entrypoint=\"pkg:main\"", "");
        std::fs::write(&config, missing_entry)?;
        assert!(parse_settings_json(&config, "darwin").is_err());
        std::fs::remove_dir_all(dir).ok();
        Ok(())
    }
}
