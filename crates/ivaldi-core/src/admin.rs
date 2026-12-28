use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub struct SudoUser {
    pub uid: u32,
    pub gid: u32,
    pub home: PathBuf,
}

/// The invoking user when running under `sudo`, derived from `SUDO_UID`/`SUDO_GID`; `None` when
/// not root or the variables are missing.
#[cfg(unix)]
pub fn sudo_user() -> Option<SudoUser> {
    // SAFETY: geteuid has no preconditions.
    sudo_user_for(
        unsafe { libc::geteuid() },
        std::env::var("SUDO_UID").ok().as_deref(),
        std::env::var("SUDO_GID").ok().as_deref(),
    )
}

/// Testable core of [`sudo_user`]: returns the invoking user only when `euid` is 0, the IDs parse
/// and are non-root, and the user's home directory can be resolved.
#[cfg(unix)]
fn sudo_user_for(euid: u32, sudo_uid: Option<&str>, sudo_gid: Option<&str>) -> Option<SudoUser> {
    if euid != 0 {
        return None;
    }
    let uid: u32 = sudo_uid?.parse().ok()?;
    let gid: u32 = sudo_gid?.parse().ok()?;
    if uid == 0 {
        return None;
    }
    let home = passwd_home(uid)?;
    Some(SudoUser { uid, gid, home })
}

#[cfg(not(unix))]
pub fn sudo_user() -> Option<SudoUser> {
    None
}

/// Best-effort home directory for the current user: the sudo user's home when elevated, otherwise
/// `dirs::home_dir`, falling back to the current directory.
pub fn user_home() -> PathBuf {
    sudo_user()
        .map(|user| user.home)
        .or_else(dirs::home_dir)
        .unwrap_or_else(|| PathBuf::from("."))
}

/// Look up the home directory for `uid` via `getpwuid_r`; `None` when the lookup fails.
#[cfg(unix)]
fn passwd_home(uid: u32) -> Option<PathBuf> {
    let mut buffer = vec![0u8; 4096];
    let mut passwd: libc::passwd = unsafe { std::mem::zeroed() };
    let mut result: *mut libc::passwd = std::ptr::null_mut();
    // SAFETY: pointers are valid for the duration of the call and buffer is sized.
    let status = unsafe {
        libc::getpwuid_r(
            uid,
            &mut passwd,
            buffer.as_mut_ptr().cast(),
            buffer.len(),
            &mut result,
        )
    };
    if status != 0 || result.is_null() || passwd.pw_dir.is_null() {
        return None;
    }
    // SAFETY: pw_dir is a valid NUL-terminated string on success.
    let cstr = unsafe { std::ffi::CStr::from_ptr(passwd.pw_dir) };
    use std::os::unix::ffi::OsStrExt;
    Some(PathBuf::from(std::ffi::OsStr::from_bytes(cstr.to_bytes())))
}

/// Change ownership of `path` without following a final symlink (`lchown`), rejecting paths that
/// contain a NUL byte.
#[cfg(unix)]
fn chown_no_follow(path: &Path, uid: u32, gid: u32) -> std::io::Result<()> {
    use std::os::unix::ffi::OsStrExt;
    let cpath = std::ffi::CString::new(path.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "path contains NUL"))?;
    // SAFETY: cpath is a valid C string.
    let result = unsafe { libc::lchown(cpath.as_ptr(), uid, gid) };
    if result == 0 {
        Ok(())
    } else {
        Err(std::io::Error::last_os_error())
    }
}

/// Recursively hand ownership of `path` and its contents back to `user`, chowning children before
/// their parents and ignoring individual failures.
#[cfg(unix)]
fn restore_ownership_with(user: &SudoUser, path: &Path) {
    if !path.exists() && path.symlink_metadata().is_err() {
        return;
    }
    let mut stack = vec![path.to_path_buf()];
    let mut entries = Vec::new();
    while let Some(current) = stack.pop() {
        entries.push(current.clone());
        if let Ok(read_dir) = std::fs::read_dir(&current) {
            for entry in read_dir.flatten() {
                let entry_path = entry.path();
                if entry.file_type().map(|kind| kind.is_dir()).unwrap_or(false) {
                    stack.push(entry_path);
                } else {
                    entries.push(entry_path);
                }
            }
        }
    }
    for entry in entries.into_iter().rev() {
        let _ = chown_no_follow(&entry, user.uid, user.gid);
    }
}

#[cfg(not(unix))]
fn restore_ownership_with(_user: &SudoUser, _path: &Path) {}

/// Restore ownership of `path` to the invoking sudo user, if running under `sudo`.
pub fn restore_sudo_ownership(path: &Path) {
    restore_sudo_ownership_for(sudo_user(), path);
}

fn restore_sudo_ownership_for(user: Option<SudoUser>, path: &Path) {
    if let Some(user) = user {
        restore_ownership_with(&user, path);
    }
}

/// Walk each path's ancestors up to (but not including) `user`'s home and give any root-owned
/// entries back to `user`.
#[cfg(unix)]
fn claim_root_owned_with(user: &SudoUser, paths: &[&Path]) {
    use std::os::unix::fs::MetadataExt;
    for path in paths {
        let mut current = (*path).to_path_buf();
        while current != user.home && current.starts_with(&user.home) {
            let Ok(metadata) = std::fs::symlink_metadata(&current) else {
                if !current.pop() {
                    break;
                }
                continue;
            };
            if metadata.uid() == 0 {
                let _ = chown_no_follow(&current, user.uid, user.gid);
            }
            if !current.pop() {
                break;
            }
        }
    }
}

#[cfg(not(unix))]
fn claim_root_owned_with(_user: &SudoUser, _paths: &[&Path]) {}

/// Re-own root-owned ancestors of `paths` under the invoking user's home when running under
/// `sudo`, so files created as root remain writable by the user.
pub fn claim_root_owned(paths: &[&Path]) {
    claim_root_owned_for(sudo_user(), paths);
}

fn claim_root_owned_for(user: Option<SudoUser>, paths: &[&Path]) {
    if let Some(user) = user {
        claim_root_owned_with(&user, paths);
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn helpers_handle_missing_paths_and_users() {
        let user = SudoUser {
            uid: 1001,
            gid: 1002,
            home: PathBuf::from("/nonexistent/home"),
        };
        restore_ownership_with(&user, Path::new("/nonexistent/path"));
        claim_root_owned_with(&user, &[Path::new("/nonexistent/path")]);
        assert!(passwd_home(u32::MAX).is_none());
        let _ = user_home();
        let _ = sudo_user();
        let uid = unsafe { libc::getuid() };
        let gid = unsafe { libc::getgid() };
        assert!(sudo_user_for(1000, Some("1"), Some("1")).is_none());
        assert!(sudo_user_for(0, Some("0"), Some("1")).is_none());
        assert!(sudo_user_for(0, Some("bad"), Some("1")).is_none());
        assert!(sudo_user_for(0, Some("1"), Some("bad")).is_none());
        let lookup_uid = if uid == 0 { 1 } else { uid };
        assert!(sudo_user_for(0, Some(&lookup_uid.to_string()), Some(&gid.to_string())).is_some());
        let root = std::env::temp_dir().join(format!("ivaldi-admin-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("sub")).ok();
        std::fs::write(root.join("sub/file"), "x").ok();
        let user = SudoUser {
            uid,
            gid,
            home: root.clone(),
        };
        restore_ownership_with(&user, &root);
        claim_root_owned_with(&user, &[root.join("sub/file").as_path()]);
        claim_root_owned_with(&user, &[root.as_path()]);
        claim_root_owned_with(&user, &[root.join("missing/child").as_path()]);
        restore_sudo_ownership_for(Some(user.clone()), &root);
        restore_sudo_ownership_for(None, &root);
        claim_root_owned_for(Some(user), &[root.join("sub/file").as_path()]);
        claim_root_owned_for(None, &[root.as_path()]);
        assert!(chown_no_follow(Path::new("bad\0path"), uid, gid).is_err());
        assert!(chown_no_follow(&root.join("missing"), uid, gid).is_err());
        std::fs::remove_dir_all(root).ok();
    }
}
