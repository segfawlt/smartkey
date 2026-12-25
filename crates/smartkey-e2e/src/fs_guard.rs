use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

static RUN_SEQ: AtomicU64 = AtomicU64::new(1);

/// Creates `dir` (if missing) and validates it is an owner-only (`0700`) real directory.
///
/// On Linux this opens the descriptor with `O_DIRECTORY | O_NOFOLLOW | O_CLOEXEC`,
/// verifies `S_ISDIR` and `st_uid == geteuid()` via `fstat`, and enforces mode `0700` via `fchmod`.
pub fn ensure_owner_dir_0700(dir: &Path) -> Result<(), String> {
    if dir.as_os_str().is_empty() {
        return Err("directory path must not be empty".to_string());
    }
    let clean_str = dir.to_string_lossy();
    let trimmed = clean_str.trim_end_matches('/');
    let norm = if trimmed.is_empty() {
        PathBuf::from("/")
    } else {
        PathBuf::from(trimmed)
    };

    if fs::symlink_metadata(&norm).is_err() {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        builder
            .create(&norm)
            .map_err(|e| format!("failed to create directory {}: {e}", norm.display()))?;
    }

    #[cfg(target_os = "linux")]
    {
        use std::ffi::CString;
        use std::os::unix::ffi::OsStrExt;

        let c_path = CString::new(norm.as_os_str().as_bytes())
            .map_err(|_| format!("directory path contains NUL byte: {}", norm.display()))?;
        let flags = libc::O_RDONLY | libc::O_DIRECTORY | libc::O_CLOEXEC | libc::O_NOFOLLOW;
        let fd = loop {
            let r = unsafe { libc::open(c_path.as_ptr(), flags) };
            if r >= 0 {
                break r;
            }
            let err = std::io::Error::last_os_error();
            if err.raw_os_error() != Some(libc::EINTR) {
                return Err(format!(
                    "O_DIRECTORY|O_NOFOLLOW open failed for {}: {err}",
                    norm.display()
                ));
            }
        };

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
            let err = std::io::Error::last_os_error();
            return Err(format!("fstat failed for {}: {err}", norm.display()));
        }
        if (st.st_mode & libc::S_IFMT) != libc::S_IFDIR {
            return Err(format!("not a real directory: {}", norm.display()));
        }
        let euid = unsafe { libc::geteuid() };
        if st.st_uid != euid {
            return Err(format!(
                "directory {} owned by uid {}, expected {euid}",
                norm.display(),
                st.st_uid
            ));
        }
        if (st.st_mode & 0o777) != 0o700 && unsafe { libc::fchmod(fd, 0o700) } != 0 {
            let err = std::io::Error::last_os_error();
            return Err(format!("fchmod(0700) failed for {}: {err}", norm.display()));
        }
        Ok(())
    }

    #[cfg(not(target_os = "linux"))]
    {
        Ok(())
    }
}

/// Manages an isolated `0700` temporary run root with short paths so child Unix sockets
/// (`wayland-0`, `niri.wayland-1.sock`, `bus.sock`, `p.sock`) stay under the 108-byte `sun_path` cap.
pub struct ManagedRunRoot {
    pub root: PathBuf,
    pub home: PathBuf,
    pub xdg_config: PathBuf,
    pub xdg_data: PathBuf,
    pub xdg_state: PathBuf,
    pub runtime_sink: PathBuf,
    pub runtime_inner: PathBuf,
    pub dict_dir: PathBuf,
    pub dbus_sock: PathBuf,
    pub probe_sock: PathBuf,
    keep: bool,
}

impl ManagedRunRoot {
    pub fn create(keep: bool) -> Result<Self, String> {
        let seq = RUN_SEQ.fetch_add(1, Ordering::Relaxed);
        let pid = std::process::id();
        let root = PathBuf::from(format!("/tmp/ske2e-{pid}-{seq}"));
        Self::create_at(root, keep)
    }

    pub fn create_at(root: PathBuf, keep: bool) -> Result<Self, String> {
        let home = root.join("h");
        let xdg_config = root.join("c");
        let xdg_data = root.join("d");
        let xdg_state = root.join("s");
        let runtime_sink = root.join("rs");
        let runtime_inner = root.join("ri");
        let dict_dir = root.join("dicts");
        let dbus_sock = runtime_inner.join("bus.sock");
        let probe_sock = runtime_inner.join("p.sock");

        crate::traits::validate_unix_socket_path(&runtime_sink.join("wayland-0"))?;
        crate::traits::validate_unix_socket_path(&runtime_inner.join("niri.wayland-1.sock"))?;
        crate::traits::validate_unix_socket_path(&dbus_sock)?;
        crate::traits::validate_unix_socket_path(&probe_sock)?;

        for dir in [
            &root,
            &home,
            &xdg_config,
            &xdg_data,
            &xdg_state,
            &runtime_sink,
            &runtime_inner,
            &dict_dir,
        ] {
            ensure_owner_dir_0700(dir)?;
        }

        Ok(Self {
            root,
            home,
            xdg_config,
            xdg_data,
            xdg_state,
            runtime_sink,
            runtime_inner,
            dict_dir,
            dbus_sock,
            probe_sock,
            keep,
        })
    }
}

impl Drop for ManagedRunRoot {
    fn drop(&mut self) {
        if !self.keep {
            let _ = fs::remove_dir_all(&self.root);
        }
    }
}
