use std::fs::{self, File, OpenOptions};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::time::{Instant, SystemTime, UNIX_EPOCH};

use smartkey_core::event_log::date_string;
use smartkey_core::SessionDebugSnapshot;

use crate::paths::ensure_private_dir;

pub const MAX_FLIGHT_LOG_BYTES: u64 = 16 * 1024 * 1024;
const MAX_ROTATIONS_PER_DAY: u32 = 1;

#[cfg(unix)]
const fn unix_o_nofollow() -> i32 {
    libc::O_NOFOLLOW
}

/// Structured payload for a single flight-recorder JSONL event.
pub struct FlightEvent<'a> {
    pub ctx_id: u64,
    pub app: &'a str,
    pub frontend: &'a str,
    pub im: &'a str,
    pub ev: &'a str,
    pub out: &'a str,
    pub code: Option<u32>,
    pub ch: Option<&'a str>,
    pub del: Option<u32>,
    pub txt: Option<&'a str>,
    pub s0: &'a str,
    pub s1: Option<&'a str>,
}

/// Hardened owner-only JSONL flight recorder with `0700` dir, `0600` `O_NOFOLLOW` files,
/// symlink rejection, and a `16 MB` size cap.
pub struct FlightRecorder {
    log_dir: PathBuf,
    explicit_file: Option<PathBuf>,
    max_file_bytes: u64,
    active_date: String,
    file: Option<File>,
    bytes_written: u64,
    rotated_today: u32,
    start: Instant,
    last_mono_ms: u64,
}

impl FlightRecorder {
    /// Creates a recorder targeting either a directory (`trace-YYYY-MM-DD.jsonl`) or an explicit `.jsonl` file.
    pub fn new(log_dir_or_file: impl Into<PathBuf>) -> Self {
        let path = log_dir_or_file.into();
        let (log_dir, explicit_file) = if path.extension().is_some_and(|ext| ext == "jsonl" || ext == "log") {
            let parent = path.parent().map(Path::to_path_buf).unwrap_or_else(|| PathBuf::from("."));
            (parent, Some(path))
        } else {
            (path, None)
        };
        Self {
            log_dir,
            explicit_file,
            max_file_bytes: MAX_FLIGHT_LOG_BYTES,
            active_date: String::new(),
            file: None,
            bytes_written: 0,
            rotated_today: 0,
            start: Instant::now(),
            last_mono_ms: 0,
        }
    }

    pub fn with_max_bytes(mut self, max_bytes: u64) -> Self {
        self.max_file_bytes = max_bytes.max(1);
        self
    }

    pub fn mono_ms(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }

    pub fn epoch_ms() -> u64 {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64
    }

    pub fn close_if_open(&mut self) {
        self.file = None;
        self.bytes_written = 0;
        self.active_date.clear();
        self.rotated_today = 0;
    }

    pub fn flush(&mut self) -> io::Result<()> {
        if let Some(file) = self.file.as_mut() {
            file.flush()?;
        }
        Ok(())
    }

    /// Appends a single raw JSONL/diagnostic line, rotating at `max_file_bytes`.
    pub fn record_line(&mut self, line: &str) -> io::Result<()> {
        self.record_line_at(Self::epoch_ms(), line)
    }

    pub fn record_line_at(&mut self, ts_ms: u64, line: &str) -> io::Result<()> {
        let day = date_string(ts_ms);
        if self.explicit_file.is_none() && day != self.active_date {
            self.close_if_open();
            self.active_date = day;
        } else if self.active_date.is_empty() {
            self.active_date = day;
        }

        let needed = (line.len() + 1) as u64;
        if self.file.is_none() {
            self.open_active()?;
        }
        if self.bytes_written.saturating_add(needed) > self.max_file_bytes {
            self.rotate_or_stop()?;
        }
        if let Some(file) = self.file.as_mut() {
            writeln!(file, "{line}")?;
            self.bytes_written = self.bytes_written.saturating_add(needed);
        }
        Ok(())
    }

    /// Records a structured flight-recorder event matching `windows-smartkey`'s JSONL schema.
    pub fn record_event(&mut self, event: FlightEvent<'_>) {
        let _ = self.try_record_event(event);
    }

    /// Fallible variant of [`Self::record_event`] that propagates serialization, symlink,
    /// rotation, and disk write errors, updating `last_mono_ms` only after a successful write.
    pub fn try_record_event(&mut self, event: FlightEvent<'_>) -> io::Result<()> {
        let ts_ms = Self::epoch_ms();
        let mono_ms = self.mono_ms();
        let dt_ms = if self.last_mono_ms == 0 || mono_ms < self.last_mono_ms {
            0
        } else {
            mono_ms - self.last_mono_ms
        };

        let is_bypass = event.im.eq_ignore_ascii_case("bypass");
        let mut obj = serde_json::Map::new();
        obj.insert("v".to_string(), serde_json::Value::from(1u8));
        obj.insert("ts_ms".to_string(), serde_json::Value::from(ts_ms));
        obj.insert("mono_ms".to_string(), serde_json::Value::from(mono_ms));
        obj.insert("dt_ms".to_string(), serde_json::Value::from(dt_ms));
        obj.insert("ic".to_string(), serde_json::Value::from(event.ctx_id));
        obj.insert("app".to_string(), serde_json::Value::from(event.app));
        obj.insert("fe".to_string(), serde_json::Value::from(event.frontend));
        obj.insert("im".to_string(), serde_json::Value::from(event.im));
        obj.insert("ev".to_string(), serde_json::Value::from(event.ev));
        obj.insert("out".to_string(), serde_json::Value::from(event.out));
        if let Some(c) = event.code {
            if !is_bypass {
                obj.insert("code".to_string(), serde_json::Value::from(c));
            }
        }
        if !is_bypass {
            if let Some(c) = event.ch.filter(|s| !s.is_empty()) {
                obj.insert("ch".to_string(), serde_json::Value::from(c));
            }
        }
        if let Some(d) = event.del {
            obj.insert("del".to_string(), serde_json::Value::from(d));
        }
        if !is_bypass {
            if let Some(t) = event.txt.filter(|s| !s.is_empty()) {
                obj.insert("txt".to_string(), serde_json::Value::from(t));
            }
            obj.insert("s0".to_string(), serde_json::Value::from(event.s0));
            if let Some(next_s) = event.s1.filter(|s| !s.is_empty() && *s != event.s0) {
                obj.insert("s1".to_string(), serde_json::Value::from(next_s));
            }
        } else {
            obj.insert("s0".to_string(), serde_json::Value::from("[REDACTED]"));
        }

        let line = serde_json::to_string(&serde_json::Value::Object(obj))
            .map_err(|e| io::Error::new(io::ErrorKind::InvalidData, e))?;
        self.record_line_at(ts_ms, &line)?;
        self.last_mono_ms = mono_ms;
        Ok(())
    }

    pub fn active_path(&self) -> PathBuf {
        if let Some(explicit) = &self.explicit_file {
            return explicit.clone();
        }
        self.log_dir.join(format!("trace-{}.jsonl", self.active_date))
    }

    fn open_active(&mut self) -> io::Result<()> {
        if self.log_dir.as_os_str().is_empty() || self.active_date.is_empty() {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "flight recorder path is empty",
            ));
        }
        ensure_private_dir(&self.log_dir)?;
        let path = self.active_path();
        let file = open_private_append(&path)?;
        self.bytes_written = file.metadata().map(|m| m.len()).unwrap_or(0);
        let rot_path = rotated_path_for(&path);
        self.rotated_today = u32::from(rot_path.exists());
        self.file = Some(file);
        Ok(())
    }

    fn rotate_or_stop(&mut self) -> io::Result<()> {
        let path = self.active_path();
        let rot_path = rotated_path_for(&path);
        self.file = None;
        if self.rotated_today < MAX_ROTATIONS_PER_DAY {
            reject_if_symlink(&rot_path)?;
            fs::rename(&path, &rot_path)?;
            self.rotated_today += 1;
            let file = open_private_append(&path)?;
            self.bytes_written = 0;
            self.file = Some(file);
            Ok(())
        } else {
            let file = open_private_truncate(&path)?;
            self.bytes_written = 0;
            self.file = Some(file);
            Ok(())
        }
    }
}

fn rotated_path_for(path: &Path) -> PathBuf {
    PathBuf::from(format!("{}.1", path.display()))
}

fn reject_if_symlink(path: &Path) -> io::Result<()> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.file_type().is_symlink() => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("refusing symlink log file: {}", path.display()),
        )),
        Ok(meta) if !meta.is_file() => Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("log path is not a regular file: {}", path.display()),
        )),
        Ok(_) => Ok(()),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    }
}

fn open_private_append(path: &Path) -> io::Result<File> {
    reject_if_symlink(path)?;
    let mut opts = OpenOptions::new();
    opts.create(true).append(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(unix_o_nofollow());
    }
    let file = opts.open(path)?;
    verify_owner_and_tighten_file_mode(&file)?;
    Ok(file)
}

fn open_private_truncate(path: &Path) -> io::Result<File> {
    reject_if_symlink(path)?;
    let mut opts = OpenOptions::new();
    opts.create(true).write(true).truncate(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        opts.mode(0o600).custom_flags(unix_o_nofollow());
    }
    let file = opts.open(path)?;
    verify_owner_and_tighten_file_mode(&file)?;
    Ok(file)
}

fn verify_owner_and_tighten_file_mode(file: &File) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let meta = file.metadata()?;
        let expected_uid = unsafe { libc::geteuid() };
        if meta.uid() != expected_uid {
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!(
                    "log file is owned by uid {}, expected {}",
                    meta.uid(),
                    expected_uid
                ),
            ));
        }
        let mode = meta.permissions().mode();
        if (mode & 0o077) != 0 || (mode & 0o600) != 0o600 {
            let mut perms = meta.permissions();
            perms.set_mode(0o600);
            file.set_permissions(perms)?;
        }
    }
    #[cfg(not(unix))]
    {
        let _ = file;
    }
    Ok(())
}

/// Compact single-line representation matching `adapters/windows-smartkey/src/trace.rs`.
pub fn format_snapshot_compact(
    mode: &str,
    buf: &str,
    aux: &str,
    prev: &str,
    trailing_count: u32,
) -> String {
    let mut out = match mode {
        "Idle" => "Idle".to_string(),
        "Composing" => {
            if aux.is_empty() || aux == buf {
                format!("Composing({buf})")
            } else {
                format!("Composing({buf},peak={aux})")
            }
        }
        "AfterWord" => {
            if trailing_count > 0 {
                format!("AfterWord({buf},sp={trailing_count})")
            } else {
                format!("AfterWord({buf})")
            }
        }
        "JustAutocorrected" => format!("JustAutocorrected({buf}<-{aux},tb={trailing_count})"),
        "EditingRestored" => format!("EditingRestored({buf}<-{aux})"),
        _ => format!("{mode}({buf})"),
    };
    if !prev.is_empty() {
        out.push_str(&format!("[prev={prev}]"));
    }
    out
}

/// Convenience wrapper formatting a borrowed `SessionDebugSnapshot` from `smartkey-core`.
pub fn format_session_snapshot(snap: &SessionDebugSnapshot<'_>) -> String {
    format_snapshot_compact(
        snap.mode,
        snap.active_buf,
        snap.aux_text,
        snap.prev_word,
        snap.trailing_count as u32,
    )
}

pub fn prune_log_dir_now(dir: &Path, keep_days: u32) {
    smartkey_core::EventLog::prune_old_files(dir, FlightRecorder::epoch_ms(), keep_days);
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::env;

    fn unique_temp_dir(label: &str) -> PathBuf {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos();
        env::temp_dir().join(format!("smartkey-trace-{label}-{}-{nanos}", std::process::id()))
    }

    #[cfg(unix)]
    #[test]
    fn flight_recorder_sets_0600_rotates_and_rejects_symlinks() {
        use std::os::unix::fs::{symlink, PermissionsExt};

        let dir = unique_temp_dir("rec");
        let log_file = dir.join("trace-test.jsonl");
        let mut rec = FlightRecorder::new(&log_file).with_max_bytes(40);
        rec.record_line("{\"event\":\"first_line_payload_123456\"}")
            .expect("first line");
        rec.flush().unwrap();

        let dir_mode = fs::symlink_metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(dir_mode, 0o700);
        let file_mode = fs::symlink_metadata(&log_file).unwrap().permissions().mode() & 0o777;
        assert_eq!(file_mode, 0o600);

        rec.record_line("{\"event\":\"second_line_triggers_rot\"}")
            .expect("rotate on second line");
        rec.flush().unwrap();
        assert!(rotated_path_for(&log_file).exists());

        let symlink_path = dir.join("trace-link.jsonl");
        symlink(&log_file, &symlink_path).unwrap();
        let mut bad_rec = FlightRecorder::new(&symlink_path);
        let err = bad_rec.record_line("nope").unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);

        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn formats_snapshot_compact_compatibly() {
        assert_eq!(format_snapshot_compact("Idle", "", "", "", 0), "Idle");
        assert_eq!(
            format_snapshot_compact("Composing", "teh", "teh", "hi", 0),
            "Composing(teh)[prev=hi]"
        );
        assert_eq!(
            format_snapshot_compact("JustAutocorrected", "the", "teh", "", 1),
            "JustAutocorrected(the<-teh,tb=1)"
        );
    }
}
