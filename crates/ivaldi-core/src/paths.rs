use anyhow::{bail, Result};
use std::path::{Path, PathBuf};

use crate::config::Config;

#[derive(Debug, Clone)]
pub struct Settings {
    pub config: Config,
    pub location: PathBuf,
    pub app: PathBuf,
    pub exec: PathBuf,
    pub bin: PathBuf,
    pub venv: PathBuf,
    pub uv_cache: PathBuf,
    pub dist: PathBuf,
    pub uv: PathBuf,
    pub uvx: PathBuf,
    pub python: PathBuf,
}

pub fn home_dir() -> PathBuf {
    #[cfg(unix)]
    {
        if let Ok(uid) = std::env::var("SUDO_UID") {
            if uid != "0" && !uid.is_empty() {
                // Best effort: preserve the invoking user's home under sudo.
                if let Ok(uid_num) = uid.parse::<u32>() {
                    if let Some(home) = user_home_from_passwd(uid_num) {
                        return home;
                    }
                }
            }
        }
    }
    dirs::home_dir().unwrap_or_else(|| PathBuf::from("."))
}

#[cfg(unix)]
fn user_home_from_passwd(uid: u32) -> Option<PathBuf> {
    let passwd = std::fs::read_to_string("/etc/passwd").ok()?;
    for line in passwd.lines() {
        let fields: Vec<&str> = line.split(':').collect();
        if fields.len() >= 6 && fields[2].parse::<u32>().ok() == Some(uid) {
            return Some(PathBuf::from(fields[5]));
        }
    }
    None
}

pub fn set_platform_home(config: Config) -> Result<Settings> {
    let location = config.platform.location.clone();
    let home = home_dir();
    let (app, exec) = if cfg!(target_os = "macos") {
        (home.join("Library").join("Application Support").join(&location), home.join(".local").join("bin"))
    } else if cfg!(target_os = "windows") {
        let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from).unwrap_or_else(|| home.join("AppData").join("Local"));
        (
            local.join("Programs").join(&location),
            local.join("Microsoft").join("WindowsApps"),
        )
    } else if cfg!(target_os = "linux") {
        let data = std::env::var_os("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local").join("share"));
        (data.join(&location), home.join(".local").join("bin"))
    } else {
        bail!("Unsupported platform");
    };
    let bin = app.join("bin");
    let venv = app.join("venv");
    let uv_cache = app.join("cache");
    let suffix = if cfg!(target_os = "windows") { ".exe" } else { "" };
    let uv = bin.join(format!("uv{suffix}"));
    let uvx = bin.join(format!("uvx{suffix}"));
    let python = if cfg!(target_os = "windows") {
        venv.join("Scripts").join("python.exe")
    } else {
        venv.join("bin").join("python")
    };
    Ok(Settings {
        config,
        location: PathBuf::new(),
        app,
        exec,
        bin,
        venv,
        uv_cache,
        dist: PathBuf::new(),
        uv,
        uvx,
        python,
    })
}

pub fn ensure_install_directories(settings: &mut Settings, bundled_dist: &Path, clean: bool) -> Result<()> {
    if clean {
        if settings.app.exists() {
            std::fs::remove_dir_all(&settings.app).ok();
        }
    }
    std::fs::create_dir_all(&settings.app)?;
    std::fs::create_dir_all(&settings.exec)?;
    std::fs::create_dir_all(&settings.bin)?;
    std::fs::create_dir_all(&settings.uv_cache)?;

    let install_dist = settings.app.join("dist");
    let bundled = bundled_dist.canonicalize().unwrap_or_else(|_| bundled_dist.to_path_buf());
    let install_canonical = install_dist.canonicalize().ok();
    if install_canonical.as_ref() != Some(&bundled) {
        if !bundled_dist.is_dir() {
            bail!("The bundled installation payload is missing: {}", bundled_dist.display());
        }
        let staged = settings.app.join(".dist.tmp");
        if staged.exists() {
            std::fs::remove_dir_all(&staged).ok();
        }
        copy_dir_recursive(bundled_dist, &staged)?;
        if install_dist.exists() {
            std::fs::remove_dir_all(&install_dist)?;
        }
        std::fs::rename(&staged, &install_dist)?;
    } else {
        std::fs::create_dir_all(&install_dist)?;
    }
    settings.dist = install_dist;
    Ok(())
}

pub fn copy_dir_recursive(source: &Path, destination: &Path) -> Result<()> {
    std::fs::create_dir_all(destination)?;
    for entry in std::fs::read_dir(source)? {
        let entry = entry?;
        let target = destination.join(entry.file_name());
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            copy_dir_recursive(&entry.path(), &target)?;
        } else if file_type.is_symlink() {
            let link = std::fs::read_link(entry.path())?;
            #[cfg(unix)]
            std::os::unix::fs::symlink(link, target)?;
        } else {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}
