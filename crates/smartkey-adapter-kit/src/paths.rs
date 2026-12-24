use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

/// Hardened XDG/platform directory resolution for SmartKey OS adapters.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmartKeyPaths {
    pub config_dir: PathBuf,
    pub state_dir: PathBuf,
    pub data_dir: PathBuf,
}

impl SmartKeyPaths {
    /// Resolves config, state, and data directories using absolute XDG env vars or OS defaults.
    pub fn resolve() -> Self {
        Self {
            config_dir: Self::resolve_config_dir(),
            state_dir: Self::resolve_state_dir(),
            data_dir: Self::resolve_data_dir(),
        }
    }

    pub fn resolve_config_dir() -> PathBuf {
        resolve_xdg_or_fallback("XDG_CONFIG_HOME", ".config", "APPDATA", "smartkey")
    }

    pub fn resolve_state_dir() -> PathBuf {
        resolve_xdg_or_fallback("XDG_STATE_HOME", ".local/state", "LOCALAPPDATA", "smartkey")
    }

    pub fn resolve_data_dir() -> PathBuf {
        resolve_xdg_or_fallback("XDG_DATA_HOME", ".local/share", "LOCALAPPDATA", "smartkey")
    }

    pub fn resolve_dict_dir() -> PathBuf {
        Self::resolve_data_dir().join("dicts")
    }

    pub fn resolve_log_dir() -> PathBuf {
        Self::resolve_state_dir().join("logs")
    }
}

fn absolute_env_dir(var: &str) -> Option<PathBuf> {
    let raw = env::var_os(var)?;
    if raw.is_empty() {
        return None;
    }
    let path = PathBuf::from(raw);
    if path.is_absolute() {
        Some(path)
    } else {
        None
    }
}

fn resolve_xdg_or_fallback(
    xdg_var: &str,
    unix_rel: &str,
    win_var: &str,
    app_name: &str,
) -> PathBuf {
    #[cfg(windows)]
    {
        let _ = (xdg_var, unix_rel);
        if let Some(base) = absolute_env_dir(win_var) {
            return base.join(app_name);
        }
        smartkey_core::resolve_home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(app_name)
    }
    #[cfg(not(windows))]
    {
        let _ = win_var;
        if let Some(base) = absolute_env_dir(xdg_var) {
            return base.join(app_name);
        }
        smartkey_core::resolve_home_dir()
            .unwrap_or_else(|| PathBuf::from("."))
            .join(unix_rel)
            .join(app_name)
    }
}

/// Ensures `path` exists as a real, owner-owned directory with `0700` permissions on Unix.
///
/// Rejects symlinks (`InvalidInput`), non-directories (`InvalidInput`), and foreign owners
/// (`PermissionDenied`) when `/proc/self` metadata is available on Unix.
pub fn ensure_private_dir(path: &Path) -> io::Result<()> {
    if path.as_os_str().is_empty() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "directory path must not be empty",
        ));
    }

    if matches!(fs::symlink_metadata(path), Err(e) if e.kind() == io::ErrorKind::NotFound) {
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            let mut builder = fs::DirBuilder::new();
            builder.recursive(true).mode(0o700);
            builder.create(path)?;
        }
        #[cfg(not(unix))]
        {
            fs::create_dir_all(path)?;
        }
    }

    let meta = fs::symlink_metadata(path)?;
    if meta.file_type().is_symlink() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("refusing symlink directory: {}", path.display()),
        ));
    }
    if !meta.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("path is not a directory: {}", path.display()),
        ));
    }

    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        use std::ffi::CString;

        let c_path = CString::new(path.as_os_str().as_bytes()).map_err(|_| {
            io::Error::new(io::ErrorKind::InvalidInput, "directory path contains NUL")
        })?;
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_NOFOLLOW | libc::O_CLOEXEC;
        let fd = unsafe { libc::open(c_path.as_ptr(), flags) };
        if fd < 0 {
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(libc::ELOOP) {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("refusing symlink directory: {}", path.display()),
                ));
            }
            return Err(err);
        }

        struct FdGuard(libc::c_int);
        impl Drop for FdGuard {
            fn drop(&mut self) {
                unsafe {
                    libc::close(self.0);
                }
            }
        }
        let _guard = FdGuard(fd);

        let mut st: libc::stat = unsafe { std::mem::zeroed() };
        if unsafe { libc::fstat(fd, &mut st) } != 0 {
            return Err(io::Error::last_os_error());
        }
        if (st.st_mode & libc::S_IFMT) != libc::S_IFDIR {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("path is not a directory: {}", path.display()),
            ));
        }
        let expected_uid = unsafe { libc::geteuid() };
        if st.st_uid != expected_uid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "directory {} is owned by uid {}, expected {}",
                    path.display(),
                    st.st_uid,
                    expected_uid
                ),
            ));
        }
        let mode = st.st_mode & 0o777;
        if mode != 0o700 && unsafe { libc::fchmod(fd, 0o700) } != 0 {
            return Err(io::Error::last_os_error());
        }
    }

    Ok(())
}

/// Rejects relative XDG paths and returns `Some(path.join(app_name))` only for absolute values.
pub fn resolve_xdg_dir_from_value(raw: Option<&str>, fallback: PathBuf) -> PathBuf {
    match raw {
        Some(v) if !v.is_empty() => {
            let p = PathBuf::from(v);
            if p.is_absolute() {
                p.join("smartkey")
            } else {
                fallback
            }
        }
        _ => fallback,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        env::temp_dir().join(format!("smartkey-paths-{label}-{}-{nanos}", std::process::id()))
    }

    #[test]
    fn rejects_relative_xdg_values() {
        let fb = PathBuf::from("/home/user/.config/smartkey");
        assert_eq!(resolve_xdg_dir_from_value(Some("relative/path"), fb.clone()), fb);
        assert_eq!(resolve_xdg_dir_from_value(Some(""), fb.clone()), fb);
        assert_eq!(
            resolve_xdg_dir_from_value(Some("/custom/cfg"), fb),
            PathBuf::from("/custom/cfg/smartkey")
        );
    }

    #[cfg(unix)]
    #[test]
    fn ensure_private_dir_sets_0700_and_rejects_symlinks() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let base = unique_temp_dir("private");
        let target = base.join("real");
        ensure_private_dir(&target).expect("create private dir");

        let mode = fs::symlink_metadata(&target).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);

        fs::set_permissions(&target, fs::Permissions::from_mode(0o755)).unwrap();
        ensure_private_dir(&target).expect("tighten permissions");
        let mode_after = fs::symlink_metadata(&target).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode_after, 0o700);

        let link = base.join("link");
        symlink(&target, &link).unwrap();
        let err = ensure_private_dir(&link).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

        let _ = fs::remove_dir_all(&base);
    }
}
