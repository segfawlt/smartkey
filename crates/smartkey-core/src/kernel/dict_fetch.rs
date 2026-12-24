//! Runtime SHA-256 verification, exclusive staging, and HTTPS dictionary fetching.

use std::fs;
use std::sync::atomic::{AtomicU64, Ordering};
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::process::Command;

const SHA256_H0: [u32; 8] = [
    0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab, 0x5be0cd19,
];

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// Incremental pure-Rust FIPS 180-4 SHA-256 hasher.
#[derive(Clone)]
pub struct Sha256 {
    state: [u32; 8],
    buf: [u8; 64],
    buf_len: usize,
    total_len: u64,
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

impl Sha256 {
    pub const fn new() -> Self {
        Self {
            state: SHA256_H0,
            buf: [0u8; 64],
            buf_len: 0,
            total_len: 0,
        }
    }

    fn compress_block(state: &mut [u32; 8], block: &[u8; 64]) {
        let mut w = [0u32; 64];
        for (i, &word_bytes) in block.as_chunks::<4>().0.iter().enumerate() {
            w[i] = u32::from_be_bytes(word_bytes);
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16]
                .wrapping_add(s0)
                .wrapping_add(w[i - 7])
                .wrapping_add(s1);
        }

        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ ((!e) & g);
            let temp1 = h
                .wrapping_add(s1)
                .wrapping_add(ch)
                .wrapping_add(SHA256_K[i])
                .wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let maj = (a & b) ^ (a & c) ^ (b & c);
            let temp2 = s0.wrapping_add(maj);

            h = g;
            g = f;
            f = e;
            e = d.wrapping_add(temp1);
            d = c;
            c = b;
            b = a;
            a = temp1.wrapping_add(temp2);
        }

        state[0] = state[0].wrapping_add(a);
        state[1] = state[1].wrapping_add(b);
        state[2] = state[2].wrapping_add(c);
        state[3] = state[3].wrapping_add(d);
        state[4] = state[4].wrapping_add(e);
        state[5] = state[5].wrapping_add(f);
        state[6] = state[6].wrapping_add(g);
        state[7] = state[7].wrapping_add(h);
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_len = self.total_len.wrapping_add(data.len() as u64);
        if self.buf_len > 0 {
            let take = (64 - self.buf_len).min(data.len());
            self.buf[self.buf_len..self.buf_len + take].copy_from_slice(&data[..take]);
            self.buf_len += take;
            data = &data[take..];
            if self.buf_len == 64 {
                Self::compress_block(&mut self.state, &self.buf);
                self.buf_len = 0;
            }
        }
        let (blocks, rem) = data.as_chunks::<64>();
        for block in blocks {
            Self::compress_block(&mut self.state, block);
        }
        if !rem.is_empty() {
            self.buf[..rem.len()].copy_from_slice(rem);
            self.buf_len = rem.len();
        }
    }

    pub fn finalize(mut self) -> [u8; 32] {
        let bit_len = self.total_len.wrapping_mul(8);
        self.buf[self.buf_len] = 0x80;
        self.buf_len += 1;
        if self.buf_len > 56 {
            self.buf[self.buf_len..64].fill(0);
            Self::compress_block(&mut self.state, &self.buf);
            self.buf_len = 0;
        }
        self.buf[self.buf_len..56].fill(0);
        self.buf[56..64].copy_from_slice(&bit_len.to_be_bytes());
        Self::compress_block(&mut self.state, &self.buf);

        let mut out = [0u8; 32];
        for (i, word) in self.state.iter().enumerate() {
            out[i * 4..(i + 1) * 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }

    pub fn finalize_hex(self) -> String {
        let digest = self.finalize();
        let mut s = String::with_capacity(64);
        for b in digest {
            use std::fmt::Write as _;
            let _ = write!(&mut s, "{b:02x}");
        }
        s
    }
}

/// Pure-Rust FIPS 180-4 SHA-256 digest (`32` bytes).
pub fn sha256_bytes(bytes: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize()
}

/// Pure-Rust FIPS 180-4 SHA-256 lowercase hex digest (`64` hex chars).
pub fn sha256_hex(bytes: &[u8]) -> String {
    let mut h = Sha256::new();
    h.update(bytes);
    h.finalize_hex()
}

/// Computes the SHA-256 digest of a stream in fixed `64 KiB` chunks without buffering the payload.
pub fn sha256_reader<R: Read>(mut reader: R) -> io::Result<[u8; 32]> {
    let mut h = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize())
}

/// Computes the lowercase hex SHA-256 digest of a stream in fixed `64 KiB` chunks.
pub fn sha256_reader_hex<R: Read>(mut reader: R) -> io::Result<String> {
    let mut h = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let n = reader.read(&mut buf)?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize_hex())
}

#[cfg(unix)]
use crate::event_log::unix_o_nofollow;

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

fn is_valid_sha256_hex(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

pub fn parse_sha256_checksum_text(raw: &str) -> Result<String, String> {
    if raw.len() > MAX_SHA256_SIDECAR_BYTES {
        return Err(format!(
            "checksum sidecar too large ({} bytes, max {MAX_SHA256_SIDECAR_BYTES})",
            raw.len()
        ));
    }
    let text = raw.strip_prefix('\u{feff}').unwrap_or(raw);
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("SHA256 (") {
            if let Some((_, digest_part)) = rest.split_once(") = ") {
                let candidate = digest_part.trim();
                if is_valid_sha256_hex(candidate) {
                    return Ok(candidate.to_ascii_lowercase());
                }
            }
            return Err("invalid BSD SHA256 checksum line".to_string());
        }
        let mut parts = trimmed.split_whitespace();
        let candidate = parts.next().unwrap_or("");
        if is_valid_sha256_hex(candidate) {
            return Ok(candidate.to_ascii_lowercase());
        }
        return Err("invalid SHA256 checksum line".to_string());
    }
    Err("checksum sidecar contains no digest".to_string())
}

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
    crate::event_log::ensure_private_owner_dir(dir)?;
    #[cfg(not(unix))]
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("refusing non-directory or symlinked staging dir: {}", dir.display()),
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
    if url.bytes().any(|b| b.is_ascii_control() || b.is_ascii_whitespace()) {
        return Err(format!("refusing URL with control characters or whitespace: {url}"));
    }
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| format!("refusing non-HTTPS URL: {url} (use https://)"))?;
    if rest.contains(['?', '#', '@']) {
        return Err(format!("refusing URL with query, fragment, or userinfo: {url}"));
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

    #[test]
    fn streaming_sha256_matches_oneshot_across_chunk_boundaries() {
        let data: Vec<u8> = (0..130_000usize).map(|i| ((i * 31 + 7) & 0xFF) as u8).collect();
        let expected = sha256_hex(&data);
        let mut h = Sha256::new();
        for chunk in data.chunks(55) {
            h.update(chunk);
        }
        assert_eq!(h.finalize_hex(), expected);
        assert_eq!(sha256_reader_hex(&data[..]).unwrap(), expected);
    }
}
