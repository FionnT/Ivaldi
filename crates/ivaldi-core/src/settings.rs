use anyhow::{bail, Result};
use std::path::Path;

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

pub fn format_toml_key(key: &str) -> String {
    if !key.is_empty() && key.chars().all(|character| character.is_ascii_alphanumeric() || character == '_' || character == '-') {
        key.to_string()
    } else {
        serde_json::to_string(key).unwrap_or_else(|_| "\"\"".to_string())
    }
}

pub fn platform_directories(system: &str, home: &Path, location: &str, env: &std::collections::HashMap<String, String>) -> Result<serde_json::Value> {
    let (app, exec) = if system == "Darwin" {
        (home.join("Library").join("Application Support").join(location), home.join(".local").join("bin"))
    } else if system == "Windows" {
        let local = env
            .get("LOCALAPPDATA")
            .map(std::path::PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Local"));
        (local.join("Programs").join(location), local.join("Microsoft").join("WindowsApps"))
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

pub fn check_application_location(location: &str) -> Result<()> {
    let path = Path::new(location);
    if path.is_absolute() || location == "." || path.components().any(|component| component == std::path::Component::ParentDir) {
        bail!("platform.location must be a relative application subdirectory");
    }
    Ok(())
}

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
    fn formats_toml_values_and_keys() {
        assert_eq!(format_toml_value(&serde_json::json!("value")).unwrap(), "\"value\"");
        assert_eq!(format_toml_value(&serde_json::json!(true)).unwrap(), "true");
        assert_eq!(format_toml_value(&serde_json::json!(3)).unwrap(), "3");
        assert_eq!(format_toml_value(&serde_json::json!(1.5)).unwrap(), "1.5");
        assert_eq!(format_toml_value(&serde_json::json!(["one", "two"])).unwrap(), "[\"one\", \"two\"]");
        assert!(format_toml_value(&serde_json::json!({"a": 1})).is_err());
        assert_eq!(format_toml_key("company-name"), "company-name");
        assert_eq!(format_toml_key("company name"), "\"company name\"");
        assert_eq!(format_toml_key("café"), "\"café\"");
    }

    #[test]
    fn builds_platform_directories() {
        let home = Path::new("/home/user");
        let env = std::collections::HashMap::new();
        let darwin = platform_directories("Darwin", home, "example.app", &env).unwrap();
        assert!(darwin["app"].as_str().unwrap().ends_with("Library/Application Support/example.app"));
        assert!(darwin["python"].as_str().unwrap().ends_with("venv/bin/python"));
        let mut windows_env = std::collections::HashMap::new();
        windows_env.insert("LOCALAPPDATA".to_string(), "/local".to_string());
        let windows = platform_directories("Windows", home, "example", &windows_env).unwrap();
        assert!(windows["app"].as_str().unwrap().ends_with("Programs/example"));
        assert!(windows["python"].as_str().unwrap().ends_with("Scripts/python.exe"));
        assert!(platform_directories("Plan9", home, "example", &env).is_err());
    }

    #[test]
    fn validates_locations_and_install_markers() {
        assert!(check_application_location("com.example.app").is_ok());
        for location in [".", "../shared", "/shared"] {
            assert!(check_application_location(location).is_err());
        }
        let root = std::env::temp_dir().join(format!("ivaldi-settings-test-{}", std::process::id()));
        let app = root.join("app");
        let dist = root.join("dist");
        std::fs::create_dir_all(&app).unwrap();
        std::fs::create_dir_all(&dist).unwrap();
        assert!(!is_installed_paths(&app, &dist));
        std::fs::write(app.join(".ivaldi-installed"), "app.whl").unwrap();
        assert!(is_installed_paths(&app, &dist));
        std::fs::write(dist.join(".ivaldi-wheel"), "other.whl").unwrap();
        assert!(!is_installed_paths(&app, &dist));
        std::fs::remove_dir_all(root).ok();
    }
}
