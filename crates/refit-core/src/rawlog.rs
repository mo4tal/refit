// SPDX-License-Identifier: GPL-3.0-or-later
// Lossless Raw Log Writer + Byte-Offset Event Index (`raw.log` + `events.jsonl` + `manifest.json`)

use crate::model::RunManifest;
use serde::{Deserialize, Serialize};
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Seek, SeekFrom, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

pub const MAX_LOG_BYTES: u64 = 128 * 1024 * 1024; // 128 MiB hard cap per run
pub const MAX_KEPT_SUCCESS_RUNS: usize = 30;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LogEvent {
    pub ts: u64,
    pub provider: String,
    pub level: String,
    pub byte_start: u64,
    pub byte_end: u64,
    pub note: String,
}

pub struct RawLogRun {
    pub run_id: String,
    pub dir: PathBuf,
    raw_file: File,
    events_file: File,
    bytes_written: u64,
    truncated: bool,
    started_at: u64,
}

fn now_epoch() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

fn open_private(path: &Path) -> io::Result<File> {
    OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)
}

impl RawLogRun {
    pub fn create(runs_root: &Path, run_id: &str) -> io::Result<Self> {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(runs_root)?;
        let dir = runs_root.join(run_id);
        fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;

        let raw_file = open_private(&dir.join("raw.log"))?;
        let events_file = open_private(&dir.join("events.jsonl"))?;

        Ok(Self {
            run_id: run_id.to_string(),
            dir,
            raw_file,
            events_file,
            bytes_written: 0,
            truncated: false,
            started_at: now_epoch(),
        })
    }

    /// Appends untouched raw bytes (preserving ANSI codes) and records a byte-offset index event.
    pub fn append_raw(&mut self, provider: &str, level: &str, note: &str, bytes: &[u8]) -> io::Result<u64> {
        let start = self.bytes_written;
        if self.bytes_written >= MAX_LOG_BYTES {
            self.truncated = true;
            return Ok(start);
        }

        let remaining = (MAX_LOG_BYTES - self.bytes_written) as usize;
        let to_write = if bytes.len() > remaining {
            self.truncated = true;
            &bytes[..remaining]
        } else {
            bytes
        };

        self.raw_file.write_all(to_write)?;
        self.bytes_written += to_write.len() as u64;

        let ev = LogEvent {
            ts: now_epoch(),
            provider: provider.to_string(),
            level: level.to_string(),
            byte_start: start,
            byte_end: self.bytes_written,
            note: note.to_string(),
        };
        let line = serde_json::to_string(&ev).map_err(io::Error::other)?;
        writeln!(self.events_file, "{line}")?;
        Ok(start)
    }

    pub fn finish(
        mut self,
        mode: &str,
        status: &str,
        updated_count: usize,
        reboot_required: bool,
        providers: Vec<String>,
    ) -> io::Result<RunManifest> {
        self.raw_file.flush()?;
        self.events_file.flush()?;

        let manifest = RunManifest {
            run_id: self.run_id.clone(),
            mode: mode.to_string(),
            started_at_epoch: self.started_at,
            finished_at_epoch: now_epoch(),
            status: status.to_string(),
            updated_count,
            reboot_required,
            providers,
            log_bytes: self.bytes_written,
            truncated: self.truncated,
            checkpoint_id: None,
            diagnostics: Vec::new(),
            self_healed_count: 0,
            boot_health_warning: None,
            pending_config_files: Vec::new(),
        };

        write_manifest(&self.dir, &manifest)?;
        Ok(manifest)
    }
}

pub fn write_manifest(run_dir: &Path, manifest: &RunManifest) -> io::Result<()> {
    let mut mf = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(run_dir.join("manifest.json"))?;
    let json = serde_json::to_string_pretty(manifest).map_err(io::Error::other)?;
    mf.write_all(json.as_bytes())?;
    mf.flush()
}

/// Reads an exact byte slice from `raw.log` in O(1) seek time (instant jump even on 50 MiB logs).
pub fn read_log_slice(run_dir: &Path, byte_start: u64, byte_end: u64) -> io::Result<String> {
    if byte_end <= byte_start {
        return Ok(String::new());
    }
    let mut f = File::open(run_dir.join("raw.log"))?;
    f.seek(SeekFrom::Start(byte_start))?;
    let len = (byte_end - byte_start).min(4 * 1024 * 1024) as usize;
    let mut buf = vec![0u8; len];
    let n = f.read(&mut buf)?;
    buf.truncate(n);
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

/// Exports a clean, optionally privacy-redacted Markdown bug report from a completed run.
pub fn export_bug_report(run_dir: &Path, redact: bool) -> io::Result<String> {
    let manifest_text = fs::read_to_string(run_dir.join("manifest.json")).unwrap_or_default();
    let raw = fs::read_to_string(run_dir.join("raw.log")).unwrap_or_default();
    let tail: String = raw.lines().rev().take(120).collect::<Vec<_>>().into_iter().rev().collect::<Vec<_>>().join("\n");

    let mut report = format!("## Refit Update Report\n\n```json\n{manifest_text}\n```\n\n### Raw Log (tail)\n\n```text\n{tail}\n```\n");
    if redact {
        if let Ok(user) = std::env::var("USER") {
            if !user.is_empty() {
                report = report.replace(&user, "<user>");
            }
        }
        if let Ok(host) = fs::read_to_string("/etc/hostname") {
            let h = host.trim();
            if !h.is_empty() {
                report = report.replace(h, "<host>");
            }
        }
    }
    Ok(report)
}

/// Rotates old successful runs beyond `MAX_KEPT_SUCCESS_RUNS`; preserves failed runs for debugging.
pub fn prune_old_runs(runs_root: &Path) -> io::Result<usize> {
    let Ok(entries) = fs::read_dir(runs_root) else {
        return Ok(0);
    };
    let mut ok_runs: Vec<(u64, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_dir() {
            continue;
        }
        let Ok(txt) = fs::read_to_string(p.join("manifest.json")) else {
            continue;
        };
        let Ok(m) = serde_json::from_str::<RunManifest>(&txt) else {
            continue;
        };
        if m.status == "success" {
            ok_runs.push((m.finished_at_epoch, p));
        }
    }
    ok_runs.sort_by(|a, b| b.0.cmp(&a.0));
    let mut removed = 0;
    for (_, dir) in ok_runs.into_iter().skip(MAX_KEPT_SUCCESS_RUNS) {
        if fs::remove_dir_all(dir).is_ok() {
            removed += 1;
        }
    }
    Ok(removed)
}
