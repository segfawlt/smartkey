use std::path::Path;
use std::process::Command;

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
