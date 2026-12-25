use std::fs::{self, File, OpenOptions};
use std::io::{self, BufWriter, Write};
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

/// Returns `libc::O_NOFOLLOW` on Unix (or `0` on non-Unix).
#[cfg(unix)]
pub fn unix_o_nofollow() -> i32 {
    libc::O_NOFOLLOW
}

#[cfg(not(unix))]
pub fn unix_o_nofollow() -> i32 {
    0
}

#[cfg(unix)]
pub(crate) fn current_euid() -> u32 {
    // SAFETY: `geteuid` has no preconditions and never fails.
    unsafe { libc::geteuid() }
}

#[cfg(unix)]
pub fn ensure_private_owner_dir(dir: &Path) -> io::Result<()> {
    use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
    match fs::symlink_metadata(dir) {
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::InvalidInput,
                    format!("refusing non-directory or symlinked dir: {}", dir.display()),
                ));
            }
            if meta.uid() != current_euid() {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("refusing directory not owned by current user: {}", dir.display()),
                ));
            }
            let mode = meta.permissions().mode() & 0o777;
            if mode & 0o077 != 0 {
                fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
            }
            Ok(())
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            let mut builder = fs::DirBuilder::new();
            builder.recursive(true).mode(0o700);
            builder.create(dir)?;
            let meta = fs::symlink_metadata(dir)?;
            if meta.file_type().is_symlink() || !meta.is_dir() || meta.uid() != current_euid() {
                return Err(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    format!("created directory failed ownership/type check: {}", dir.display()),
                ));
            }
            let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
            Ok(())
        }
        Err(e) => Err(e),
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
        let p = PathBuf::from(&home);
        if !home.is_empty() && home.to_string_lossy().trim() != "" && p.is_absolute() {
            return Some(p);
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
        let p = PathBuf::from(trimmed);
        if !trimmed.is_empty() && p.is_absolute() {
            return p;
        }
    }
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        let trimmed = xdg.trim();
        let p = PathBuf::from(trimmed);
        if !trimmed.is_empty() && p.is_absolute() {
            return p.join("smartkey");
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
        let p = PathBuf::from(trimmed);
        if !trimmed.is_empty() && p.is_absolute() {
            return p.join("smartkey/logs");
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
    if parts.next().is_some() || y_str.len() != 4 || m_str.len() != 2 || d_str.len() != 2 {
        return None;
    }
    let y: i32 = y_str.parse().ok()?;
    let m: u32 = m_str.parse().ok()?;
    let d: u32 = d_str.parse().ok()?;
    if !(1..=12).contains(&m) || !(1..=31).contains(&d) {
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

struct CachedEventWriter {
    date: String,
    path: PathBuf,
    writer: BufWriter<File>,
    #[cfg(unix)]
    dev_ino: (u64, u64),
}

impl std::fmt::Debug for CachedEventWriter {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CachedEventWriter")
            .field("date", &self.date)
            .field("path", &self.path)
            .finish_non_exhaustive()
    }
}

/// Append-only day-partitioned JSONL writer with cached FD and `(dev, ino)` rollover safety.
///
/// Never reads `$HOME` implicitly; the log directory is always injected by the host
/// (`None` in unit tests and in-memory stores by default).
#[derive(Debug, Default)]
pub struct EventLog {
    dir: Option<PathBuf>,
    app: Option<String>,
    last_pruned_date: Option<String>,
    cached_writer: Option<CachedEventWriter>,
}

impl Clone for EventLog {
    fn clone(&self) -> Self {
        Self {
            dir: self.dir.clone(),
            app: self.app.clone(),
            last_pruned_date: self.last_pruned_date.clone(),
            cached_writer: None,
        }
    }
}

impl Drop for EventLog {
    fn drop(&mut self) {
        self.drop_cached_writer();
    }
}

impl EventLog {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn flush(&mut self) {
        if let Some(cw) = self.cached_writer.as_mut() {
            let _ = cw.writer.flush();
        }
    }

    fn drop_cached_writer(&mut self) {
        if let Some(mut cw) = self.cached_writer.take() {
            let _ = cw.writer.flush();
        }
    }

    pub fn set_dir(&mut self, dir: Option<PathBuf>) {
        if self.dir != dir {
            self.drop_cached_writer();
            self.dir = dir;
            self.last_pruned_date = None;
        }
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

    pub fn record_with_app(
        &mut self,
        diag: &DiagnosticsConfig,
        lang: &str,
        app: Option<&str>,
        ev: &DiagnosticEvent,
    ) {
        self.record_at_with_app(diag, lang, app, ev, current_epoch_ms());
    }

    fn open_event_writer(path: &Path, date: &str) -> Option<CachedEventWriter> {
        #[cfg(unix)]
        if let Ok(meta) = fs::symlink_metadata(path) {
            if meta.file_type().is_symlink() || !meta.file_type().is_file() {
                return None;
            }
        }
        let mut opts = OpenOptions::new();
        opts.create(true).append(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt;
            opts.mode(0o600).custom_flags(unix_o_nofollow());
        }
        let file = opts.open(path).ok()?;
        #[cfg(unix)]
        let dev_ino = {
            use std::os::unix::fs::{MetadataExt, PermissionsExt};
            file.set_permissions(fs::Permissions::from_mode(0o600)).ok()?;
            let meta = file.metadata().ok()?;
            (meta.dev(), meta.ino())
        };
        Some(CachedEventWriter {
            date: date.to_string(),
            path: path.to_path_buf(),
            writer: BufWriter::new(file),
            #[cfg(unix)]
            dev_ino,
        })
    }

    fn ensure_writer_valid(&mut self, path: &Path, date: &str) -> bool {
        let stale = match self.cached_writer.as_ref() {
            None => true,
            Some(cw) => {
                if cw.date != date || cw.path != path {
                    true
                } else {
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::MetadataExt;
                        match fs::symlink_metadata(path) {
                            Ok(meta) => {
                                meta.file_type().is_symlink()
                                    || !meta.file_type().is_file()
                                    || (meta.dev(), meta.ino()) != cw.dev_ino
                            }
                            Err(_) => true,
                        }
                    }
                    #[cfg(not(unix))]
                    {
                        !path.exists()
                    }
                }
            }
        };
        if stale {
            self.drop_cached_writer();
            self.cached_writer = Self::open_event_writer(path, date);
        }
        self.cached_writer.is_some()
    }

    pub fn record_at(
        &mut self,
        diag: &DiagnosticsConfig,
        lang: &str,
        ev: &DiagnosticEvent,
        ts_ms: u64,
    ) {
        let app = self.app.clone();
        self.record_at_with_app(diag, lang, app.as_deref(), ev, ts_ms);
    }

    pub fn record_at_with_app(
        &mut self,
        diag: &DiagnosticsConfig,
        lang: &str,
        app: Option<&str>,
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
        if ensure_private_owner_dir(&dir).is_err() {
            return;
        }
        #[cfg(not(unix))]
        if fs::create_dir_all(&dir).is_err() {
            return;
        }

        if self.last_pruned_date.as_deref() != Some(date.as_str()) {
            Self::prune_old_files(&dir, ts_ms, diag.keep_days);
            self.last_pruned_date = Some(date.clone());
        }

        let Ok(Value::Object(mut obj)) = serde_json::to_value(ev) else {
            return;
        };
        Self::stamp_envelope(&mut obj, ts_ms, app, lang);

        let Ok(mut line) = serde_json::to_string(&Value::Object(obj)) else {
            return;
        };
        line.push('\n');

        let path = dir.join(format!("events-{date}.jsonl"));
        if !self.ensure_writer_valid(&path, &date) {
            return;
        }
        if let Some(cw) = self.cached_writer.as_mut() {
            if cw.writer.write_all(line.as_bytes()).is_ok() {
                let _ = cw.writer.flush();
            } else {
                self.drop_cached_writer();
            }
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

        const MAX_EVENT_FILE_BYTES: u64 = 32 * 1024 * 1024;
        let mut records = Vec::new();
        for (_, path) in files {
            use std::io::Read as _;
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
            let Ok(meta) = file.metadata() else {
                continue;
            };
            if !meta.is_file() {
                continue;
            }
            let mut buf = Vec::new();
            if file
                .take(MAX_EVENT_FILE_BYTES + 1)
                .read_to_end(&mut buf)
                .is_err()
                || (buf.len() as u64) > MAX_EVENT_FILE_BYTES
            {
                continue;
            }
            let Ok(content) = String::from_utf8(buf) else {
                continue;
            };
            for line in content.lines() {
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
                    .map(|n| n as u8)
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
    fn single_write_all_jsonl_record_is_well_formed() {
        let base = std::env::temp_dir().join(format!(
            "smartkey_event_log_single_write_{}",
            std::process::id()
        ));
        let _ = fs::remove_dir_all(&base);
        fs::create_dir_all(&base).unwrap();
        let mut log = EventLog::new();
        log.set_dir(Some(base.clone()));
        let cfg = DiagnosticsConfig {
            event_log: true,
            ..DiagnosticsConfig::default()
        };
        let ts_ms = 1_760_000_000_000u64;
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
        let path = base.join(format!("events-{}.jsonl", date_string(ts_ms)));
        let raw = fs::read_to_string(&path).unwrap();
        assert!(raw.ends_with('\n'));
        let lines: Vec<&str> = raw.lines().collect();
        assert_eq!(lines.len(), 1);
        let v: Value = serde_json::from_str(lines[0]).unwrap();
        assert_eq!(v.get("v").and_then(Value::as_u64), Some(1));
        assert_eq!(v.get("ts_ms").and_then(Value::as_u64), Some(ts_ms));
        let _ = fs::remove_dir_all(&base);
    }
}
