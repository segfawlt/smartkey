use std::fs::{self, OpenOptions};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use crate::store::DiagnosticEvent;

/// Parsed record from a durable `events-YYYY-MM-DD.jsonl` file.
#[derive(Debug, Clone, PartialEq)]
pub struct LoggedDiagnosticRecord {
    pub v: u8,
    pub ts_ms: u64,
    pub app: Option<String>,
    pub lang: String,
    pub event: DiagnosticEvent,
    pub raw_line: String,
}

/// Verbosity level for the durable JSONL event log (`[diagnostics].log_level`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum EventLogLevel {
    /// Log corrections, undos, manual edits, near-miss unknowns, real-word context misses,
    /// rule graduations/supersessions, and app profile transitions.
    #[default]
    Interesting,
    /// Log every committed word (including unchanged valid/bypassed tokens).
    All,
}

impl EventLogLevel {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "all" | "verbose" | "debug" => Self::All,
            _ => Self::Interesting,
        }
    }
}

/// `[diagnostics]` configuration parsed from `rules.toml`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct DiagnosticsConfig {
    pub event_log: bool,
    pub trace_log: bool,
    pub log_level: EventLogLevel,
    pub keep_days: u32,
    pub near_miss_band: f32,
    pub annotate_rules: bool,
}

impl Default for DiagnosticsConfig {
    fn default() -> Self {
        Self {
            event_log: true,
            trace_log: false,
            log_level: EventLogLevel::Interesting,
            keep_days: 14,
            near_miss_band: 0.5,
            annotate_rules: true,
        }
    }
}

#[cfg(unix)]
const fn unix_o_nofollow() -> i32 {
    #[cfg(all(
        any(target_os = "linux", target_os = "android"),
        any(
            target_arch = "aarch64",
            target_arch = "arm",
            target_arch = "powerpc",
            target_arch = "powerpc64"
        )
    ))]
    {
        0o100000
    }
    #[cfg(all(
        any(target_os = "linux", target_os = "android"),
        not(any(
            target_arch = "aarch64",
            target_arch = "arm",
            target_arch = "powerpc",
            target_arch = "powerpc64"
        ))
    ))]
    {
        0o400000
    }
    #[cfg(any(
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    ))]
    {
        0x0100
    }
    #[cfg(not(any(
        target_os = "linux",
        target_os = "android",
        target_os = "macos",
        target_os = "ios",
        target_os = "freebsd",
        target_os = "openbsd",
        target_os = "netbsd",
        target_os = "dragonfly"
    )))]
    {
        0
    }
}

#[cfg(unix)]
fn ensure_uid_temp_home(base_tmp: &Path, uid: u32) -> Option<PathBuf> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt};
    let candidate = base_tmp.join(format!("smartkey-uid-{uid}"));
    match fs::symlink_metadata(&candidate) {
        Ok(meta) => {
            if !meta.is_dir() || meta.file_type().is_symlink() || meta.uid() != uid {
                return None;
            }
            return Some(candidate);
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(_) => return None,
    }
    let mut builder = fs::DirBuilder::new();
    builder.mode(0o700);
    match builder.create(&candidate) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(_) => return None,
    }
    let meta = fs::symlink_metadata(&candidate).ok()?;
    if meta.is_dir() && !meta.file_type().is_symlink() && meta.uid() == uid {
        Some(candidate)
    } else {
        None
    }
}

/// Resolves the user's home directory without C bindings: checks `$HOME` first, then on Unix
/// matches the effective UID of `/proc/self` against `/etc/passwd` so processes started with an
/// unset `$HOME` never diverge on `cwd`-relative `.smartkey` paths.
pub fn resolve_home_dir() -> Option<PathBuf> {
    if let Some(home) = std::env::var_os("HOME") {
        if !home.is_empty() && home.to_string_lossy().trim() != "" {
            return Some(PathBuf::from(home));
        }
    }
    #[cfg(windows)]
    {
        if let Some(profile) = std::env::var_os("USERPROFILE") {
            if !profile.is_empty() && profile.to_string_lossy().trim() != "" {
                return Some(PathBuf::from(profile));
            }
        }
        if let (Some(drive), Some(path)) =
            (std::env::var_os("HOMEDRIVE"), std::env::var_os("HOMEPATH"))
        {
            let mut combined = drive;
            combined.push(path);
            if !combined.is_empty() && combined.to_string_lossy().trim() != "" {
                return Some(PathBuf::from(combined));
            }
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if let Ok(meta) = fs::metadata("/proc/self") {
            let uid = meta.uid();
            if let Ok(passwd) = fs::read_to_string("/etc/passwd") {
                for line in passwd.lines() {
                    let line = line.trim();
                    if line.is_empty() || line.starts_with('#') {
                        continue;
                    }
                    let mut fields = line.split(':');
                    let _name = fields.next();
                    let _pw = fields.next();
                    let Some(uid_str) = fields.next() else {
                        continue;
                    };
                    let _gid = fields.next();
                    let _gecos = fields.next();
                    let Some(dir_str) = fields.next() else {
                        continue;
                    };
                    if uid_str.parse::<u32>().ok() == Some(uid) && !dir_str.trim().is_empty() {
                        return Some(PathBuf::from(dir_str));
                    }
                }
            }
            return ensure_uid_temp_home(&std::env::temp_dir(), uid);
        }
    }
    None
}

/// Resolves the SmartKey configuration and brain directory (`rules.toml`, `learner_state.json`).
/// Checks `$SMARTKEY_CONFIG_DIR` and `$XDG_CONFIG_HOME` first, then `%APPDATA%\smartkey` on
/// Windows or `~/.config/smartkey` on Unix.
pub fn default_config_dir() -> PathBuf {
    if let Ok(custom) = std::env::var("SMARTKEY_CONFIG_DIR") {
        let trimmed = custom.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed);
        }
    }
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        let trimmed = xdg.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join("smartkey");
        }
    }
    #[cfg(windows)]
    {
        if let Ok(appdata) = std::env::var("APPDATA") {
            let trimmed = appdata.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed).join("smartkey");
            }
        }
        if let Some(home) = resolve_home_dir() {
            return home.join("AppData").join("Roaming").join("smartkey");
        }
    }
    #[cfg(not(windows))]
    if let Some(home) = resolve_home_dir() {
        return home.join(".config").join("smartkey");
    }
    std::env::temp_dir().join("smartkey").join("config")
}

/// Resolves `$XDG_STATE_HOME/smartkey/logs` (defaulting to `~/.local/state/smartkey/logs` on Unix
/// or `%LOCALAPPDATA%\smartkey\logs` on Windows).
pub fn default_state_log_dir() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_STATE_HOME") {
        let trimmed = xdg.trim();
        if !trimmed.is_empty() {
            return PathBuf::from(trimmed).join("smartkey/logs");
        }
    }
    #[cfg(windows)]
    {
        if let Ok(local) = std::env::var("LOCALAPPDATA") {
            let trimmed = local.trim();
            if !trimmed.is_empty() {
                return PathBuf::from(trimmed).join("smartkey").join("logs");
            }
        }
        if let Some(home) = resolve_home_dir() {
            return home
                .join("AppData")
                .join("Local")
                .join("smartkey")
                .join("logs");
        }
    }
    #[cfg(not(windows))]
    if let Some(home) = resolve_home_dir() {
        return home.join(".local/state/smartkey/logs");
    }
    std::env::temp_dir().join("smartkey/logs")
}

/// Returns current wall-clock time in milliseconds since `UNIX_EPOCH`.
pub fn current_epoch_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// Howard Hinnant's `civil_from_days` algorithm: converts days since 1970-01-01 to `(year, month, day)`.
pub fn civil_from_days(z_in: i64) -> (i32, u32, u32) {
    let z = z_in + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u32; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365; // [0, 399]
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100); // [0, 365]
    let mp = (5 * doy + 2) / 153; // [0, 11]
    let d = doy - (153 * mp + 2) / 5 + 1; // [1, 31]
    let m = if mp < 10 { mp + 3 } else { mp - 9 }; // [1, 12]
    let year = if m <= 2 { y + 1 } else { y };
    (year as i32, m, d)
}

/// Howard Hinnant's `days_from_civil` algorithm: converts `(year, month, day)` to days since 1970-01-01.
pub fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
    let y = (year as i64) - if month <= 2 { 1 } else { 0 };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u32; // [0, 399]
    let m = month;
    let doy = (153 * (if m > 2 { m - 3 } else { m + 9 }) + 2) / 5 + day - 1; // [0, 365]
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy; // [0, 146096]
    era * 146_097 + (doe as i64) - 719_468
}

/// Formats `epoch_ms` as `"YYYY-MM-DD"`.
pub fn date_string(epoch_ms: u64) -> String {
    let days = (epoch_ms / 86_400_000) as i64;
    let (y, m, d) = civil_from_days(days);
    format!("{y:04}-{m:02}-{d:02}")
}

fn parse_ymd_days(ymd: &str) -> Option<i64> {
    let mut parts = ymd.split('-');
    let y_str = parts.next()?;
    let m_str = parts.next()?;
    let d_str = parts.next()?;
    if parts.next().is_some()
        || y_str.len() != 4
        || m_str.len() != 2
        || d_str.len() != 2
        || !y_str.bytes().all(|b| b.is_ascii_digit())
        || !m_str.bytes().all(|b| b.is_ascii_digit())
        || !d_str.bytes().all(|b| b.is_ascii_digit())
    {
        return None;
    }
    let y: i32 = y_str.parse().ok()?;
    let m: u32 = m_str.parse().ok()?;
    let d: u32 = d_str.parse().ok()?;
    let max_d = match m {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (y % 4 == 0 && y % 100 != 0) || (y % 400 == 0) {
                29
            } else {
                28
            }
        }
        _ => return None,
    };
    if !(1..=max_d).contains(&d) {
        return None;
    }
    Some(days_from_civil(y, m, d))
}

fn parse_event_filename_days(file_name: &str) -> Option<i64> {
    let stem = file_name.strip_prefix("events-")?.strip_suffix(".jsonl")?;
    parse_ymd_days(stem)
}

/// Parses UTC day index from `trace-YYYY-MM-DD.jsonl` or rotated `trace-YYYY-MM-DD.jsonl.1`.
pub fn parse_trace_filename_days(file_name: &str) -> Option<i64> {
    let rest = file_name.strip_prefix("trace-")?;
    let stem = rest
        .strip_suffix(".jsonl.1")
        .or_else(|| rest.strip_suffix(".jsonl"))?;
    parse_ymd_days(stem)
}

/// Append-only day-partitioned JSONL writer.
///
/// Never reads `$HOME` implicitly; the log directory is always injected by the host
/// (`None` in unit tests and in-memory stores by default).
#[derive(Debug, Clone, Default)]
pub struct EventLog {
    dir: Option<PathBuf>,
    app: Option<String>,
    last_pruned_key: Option<(String, u32)>,
}

impl EventLog {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn set_dir(&mut self, dir: Option<PathBuf>) {
        self.dir = dir;
        self.last_pruned_key = None;
    }

    pub fn dir(&self) -> Option<&Path> {
        self.dir.as_deref()
    }

    pub fn set_app(&mut self, app: Option<&str>) {
        self.app = app.map(str::to_string);
    }

    pub fn app(&self) -> Option<&str> {
        self.app.as_deref()
    }

    /// Evaluates level and near-miss band filters for a `DiagnosticEvent`.
    pub fn should_record(diag: &DiagnosticsConfig, ev: &DiagnosticEvent) -> bool {
        if !diag.event_log {
            return false;
        }
        match ev {
            DiagnosticEvent::WordUnchanged { .. } => diag.log_level == EventLogLevel::All,
            DiagnosticEvent::UnfixedUnknown {
                best_candidate,
                best_score,
                threshold,
                ..
            } => {
                if diag.log_level == EventLogLevel::All || diag.near_miss_band <= 0.0 {
                    return true;
                }
                best_candidate.is_some() && *best_score >= diag.near_miss_band * (*threshold)
            }
            _ => true,
        }
    }

    pub fn record(&mut self, diag: &DiagnosticsConfig, lang: &str, ev: &DiagnosticEvent) {
        self.record_at(diag, lang, ev, current_epoch_ms());
    }

    pub fn record_at(
        &mut self,
        diag: &DiagnosticsConfig,
        lang: &str,
        ev: &DiagnosticEvent,
        ts_ms: u64,
    ) {
        let Some(dir) = self.dir.as_ref().cloned() else {
            return;
        };
        if !Self::should_record(diag, ev) {
            return;
        }

        let date = date_string(ts_ms);
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            let mut builder = fs::DirBuilder::new();
            builder.recursive(true).mode(0o700);
            if builder.create(&dir).is_err() {
                return;
            }
        }
        #[cfg(not(unix))]
        if fs::create_dir_all(&dir).is_err() {
            return;
        }

        if self
            .last_pruned_key
            .as_ref()
            .map(|(d, k)| (d.as_str(), *k))
            != Some((date.as_str(), diag.keep_days))
        {
            Self::prune_old_files(&dir, ts_ms, diag.keep_days);
            self.last_pruned_key = Some((date.clone(), diag.keep_days));
        }

        let Ok(Value::Object(mut obj)) = serde_json::to_value(ev) else {
            return;
        };
        Self::stamp_envelope(&mut obj, ts_ms, self.app.as_deref(), lang);

        let Ok(mut line) = serde_json::to_string(&Value::Object(obj)) else {
            return;
        };
        line.push('\n');

        let path = dir.join(format!("events-{date}.jsonl"));
        #[cfg(unix)]
        if let Ok(meta) = fs::symlink_metadata(&path) {
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                return;
            }
        }
        let mut opts = OpenOptions::new();
        opts.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600).custom_flags(unix_o_nofollow());
        }
        if let Ok(mut file) = opts.open(&path) {
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = file.set_permissions(fs::Permissions::from_mode(0o600));
            }
            let _ = file.write_all(line.as_bytes());
        }
    }

    fn stamp_envelope(
        obj: &mut Map<String, Value>,
        ts_ms: u64,
        host_app: Option<&str>,
        lang: &str,
    ) {
        obj.insert("v".to_string(), Value::from(1u8));
        obj.insert("ts_ms".to_string(), Value::from(ts_ms));
        if !obj.contains_key("app") {
            match host_app {
                Some(a) => {
                    obj.insert("app".to_string(), Value::from(a));
                }
                None => {
                    obj.insert("app".to_string(), Value::Null);
                }
            }
        }
        obj.insert("lang".to_string(), Value::from(lang));
    }

    pub fn prune_old_files(dir: &Path, now_ms: u64, keep_days: u32) {
        if keep_days == 0 {
            return;
        }
        let today_days = (now_ms / 86_400_000) as i64;
        let Ok(entries) = fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            if !entry.file_type().is_ok_and(|ft| ft.is_file()) {
                continue;
            }
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            let file_days = parse_event_filename_days(&name)
                .or_else(|| parse_trace_filename_days(&name));
            if let Some(file_days) = file_days {
                if today_days - file_days >= keep_days as i64 {
                    let _ = fs::remove_file(entry.path());
                }
            }
        }
    }

    /// Removes all `trace-YYYY-MM-DD.jsonl*` files in `dir`, returning the number of deleted files.
    pub fn clear_trace_files(dir: &Path) -> io::Result<usize> {
        if !dir.exists() {
            return Ok(0);
        }
        let mut removed = 0usize;
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            if !entry.file_type().is_ok_and(|ft| ft.is_file()) {
                continue;
            }
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if parse_trace_filename_days(&name).is_some() {
                fs::remove_file(entry.path())?;
                removed += 1;
            }
        }
        Ok(removed)
    }

    /// Removes all `events-YYYY-MM-DD.jsonl` and `trace-YYYY-MM-DD.jsonl*` files in `dir`,
    /// returning the number of deleted files.
    pub fn clear_all_files(dir: &Path) -> io::Result<usize> {
        if !dir.exists() {
            return Ok(0);
        }
        let mut removed = 0usize;
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            if !entry.file_type().is_ok_and(|ft| ft.is_file()) {
                continue;
            }
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            if parse_event_filename_days(&name).is_some()
                || parse_trace_filename_days(&name).is_some()
            {
                fs::remove_file(entry.path())?;
                removed += 1;
            }
        }
        Ok(removed)
    }

    /// Reads durable JSONL records from `dir` whose `ts_ms` falls within `[start_ms, end_ms)`.
    ///
    /// Because `events-YYYY-MM-DD.jsonl` files are partitioned by UTC day (`ts_ms / 86_400_000`),
    /// local-midnight queries (`--today`, `--yesterday`, `--since YYYY-MM-DD`) in non-UTC timezones
    /// straddle two UTC day files. We scan `[min_utc_day - 1, max_utc_day + 1]` in chronological
    /// order and filter records strictly by `ts_ms`.
    pub fn read_records_in_range(
        dir: &Path,
        start_ms: Option<u64>,
        end_ms: Option<u64>,
    ) -> io::Result<Vec<LoggedDiagnosticRecord>> {
        if !dir.exists() {
            return Ok(Vec::new());
        }
        let min_file_day = start_ms.map(|ms| (ms / 86_400_000) as i64 - 1);
        let max_file_day = end_ms.map(|ms| (ms / 86_400_000) as i64 + 1);

        let mut files: Vec<(i64, PathBuf)> = Vec::new();
        for entry in fs::read_dir(dir)? {
            let entry = entry?;
            if !entry.file_type().is_ok_and(|ft| ft.is_file()) {
                continue;
            }
            let Ok(name) = entry.file_name().into_string() else {
                continue;
            };
            let Some(file_days) = parse_event_filename_days(&name) else {
                continue;
            };
            if min_file_day.is_some_and(|min_d| file_days < min_d) {
                continue;
            }
            if max_file_day.is_some_and(|max_d| file_days > max_d) {
                continue;
            }
            files.push((file_days, entry.path()));
        }
        files.sort_by(|a, b| a.0.cmp(&b.0).then_with(|| a.1.cmp(&b.1)));

        const MAX_EVENT_LINE_BYTES: usize = 64 * 1024;
        fn read_bounded_line<R: BufRead>(
            reader: &mut R,
            buf: &mut Vec<u8>,
            max_bytes: usize,
        ) -> io::Result<Option<bool>> {
            buf.clear();
            let mut oversized = false;
            let mut saw_any = false;
            loop {
                let chunk = reader.fill_buf()?;
                if chunk.is_empty() {
                    return Ok(if saw_any { Some(!oversized) } else { None });
                }
                saw_any = true;
                if let Some(nl_pos) = chunk.iter().position(|&b| b == b'\n') {
                    let take = &chunk[..nl_pos];
                    if !oversized {
                        if buf.len().saturating_add(take.len()) <= max_bytes {
                            buf.extend_from_slice(take);
                        } else {
                            oversized = true;
                            buf.clear();
                        }
                    }
                    reader.consume(nl_pos + 1);
                    return Ok(Some(!oversized));
                }
                let len = chunk.len();
                if !oversized {
                    if buf.len().saturating_add(len) <= max_bytes {
                        buf.extend_from_slice(chunk);
                    } else {
                        oversized = true;
                        buf.clear();
                    }
                }
                reader.consume(len);
            }
        }

        let mut records = Vec::new();
        let mut line_buf = Vec::new();
        for (_, path) in files {
            let mut opts = OpenOptions::new();
            opts.read(true);
            #[cfg(unix)]
            {
                use std::os::unix::fs::OpenOptionsExt;
                opts.custom_flags(unix_o_nofollow());
            }
            let Ok(file) = opts.open(&path) else {
                continue;
            };
            let mut reader = BufReader::new(file);
            while let Ok(Some(within_limit)) =
                read_bounded_line(&mut reader, &mut line_buf, MAX_EVENT_LINE_BYTES)
            {
                if !within_limit {
                    continue;
                }
                let Ok(line) = std::str::from_utf8(&line_buf) else {
                    continue;
                };
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let Ok(val) = serde_json::from_str::<Value>(trimmed) else {
                    continue;
                };
                let ts_ms = val.get("ts_ms").and_then(Value::as_u64).unwrap_or(0);
                if start_ms.is_some_and(|s| ts_ms < s) {
                    continue;
                }
                if end_ms.is_some_and(|e| ts_ms >= e) {
                    continue;
                }
                let v = val
                    .get("v")
                    .and_then(Value::as_u64)
                    .map(|n| u8::try_from(n).unwrap_or(u8::MAX))
                    .unwrap_or(1);
                let app = val
                    .get("app")
                    .and_then(Value::as_str)
                    .map(ToString::to_string);
                let lang = val
                    .get("lang")
                    .and_then(Value::as_str)
                    .unwrap_or("en")
                    .to_string();
                let Ok(event) = serde_json::from_value::<DiagnosticEvent>(val) else {
                    continue;
                };
                records.push(LoggedDiagnosticRecord {
                    v,
                    ts_ms,
                    app,
                    lang,
                    event,
                    raw_line: trimmed.to_string(),
                });
            }
        }
        records.sort_by_key(|r| r.ts_ms);
        Ok(records)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::MatchKind;

    #[test]
    fn civil_date_roundtrip_and_formatting() {
        assert_eq!(date_string(0), "1970-01-01");
        assert_eq!(days_from_civil(1970, 1, 1), 0);
        // 2026-11-08 00:00:00 UTC
        let days = days_from_civil(2026, 11, 8);
        assert_eq!(civil_from_days(days), (2026, 11, 8));
        let ms = (days as u64) * 86_400_000 + 12_345;
        assert_eq!(date_string(ms), "2026-11-08");
    }

    #[test]
    fn near_miss_band_and_level_filtering() {
        let mut cfg = DiagnosticsConfig::default();
        let near_miss = DiagnosticEvent::UnfixedUnknown {
            word: "tehre".to_string(),
            best_candidate: Some("there".to_string()),
            best_score: 0.09,
            threshold: 0.14,
            total_count: 1,
        };
        let far_miss = DiagnosticEvent::UnfixedUnknown {
            word: "xyzzy".to_string(),
            best_candidate: Some("fuzzy".to_string()),
            best_score: 0.03,
            threshold: 0.14,
            total_count: 1,
        };
        let no_cand = DiagnosticEvent::UnfixedUnknown {
            word: "qwfp".to_string(),
            best_candidate: None,
            best_score: 0.0,
            threshold: 0.14,
            total_count: 1,
        };
        let unchanged = DiagnosticEvent::WordUnchanged {
            word: "hello".to_string(),
            reason: MatchKind::ValidWord,
        };

        assert!(EventLog::should_record(&cfg, &near_miss));
        assert!(!EventLog::should_record(&cfg, &far_miss));
        assert!(!EventLog::should_record(&cfg, &no_cand));
        assert!(!EventLog::should_record(&cfg, &unchanged));

        cfg.log_level = EventLogLevel::All;
        assert!(EventLog::should_record(&cfg, &far_miss));
        assert!(EventLog::should_record(&cfg, &no_cand));
        assert!(EventLog::should_record(&cfg, &unchanged));

        cfg.event_log = false;
        assert!(!EventLog::should_record(&cfg, &near_miss));
    }

    #[test]
    fn trace_filenames_prune_and_clear_trace_files_preserve_event_logs() {
        assert_eq!(
            parse_trace_filename_days("trace-2026-11-18.jsonl"),
            Some(days_from_civil(2026, 11, 18))
        );
        assert_eq!(
            parse_trace_filename_days("trace-2026-11-18.jsonl.1"),
            Some(days_from_civil(2026, 11, 18))
        );
        assert_eq!(parse_trace_filename_days("events-2026-11-18.jsonl"), None);
        assert_eq!(parse_trace_filename_days("trace-2026-11-18.jsonl.2"), None);
        assert_eq!(parse_trace_filename_days("trace-bad.jsonl"), None);

        let dir = std::env::temp_dir().join(format!(
            "smartkey_trace_prune_{}_{}",
            std::process::id(),
            current_epoch_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let old_trace = dir.join("trace-2026-10-01.jsonl");
        let old_trace_rot = dir.join("trace-2026-10-01.jsonl.1");
        let fresh_trace = dir.join("trace-2026-11-18.jsonl");
        let fresh_trace_rot = dir.join("trace-2026-11-18.jsonl.1");
        let old_events = dir.join("events-2026-10-01.jsonl");
        let fresh_events = dir.join("events-2026-11-18.jsonl");
        for p in [
            &old_trace,
            &old_trace_rot,
            &fresh_trace,
            &fresh_trace_rot,
            &old_events,
            &fresh_events,
        ] {
            fs::write(p, "{}\n").unwrap();
        }

        // `prune_old_files` removes stale trace + trace.1 + events files.
        let now_ms = (days_from_civil(2026, 11, 18) as u64) * 86_400_000 + 1_000;
        EventLog::prune_old_files(&dir, now_ms, 14);
        assert!(!old_trace.exists());
        assert!(!old_trace_rot.exists());
        assert!(!old_events.exists());
        assert!(fresh_trace.exists());
        assert!(fresh_trace_rot.exists());
        assert!(fresh_events.exists());

        // `clear_trace_files` deletes trace-*.jsonl* while preserving events-*.jsonl.
        let removed_trace = EventLog::clear_trace_files(&dir).unwrap();
        assert_eq!(removed_trace, 2);
        assert!(!fresh_trace.exists());
        assert!(!fresh_trace_rot.exists());
        assert!(fresh_events.exists());

        // Recreate fresh trace + verify `clear_all_files` removes both events and traces.
        fs::write(&fresh_trace, "{}\n").unwrap();
        fs::write(&fresh_trace_rot, "{}\n").unwrap();
        let removed_all = EventLog::clear_all_files(&dir).unwrap();
        assert_eq!(removed_all, 3);
        assert!(!fresh_trace.exists());
        assert!(!fresh_trace_rot.exists());
        assert!(!fresh_events.exists());

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn event_log_file_permissions_are_owner_only_on_unix() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!(
            "smartkey_evlog_perm_{}_{}",
            std::process::id(),
            current_epoch_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        let mut log = EventLog::new();
        log.set_dir(Some(dir.clone()));
        let cfg = DiagnosticsConfig::default();
        log.record(
            &cfg,
            "en",
            &DiagnosticEvent::AutocorrectApplied {
                typed: "teh".to_string(),
                applied: "the".to_string(),
                kind: crate::types::MatchKind::KnownTypoDict,
                total_count: 1,
            },
        );
        let log_file = fs::read_dir(&dir)
            .unwrap()
            .filter_map(Result::ok)
            .map(|e| e.path())
            .find(|p| p.extension().is_some_and(|e| e == "jsonl"))
            .expect("expected jsonl file");
        let mode = fs::metadata(&log_file).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o600);
        let dir_mode = fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);

        let _ = fs::remove_dir_all(&dir);
    }

    #[cfg(unix)]
    #[test]
    fn event_log_refuses_symlink_target_and_hardens_uid_temp_home() {
        use std::os::unix::fs::{symlink, MetadataExt, PermissionsExt};

        let base = std::env::temp_dir().join(format!(
            "smartkey_evlog_sec_{}_{}",
            std::process::id(),
            current_epoch_ms()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();

        let uid = fs::metadata("/proc/self")
            .map(|m| m.uid())
            .unwrap_or_else(|_| fs::metadata(&base).unwrap().uid());

        // 1. Normal temp home creation sets 0o700 and verifies ownership.
        let home_dir = ensure_uid_temp_home(&base, uid).expect("should create uid temp home");
        assert_eq!(
            fs::symlink_metadata(&home_dir).unwrap().permissions().mode() & 0o777,
            0o700
        );
        // Foreign UID mismatch must return None.
        assert_eq!(ensure_uid_temp_home(&base, uid.saturating_add(1)), None);

        // 2. Pre-created symlink or regular file at smartkey-uid-{uid} must be rejected.
        let sym_base = base.join("sym_case");
        fs::create_dir_all(&sym_base).unwrap();
        let target_dir = base.join("attacker_dir");
        fs::create_dir_all(&target_dir).unwrap();
        symlink(&target_dir, sym_base.join(format!("smartkey-uid-{uid}"))).unwrap();
        assert_eq!(ensure_uid_temp_home(&sym_base, uid), None);

        let file_base = base.join("file_case");
        fs::create_dir_all(&file_base).unwrap();
        fs::write(file_base.join(format!("smartkey-uid-{uid}")), b"x").unwrap();
        assert_eq!(ensure_uid_temp_home(&file_base, uid), None);

        // 3. EventLog::record_at refuses to write through a symlinked events-YYYY-MM-DD.jsonl.
        let log_dir = base.join("logs");
        fs::create_dir_all(&log_dir).unwrap();
        let decoy = base.join("decoy.txt");
        fs::write(&decoy, "untouched\n").unwrap();
        let ts_ms = 1_700_000_000_000u64;
        let date = date_string(ts_ms);
        symlink(&decoy, log_dir.join(format!("events-{date}.jsonl"))).unwrap();

        let mut log = EventLog::new();
        log.set_dir(Some(log_dir));
        let cfg = DiagnosticsConfig::default();
        log.record_at(
            &cfg,
            "en",
            &DiagnosticEvent::AutocorrectApplied {
                typed: "teh".to_string(),
                applied: "the".to_string(),
                kind: crate::types::MatchKind::KnownTypoDict,
                total_count: 1,
            },
            ts_ms,
        );
        assert_eq!(fs::read_to_string(&decoy).unwrap(), "untouched\n");

        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn read_records_in_range_skips_corrupt_non_utf8_line_without_dropping_day_file() {
        let dir = std::env::temp_dir().join(format!(
            "smartkey_evlog_utf8_{}_{}",
            std::process::id(),
            current_epoch_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let ts1 = 1_700_000_000_000u64;
        let ts2 = ts1 + 1_000;
        let date = date_string(ts1);
        let path = dir.join(format!("events-{date}.jsonl"));
        let mut bytes = Vec::new();
        bytes.extend_from_slice(
            format!(
                "{{\"v\":2,\"ts_ms\":{ts1},\"app\":\"kitty\",\"lang\":\"en\",\"event\":\"autocorrect_applied\",\"typed\":\"teh\",\"applied\":\"the\",\"kind\":\"known_typo_dict\",\"total_count\":1}}\n"
            )
            .as_bytes(),
        );
        bytes.extend_from_slice(b"{\"corrupt\":\xff}\n");
        bytes.extend_from_slice(
            format!(
                "{{\"v\":2,\"ts_ms\":{ts2},\"app\":\"kitty\",\"lang\":\"en\",\"event\":\"autocorrect_applied\",\"typed\":\"hte\",\"applied\":\"the\",\"kind\":\"known_typo_dict\",\"total_count\":2}}\n"
            )
            .as_bytes(),
        );
        fs::write(&path, bytes).unwrap();

        let records = EventLog::read_records_in_range(&dir, Some(ts1), Some(ts2 + 1)).unwrap();
        assert_eq!(records.len(), 2);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_records_in_range_skips_oversized_line_and_saturates_version() {
        let dir = std::env::temp_dir().join(format!(
            "smartkey_evlog_bounds_{}_{}",
            std::process::id(),
            current_epoch_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let ts1 = 1_700_000_000_000u64;
        let date = date_string(ts1);
        let path = dir.join(format!("events-{date}.jsonl"));
        let mut bytes = Vec::new();
        bytes.extend_from_slice(&vec![b'x'; 70 * 1024]);
        bytes.push(b'\n');
        bytes.extend_from_slice(
            format!(
                "{{\"v\":257,\"ts_ms\":{ts1},\"app\":\"kitty\",\"lang\":\"en\",\"event\":\"autocorrect_applied\",\"typed\":\"teh\",\"applied\":\"the\",\"kind\":\"known_typo_dict\",\"total_count\":1}}\n"
            )
            .as_bytes(),
        );
        fs::write(&path, bytes).unwrap();

        let records = EventLog::read_records_in_range(&dir, Some(ts1), Some(ts1 + 1)).unwrap();
        assert_eq!(records.len(), 1);
        assert_eq!(records[0].v, u8::MAX);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn parse_ymd_days_enforces_ascii_digits_and_calendar_bounds() {
        assert_eq!(parse_ymd_days("-001-01-01"), None);
        assert_eq!(parse_ymd_days("+026-01-01"), None);
        assert_eq!(parse_ymd_days("2026-02-29"), None);
        assert_eq!(parse_ymd_days("2026-04-31"), None);
        assert_eq!(parse_ymd_days("2024-02-29"), Some(days_from_civil(2024, 2, 29)));
    }

    #[test]
    fn keep_days_change_re_prunes_same_day_and_skips_symlinks() {
        let dir = std::env::temp_dir().join(format!(
            "smartkey_evlog_prune_key_{}_{}",
            std::process::id(),
            current_epoch_ms()
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();

        let now_ms = (days_from_civil(2026, 11, 20) as u64) * 86_400_000 + 1000;
        let old_path = dir.join("events-2026-11-01.jsonl");
        fs::write(&old_path, "{}\n").unwrap();

        #[cfg(unix)]
        let sym_path = {
            let target = dir.join("real.jsonl");
            fs::write(
                &target,
                format!(
                    "{{\"v\":1,\"ts_ms\":{now_ms},\"app\":\"kitty\",\"lang\":\"en\",\"event\":\"autocorrect_applied\",\"typed\":\"teh\",\"applied\":\"the\",\"kind\":\"known_typo_dict\",\"total_count\":1}}\n"
                ),
            )
            .unwrap();
            let sp = dir.join("events-2026-10-01.jsonl");
            std::os::unix::fs::symlink(&target, &sp).unwrap();
            sp
        };

        let mut log = EventLog::new();
        log.set_dir(Some(dir.clone()));
        let ev = DiagnosticEvent::WordUnchanged {
            word: "hello".to_string(),
            reason: MatchKind::ValidWord,
        };
        let mut cfg = DiagnosticsConfig {
            event_log: true,
            log_level: EventLogLevel::All,
            keep_days: 0,
            ..DiagnosticsConfig::default()
        };
        log.record_at(&cfg, "en", &ev, now_ms);
        assert!(old_path.exists());

        cfg.keep_days = 7;
        log.record_at(&cfg, "en", &ev, now_ms + 1);
        assert!(!old_path.exists());

        #[cfg(unix)]
        {
            assert!(sym_path.symlink_metadata().is_ok());
            let read_back = EventLog::read_records_in_range(&dir, None, None).unwrap();
            assert!(read_back.iter().all(|r| r.ts_ms >= now_ms));
        }

        let _ = fs::remove_dir_all(&dir);
    }
}
