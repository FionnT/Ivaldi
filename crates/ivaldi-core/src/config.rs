use anyhow::{anyhow, bail, Context, Result};
use serde::Deserialize;
use std::path::Path;

use crate::target::BuildTarget;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    Proxy,
    Executor,
}

impl Mode {
    /// Parses the `app.mode` value, defaulting to `proxy`. Errors on unknown values.
    pub fn parse(value: Option<&str>) -> Result<Self> {
        match value.unwrap_or("proxy") {
            "proxy" => Ok(Self::Proxy),
            "executor" => Ok(Self::Executor),
            other => bail!("mode must be 'proxy' or 'executor', got {other:?}"),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Security {
    Default,
    Install,
    Runtime,
}

impl Security {
    /// Parses `app.security`, defaulting to `default`. Errors on unknown values.
    pub fn parse(value: Option<&str>) -> Result<Self> {
        match value.unwrap_or("default") {
            "default" => Ok(Self::Default),
            "install" => Ok(Self::Install),
            "runtime" => Ok(Self::Runtime),
            other => {
                bail!("app.security must be 'default', 'install', or 'runtime', got {other:?}")
            }
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Default => "default",
            Self::Install => "install",
            Self::Runtime => "runtime",
        }
    }

    /// Whether the tier enables hardened build behavior (`install` or `runtime`).
    pub fn is_hardened(self) -> bool {
        !matches!(self, Self::Default)
    }

    pub fn is_runtime(self) -> bool {
        matches!(self, Self::Runtime)
    }
}

#[derive(Debug, Deserialize)]
struct RawConfig {
    mode: Option<String>,
    #[serde(default)]
    app: RawApp,
    #[serde(default)]
    python: RawPython,
    #[serde(default)]
    uv: RawUv,
    darwin: Option<RawPlatform>,
    linux: Option<RawPlatform>,
    windows: Option<RawPlatform>,
}

#[derive(Debug, Deserialize, Default)]
struct RawApp {
    mode: Option<String>,
    security: Option<String>,
    version: Option<String>,
    entrypoint: Option<String>,
    build: Option<RawAppBuild>,
}

#[derive(Debug, Deserialize, Default)]
struct RawAppBuild {
    #[serde(default)]
    include_wheels: bool,
    #[serde(default)]
    all_extras: bool,
}

#[derive(Debug, Deserialize, Default)]
struct RawPython {
    version: Option<String>,
    install_args: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, Default)]
struct RawUv {
    version: Option<String>,
    repo: Option<String>,
    install_args: Option<Vec<String>>,
}

#[derive(Debug, Deserialize, Default)]
struct RawPlatform {
    name: Option<String>,
    location: Option<String>,
    alias: Option<String>,
    targets: Option<Vec<String>>,
    add_to_path: Option<bool>,
    admin: Option<AdminSetting>,
    #[serde(rename = "skip-broken")]
    skip_broken: Option<bool>,
}

#[derive(Debug, Deserialize, Clone)]
#[serde(untagged)]
enum AdminSetting {
    Bool(bool),
    String(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AdminMode {
    False,
    True,
    Install,
    Run,
}

impl AdminMode {
    /// Whether the `phase` (`"install"` or `"run"`) requires administrator privileges.
    pub fn needs(self, phase: &str) -> bool {
        matches!(self, Self::True)
            || (matches!(self, Self::Install) && phase == "install")
            || (matches!(self, Self::Run) && phase == "run")
    }

    pub fn is_install_only(self) -> bool {
        matches!(self, Self::Install)
    }
}

#[derive(Debug, Clone)]
pub struct AppConfig {
    #[allow(dead_code)]
    pub version: String,
    pub entrypoint: String,
    pub include_wheels: bool,
    pub all_extras: bool,
}

#[derive(Debug, Clone)]
pub struct PythonConfig {
    pub version: String,
    pub install_args: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct UvConfig {
    pub version: String,
    pub repo: String,
    pub install_args: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct PlatformConfig {
    #[allow(dead_code)]
    pub name: Option<String>,
    pub location: String,
    pub alias: Option<String>,
    pub targets: Vec<&'static BuildTarget>,
    pub add_to_path: bool,
    pub admin: AdminMode,
    pub skip_broken: bool,
}

#[derive(Debug, Clone)]
pub struct Config {
    pub mode: Mode,
    pub security: Security,
    pub app: AppConfig,
    pub python: PythonConfig,
    pub uv: UvConfig,
    pub platform: PlatformConfig,
}

const DEFAULT_UV_INSTALL_ARGS: &[&str] = &[
    "--no-break-system-packages",
    "--no-editable",
    "--reinstall",
    "--no-sources",
    "-q",
    "--no-config",
    "--no-cache",
    "--compile-bytecode",
];

const DEFAULT_PYTHON_INSTALL_ARGS: &[&str] = &["--no-registry", "-q", "--no-config", "--no-bin"];

/// Reads and parses an `ivaldi.toml` config file from disk.
pub fn load_config(config_file: &Path) -> Result<Config> {
    let content = std::fs::read_to_string(config_file)
        .with_context(|| format!("could not read {}", config_file.display()))?;
    parse_config(&content)
}

/// Parses config text using the current platform's section.
pub fn parse_config(content: &str) -> Result<Config> {
    parse_config_for(content, current_platform_name())
}

/// Parses config text for an explicit `system` (Darwin/Windows/Linux), validating required
/// settings and per-platform targets.
fn parse_config_for(content: &str, system: &str) -> Result<Config> {
    let raw: RawConfig = toml::from_str(content).context("invalid ivaldi.toml")?;
    if raw.mode.is_some() {
        bail!("mode must be set under [app] (app.mode)");
    }
    let mode = Mode::parse(raw.app.mode.as_deref())?;
    let security = Security::parse(raw.app.security.as_deref())?;
    let entrypoint = raw
        .app
        .entrypoint
        .filter(|value| !value.is_empty())
        .ok_or_else(|| anyhow!("Missing required Ivaldi setting: app.entrypoint"))?;
    let app_build = raw.app.build.unwrap_or_default();

    let python_version = raw
        .python
        .version
        .filter(|value| !value.is_empty())
        .ok_or_else(|| anyhow!("Missing required Ivaldi setting: python.version"))?;
    let python_install_args = raw.python.install_args.unwrap_or_else(|| {
        DEFAULT_PYTHON_INSTALL_ARGS
            .iter()
            .map(|value| (*value).to_string())
            .collect()
    });

    let uv = raw.uv;
    let uv_version = uv.version.unwrap_or_else(|| "0.14.0".to_string());
    let uv_repo = uv
        .repo
        .unwrap_or_else(|| "https://releases.astral.sh/github/uv/releases/download".to_string())
        .trim_end_matches('/')
        .to_string();
    let uv_install_args = uv.install_args.unwrap_or_else(|| {
        DEFAULT_UV_INSTALL_ARGS
            .iter()
            .map(|value| (*value).to_string())
            .collect()
    });

    let raw_platform = match system {
        "Darwin" => raw.darwin,
        "Windows" => raw.windows,
        "Linux" => raw.linux,
        other => bail!("Unsupported platform: {other}"),
    }
    .ok_or_else(|| anyhow!("Missing required Ivaldi platform section for {system}"))?;

    let location = raw_platform
        .location
        .filter(|value| !value.is_empty())
        .ok_or_else(|| anyhow!("Missing required Ivaldi setting: platform.location"))?;
    validate_location(&location)?;
    let add_to_path = raw_platform.add_to_path.unwrap_or(true);
    let alias = raw_platform.alias.filter(|value| !value.is_empty());
    if add_to_path && alias.is_none() {
        bail!("Missing required Ivaldi setting: platform.alias");
    }
    let targets = match raw_platform.targets {
        Some(values) if !values.is_empty() => {
            let mut targets = Vec::new();
            for value in values {
                let target = BuildTarget::parse(system, &value)?;
                if !targets
                    .iter()
                    .any(|existing: &&BuildTarget| existing.triple == target.triple)
                {
                    targets.push(target);
                }
            }
            targets
        }
        _ => BuildTarget::for_os(system),
    };
    let admin = match raw_platform.admin.unwrap_or(AdminSetting::Bool(false)) {
        AdminSetting::Bool(true) => AdminMode::True,
        AdminSetting::Bool(false) => AdminMode::False,
        AdminSetting::String(value) => match value.to_ascii_lowercase().as_str() {
            "true" => AdminMode::True,
            "false" => AdminMode::False,
            "install" => AdminMode::Install,
            "run" => AdminMode::Run,
            _ => bail!("platform.admin must be true, false, 'run', or 'install'"),
        },
    };
    let skip_broken = raw_platform.skip_broken.unwrap_or(false);

    Ok(Config {
        mode,
        security,
        app: AppConfig {
            version: raw.app.version.unwrap_or_else(|| "0.0.1".to_string()),
            entrypoint,
            include_wheels: app_build.include_wheels,
            all_extras: app_build.all_extras,
        },
        python: PythonConfig {
            version: python_version,
            install_args: python_install_args,
        },
        uv: UvConfig {
            version: uv_version,
            repo: uv_repo,
            install_args: uv_install_args,
        },
        platform: PlatformConfig {
            name: raw_platform.name,
            location,
            alias,
            targets,
            add_to_path,
            admin,
            skip_broken,
        },
    })
}

#[cfg(target_os = "macos")]
/// The current platform label (`Darwin`, `Windows`, or `Linux`).
pub fn current_platform_name() -> &'static str {
    "Darwin"
}

#[cfg(target_os = "windows")]
/// The current platform label (`Darwin`, `Windows`, or `Linux`).
pub fn current_platform_name() -> &'static str {
    "Windows"
}

#[cfg(not(any(target_os = "macos", target_os = "windows")))]
/// The current platform label (`Darwin`, `Windows`, or `Linux`).
pub fn current_platform_name() -> &'static str {
    "Linux"
}

/// Rejects `platform.location` values that are absolute, `.`, or contain `..`, preventing
/// installation outside the intended application directory.
pub fn validate_location(location: &str) -> Result<()> {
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

#[cfg(test)]
mod tests {
    use super::*;

    fn config(mode: Option<&str>, entrypoint: &str) -> String {
        let mode_line = mode
            .map(|value| format!("mode = {value:?}\n"))
            .unwrap_or_default();
        let platform = current_platform_name().to_ascii_lowercase();
        format!(
            "[app]\n{mode_line}entrypoint = {entrypoint:?}\n[python]\nversion = \"3.14.5\"\n[{platform}]\nlocation = \"example.app\"\nalias = \"example\"\n"
        )
    }

    #[test]
    fn defaults_mode_to_proxy() -> Result<(), Box<dyn std::error::Error>> {
        let parsed = parse_config(&config(None, "pkg:main"))?;
        assert_eq!(parsed.mode, Mode::Proxy);
        assert_eq!(parsed.app.entrypoint, "pkg:main");
        Ok(())
    }

    #[test]
    fn accepts_executor_mode() -> Result<(), Box<dyn std::error::Error>> {
        let parsed = parse_config(&config(Some("executor"), "pkg:main"))?;
        assert_eq!(parsed.mode, Mode::Executor);
        Ok(())
    }

    #[test]
    fn rejects_invalid_mode_and_missing_required_settings() -> Result<(), Box<dyn std::error::Error>>
    {
        assert!(parse_config(&config(Some("other"), "pkg:main")).is_err());
        assert!(parse_config(&config(None, "")).is_err());
        Ok(())
    }

    #[test]
    fn parses_security_tiers_and_rejects_invalid_values() -> Result<(), Box<dyn std::error::Error>>
    {
        assert_eq!(
            parse_config(&config(None, "pkg:main"))?.security,
            Security::Default
        );
        for (value, expected) in [
            ("default", Security::Default),
            ("install", Security::Install),
            ("runtime", Security::Runtime),
        ] {
            let content = config(None, "pkg:main").replace(
                "entrypoint = \"pkg:main\"",
                &format!("entrypoint = \"pkg:main\"\nsecurity = \"{value}\""),
            );
            let parsed = parse_config(&content)?;
            assert_eq!(parsed.security, expected);
            assert_eq!(parsed.security.as_str(), value);
        }
        let invalid = config(None, "pkg:main").replace(
            "entrypoint = \"pkg:main\"",
            "entrypoint = \"pkg:main\"\nsecurity = \"paranoid\"",
        );
        assert!(parse_config(&invalid).is_err());
        assert!(!Security::Default.is_hardened());
        assert!(Security::Install.is_hardened());
        assert!(Security::Runtime.is_hardened());
        assert!(Security::Runtime.is_runtime());
        assert!(!Security::Install.is_runtime());
        Ok(())
    }

    #[test]
    fn rejects_unsafe_locations() -> Result<(), Box<dyn std::error::Error>> {
        #[cfg(target_os = "windows")]
        let absolute = "C:\\shared";
        #[cfg(not(target_os = "windows"))]
        let absolute = "/shared";
        for location in [".", "../shared", absolute] {
            assert!(validate_location(location).is_err());
        }
        assert!(validate_location("com.example.app").is_ok());
        Ok(())
    }

    #[test]
    fn parses_platform_sections_for_all_systems() -> Result<(), Box<dyn std::error::Error>> {
        let base = "[app]\nentrypoint = \"pkg:main\"\n[python]\nversion = \"3.14.5\"\n";
        let windows =
            format!("{base}[windows]\nlocation = \"App\"\nalias = \"app\"\nadd_to_path = false\n");
        assert!(parse_config_for(&windows, "Windows").is_ok());
        let linux =
            format!("{base}[linux]\nlocation = \"app\"\nalias = \"app\"\nadd_to_path = false\n");
        assert!(parse_config_for(&linux, "Linux").is_ok());
        assert!(parse_config_for(&windows, "Darwin").is_err());
        assert!(parse_config_for(&linux, "Plan9").is_err());
        Ok(())
    }

    #[test]
    fn parses_platform_targets_and_defaults_to_all_supported(
    ) -> Result<(), Box<dyn std::error::Error>> {
        let base = "[app]\nentrypoint = \"pkg:main\"\n[python]\nversion = \"3.14.5\"\n";
        let default =
            format!("{base}[linux]\nlocation = \"app\"\nalias = \"app\"\nadd_to_path = false\n");
        let parsed = parse_config_for(&default, "Linux")?;
        let expected: Vec<&str> = BuildTarget::for_os("linux")
            .into_iter()
            .map(|target| target.triple)
            .collect();
        assert_eq!(
            parsed
                .platform
                .targets
                .iter()
                .map(|target| target.triple)
                .collect::<Vec<_>>(),
            expected
        );

        let explicit = format!(
            "{base}[linux]\nlocation = \"app\"\nalias = \"app\"\nadd_to_path = false\ntargets = [\"aarch64-unknown-linux-gnu\"]\n"
        );
        let parsed = parse_config_for(&explicit, "Linux")?;
        assert_eq!(parsed.platform.targets.len(), 1);
        assert_eq!(
            parsed.platform.targets[0].triple,
            "aarch64-unknown-linux-gnu"
        );

        let invalid = format!(
            "{base}[linux]\nlocation = \"app\"\nalias = \"app\"\nadd_to_path = false\ntargets = [\"x86_64-apple-darwin\"]\n"
        );
        assert!(parse_config_for(&invalid, "Linux").is_err());
        assert!(!parse_config_for(&default, "Linux")?.platform.skip_broken);
        let skip_broken = format!(
            "{base}[linux]\nlocation = \"app\"\nalias = \"app\"\nadd_to_path = false\nskip-broken = true\n"
        );
        assert!(
            parse_config_for(&skip_broken, "Linux")?
                .platform
                .skip_broken
        );
        let invalid_skip = format!(
            "{base}[linux]\nlocation = \"app\"\nalias = \"app\"\nadd_to_path = false\nskip-broken = \"yes\"\n"
        );
        assert!(parse_config_for(&invalid_skip, "Linux").is_err());
        Ok(())
    }
}

#[cfg(test)]
mod more_tests {
    use super::*;

    fn base() -> String {
        let platform = current_platform_name().to_ascii_lowercase();
        format!("[app]\nentrypoint = \"pkg:main\"\n[python]\nversion = \"3.14.5\"\n[{platform}]\nlocation = \"app\"\nalias = \"app\"\n")
    }

    #[test]
    fn parses_all_admin_modes_and_validation_errors() -> Result<(), Box<dyn std::error::Error>> {
        for (value, expected) in [
            ("true", AdminMode::True),
            ("false", AdminMode::False),
            ("install", AdminMode::Install),
            ("run", AdminMode::Run),
        ] {
            let content = base().replace(
                "alias = \"app\"",
                &format!("alias = \"app\"\nadmin = \"{value}\""),
            );
            assert_eq!(parse_config(&content)?.platform.admin, expected);
        }
        assert_eq_admin(
            parse_config(&base().replace("alias = \"app\"", "alias = \"app\"\nadmin = true"))?
                .platform
                .admin,
            AdminMode::True,
        );
        assert_eq_admin(
            parse_config(&base().replace("alias = \"app\"", "alias = \"app\"\nadmin = false"))?
                .platform
                .admin,
            AdminMode::False,
        );
        assert!(parse_config(&base()).is_ok());
        assert!(parse_config("[app]\nmode = \"bad\"\n").is_err());
        assert!(parse_config(&base().replace("[app]", "mode = \"executor\"\n[app]")).is_err());
        assert!(
            parse_config(&base().replace("entrypoint = \"pkg:main\"", "entrypoint = \"\""))
                .is_err()
        );
        assert!(parse_config(&base().replace("version = \"3.14.5\"", "version = \"\"")).is_err());
        assert!(
            parse_config(&base().replace("location = \"app\"", "location = \"../bad\"")).is_err()
        );
        assert!(parse_config(&base().replace("location = \"app\"", "location = \"\"")).is_err());
        assert!(parse_config(&base().replace("alias = \"app\"", "")).is_err());
        assert!(parse_config(
            &base().replace("alias = \"app\"", "alias = \"app\"\nadmin = \"sometimes\"")
        )
        .is_err());
        assert!(parse_config("[app]\nentrypoint = \"pkg:main\"\n").is_err());
        assert!(
            parse_config("[app]\nentrypoint = \"pkg:main\"\n[python]\nversion = \"3.14\"\n")
                .is_err()
        );
        assert!(parse_config("not = [toml").is_err());
        let path =
            std::env::temp_dir().join(format!("ivaldi-config-test-{}.toml", std::process::id()));
        std::fs::write(&path, base())?;
        assert!(load_config(&path).is_ok());
        std::fs::remove_file(path).ok();
        Ok(())
    }

    fn assert_eq_admin(left: AdminMode, right: AdminMode) {
        assert_eq!(format!("{left:?}"), format!("{right:?}"));
    }

    #[test]
    fn admin_mode_helpers() -> Result<(), Box<dyn std::error::Error>> {
        assert!(AdminMode::True.needs("install"));
        assert!(AdminMode::True.needs("run"));
        assert!(AdminMode::Install.needs("install"));
        assert!(!AdminMode::Install.needs("run"));
        assert!(AdminMode::Run.needs("run"));
        assert!(!AdminMode::Run.needs("install"));
        assert!(!AdminMode::False.needs("install"));
        assert!(AdminMode::Install.is_install_only());
        assert!(!AdminMode::False.is_install_only());
        #[cfg(target_os = "macos")]
        assert_eq!(current_platform_name(), "Darwin");
        #[cfg(target_os = "windows")]
        assert_eq!(current_platform_name(), "Windows");
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        assert_eq!(current_platform_name(), "Linux");
        Ok(())
    }
}
