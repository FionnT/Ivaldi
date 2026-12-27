use anyhow::{Context, Result};
use std::path::Path;
use std::process::ExitCode;

use ivaldi_core::paths::Settings;
use ivaldi_core::{config, install, paths, payload, run, security};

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

fn run_elevated() -> i32 {
    if cfg!(target_os = "windows") {
        eprintln!("Administrator privileges are required; rerun this command as an Administrator");
    } else {
        eprintln!("Sudo privileges are required; rerun this command with sudo");
    }
    1
}

fn load_runtime_settings(config_file: &Path, extracted_root: &Path) -> Result<Settings> {
    let config = config::load_config(config_file)?;
    let mut settings = paths::set_platform_home(config)?;
    settings.location = extracted_root.to_path_buf();
    settings.dist = settings.app.join("dist");
    Ok(settings)
}

fn application() -> Result<i32> {
    let executable = std::env::current_exe().context("could not determine launcher path")?;
    let extracted_root = payload::extract_payload(&executable)?;
    let config_file = extracted_root.join("dist").join("ivaldi.toml");
    let mut settings = load_runtime_settings(&config_file, &extracted_root)?;
    let bundled_dist = extracted_root.join("dist");

    let arguments: Vec<String> = std::env::args().skip(1).collect();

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
        install::install_with_ownership(&mut settings, &bundled_dist, Some(&executable))?;
        if settings.config.platform.admin.is_install_only() {
            return Ok(0);
        }
    } else if !installed {
        install::install_with_ownership(&mut settings, &bundled_dist, Some(&executable))?;
    }

    if settings.config.security.is_strict() && install::is_installed(&settings) {
        security::verify_installed_runtime(&settings.dist, &bundled_dist)?;
    }

    if settings.config.platform.admin.needs("run") && !is_admin() {
        return Ok(run_elevated());
    }

    run::run(&settings, &arguments, &executable)
}

fn main() -> ExitCode {
    match application() {
        Ok(code) => ExitCode::from(code.clamp(0, 255) as u8),
        Err(error) => {
            eprintln!("Error: {error:#}");
            ExitCode::from(1)
        }
    }
}
