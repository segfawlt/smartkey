use serde_json::Value;
use std::fs::{self, File};
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::thread;
use std::time::{Duration, Instant};

/// Tracks read progress across daily UTC-rotated `trace-YYYY-MM-DD.jsonl` files.
///
/// Storing `(last_file, lines_read)` prevents dropping records when a run crosses UTC midnight.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct TraceCursor {
    pub last_file: Option<String>,
    pub lines_read: usize,
}

impl TraceCursor {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn advance_to_end(&mut self, log_dir: &Path) {
        let _ = self.read_new_records(log_dir);
    }

    pub fn list_trace_files(log_dir: &Path) -> Vec<(String, PathBuf)> {
        let Ok(rd) = fs::read_dir(log_dir) else {
            return Vec::new();
        };
        let mut files: Vec<(String, PathBuf)> = rd
            .filter_map(Result::ok)
            .filter_map(|entry| {
                let name = entry.file_name().to_string_lossy().into_owned();
                if name.starts_with("trace-") && name.ends_with(".jsonl") {
                    Some((name, entry.path()))
                } else {
                    None
                }
            })
            .collect();
        files.sort_by(|a, b| a.0.cmp(&b.0));
        files
    }

    pub fn read_new_records(&mut self, log_dir: &Path) -> Vec<Value> {
        let files = Self::list_trace_files(log_dir);
        let mut out = Vec::new();

        for (name, path) in files {
            if let Some(ref prev) = self.last_file {
                if name < *prev {
                    continue;
                }
            }
            let start_line = match self.last_file.as_deref() {
                Some(prev) if prev == name => self.lines_read,
                _ => 0,
            };

            let Ok(file) = File::open(&path) else {
                continue;
            };
            let reader = BufReader::new(file);
            let mut total_seen = 0usize;
            for line_res in reader.lines() {
                let Ok(line) = line_res else {
                    break;
                };
                if total_seen >= start_line && !line.trim().is_empty() {
                    if let Ok(val) = serde_json::from_str::<Value>(&line) {
                        out.push(val);
                    }
                }
                total_seen += 1;
            }

            self.last_file = Some(name);
            self.lines_read = total_seen;
        }

        out
    }

    pub fn wait_for_record<F>(
        &mut self,
        log_dir: &Path,
        timeout: Duration,
        mut predicate: F,
    ) -> Result<Value, String>
    where
        F: FnMut(&Value) -> bool,
    {
        let deadline = Instant::now() + timeout;
        loop {
            for rec in self.read_new_records(log_dir) {
                if predicate(&rec) {
                    return Ok(rec);
                }
            }
            if Instant::now() >= deadline {
                return Err(format!(
                    "timed out waiting for matching trace record in {} after {:?}",
                    log_dir.display(),
                    timeout
                ));
            }
            thread::sleep(Duration::from_millis(5));
        }
    }
}

pub fn record_matches_ev_out(rec: &Value, ev: &str, out: &str) -> bool {
    rec.get("ev").and_then(Value::as_str) == Some(ev)
        && rec.get("out").and_then(Value::as_str) == Some(out)
}
