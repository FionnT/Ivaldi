use anyhow::{Context, Result};
use std::path::{Path, PathBuf};
use std::process::ExitCode;

use ivaldi_core::paths::Settings;
use ivaldi_core::{cli, config, install, paths, payload, run};

/// Reports whether the process is running with elevated privileges.
///
/// Checks the effective UID on unix and `IsUserAnAdmin` on Windows; returns `false` elsewhere.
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

/// Prints a platform-specific "rerun elevated" message to stderr and returns exit code 1.
fn run_elevated() -> i32 {
    if cfg!(target_os = "windows") {
        eprintln!("Administrator privileges are required; rerun this command as an Administrator");
    } else {
        eprintln!("Sudo privileges are required; rerun this command with sudo");
    }
    1
}

/// Loads the config and derives runtime settings rooted at `extracted_root`.
///
/// Overrides the resolved location with `extracted_root` and points `dist` at its `dist` subdirectory.
fn load_runtime_settings(config_file: &Path, extracted_root: &Path) -> Result<Settings> {
    let config = config::load_config(config_file)?;
    let mut settings = paths::set_platform_home(config)?;
    settings.location = extracted_root.to_path_buf();
    settings.dist = settings.app.join("dist");
    Ok(settings)
}

/// Runs the launcher using the current executable path and command-line arguments.
fn application() -> Result<i32> {
    let executable = std::env::current_exe().context("could not determine launcher path")?;
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    run_application(&executable, &arguments)
}

/// Extracts the bundled payload and dispatches the launcher's behavior.
///
/// Handles `--uninstall`, installs the runtime when needed (respecting admin gates), and finally
/// runs the application, returning the resulting exit code.
fn run_application(executable: &Path, arguments: &[String]) -> Result<i32> {
    let extracted_root = payload::extract_payload(executable)?;
    let config_file = extracted_root.join("dist").join("ivaldi.toml");
    let mut settings = load_runtime_settings(&config_file, &extracted_root)?;
    let bundled_dist = extracted_root.join("dist");

    if arguments.iter().any(|argument| argument == "--uninstall") {
        if arguments != ["--uninstall"] {
            eprintln!("--uninstall does not accept other arguments");
            return Ok(1);
        }
        if settings.config.platform.admin.needs("install") && !is_admin() {
            return Ok(run_elevated());
        }
        install::uninstall(&settings)?;
        return Ok(0);
    }

    let installed = install::is_installed(&settings);
    if !installed && settings.config.platform.admin.needs("install") {
        if !is_admin() {
            return Ok(run_elevated());
        }
        install::install_with_ownership(&mut settings, &bundled_dist, Some(executable))?;
        if settings.config.platform.admin.is_install_only() {
            return Ok(0);
        }
    } else if !installed {
        install::install_with_ownership(&mut settings, &bundled_dist, Some(executable))?;
    }

    if settings.config.platform.admin.needs("run") && !is_admin() {
        return Ok(run_elevated());
    }

    run::run(&settings, arguments, executable)
}

/// Resolves the installed package directory for command-line invocations.
///
/// The Python shim passes `IVALDI_PACKAGE_LOCATION`; direct invocations from `_bin/` derive the
/// package root from the executable path.
fn cli_location(executable: &Path) -> PathBuf {
    if let Some(configured) = std::env::var_os("IVALDI_PACKAGE_LOCATION") {
        return PathBuf::from(configured);
    }
    if let Some(parent) = executable.parent() {
        if parent.file_name().and_then(|name| name.to_str()) == Some("_bin") {
            if let Some(package) = parent.parent() {
                return package.to_path_buf();
            }
        }
    }
    std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."))
}

/// Runs the native command-line interface for the current executable.
fn command_line() -> Result<i32> {
    let executable = std::env::current_exe().context("could not determine executable path")?;
    let location = cli_location(&executable);
    let arguments: Vec<String> = std::env::args().skip(1).collect();
    cli::run(&location, &arguments)
}

/// Writes a CLI error to the configured error file so the Python shim can raise a matching
/// exception while preserving inherited stdio for the child process.
fn record_cli_error(error: &anyhow::Error) {
    if let Some(path) = std::env::var_os("IVALDI_CLI_ERROR_FILE") {
        let _ = std::fs::write(path, format!("{error:#}"));
    }
}

/// Converts a run result into an [`ExitCode`], clamping success codes to `0..=255`.
///
/// On error, prints `Error: {error:#}` to stderr and returns exit code 1.
fn exit_code(result: Result<i32>) -> ExitCode {
    match result {
        Ok(code) => ExitCode::from(code.clamp(0, 255) as u8),
        Err(error) => {
            record_cli_error(&error);
            eprintln!("Error: {error:#}");
            ExitCode::from(1)
        }
    }
}

/// Entry point: runs the bundled application when a payload is present, otherwise the CLI.
fn main() -> ExitCode {
    let executable = match std::env::current_exe() {
        Ok(path) => path,
        Err(error) => {
            return exit_code(Err(error).context("could not determine executable path"));
        }
    };
    if payload::read_payload_info(&executable).is_ok() {
        exit_code(application())
    } else {
        exit_code(command_line())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::path::PathBuf;
    use std::sync::OnceLock;

    fn test_root() -> PathBuf {
        std::env::temp_dir().join(format!("ivaldi-launcher-tests-{}", std::process::id()))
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
        });
        test_root()
    }

    fn config_toml(
        location: &str,
        security: &str,
        admin: Option<&str>,
        uv_repo: Option<&str>,
    ) -> String {
        #[cfg(target_os = "macos")]
        let platform = "darwin";
        #[cfg(target_os = "windows")]
        let platform = "windows";
        #[cfg(not(any(target_os = "macos", target_os = "windows")))]
        let platform = "linux";
        let admin_line = admin
            .map(|value| format!("admin = \"{value}\"\n"))
            .unwrap_or_default();
        let repo_line = uv_repo
            .map(|value| format!("repo = \"{value}\"\n"))
            .unwrap_or_default();
        format!(
            "[app]\nentrypoint = \"pkg:main\"\nsecurity = \"{security}\"\n[python]\nversion = \"3.14.5\"\n[uv]\nversion = \"1.0\"\n{repo_line}[{platform}]\nlocation = \"{location}\"\nalias = \"{location}\"\nadd_to_path = false\n{admin_line}"
        )
    }

    fn launcher_for(root: &Path, name: &str, config_text: &str) -> Result<PathBuf> {
        let dir = root.join(name);
        let dist = dir.join("dist");
        fs::create_dir_all(&dist)?;
        fs::write(dist.join("ivaldi.toml"), config_text)?;
        let host = dir.join("host");
        fs::write(&host, b"host")?;
        let output = dir.join("launcher");
        ivaldi_core::assemble::assemble_launcher(&host, &dist, &output, None)?;
        Ok(output)
    }

    fn mark_installed(config_text: &str) -> Result<PathBuf> {
        let settings = paths::set_platform_home(config::parse_config(config_text)?)?;
        fs::create_dir_all(settings.app.join("bin"))?;
        fs::write(settings.app.join(".ivaldi-installed"), "")?;
        Ok(settings.uv)
    }

    #[test]
    fn loads_runtime_settings_and_reports_admin() -> Result<()> {
        let root = setup();
        let dir = root.join("load");
        fs::create_dir_all(&dir)?;
        let config_path = dir.join("ivaldi.toml");
        fs::write(
            &config_path,
            config_toml("ivaldi.load", "default", None, None),
        )?;
        let extracted = root.join("extracted");
        let settings = load_runtime_settings(&config_path, &extracted)?;
        assert_eq!(settings.location, extracted);
        assert_eq!(settings.dist, settings.app.join("dist"));
        assert!(load_runtime_settings(&root.join("missing.toml"), &extracted).is_err());
        assert_eq!(run_elevated(), 1);
        let _ = is_admin();
        Ok(())
    }

    #[test]
    fn handles_uninstall_and_admin_gates() -> Result<()> {
        let root = setup();
        let launcher = launcher_for(
            &root,
            "uninstall",
            &config_toml("ivaldi.uninstall", "default", None, None),
        )?;
        assert_eq!(run_application(&launcher, &["--uninstall".to_string()])?, 0);
        assert_eq!(
            run_application(&launcher, &["--uninstall".to_string(), "extra".to_string()])?,
            1
        );
        let admin_install = launcher_for(
            &root,
            "admin-install",
            &config_toml("ivaldi.admininstall", "default", Some("install"), None),
        )?;
        if !is_admin() {
            assert_eq!(run_application(&admin_install, &[])?, 1);
            assert_eq!(
                run_application(&admin_install, &["--uninstall".to_string()])?,
                1
            );
        }
        let admin_run_text = config_toml("ivaldi.adminrun", "default", Some("run"), None);
        let _ = mark_installed(&admin_run_text)?;
        let admin_run = launcher_for(&root, "admin-run", &admin_run_text)?;
        if !is_admin() {
            assert_eq!(run_application(&admin_run, &[])?, 1);
        }
        let strict_text = config_toml("ivaldi.strict", "runtime", None, None);
        let _ = mark_installed(&strict_text)?;
        let strict = launcher_for(&root, "runtime", &strict_text)?;
        assert!(run_application(&strict, &[]).is_err());
        Ok(())
    }

    #[test]
    fn propagates_install_failures() -> Result<()> {
        let root = setup();
        let launcher = launcher_for(
            &root,
            "install-fail",
            &config_toml(
                "ivaldi.installfail",
                "default",
                None,
                Some("http://127.0.0.1:1"),
            ),
        )?;
        assert!(run_application(&launcher, &[]).is_err());
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn runs_installed_application_through_fake_uv() -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let root = setup();
        let config_text = config_toml("ivaldi.run", "default", None, None);
        let uv = mark_installed(&config_text)?;
        fs::write(&uv, "#!/bin/sh\nexit 7\n")?;
        fs::set_permissions(&uv, fs::Permissions::from_mode(0o755))?;
        let launcher = launcher_for(&root, "run", &config_text)?;
        assert_eq!(run_application(&launcher, &["arg".to_string()])?, 7);
        Ok(())
    }

    #[test]
    fn reports_missing_payload_and_maps_exit_codes() {
        let _root = setup();
        let _ = main();
        let clamped = exit_code(Ok(300));
        assert!(format!("{clamped:?}").contains("255"));
        let _ = exit_code(Ok(3));
        let failed = exit_code(Err(anyhow::anyhow!("boom")));
        assert!(format!("{failed:?}").contains("1"));
    }
}
