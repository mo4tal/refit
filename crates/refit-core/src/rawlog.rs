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

static RUN_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl RawLogRun {
    pub fn create(runs_root: &Path, run_id: &str) -> io::Result<Self> {
        fs::DirBuilder::new().recursive(true).mode(0o700).create(runs_root)?;
        let mut effective_id = run_id.to_string();
        let mut dir = runs_root.join(&effective_id);
        if dir.exists() {
            let seq = RUN_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            effective_id = format!("{run_id}-{seq}");
            dir = runs_root.join(&effective_id);
        }
        fs::DirBuilder::new().recursive(true).mode(0o700).create(&dir)?;

        let raw_path = dir.join("raw.log");
        let events_path = dir.join("events.jsonl");
        let raw_file = open_private(&raw_path)?;
        let events_file = open_private(&events_path)?;
        let bytes_written = raw_file.metadata().map(|m| m.len()).unwrap_or(0);

        Ok(Self {
            run_id: effective_id,
            dir,
            raw_file,
            events_file,
            bytes_written,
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
            failed_count: 0,
            skipped_count: 0,
            failed_providers: Vec::new(),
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
    let len = (byte_end - byte_start).min(4 * 1024 * 1024);
    let mut buf = Vec::with_capacity(len as usize);
    f.take(len).read_to_end(&mut buf)?;
    Ok(String::from_utf8_lossy(&buf).into_owned())
}

fn read_tail_lines(path: &Path, max_bytes: u64, max_lines: usize) -> String {
    let Ok(mut f) = File::open(path) else {
        return String::new();
    };
    let len = f.metadata().map(|m| m.len()).unwrap_or(0);
    if len == 0 {
        return String::new();
    }
    let start = len.saturating_sub(max_bytes);
    if f.seek(SeekFrom::Start(start)).is_err() {
        return String::new();
    }
    let mut buf = Vec::new();
    if f.read_to_end(&mut buf).is_err() {
        return String::new();
    }
    let text = String::from_utf8_lossy(&buf);
    let mut lines: Vec<&str> = text.lines().collect();
    if start > 0 && !lines.is_empty() {
        // Drop potentially partial first line when seeking mid-file
        lines.remove(0);
    }
    let keep_from = lines.len().saturating_sub(max_lines);
    lines[keep_from..].join("\n")
}

fn redact_sensitive(input: &str) -> String {
    let mut out = input.to_string();
    if let Some(home) = std::env::var_os("HOME").map(|h| h.to_string_lossy().to_string())
        && !home.is_empty() && home != "/" {
            out = out.replace(&home, "/home/<user>");
        }
    if let Ok(user) = std::env::var("USER")
        && user.len() >= 3 {
            out = out.replace(&format!("/{user}/"), "/<user>/");
        }
    if let Ok(host) = fs::read_to_string("/etc/hostname") {
        let h = host.trim();
        if h.len() >= 2 {
            out = out.replace(h, "<host>");
        }
    }
    // Mask Bearer tokens and GitHub PATs / query tokens line-by-line with an advancing cursor (never loops!)
    let mut cleaned = String::with_capacity(out.len());
    for line in out.split_inclusive('\n') {
        let mut s = line.to_string();
        for prefix in ["bearer ", "ghp_", "gho_", "github_pat_", "token=", "access_token="] {
            let mut offset = 0usize;
            while offset < s.len() {
                let lower_tail = s[offset..].to_ascii_lowercase();
                let Some(rel_pos) = lower_tail.find(prefix) else {
                    break;
                };
                let start = offset + rel_pos + prefix.len();
                let end = s[start..]
                    .find(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '&' | ')' | ']' | ','))
                    .map(|e| start + e)
                    .unwrap_or(s.len());
                if end > start {
                    s.replace_range(start..end, "<redacted>");
                    offset = start + "<redacted>".len();
                } else {
                    offset = start;
                }
            }
        }
        cleaned.push_str(&s);
    }
    // Mask MAC addresses (xx:xx:xx:xx:xx:xx)
    let bytes = cleaned.as_bytes();
    if bytes.len() >= 17 {
        let mut mac_out = String::with_capacity(cleaned.len());
        let mut i = 0;
        while i < bytes.len() {
            if i + 17 <= bytes.len()
                && bytes[i + 2] == b':'
                && bytes[i + 5] == b':'
                && bytes[i + 8] == b':'
                && bytes[i + 11] == b':'
                && bytes[i + 14] == b':'
                && [0, 1, 3, 4, 6, 7, 9, 10, 12, 13, 15, 16]
                    .iter()
                    .all(|&k| bytes[i + k].is_ascii_hexdigit())
            {
                mac_out.push_str("<mac>");
                i += 17;
            } else if let Some(ch) = cleaned[i..].chars().next() {
                mac_out.push(ch);
                i += ch.len_utf8();
            } else {
                break;
            }
        }
        return mac_out;
    }
    cleaned
}

/// Exports a clean, optionally privacy-redacted Markdown bug report from a completed run.
pub fn export_bug_report(run_dir: &Path, redact: bool) -> io::Result<String> {
    let manifest_text = fs::read_to_string(run_dir.join("manifest.json")).unwrap_or_default();
    let tail = read_tail_lines(&run_dir.join("raw.log"), 64 * 1024, 120);

    let report = format!("## Refit Update Report\n\n```json\n{manifest_text}\n```\n\n### Raw Log (tail)\n\n```text\n{tail}\n```\n");
    if redact {
        Ok(redact_sensitive(&report))
    } else {
        Ok(report)
    }
}

/// Rotates old run directories beyond `MAX_KEPT_SUCCESS_RUNS` across all statuses so disk usage stays bounded.
pub fn prune_old_runs(runs_root: &Path) -> io::Result<usize> {
    let Ok(entries) = fs::read_dir(runs_root) else {
        return Ok(0);
    };
    let mut runs: Vec<(u64, PathBuf)> = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_dir() {
            continue;
        }
        let ts = fs::read_to_string(p.join("manifest.json"))
            .ok()
            .and_then(|txt| serde_json::from_str::<RunManifest>(&txt).ok())
            .map(|m| m.finished_at_epoch)
            .or_else(|| {
                p.metadata()
                    .and_then(|m| m.modified())
                    .ok()
                    .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                    .map(|d| d.as_secs())
            })
            .unwrap_or(0);
        runs.push((ts, p));
    }
    runs.sort_by_key(|a| std::cmp::Reverse(a.0));
    let mut removed = 0;
    for (_, dir) in runs.into_iter().skip(MAX_KEPT_SUCCESS_RUNS) {
        if fs::remove_dir_all(dir).is_ok() {
            removed += 1;
        }
    }
    Ok(removed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redact_sensitive_terminates_and_masks_tokens_case_insensitively() {
        let input = "Authorization: Bearer secret123\nurl=https://x?token=abc&foo=1\nghp_myPat999\naccess_token=zzz";
        let out = redact_sensitive(input);
        assert!(!out.contains("secret123"));
        assert!(!out.contains("abc"));
        assert!(!out.contains("myPat999"));
        assert!(!out.contains("zzz"));
        assert!(out.contains("Bearer <redacted>"));
        assert!(out.contains("token=<redacted>&foo=1"));
        assert!(out.contains("ghp_<redacted>"));
        assert!(out.contains("access_token=<redacted>"));
    }
}
