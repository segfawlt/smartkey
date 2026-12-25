use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use smartkey_core::dict_fetch::{parse_sha256_checksum_text, sha256_reader_hex};
#[cfg(unix)]
use smartkey_core::event_log::{ensure_private_owner_dir, unix_o_nofollow};

#[cfg(unix)]
fn unix_o_nonblock() -> i32 {
    libc::O_NONBLOCK
}

struct StagedFileGuard {
    path: Option<PathBuf>,
}

impl StagedFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path: Some(path) }
    }

    fn path(&self) -> &Path {
        self.path.as_deref().expect("staged path already taken")
    }

    fn disarm(mut self) -> PathBuf {
        self.path.take().expect("staged path already taken")
    }
}

impl Drop for StagedFileGuard {
    fn drop(&mut self) {
        if let Some(ref p) = self.path {
            let _ = fs::remove_file(p);
        }
    }
}

const MAX_SHA256_SIDECAR_BYTES: usize = 4096;
const MAX_LOCAL_PACK_BYTES: u64 = 512 * 1024 * 1024;
static STAGING_NONCE: AtomicU64 = AtomicU64::new(0);

pub fn create_exclusive_staging_file(dir: &Path, prefix: &str) -> io::Result<(fs::File, PathBuf)> {
    if prefix.is_empty()
        || prefix.contains('/')
        || prefix.contains('\\')
        || prefix.contains('\0')
        || prefix == "."
        || prefix == ".."
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "invalid staging file prefix",
        ));
    }
    #[cfg(unix)]
    ensure_private_owner_dir(dir)?;
    #[cfg(not(unix))]
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!(
                        "refusing non-directory or symlinked staging dir: {}",
                        dir.display()
                    ),
                ));
            }
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(dir)?;
        }
        Err(err) => return Err(err),
    }

    let pid = std::process::id();
    for _ in 0..64 {
        let seq = STAGING_NONCE.fetch_add(1, Ordering::Relaxed);
        let candidate = dir.join(format!(".{prefix}.tmp.{pid}.{seq}"));
        let mut opts = fs::OpenOptions::new();
        opts.read(true).write(true).create_new(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600).custom_flags(unix_o_nofollow());
        }
        match opts.open(&candidate) {
            Ok(file) => return Ok((file, candidate)),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(err) => return Err(err),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::AlreadyExists,
        "could not allocate unique staging file",
    ))
}

fn open_regular_file_nofollow(path: &Path) -> Result<fs::File, String> {
    let mut opts = fs::OpenOptions::new();
    opts.read(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.custom_flags(unix_o_nofollow() | unix_o_nonblock());
    }
    let file = opts
        .open(path)
        .map_err(|e| format!("failed to open {}: {e}", path.display()))?;
    let meta = file
        .metadata()
        .map_err(|e| format!("failed to stat {}: {e}", path.display()))?;
    if !meta.is_file() {
        return Err(format!("refusing non-regular source file: {}", path.display()));
    }
    Ok(file)
}

pub fn stage_local_file_exclusive(
    src: &Path,
    dir: &Path,
    prefix: &str,
) -> Result<PathBuf, String> {
    let mut reader = open_regular_file_nofollow(src)?;
    let (mut writer, path) = create_exclusive_staging_file(dir, prefix)
        .map_err(|e| format!("failed to create staging file in {}: {e}", dir.display()))?;
    let guard = StagedFileGuard::new(path);

    let mut total: u64 = 0;
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader
            .read(&mut buf)
            .map_err(|e| format!("failed to read {}: {e}", src.display()))?;
        if n == 0 {
            break;
        }
        total = total.saturating_add(n as u64);
        if total > MAX_LOCAL_PACK_BYTES {
            return Err(format!(
                "source file exceeds maximum allowed size ({MAX_LOCAL_PACK_BYTES} bytes): {}",
                src.display()
            ));
        }
        writer
            .write_all(&buf[..n])
            .map_err(|e| format!("failed to write staged file: {e}"))?;
    }
    writer
        .sync_all()
        .map_err(|e| format!("failed to sync staged file: {e}"))?;
    Ok(guard.disarm())
}

pub fn validate_https_url(url: &str) -> Result<&str, String> {
    if url.is_empty() {
        return Err("empty URL".to_string());
    }
    if url.starts_with('-') {
        return Err(format!("refusing URL starting with '-': {url}"));
    }
    if url
        .bytes()
        .any(|b| b.is_ascii_control() || b.is_ascii_whitespace())
    {
        return Err(format!(
            "refusing URL with control characters or whitespace: {url}"
        ));
    }
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| format!("refusing non-HTTPS URL: {url} (use https://)"))?;
    if rest.contains(['?', '#', '@']) {
        return Err(format!(
            "refusing URL with query, fragment, or userinfo: {url}"
        ));
    }
    let host = rest.split('/').next().unwrap_or("");
    if host.is_empty() {
        return Err(format!("refusing URL with empty host: {url}"));
    }
    Ok(url)
}

pub fn run_curl_to_path(url: &str, out_path: &Path, max_time_secs: &str) -> Result<(), String> {
    let valid_url = validate_https_url(url)?;
    let curl_bin = if Path::new("/usr/bin/curl").is_file() {
        "/usr/bin/curl"
    } else if Path::new("/bin/curl").is_file() {
        "/bin/curl"
    } else {
        return Err("curl binary not found at /usr/bin/curl or /bin/curl".to_string());
    };
    let status = Command::new(curl_bin)
        .args([
            "-fsSL",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--tlsv1.2",
            "--retry",
            "3",
            "--max-time",
            max_time_secs,
            "--max-filesize",
            "536870912",
            "-o",
        ])
        .arg(out_path.as_os_str())
        .args(["--", valid_url])
        .status()
        .map_err(|e| format!("failed to run curl for {valid_url}: {e}"))?;
    if !status.success() {
        return Err(format!("curl failed for {valid_url}: {status}"));
    }
    Ok(())
}

pub fn download_https_verified_with_sidecar(
    url: &str,
    dir: &Path,
    prefix: &str,
) -> Result<PathBuf, String> {
    let valid_url = validate_https_url(url)?;
    let sidecar_url = format!("{valid_url}.sha256");

    let (sidecar_file, sidecar_path) =
        create_exclusive_staging_file(dir, &format!("{prefix}.sha256"))
            .map_err(|e| format!("failed to create checksum staging file: {e}"))?;
    drop(sidecar_file);
    let sidecar_guard = StagedFileGuard::new(sidecar_path);
    run_curl_to_path(&sidecar_url, sidecar_guard.path(), "60")?;
    let sidecar_reader = open_regular_file_nofollow(sidecar_guard.path())?;
    let mut sidecar_buf = Vec::new();
    sidecar_reader
        .take((MAX_SHA256_SIDECAR_BYTES as u64) + 1)
        .read_to_end(&mut sidecar_buf)
        .map_err(|e| format!("failed to read checksum sidecar: {e}"))?;
    if sidecar_buf.len() > MAX_SHA256_SIDECAR_BYTES {
        return Err(format!(
            "checksum sidecar exceeds maximum allowed size ({MAX_SHA256_SIDECAR_BYTES} bytes)"
        ));
    }
    let sidecar_text = String::from_utf8(sidecar_buf)
        .map_err(|e| format!("checksum sidecar is not valid UTF-8: {e}"))?;
    let expected_sha = parse_sha256_checksum_text(&sidecar_text)?;

    let (payload_file, payload_path) = create_exclusive_staging_file(dir, prefix)
        .map_err(|e| format!("failed to create download staging file: {e}"))?;
    drop(payload_file);
    let payload_guard = StagedFileGuard::new(payload_path);
    run_curl_to_path(valid_url, payload_guard.path(), "180")?;

    let payload_file = open_regular_file_nofollow(payload_guard.path())?;
    let payload_len = payload_file
        .metadata()
        .map_err(|e| format!("failed to stat downloaded file: {e}"))?
        .len();
    if payload_len > MAX_LOCAL_PACK_BYTES {
        return Err(format!(
            "downloaded file exceeds maximum allowed size ({MAX_LOCAL_PACK_BYTES} bytes)"
        ));
    }
    let actual_sha = sha256_reader_hex(payload_file.take(MAX_LOCAL_PACK_BYTES + 1))
        .map_err(|e| format!("failed to hash downloaded file for verification: {e}"))?;
    if actual_sha != expected_sha {
        return Err(format!(
            "SHA-256 mismatch for {valid_url}: expected {expected_sha}, got {actual_sha}"
        ));
    }
    Ok(payload_guard.disarm())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validate_https_url_rejects_query_fragment_and_userinfo() {
        assert!(validate_https_url("https://example.com/packs/en.skdict").is_ok());
        assert!(validate_https_url("https://example.com/packs/en.skdict?token=1").is_err());
        assert!(validate_https_url("https://example.com/packs/en.skdict#frag").is_err());
        assert!(validate_https_url("https://user:pass@example.com/packs/en.skdict").is_err());
    }
}
