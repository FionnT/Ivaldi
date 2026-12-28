use anyhow::{bail, Result};
use std::path::{Path, PathBuf};

use crate::config::Config;

#[derive(Debug, Clone)]
pub struct Settings {
    pub config: Config,
    pub home: PathBuf,
    pub shell: String,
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

/// Resolve the invoking user's home directory.
///
/// Under sudo on unix, prefers the home of the user identified by `SUDO_UID` so installs do not
/// land in root's home. Falls back to `dirs::home_dir()` and finally to `.`.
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

/// Look up a user's home directory in `/etc/passwd` by numeric uid.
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

#[cfg(target_os = "macos")]
fn platform_name() -> &'static str {
    "Darwin"
}

#[cfg(target_os = "windows")]
fn platform_name() -> &'static str {
    "Windows"
}

#[cfg(target_os = "linux")]
fn platform_name() -> &'static str {
    "Linux"
}

#[cfg(not(any(target_os = "macos", target_os = "windows", target_os = "linux")))]
fn platform_name() -> &'static str {
    "Unsupported"
}

/// Build [`Settings`] for the current platform using the real environment.
pub fn set_platform_home(config: Config) -> Result<Settings> {
    set_platform_home_for(config, platform_name(), &home_dir(), &|key| {
        std::env::var_os(key)
    })
}

/// Build [`Settings`] for an explicit platform, home and environment lookup.
///
/// Resolves per-platform app, exec, bin, venv and interpreter paths; `dist` and `location` are left
/// empty and filled in later. Errors on unsupported platforms.
pub(crate) fn set_platform_home_for(
    config: Config,
    system: &str,
    home: &Path,
    env: &dyn Fn(&str) -> Option<std::ffi::OsString>,
) -> Result<Settings> {
    let location = config.platform.location.clone();
    let home = home.to_path_buf();
    let (app, exec) = if system == "Darwin" {
        (
            home.join("Library")
                .join("Application Support")
                .join(&location),
            home.join(".local").join("bin"),
        )
    } else if system == "Windows" {
        let local = env("LOCALAPPDATA")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join("AppData").join("Local"));
        (
            local.join("Programs").join(&location),
            local.join("Microsoft").join("WindowsApps"),
        )
    } else if system == "Linux" {
        let data = env("XDG_DATA_HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| home.join(".local").join("share"));
        (data.join(&location), home.join(".local").join("bin"))
    } else {
        bail!("Unsupported platform");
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
    let shell = env("SHELL")
        .and_then(|value| value.into_string().ok())
        .unwrap_or_default();
    Ok(Settings {
        config,
        home: home.clone(),
        shell,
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

/// Create the install directories and stage the bundled dist into `settings.app/dist`, setting
/// `settings.dist`.
///
/// When `clean` is set the whole app directory is removed first. The dist is copied via a temporary
/// directory and renamed into place; errors when the bundled dist is missing.
pub fn ensure_install_directories(
    settings: &mut Settings,
    bundled_dist: &Path,
    clean: bool,
) -> Result<()> {
    if clean && settings.app.exists() {
        std::fs::remove_dir_all(&settings.app).ok();
    }
    std::fs::create_dir_all(&settings.app)?;
    std::fs::create_dir_all(&settings.exec)?;
    std::fs::create_dir_all(&settings.bin)?;
    std::fs::create_dir_all(&settings.uv_cache)?;

    let install_dist = settings.app.join("dist");
    let bundled = bundled_dist
        .canonicalize()
        .unwrap_or_else(|_| bundled_dist.to_path_buf());
    let install_canonical = install_dist.canonicalize().ok();
    if install_canonical.as_ref() != Some(&bundled) {
        if !bundled_dist.is_dir() {
            bail!(
                "The bundled installation payload is missing: {}",
                bundled_dist.display()
            );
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

/// Recursively copy `source` into `destination`, recreating directory structure, regular files and
/// unix symlinks (symlinks are skipped on non-unix platforms).
pub fn copy_dir_recursive(source: &Path, destination: &Path) -> Result<()> {
    std::fs::create_dir_all(destination)?;
    for entry in std::fs::read_dir(source)? {
        let entry = entry?;
        let target = destination.join(entry.file_name());
        let file_type = entry.file_type()?;
        if file_type.is_dir() {
            copy_dir_recursive(&entry.path(), &target)?;
        } else if file_type.is_symlink() {
            #[cfg(unix)]
            {
                let link = std::fs::read_link(entry.path())?;
                std::os::unix::fs::symlink(link, target)?;
            }
        } else {
            std::fs::copy(entry.path(), &target)?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> Result<Config, Box<dyn std::error::Error>> {
        Ok(crate::config::parse_config(
            "[app]\nmode = \"proxy\"\nentrypoint = \"pkg:main\"\n[python]\nversion = \"3.14.5\"\n[darwin]\nlocation = \"example.app\"\nalias = \"example\"\n[linux]\nlocation = \"example.app\"\nalias = \"example\"\n[windows]\nlocation = \"example.app\"\nalias = \"example\"\n",
        )?)
    }

    #[test]
    fn resolves_platform_homes_for_all_systems() -> Result<(), Box<dyn std::error::Error>> {
        let home = Path::new("/home/user");
        let env = |key: &str| match key {
            "LOCALAPPDATA" => Some(std::ffi::OsString::from("/local")),
            "XDG_DATA_HOME" => Some(std::ffi::OsString::from("/data")),
            "SHELL" => Some(std::ffi::OsString::from("/bin/zsh")),
            _ => None,
        };
        assert!(env("OTHER").is_none());
        let darwin = set_platform_home_for(config()?, "Darwin", home, &env)?;
        assert_eq!(darwin.shell, "/bin/zsh");
        assert_eq_suffix(&darwin.app, "Library/Application Support/example.app");
        assert_eq!(darwin.python, darwin.venv.join("bin/python"));
        let windows = set_platform_home_for(config()?, "Windows", home, &env)?;
        assert_path_eq(&windows.app, "/local/Programs/example.app");
        assert_eq!(windows.python, windows.venv_scripts());
        let linux = set_platform_home_for(config()?, "Linux", home, &env)?;
        assert_path_eq(&linux.app, "/data/example.app");
        let no_env = |_: &str| None;
        let linux_default = set_platform_home_for(config()?, "Linux", home, &no_env)?;
        assert!(linux_default.shell.is_empty());
        assert_eq_suffix(&linux_default.app, ".local/share/example.app");
        let windows_default = set_platform_home_for(config()?, "Windows", home, &no_env)?;
        assert_path_eq(
            &windows_default.app,
            "/home/user/AppData/Local/Programs/example.app",
        );
        assert!(set_platform_home_for(config()?, "Plan9", home, &no_env).is_err());
        Ok(())
    }

    trait TestPaths {
        fn venv_scripts(&self) -> PathBuf;
    }
    impl TestPaths for Settings {
        fn venv_scripts(&self) -> PathBuf {
            self.venv.join("Scripts").join("python.exe")
        }
    }

    fn assert_eq_suffix(path: &Path, suffix: &str) {
        let normalized = path.to_string_lossy().replace('\\', "/");
        assert!(
            normalized.ends_with(suffix),
            "{} did not end with {suffix}",
            path.display()
        );
    }

    fn assert_path_eq(path: &Path, expected: &str) {
        assert_eq!(path.to_string_lossy().replace('\\', "/"), expected);
    }

    #[test]
    fn resolves_home_and_copy_directories() -> Result<(), Box<dyn std::error::Error>> {
        assert!(home_dir().is_absolute() || home_dir() == Path::new("."));
        #[cfg(unix)]
        {
            assert!(user_home_from_passwd(0).is_some());
            std::env::set_var("SUDO_UID", "1");
            let _ = home_dir();
            std::env::set_var("SUDO_UID", "not-a-number");
            let _ = home_dir();
            std::env::set_var("SUDO_UID", "999999");
            let _ = home_dir();
            std::env::remove_var("SUDO_UID");
        }
        let root = std::env::temp_dir().join(format!("ivaldi-paths-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let source = root.join("source");
        let destination = root.join("destination");
        std::fs::create_dir_all(source.join("nested"))?;
        std::fs::write(source.join("nested/file.txt"), "data")?;
        copy_dir_recursive(&source, &destination)?;
        assert_eq!(
            std::fs::read_to_string(destination.join("nested/file.txt"))?,
            "data"
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("nested/file.txt", source.join("link"))?;
            copy_dir_recursive(&source, &root.join("destination2"))?;
            assert!(root
                .join("destination2/link")
                .symlink_metadata()?
                .file_type()
                .is_symlink());
        }
        std::fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[test]
    fn ensures_install_directories_and_copies_payload() -> Result<(), Box<dyn std::error::Error>> {
        let root = std::env::temp_dir().join(format!("ivaldi-install-dirs-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let home = root.join("home");
        let settings_home = |key: &str| match key {
            "LOCALAPPDATA" => Some(root.join("local").into_os_string()),
            "XDG_DATA_HOME" => Some(root.join("data").into_os_string()),
            _ => None,
        };
        let _ = set_platform_home_for(config()?, "Windows", &home, &settings_home)?;
        let _ = set_platform_home_for(config()?, "Linux", &home, &settings_home)?;
        let mut settings = set_platform_home_for(config()?, "Darwin", &home, &settings_home)?;
        let bundled = root.join("bundle/dist");
        std::fs::create_dir_all(&bundled)?;
        std::fs::write(bundled.join("ivaldi.toml"), "[app]\n")?;
        ensure_install_directories(&mut settings, &bundled, true)?;
        assert!(settings.dist.join("ivaldi.toml").is_file());
        assert!(!settings.app.join(".dist.tmp").exists());
        let current_dist = settings.dist.clone();
        ensure_install_directories(&mut settings, &current_dist, false)?;
        let missing = root.join("missing");
        assert!(ensure_install_directories(&mut settings, &missing, false).is_err());
        let _ = set_platform_home_for(config()?, "Plan9", &home, &settings_home);
        std::fs::remove_dir_all(root).ok();
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn covers_sudo_home_lookup() -> Result<(), Box<dyn std::error::Error>> {
        let uid = unsafe { libc::getuid() };
        std::env::set_var("SUDO_UID", uid.to_string());
        let _ = home_dir();
        std::env::remove_var("SUDO_UID");
        assert!(user_home_from_passwd(999_999).is_none());
        Ok(())
    }

    #[test]
    fn covers_directory_replacement() -> Result<(), Box<dyn std::error::Error>> {
        let root =
            std::env::temp_dir().join(format!("ivaldi-install-replace-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        let home = root.join("home");
        let mut settings = set_platform_home_for(config()?, "Darwin", &home, &|_| None)?;
        let bundled = root.join("bundle");
        std::fs::create_dir_all(&bundled)?;
        std::fs::write(bundled.join("ivaldi.toml"), "[app]\n")?;
        ensure_install_directories(&mut settings, &bundled, false)?;
        std::fs::create_dir_all(settings.app.join(".dist.tmp"))?;
        std::fs::write(settings.app.join(".dist.tmp/old"), "x")?;
        let bundled2 = root.join("bundle2");
        std::fs::create_dir_all(&bundled2)?;
        std::fs::write(bundled2.join("ivaldi.toml"), "[app]\n")?;
        ensure_install_directories(&mut settings, &bundled2, false)?;
        assert!(settings.app.join("dist/ivaldi.toml").is_file());
        std::fs::remove_dir_all(root).ok();
        Ok(())
    }
}
