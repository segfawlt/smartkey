use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::{self, JoinHandle};

use super::state::{
    atomic_write_bytes, merge_learner_state_three_way, quarantine_corrupt_file, FileStamp,
    LearnerState,
};
use super::RuleStore;

#[derive(Default)]
pub(super) struct CoalescedFlushState {
    pub(super) pending_snapshot: Option<(LearnerState, LearnerState)>,
    last_merged: Option<(LearnerState, Option<FileStamp>)>,
    pub(super) dirty_gen: u64,
    pub(super) in_flight_gen: Option<u64>,
    last_written_gen: u64,
    pub(super) last_drained_gen: u64,
    pub(super) flushed_gen: u64,
    shutdown: bool,
    pub(super) last_error: Option<String>,
}

pub(super) type FlushAttemptResult = std::thread::Result<io::Result<Option<(LearnerState, Option<FileStamp>)>>>;

impl CoalescedFlushState {
    pub(super) fn finish_flush_generation(
        &mut self,
        target_gen: u64,
        failed_snapshot: Option<(LearnerState, LearnerState)>,
        result: FlushAttemptResult,
    ) {
        match result {
            Ok(Ok(Some(merged))) => {
                self.last_merged = Some(merged);
                if target_gen >= self.last_drained_gen {
                    self.last_error = None;
                }
                self.last_written_gen = self.last_written_gen.max(target_gen);
            }
            Ok(Ok(None)) => {}
            Ok(Err(e)) => {
                self.last_error = Some(e.to_string());
                if let Some((fb, fl)) = failed_snapshot {
                    if let Some((existing_base, _)) = self.pending_snapshot.as_mut() {
                        *existing_base = fb;
                    } else {
                        self.pending_snapshot = Some((fb, fl));
                    }
                }
            }
            Err(_) => {
                self.last_error = Some("flush worker panicked".to_string());
                if let Some((fb, fl)) = failed_snapshot {
                    if let Some((existing_base, _)) = self.pending_snapshot.as_mut() {
                        *existing_base = fb;
                    } else {
                        self.pending_snapshot = Some((fb, fl));
                    }
                }
            }
        }
        self.in_flight_gen = None;
        self.flushed_gen = self
            .flushed_gen
            .max(target_gen)
            .max(self.last_written_gen)
            .max(self.last_drained_gen);
    }
}

/// Non-blocking coalescing background writer for `learner_state.json`.
/// Guarantees deadlock-free lock ordering: `Mutex<CoalescedFlushState>` is NEVER held while
/// acquiring `.smartkey.lock` or performing disk I/O.
pub(super) struct FlushWorker {
    pub(super) shared: Arc<(Mutex<CoalescedFlushState>, Condvar)>,
    handle: Option<JoinHandle<()>>,
}

impl FlushWorker {
    pub(super) fn spawn(state_path: PathBuf, lock_path: Option<PathBuf>) -> io::Result<Self> {
        let shared = Arc::new((Mutex::new(CoalescedFlushState::default()), Condvar::new()));
        let worker_shared = Arc::clone(&shared);
        let handle = thread::Builder::new()
            .name("smartkey-flush".to_string())
            .spawn(move || loop {
                let (base, local, target_gen) = {
                    let (lock, cvar) = &*worker_shared;
                    let mut guard = match lock.lock() {
                        Ok(g) => g,
                        Err(poisoned) => poisoned.into_inner(),
                    };
                    while guard.pending_snapshot.is_none() && !guard.shutdown {
                        guard = match cvar.wait(guard) {
                            Ok(g) => g,
                            Err(poisoned) => poisoned.into_inner(),
                        };
                    }
                    if let Some((base, local)) = guard.pending_snapshot.take() {
                        let target_gen = guard.dirty_gen;
                        guard.in_flight_gen = Some(target_gen);
                        (base, local, target_gen)
                    } else {
                        break;
                    }
                };

                let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let _flock = match lock_path.as_deref() {
                        Some(lp) => Some(RuleStore::acquire_lock_file_at_result(lp)?),
                        None => None,
                    };
                    let skip_stale = {
                        let (lock, _) = &*worker_shared;
                        let guard = match lock.lock() {
                            Ok(g) => g,
                            Err(poisoned) => poisoned.into_inner(),
                        };
                        target_gen <= guard.last_written_gen || target_gen <= guard.last_drained_gen
                    };
                    if skip_stale {
                        return Ok(None);
                    }
                    Self::flush_one_unlocked(&state_path, &base, &local).map(Some)
                }));

                let failed_snapshot = if matches!(&result, Ok(Err(_)) | Err(_)) {
                    Some((base, local))
                } else {
                    None
                };
                let (lock, cvar) = &*worker_shared;
                let mut guard = match lock.lock() {
                    Ok(g) => g,
                    Err(poisoned) => poisoned.into_inner(),
                };
                guard.finish_flush_generation(target_gen, failed_snapshot, result);
                cvar.notify_all();
            })?;
        Ok(Self {
            shared,
            handle: Some(handle),
        })
    }

    pub(super) fn flush_one_unlocked(
        state_path: &Path,
        base: &LearnerState,
        local: &LearnerState,
    ) -> io::Result<(LearnerState, Option<FileStamp>)> {
        let disk = match fs::read(state_path) {
            Ok(raw_bytes) if !raw_bytes.iter().all(|b| b.is_ascii_whitespace()) => {
                match serde_json::from_slice::<LearnerState>(&raw_bytes) {
                    Ok(mut parsed) => {
                        parsed.migrate_legacy_unfixed_unknowns();
                        parsed.sanitize();
                        parsed
                    }
                    Err(_) => {
                        let _ = quarantine_corrupt_file(state_path, &raw_bytes, true);
                        LearnerState::default()
                    }
                }
            }
            Ok(_) => LearnerState::default(),
            Err(e) if e.kind() == io::ErrorKind::NotFound => LearnerState::default(),
            Err(e) => return Err(e),
        };
        let merged = merge_learner_state_three_way(base, local, &disk);
        let bytes = serde_json::to_vec(&merged).map_err(io::Error::other)?;
        atomic_write_bytes(state_path, &bytes)?;
        let stamp = FileStamp::of(state_path);
        Ok((merged, stamp))
    }

    pub(super) fn enqueue(&self, base: LearnerState, local: LearnerState) -> u64 {
        let (lock, cvar) = &*self.shared;
        let mut guard = match lock.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.dirty_gen = guard.dirty_gen.saturating_add(1);
        let gen = guard.dirty_gen;
        let preserved_base = guard
            .pending_snapshot
            .take()
            .map(|(old_base, _)| old_base)
            .unwrap_or(base);
        guard.pending_snapshot = Some((preserved_base, local));
        cvar.notify_all();
        gen
    }

    pub(super) fn flush_now(&self) -> io::Result<Option<(LearnerState, Option<FileStamp>)>> {
        let (lock, cvar) = &*self.shared;
        let mut guard = match lock.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        let target_gen = guard.dirty_gen;
        while guard.flushed_gen < target_gen && !guard.shutdown {
            guard = match cvar.wait(guard) {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
        }
        let merged = guard.last_merged.take();
        if let Some(err) = guard.last_error.take() {
            Err(io::Error::other(err))
        } else {
            Ok(merged)
        }
    }

    /// Drains any pending snapshot synchronously while the caller already holds `.smartkey.lock`,
    /// without blocking on `cvar.wait()` (preventing self-deadlock if the worker waits on `.smartkey.lock`).
    pub(super) fn drain_pending_unlocked(
        &self,
        state_path: &Path,
    ) -> io::Result<Option<(LearnerState, Option<FileStamp>)>> {
        let taken = {
            let (lock, _) = &*self.shared;
            let mut guard = match lock.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            guard
                .pending_snapshot
                .take()
                .map(|(base, local)| (base, local, guard.dirty_gen))
        };
        let Some((base, local, target_gen)) = taken else {
            return Ok(None);
        };
        let res = Self::flush_one_unlocked(state_path, &base, &local);
        let (lock, cvar) = &*self.shared;
        let mut guard = match lock.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        };
        guard.last_drained_gen = guard.last_drained_gen.max(target_gen);
        match &res {
            Ok(merged) => {
                guard.last_merged = Some(merged.clone());
                guard.last_error = None;
                guard.last_written_gen = guard.last_written_gen.max(target_gen);
            }
            Err(e) => {
                guard.last_error = Some(e.to_string());
            }
        }
        if guard.in_flight_gen.is_none() {
            guard.flushed_gen = guard.flushed_gen.max(target_gen);
        }
        cvar.notify_all();
        res.map(Some)
    }
}

impl Drop for FlushWorker {
    fn drop(&mut self) {
        {
            let (lock, cvar) = &*self.shared;
            let mut guard = match lock.lock() {
                Ok(g) => g,
                Err(poisoned) => poisoned.into_inner(),
            };
            guard.shutdown = true;
            cvar.notify_all();
        }
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}
