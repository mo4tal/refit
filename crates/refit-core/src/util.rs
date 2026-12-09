// SPDX-License-Identifier: GPL-3.0-or-later
// Shared formatting, version comparison, ANSI stripping, distro/DE detection, and terminal helpers.

use crate::preflight::find_in_path;
use std::fs;
use std::path::Path;

pub const TERMINAL_CANDIDATES: &[(&str, Option<&str>)] = &[
    ("xdg-terminal-exec", None),
    ("ptyxis", Some("--")),
    ("kgx", Some("-e")),
    ("ghostty", Some("-e")),
    ("gnome-terminal", Some("--")),
    ("alacritty", Some("-e")),
    ("kitty", Some("--")),
    ("konsole", Some("-e")),
];

/// Formats a byte count into human-readable units (`B`, `KiB`, `MiB`, `GiB`).
pub fn format_bytes(bytes: u64) -> String {
    if bytes == 0 {
        return "—".into();
    }
    const UNITS: &[&str] = &["B", "KiB", "MiB", "GiB"];
    let mut val = bytes as f64;
    let mut i = 0;
    while val >= 1024.0 && i < UNITS.len() - 1 {
        val /= 1024.0;
        i += 1;
    }
    if i == 0 || val >= 100.0 {
        format!("{val:.0} {}", UNITS[i])
    } else {
        format!("{val:.1} {}", UNITS[i])
    }
}

/// Strips ANSI CSI escape sequences and `\r` from terminal output.
pub fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for ch in chars.by_ref() {
                    if ch.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else if c != '\r' {
            out.push(c);
        }
    }
    out
}

pub fn is_opensuse_rolling() -> bool {
    fs::read_to_string("/etc/os-release")
        .map(|s| {
            let l = s.to_lowercase();
            l.contains("tumbleweed") || l.contains("slowroll")
        })
        .unwrap_or(false)
}

pub fn detect_distro_id() -> String {
    let Ok(txt) = fs::read_to_string("/etc/os-release") else {
        return "linux".into();
    };
    for line in txt.lines() {
        if let Some(val) = line.strip_prefix("ID=") {
            return val.trim_matches('"').to_lowercase();
        }
    }
    "linux".into()
}

pub fn detect_gnome_shell_major() -> String {
    find_in_path("gnome-shell")
        .and_then(|b| {
            std::process::Command::new(b)
                .arg("--version")
                .stdin(std::process::Stdio::null())
                .output()
                .ok()
        })
        .filter(|o| o.status.success())
        .and_then(|o| {
            String::from_utf8_lossy(&o.stdout)
                .split_whitespace()
                .last()
                .map(|s| s.split('.').next().unwrap_or(s).to_string())
        })
        .unwrap_or_else(|| "49".to_string())
}

/// Parses human-readable byte sizes (`131.3 MB`, `15,7 MB`, `282.8 kB`, `1.5 GiB`, `45.6M`, `200K`).
pub fn parse_human_size_bytes(raw: &str) -> u64 {
    let normalized = raw.replace('\u{00a0}', " ").replace(',', ".");
    let trimmed = normalized.trim();
    if trimmed.is_empty() {
        return 0;
    }

    // Support both space-separated (`131.3 MB`) and compact (`45.6M`) tokens
    let mut parts = trimmed.split_whitespace();
    let Some(first) = parts.next() else {
        return 0;
    };

    let (num_str, unit_str) = if let Some(u) = parts.next() {
        (first, u.to_ascii_lowercase())
    } else {
        let split_at = first
            .find(|c: char| !c.is_ascii_digit() && c != '.')
            .unwrap_or(first.len());
        (&first[..split_at], first[split_at..].to_ascii_lowercase())
    };

    let Ok(val) = num_str.parse::<f64>() else {
        return 0;
    };
    if !val.is_finite() || val < 0.0 {
        return 0;
    }
    let mult: f64 = match unit_str.as_str() {
        "" | "b" | "byte" | "bytes" => 1.0,
        "k" | "kb" => 1_000.0,
        "kib" => 1_024.0,
        "m" | "mb" => 1_000_000.0,
        "mib" => 1_048_576.0,
        "g" | "gb" => 1_000_000_000.0,
        "gib" => 1_073_741_824.0,
        "t" | "tb" => 1_000_000_000_000.0,
        "tib" => 1_099_511_627_776.0,
        _ => 1.0,
    };
    (val * mult).round() as u64
}

/// Semver/PEP440/Arch-aware version comparison delegating to `crate::version::is_newer_version`.
pub fn is_newer_version(current: &str, latest: &str) -> bool {
    crate::version::is_newer_version(current, latest)
}

/// Resolves an available terminal emulator and builds the argv to launch `tui_bin`.
pub fn resolve_terminal_argv(tui_bin: &Path) -> Option<Vec<String>> {
    for (term, flag) in TERMINAL_CANDIDATES {
        if let Some(tbin) = find_in_path(term) {
            let mut argv = vec![tbin.display().to_string()];
            if let Some(f) = flag {
                argv.push((*f).to_string());
            }
            argv.push(tui_bin.display().to_string());
            return Some(argv);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_handles_prereleases_accurately() {
        assert!(is_newer_version("1.0.0-rc.2", "1.0.0"));
        assert!(!is_newer_version("1.0.0", "1.0.0-rc.2"));
        assert!(is_newer_version("1.0.0-rc.1", "1.0.0-rc.2"));
        assert!(!is_newer_version("1.0.0-rc.2", "1.0.0-rc.1"));
        assert!(is_newer_version("1.5.25", "1.5.26"));
        assert!(!is_newer_version("1.5.26", "1.5.26"));
        assert!(is_newer_version("v2.0.6", "v2.0.7"));
    }

    #[test]
    fn format_bytes_and_strip_ansi_work() {
        assert_eq!(format_bytes(0), "—");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(1536), "1.5 KiB");
        assert_eq!(strip_ansi("\x1b[32mok\x1b[0m\r\n"), "ok\n");
    }
}
