// SPDX-License-Identifier: GPL-3.0-or-later
// Universal 39-Provider Parallel Scanner + Active Desktop Themes + Hardware/Driver + Harmony Engine
// Uses a bounded work-stealing worker pool (`ionice -c 3 nice -n 19` + per-command timeouts)
// so runtime stays fast (< 1s typical) and never freezes GNOME Shell or the desktop.

use crate::assets::load_assets_config;
use crate::catalog::probe_all_providers;
use crate::hardware::scan_hardware_and_drivers;
use crate::harmony::run_system_harmony_audit;
use crate::icons::IconResolver;
use crate::model::{UpdateItem, UpdateSnapshot, Urgency};
use crate::naming::{diff_versions, resolve_display_name, NamingInput};
use crate::preflight::{find_in_path, find_user_tool, run_cmd_timeout, run_preflight};
use crate::settings::RefitSettings;
use crate::themes::scan_active_desktop_themes;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::{Read, Write};
use std::os::unix::fs::MetadataExt;
use std::os::unix::net::UnixStream;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const DEFAULT_HW_PATTERNS: &[&str] = &[
    "linux",
    "linux-cachyos*",
    "linux-zen*",
    "linux-lts*",
    "linux-hardened*",
    "linux-image-*",
    "kernel-core",
    "kernel-default",
    "kernel-longterm",
    "amd-ucode",
    "intel-ucode",
    "linux-firmware*",
    "sof-firmware",
    "nvidia*",
    "mesa*",
    "vulkan-*",
];

pub fn glob_match(text: &str, pat: &str) -> bool {
    let t = text.to_lowercase();
    let p = pat.to_lowercase();
    let parts: Vec<&str> = p.split('*').collect();
    if parts.len() == 1 {
        return t == p;
    }
    let mut pos = 0;
    for (idx, part) in parts.iter().enumerate() {
        if part.is_empty() {
            continue;
        }
        if idx == 0 {
            if !t.starts_with(part) {
                return false;
            }
            pos = part.len();
        } else if idx == parts.len() - 1 {
            return t[pos..].ends_with(part);
        } else if let Some(found) = t[pos..].find(part) {
            pos += found + part.len();
        } else {
            return false;
        }
    }
    true
}

pub fn classify_urgency(provider: &str, raw_name: &str, advisories: &[String]) -> Urgency {
    if provider == "fwupd" {
        return Urgency::CriticalHardware;
    }
    let lower = raw_name.to_lowercase();
    for pat in DEFAULT_HW_PATTERNS {
        if glob_match(&lower, pat) {
            if lower == "linux"
                || lower.starts_with("linux-cachyos")
                || lower.starts_with("linux-zen")
                || lower.starts_with("linux-lts")
                || lower.starts_with("linux-hardened")
                || lower.starts_with("linux-image-")
                || lower.starts_with("kernel-")
            {
                return Urgency::CriticalKernel;
            }
            return Urgency::CriticalHardware;
        }
    }
    if !advisories.is_empty() {
        return Urgency::SecurityHigh;
    }
    Urgency::Standard
}

fn read_pacman_ignores() -> HashSet<String> {
    let mut set = HashSet::new();
    let Ok(txt) = fs::read_to_string("/etc/pacman.conf") else {
        return set;
    };
    for line in txt.lines() {
        let l = line.trim();
        if l.starts_with('#') {
            continue;
        }
        if let Some(rest) = l.strip_prefix("IgnorePkg") {
            if let Some((_, val)) = rest.split_once('=') {
                for pkg in val.split_whitespace() {
                    set.insert(pkg.to_string());
                }
            }
        }
    }
    set
}

fn is_opensuse_rolling() -> bool {
    let Ok(txt) = fs::read_to_string("/etc/os-release") else {
        return false;
    };
    let l = txt.to_lowercase();
    l.contains("tumbleweed") || l.contains("slowroll")
}

fn run_low_prio_bounded(program: &Path, args: &[&str], cwd: Option<&Path>, timeout_secs: u64) -> std::io::Result<std::process::Output> {
    let p_str = program.display().to_string();
    if let Some(ionice) = find_in_path("ionice") {
        let mut full_args: Vec<&str> = vec!["-c", "3"];
        let nice_path = find_in_path("nice").map(|n| n.display().to_string());
        if let Some(ref np) = nice_path {
            full_args.extend_from_slice(&[np.as_str(), "-n", "19", p_str.as_str()]);
            full_args.extend_from_slice(args);
            return run_cmd_timeout(&ionice, &full_args, cwd, Duration::from_secs(timeout_secs));
        }
        full_args.push(p_str.as_str());
        full_args.extend_from_slice(args);
        return run_cmd_timeout(&ionice, &full_args, cwd, Duration::from_secs(timeout_secs));
    }
    run_cmd_timeout(program, args, cwd, Duration::from_secs(timeout_secs))
}

#[derive(Debug, Clone)]
pub struct RawCandidate {
    pub provider: String,
    pub category: String,
    pub sub_group: Option<String>,
    pub raw_name: String,
    pub summary: String,
    pub current_version: String,
    pub new_version: String,
    pub download_bytes: u64,
    pub selectable: bool,
    pub advisories: Vec<String>,
}

// ---------------------------------------------------------------------------
// Pure, Unit-Tested Parsers across OS & Developer Ecosystems
// ---------------------------------------------------------------------------

pub fn parse_pacman_like(stdout: &str, provider: &str) -> Vec<RawCandidate> {
    let mut out = Vec::new();
    for line in stdout.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 4 && parts[2] == "->" {
            out.push(RawCandidate {
                provider: provider.to_string(),
                category: "system".to_string(),
                sub_group: None,
                raw_name: parts[0].to_string(),
                summary: String::new(),
                current_version: parts[1].to_string(),
                new_version: parts[3].to_string(),
                download_bytes: 0,
                selectable: provider != "pacman",
                advisories: Vec::new(),
            });
        }
    }
    out
}

pub fn parse_apt_upgradable(stdout: &str) -> Vec<RawCandidate> {
    let mut out = Vec::new();
    for raw in stdout.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("Listing") {
            continue;
        }
        let Some((pkg_repo, rest)) = line.split_once(' ') else {
            continue;
        };
        let Some((pkg, _repo)) = pkg_repo.split_once('/') else {
            continue;
        };
        let mut fields = rest.split_whitespace();
        let Some(new_ver) = fields.next() else {
            continue;
        };
        let cur_ver = rest
            .split_once("[upgradable from:")
            .and_then(|(_, r)| r.split_once(']'))
            .map(|(v, _)| v.trim())
            .unwrap_or("");
        if cur_ver.is_empty() {
            continue;
        }
        out.push(RawCandidate {
            provider: "apt".into(),
            category: "system".into(),
            sub_group: None,
            raw_name: pkg.to_string(),
            summary: String::new(),
            current_version: cur_ver.to_string(),
            new_version: new_ver.to_string(),
            download_bytes: 0,
            selectable: true,
            advisories: Vec::new(),
        });
    }
    out
}

pub fn parse_dnf4_check_upgrade(stdout: &str) -> Vec<RawCandidate> {
    let mut out = Vec::new();
    for raw in stdout.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("Last metadata") || line.starts_with("Obsoleting") {
            continue;
        }
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() != 3 {
            continue;
        }
        let Some((pkg, arch)) = cols[0].rsplit_once('.') else {
            continue;
        };
        if !matches!(arch, "x86_64" | "aarch64" | "noarch" | "i686") {
            continue;
        }
        out.push(RawCandidate {
            provider: "dnf".into(),
            category: "system".into(),
            sub_group: None,
            raw_name: pkg.to_string(),
            summary: String::new(),
            current_version: String::new(),
            new_version: cols[1].to_string(),
            download_bytes: 0,
            selectable: true,
            advisories: Vec::new(),
        });
    }
    out
}

pub fn parse_zypper_xml(stdout: &str) -> Vec<RawCandidate> {
    let mut out = Vec::new();
    let extract_attr = |tag: &str, key: &str| -> Option<String> {
        let needle = format!("{key}=\"");
        let start = tag.find(&needle)? + needle.len();
        let end = tag[start..].find('"')? + start;
        Some(tag[start..end].to_string())
    };
    for line in stdout.lines() {
        let trimmed = line.trim();
        if !trimmed.starts_with("<update ") {
            continue;
        }
        let Some(name) = extract_attr(trimmed, "name") else {
            continue;
        };
        let Some(new_ver) = extract_attr(trimmed, "edition") else {
            continue;
        };
        let cur_ver = extract_attr(trimmed, "edition-old").unwrap_or_default();
        out.push(RawCandidate {
            provider: "zypper".into(),
            category: "system".into(),
            sub_group: None,
            raw_name: name,
            summary: extract_attr(trimmed, "summary").unwrap_or_default(),
            current_version: cur_ver,
            new_version: new_ver,
            download_bytes: 0,
            selectable: false,
            advisories: Vec::new(),
        });
    }
    out
}

pub fn parse_xbps_updates(stdout: &str) -> Vec<RawCandidate> {
    let mut out = Vec::new();
    for raw in stdout.lines() {
        let cols: Vec<&str> = raw.split_whitespace().collect();
        if cols.len() >= 2 && cols[1] == "update" {
            if let Some((pkg, ver)) = cols[0].rsplit_once('-') {
                out.push(RawCandidate {
                    provider: "xbps".into(),
                    category: "system".into(),
                    sub_group: None,
                    raw_name: pkg.to_string(),
                    summary: String::new(),
                    current_version: String::new(),
                    new_version: ver.to_string(),
                    download_bytes: 0,
                    selectable: false,
                    advisories: Vec::new(),
                });
            }
        }
    }
    out
}

pub fn parse_apk_updates(stdout: &str) -> Vec<RawCandidate> {
    let mut out = Vec::new();
    for raw in stdout.lines() {
        let Some((left, right)) = raw.trim().split_once("[upgradable from:") else {
            continue;
        };
        let first_tok = left.split_whitespace().next().unwrap_or("");
        let old_tok = right.trim_end_matches(']').trim();
        let split_apk_pkg = |tok: &str| -> Option<(String, String)> {
            let bytes = tok.as_bytes();
            for i in 1..bytes.len().saturating_sub(1) {
                if bytes[i] == b'-' && bytes[i + 1].is_ascii_digit() {
                    return Some((tok[..i].to_string(), tok[i + 1..].to_string()));
                }
            }
            None
        };
        if let (Some((name, new_v)), Some((_, old_v))) = (split_apk_pkg(first_tok), split_apk_pkg(old_tok)) {
            out.push(RawCandidate {
                provider: "apk".into(),
                category: "system".into(),
                sub_group: None,
                raw_name: name,
                summary: String::new(),
                current_version: old_v,
                new_version: new_v,
                download_bytes: 0,
                selectable: false,
                advisories: Vec::new(),
            });
        }
    }
    out
}

pub fn parse_flatpak_updates(stdout: &str) -> Vec<RawCandidate> {
    let mut out = Vec::new();
    for line in stdout.lines() {
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.is_empty() || cols[0].trim().is_empty() {
            continue;
        }
        out.push(RawCandidate {
            provider: "flatpak".to_string(),
            category: "application".to_string(),
            sub_group: None,
            raw_name: cols[0].trim().to_string(),
            summary: String::new(),
            current_version: cols.get(2).copied().unwrap_or("installed").to_string(),
            new_version: cols.get(1).copied().unwrap_or("latest").to_string(),
            download_bytes: 0,
            selectable: true,
            advisories: Vec::new(),
        });
    }
    out
}

pub fn is_os_managed_node_pkg(pkg_name: &str, location_hint: Option<&str>) -> bool {
    if let Some(loc) = location_hint {
        if loc.starts_with("/usr/lib/") || loc.starts_with("/lib/") {
            return true;
        }
    }
    let sys_pkg_dir = Path::new("/usr/lib/node_modules").join(pkg_name);
    if sys_pkg_dir.exists() {
        let current_uid = unsafe { libc::geteuid() };
        if current_uid != 0 {
            if let Ok(meta) = fs::metadata(&sys_pkg_dir) {
                if meta.uid() == 0 {
                    return true;
                }
            }
        }
    }
    false
}

pub fn parse_node_outdated_json(stdout: &str, provider: &str) -> Vec<RawCandidate> {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(stdout) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if let Some(arr) = val.as_array() {
        for p in arr {
            let Some(name) = p.get("name").and_then(|v| v.as_str()) else {
                continue;
            };
            let Some(new_ver) = p.get("latest").or_else(|| p.get("wanted")).and_then(|v| v.as_str()) else {
                continue;
            };
            let cur_ver = p.get("current").and_then(|v| v.as_str()).unwrap_or("");
            if cur_ver == new_ver {
                continue;
            }
            out.push(RawCandidate {
                provider: provider.to_string(),
                category: "developer".to_string(),
                sub_group: Some("node".to_string()),
                raw_name: name.to_string(),
                summary: String::new(),
                current_version: cur_ver.to_string(),
                new_version: new_ver.to_string(),
                download_bytes: 0,
                selectable: true,
                advisories: Vec::new(),
            });
        }
        return out;
    }

    let Some(obj) = val.as_object() else {
        return Vec::new();
    };
    if obj.get("error").is_some_and(|e| e.is_object()) {
        return Vec::new();
    }
    for (name, info) in obj {
        let latest = info.get("latest").or_else(|| info.get("wanted")).and_then(|v| v.as_str());
        let Some(new_ver) = latest else {
            continue;
        };
        let cur_ver = info.get("current").and_then(|v| v.as_str()).unwrap_or("");
        if cur_ver == new_ver {
            continue;
        }
        let loc = info.get("location").and_then(|v| v.as_str());
        if provider == "npm" && is_os_managed_node_pkg(name, loc) {
            continue;
        }
        out.push(RawCandidate {
            provider: provider.to_string(),
            category: "developer".to_string(),
            sub_group: Some("node".to_string()),
            raw_name: name.clone(),
            summary: String::new(),
            current_version: cur_ver.to_string(),
            new_version: new_ver.to_string(),
            download_bytes: 0,
            selectable: true,
            advisories: Vec::new(),
        });
    }
    out
}

fn strip_ansi(input: &str) -> String {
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
        } else {
            out.push(c);
        }
    }
    out
}

pub fn parse_bun_outdated_table(stdout: &str) -> Vec<RawCandidate> {
    let clean = strip_ansi(stdout);
    let mut out = Vec::new();
    for line in clean.lines() {
        let t = line.trim();
        if !(t.starts_with('|') || t.starts_with('│')) {
            continue;
        }
        let cols: Vec<&str> = t
            .split(['|', '│'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .collect();
        if cols.len() < 4 {
            continue;
        }
        let pkg = cols[0].trim_end_matches(" (dev)").trim();
        let cur = cols[1];
        let latest = cols[3];
        if pkg.eq_ignore_ascii_case("package")
            || pkg.chars().all(|c| c == '-' || c == '─')
            || cur.is_empty()
            || latest.is_empty()
            || cur == latest
        {
            continue;
        }
        if !cur.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            continue;
        }
        out.push(RawCandidate {
            provider: "bun".into(),
            category: "developer".into(),
            sub_group: Some("bun".into()),
            raw_name: pkg.to_string(),
            summary: "Bun global CLI paketi".into(),
            current_version: cur.to_string(),
            new_version: latest.to_string(),
            download_bytes: 0,
            selectable: true,
            advisories: Vec::new(),
        });
    }
    out
}

pub fn parse_cargo_crates2_json(json_text: &str) -> Vec<(String, String)> {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(json_text) else {
        return Vec::new();
    };
    let Some(installs) = val.get("installs").and_then(|v| v.as_object()) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for key in installs.keys() {
        if !key.contains("(registry+") {
            continue;
        }
        let mut parts = key.split_whitespace();
        if let (Some(name), Some(ver)) = (parts.next(), parts.next()) {
            out.push((name.to_string(), ver.to_string()));
        }
    }
    out
}

pub fn parse_cargo_search_version(stdout: &str, expected_crate: &str) -> Option<String> {
    for line in stdout.lines() {
        let (left, _) = line.split_once('#').unwrap_or((line, ""));
        let (name, ver_part) = left.split_once('=')?;
        if name.trim() == expected_crate {
            let v = ver_part.trim().trim_matches('"').trim();
            if !v.is_empty() {
                return Some(v.to_string());
            }
        }
    }
    None
}

pub fn parse_brew_outdated_json(stdout: &str) -> Vec<RawCandidate> {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(stdout) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if let Some(arr) = val.get("formulae").and_then(|v| v.as_array()) {
        for f in arr {
            let Some(name) = f.get("name").and_then(|v| v.as_str()) else {
                continue;
            };
            let cur = f
                .get("installed_versions")
                .and_then(|v| v.as_array())
                .and_then(|a| a.first())
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let new_v = f.get("current_version").and_then(|v| v.as_str()).unwrap_or("");
            if !new_v.is_empty() && cur != new_v {
                out.push(RawCandidate {
                    provider: "brew".into(),
                    category: "developer".into(),
                    sub_group: Some("brew".into()),
                    raw_name: name.into(),
                    summary: "Homebrew paketi".into(),
                    current_version: cur.into(),
                    new_version: new_v.into(),
                    download_bytes: 0,
                    selectable: true,
                    advisories: Vec::new(),
                });
            }
        }
    }
    out
}

pub fn parse_mise_outdated_json(stdout: &str) -> Vec<RawCandidate> {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(stdout) else {
        return Vec::new();
    };
    let Some(obj) = val.as_object() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (name, info) in obj {
        let Some(latest) = info.get("latest").and_then(|v| v.as_str()) else {
            continue;
        };
        let cur = info.get("current").and_then(|v| v.as_str()).unwrap_or("");
        if cur != latest {
            out.push(RawCandidate {
                provider: "mise".into(),
                category: "developer".into(),
                sub_group: Some("mise".into()),
                raw_name: name.clone(),
                summary: "mise çalışma zamanı aracı".into(),
                current_version: cur.into(),
                new_version: latest.into(),
                download_bytes: 0,
                selectable: true,
                advisories: Vec::new(),
            });
        }
    }
    out
}

pub fn parse_composer_outdated_json(stdout: &str) -> Vec<RawCandidate> {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(stdout) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if let Some(arr) = val.get("installed").and_then(|v| v.as_array()) {
        for p in arr {
            let Some(name) = p.get("name").and_then(|v| v.as_str()) else {
                continue;
            };
            let cur = p.get("version").and_then(|v| v.as_str()).unwrap_or("");
            let latest = p.get("latest").and_then(|v| v.as_str()).unwrap_or("");
            if !latest.is_empty() && cur != latest {
                out.push(RawCandidate {
                    provider: "composer".into(),
                    category: "developer".into(),
                    sub_group: Some("php".into()),
                    raw_name: name.into(),
                    summary: "Composer global PHP aracı".into(),
                    current_version: cur.into(),
                    new_version: latest.into(),
                    download_bytes: 0,
                    selectable: true,
                    advisories: Vec::new(),
                });
            }
        }
    }
    out
}

pub fn parse_gem_outdated(stdout: &str) -> Vec<RawCandidate> {
    // e.g. `rubocop (1.68.0 < 1.69.1)`
    let mut out = Vec::new();
    for line in stdout.lines() {
        let Some((name, rest)) = line.trim().split_once(" (") else {
            continue;
        };
        let Some((cur, r2)) = rest.split_once(" < ") else {
            continue;
        };
        let latest = r2.trim_end_matches(')').trim();
        let pkg = name.trim();
        if Path::new("/usr/lib/ruby/gems").exists() && pkg == "bundler" {
            continue;
        }
        out.push(RawCandidate {
            provider: "gem".into(),
            category: "developer".into(),
            sub_group: Some("ruby".into()),
            raw_name: pkg.to_string(),
            summary: "RubyGems paketi".into(),
            current_version: cur.trim().to_string(),
            new_version: latest.to_string(),
            download_bytes: 0,
            selectable: true,
            advisories: Vec::new(),
        });
    }
    out
}

fn query_snapd_socket() -> Vec<RawCandidate> {
    if !Path::new("/run/snapd.socket").exists() {
        return Vec::new();
    }
    let Ok(mut stream) = UnixStream::connect("/run/snapd.socket") else {
        return Vec::new();
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(4)));
    let _ = stream.write_all(b"GET /v2/find?select=refresh HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n");
    let mut raw = String::new();
    let _ = stream.read_to_string(&mut raw);
    let Some((_, body)) = raw.split_once("\r\n\r\n") else {
        return Vec::new();
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(body) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    if let Some(arr) = val.get("result").and_then(|r| r.as_array()) {
        for s in arr {
            let Some(name) = s.get("name").and_then(|v| v.as_str()) else {
                continue;
            };
            out.push(RawCandidate {
                provider: "snap".to_string(),
                category: "application".to_string(),
                sub_group: None,
                raw_name: name.to_string(),
                summary: s.get("summary").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                current_version: s.get("installed_version").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                new_version: s.get("version").and_then(|v| v.as_str()).unwrap_or("").to_string(),
                download_bytes: s.get("download-size").and_then(|v| v.as_u64()).unwrap_or(0),
                selectable: true,
                advisories: Vec::new(),
            });
        }
    }
    out
}

fn scan_bun_global(bun_bin: &Path) -> Vec<RawCandidate> {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return Vec::new();
    };
    let global_dir = home.join(".bun/install/global");
    let pkg_json = global_dir.join("package.json");
    let Ok(txt) = fs::read_to_string(&pkg_json) else {
        return Vec::new();
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&txt) else {
        return Vec::new();
    };
    if val.get("dependencies").and_then(|d| d.as_object()).is_none_or(|d| d.is_empty()) {
        return Vec::new();
    }

    if let Ok(out) = run_low_prio_bounded(bun_bin, &["outdated", "--no-progress"], Some(&global_dir), 8) {
        let parsed = parse_bun_outdated_table(&String::from_utf8_lossy(&out.stdout));
        if !parsed.is_empty() {
            return parsed;
        }
    }
    Vec::new()
}

fn scan_cargo_global(cargo_bin: &Path) -> Vec<RawCandidate> {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return Vec::new();
    };
    let crates2 = home.join(".cargo/.crates2.json");
    let Ok(txt) = fs::read_to_string(&crates2) else {
        return Vec::new();
    };
    let installed = parse_cargo_crates2_json(&txt);
    let mut out = Vec::new();
    for (crate_name, cur_ver) in installed.into_iter().take(20) {
        if let Ok(res) = run_low_prio_bounded(cargo_bin, &["search", &crate_name, "--limit", "1"], None, 6) {
            if res.status.success() {
                if let Some(latest) = parse_cargo_search_version(&String::from_utf8_lossy(&res.stdout), &crate_name) {
                    if latest != cur_ver {
                        out.push(RawCandidate {
                            provider: "cargo".into(),
                            category: "developer".into(),
                            sub_group: Some("rust".into()),
                            raw_name: crate_name,
                            summary: "Cargo global Rust ikilisi".into(),
                            current_version: cur_ver,
                            new_version: latest,
                            download_bytes: 0,
                            selectable: true,
                            advisories: Vec::new(),
                        });
                    }
                }
            }
        }
    }
    out
}

fn assets_config_default_path() -> PathBuf {
    let base = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")))
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join("refit").join("assets.json")
}

/// Runs a full parallel read-only scan using the user's saved `RefitSettings` (`~/.config/refit/settings.json`).
pub fn scan_all(user_overrides: &HashMap<String, String>) -> UpdateSnapshot {
    let settings = RefitSettings::load();
    scan_all_with_settings(user_overrides, &settings)
}

/// Runs a bounded-concurrency, idle-priority scan across all enabled & detected providers (39 supported),
/// plus active desktop icon/cursor/theme/font updates, wired/wireless/Bluetooth hardware & drivers, and System Harmony.
pub fn scan_all_with_settings(user_overrides: &HashMap<String, String>, settings: &RefitSettings) -> UpdateSnapshot {
    let t0 = Instant::now();
    let preflight = run_preflight();
    let icon_resolver = IconResolver::build();
    let ignored_pacman = read_pacman_ignores();
    let provider_catalog = probe_all_providers(settings);

    let detected_providers: Vec<String> = provider_catalog
        .iter()
        .filter(|p| p.detected && p.enabled)
        .map(|p| p.id.clone())
        .collect();

    type TaskFn = Box<dyn FnOnce() -> Result<Vec<RawCandidate>, String> + Send>;
    let mut tasks: VecDeque<TaskFn> = VecDeque::new();

    let is_active = |id: &str| provider_catalog.iter().any(|p| p.id == id && p.detected && p.enabled);

    // 1. Primary OS Provider (strictly deduplicated across all 15 OS managers)
    if is_active("pacman") {
        if let Some(bin) = find_in_path("checkupdates") {
            tasks.push_back(Box::new(move || match run_low_prio_bounded(&bin, &[], None, 25) {
                Ok(out) if out.status.code() == Some(0) || out.status.code() == Some(2) => {
                    Ok(parse_pacman_like(&String::from_utf8_lossy(&out.stdout), "pacman"))
                }
                Ok(out) => {
                    if let Some(pac) = find_in_path("pacman") {
                        if let Ok(fb) = run_low_prio_bounded(&pac, &["-Qu"], None, 8) {
                            return Ok(parse_pacman_like(&String::from_utf8_lossy(&fb.stdout), "pacman"));
                        }
                    }
                    Err(format!("pacman: {}", String::from_utf8_lossy(&out.stderr).trim()))
                }
                Err(e) => Err(format!("pacman: {e}")),
            }));
        } else if let Some(pac) = find_in_path("pacman") {
            tasks.push_back(Box::new(move || {
                let out = run_low_prio_bounded(&pac, &["-Qu"], None, 10).map_err(|e| format!("pacman: {e}"))?;
                Ok(parse_pacman_like(&String::from_utf8_lossy(&out.stdout), "pacman"))
            }));
        }
    } else if is_active("rpm-ostree") {
        if let Some(bin) = find_in_path("rpm-ostree") {
            tasks.push_back(Box::new(move || {
                let out = run_low_prio_bounded(&bin, &["upgrade", "--check"], None, 25).map_err(|e| e.to_string())?;
                if String::from_utf8_lossy(&out.stdout).contains("AvailableUpdate") {
                    Ok(vec![RawCandidate {
                        provider: "rpm-ostree".into(),
                        category: "system".into(),
                        sub_group: None,
                        raw_name: "ostree-system-image".into(),
                        summary: "Atomik işletim sistemi imajı güncellemesi".into(),
                        current_version: "current".into(),
                        new_version: "available".into(),
                        download_bytes: 0,
                        selectable: false,
                        advisories: Vec::new(),
                    }])
                } else {
                    Ok(Vec::new())
                }
            }));
        }
    } else if is_active("bootc") {
        if let Some(bin) = find_in_path("bootc") {
            tasks.push_back(Box::new(move || {
                let out = run_low_prio_bounded(&bin, &["upgrade", "--check"], None, 20).map_err(|e| e.to_string())?;
                let s = String::from_utf8_lossy(&out.stdout);
                if s.contains("Update available") || s.contains("Queued") {
                    Ok(vec![RawCandidate {
                        provider: "bootc".into(),
                        category: "system".into(),
                        sub_group: None,
                        raw_name: "bootc-container-image".into(),
                        summary: "OCI işletim sistemi konteyneri güncellemesi".into(),
                        current_version: "current".into(),
                        new_version: "available".into(),
                        download_bytes: 0,
                        selectable: false,
                        advisories: Vec::new(),
                    }])
                } else {
                    Ok(Vec::new())
                }
            }));
        }
    } else if is_active("dnf5") {
        if let Some(bin) = find_in_path("dnf5") {
            tasks.push_back(Box::new(move || {
                let out = run_low_prio_bounded(&bin, &["check-upgrade", "--json"], None, 25).map_err(|e| e.to_string())?;
                let mut list = Vec::new();
                if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&out.stdout) {
                    if let Some(arr) = val.as_array() {
                        for p in arr {
                            if let Some(name) = p.get("name").and_then(|v| v.as_str()) {
                                list.push(RawCandidate {
                                    provider: "dnf5".into(),
                                    category: "system".into(),
                                    sub_group: None,
                                    raw_name: name.into(),
                                    summary: String::new(),
                                    current_version: p.get("installed_version").and_then(|v| v.as_str()).unwrap_or("").into(),
                                    new_version: p.get("evr").and_then(|v| v.as_str()).unwrap_or("").into(),
                                    download_bytes: 0,
                                    selectable: true,
                                    advisories: Vec::new(),
                                });
                            }
                        }
                    }
                }
                Ok(list)
            }));
        }
    } else if is_active("dnf") {
        if let Some(bin) = find_in_path("dnf") {
            tasks.push_back(Box::new(move || {
                let out = run_low_prio_bounded(&bin, &["-q", "check-upgrade"], None, 25).map_err(|e| e.to_string())?;
                Ok(parse_dnf4_check_upgrade(&String::from_utf8_lossy(&out.stdout)))
            }));
        }
    } else if is_active("apt") {
        if let Some(bin) = find_in_path("apt") {
            tasks.push_back(Box::new(move || {
                let out = run_low_prio_bounded(&bin, &["list", "--upgradable"], None, 20).map_err(|e| e.to_string())?;
                Ok(parse_apt_upgradable(&String::from_utf8_lossy(&out.stdout)))
            }));
        }
    } else if is_active("zypper") {
        if let Some(bin) = find_in_path("zypper") {
            let rolling = is_opensuse_rolling();
            tasks.push_back(Box::new(move || {
                let args: &[&str] = if rolling {
                    &["--non-interactive", "--xmlout", "dup", "--dry-run"]
                } else {
                    &["--non-interactive", "--xmlout", "list-updates"]
                };
                let out = run_low_prio_bounded(&bin, args, None, 25).map_err(|e| e.to_string())?;
                Ok(parse_zypper_xml(&String::from_utf8_lossy(&out.stdout)))
            }));
        }
    } else if is_active("xbps") {
        if let Some(bin) = find_in_path("xbps-install") {
            tasks.push_back(Box::new(move || {
                let out = run_low_prio_bounded(&bin, &["-Mun"], None, 20).map_err(|e| e.to_string())?;
                Ok(parse_xbps_updates(&String::from_utf8_lossy(&out.stdout)))
            }));
        }
    } else if is_active("apk") {
        if let Some(bin) = find_user_tool("apk") {
            tasks.push_back(Box::new(move || {
                let out = run_low_prio_bounded(&bin, &["list", "-u"], None, 15).map_err(|e| e.to_string())?;
                Ok(parse_apk_updates(&String::from_utf8_lossy(&out.stdout)))
            }));
        }
    } else if is_active("eopkg") {
        if let Some(bin) = find_in_path("eopkg") {
            tasks.push_back(Box::new(move || {
                let out = run_low_prio_bounded(&bin, &["lu", "-N"], None, 20).map_err(|e| e.to_string())?;
                let mut list = Vec::new();
                for line in String::from_utf8_lossy(&out.stdout).lines() {
                    if let Some((pkg, rest)) = line.split_once(" - ") {
                        list.push(RawCandidate {
                            provider: "eopkg".into(),
                            category: "system".into(),
                            sub_group: None,
                            raw_name: pkg.trim().into(),
                            summary: rest.trim().into(),
                            current_version: "installed".into(),
                            new_version: "available".into(),
                            download_bytes: 0,
                            selectable: false,
                            advisories: Vec::new(),
                        });
                    }
                }
                Ok(list)
            }));
        }
    }

    // 2. AUR (deduplicated: first enabled of paru / yay / pikaur)
    for aur_name in ["paru", "yay", "pikaur"] {
        if is_active(aur_name) {
            if let Some(bin) = find_in_path(aur_name) {
                tasks.push_back(Box::new(move || {
                    let out = run_low_prio_bounded(&bin, &["-Qua"], None, 18).map_err(|e| e.to_string())?;
                    Ok(parse_pacman_like(&String::from_utf8_lossy(&out.stdout), aur_name))
                }));
                break;
            }
        }
    }

    // 3. Universal Apps & Firmware (flatpak, snap, fwupd, brew)
    if is_active("flatpak") {
        if let Some(bin) = find_in_path("flatpak") {
            tasks.push_back(Box::new(move || {
                let out = run_low_prio_bounded(
                    &bin,
                    &["remote-ls", "--updates", "--columns=application,version,branch,installation"],
                    None,
                    18,
                )
                .map_err(|e| e.to_string())?;
                Ok(parse_flatpak_updates(&String::from_utf8_lossy(&out.stdout)))
            }));
        }
    }
    if is_active("snap") {
        tasks.push_back(Box::new(|| Ok(query_snapd_socket())));
    }
    if is_active("fwupd") {
        if let Some(bin) = find_in_path("fwupdmgr") {
            tasks.push_back(Box::new(move || {
                let out = run_low_prio_bounded(&bin, &["get-updates", "--json"], None, 10).map_err(|e| e.to_string())?;
                let mut list = Vec::new();
                if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&out.stdout) {
                    if let Some(devs) = val.get("Devices").and_then(|d| d.as_array()) {
                        for dev in devs {
                            let name = dev.get("Name").and_then(|v| v.as_str()).unwrap_or("Firmware");
                            let cur = dev.get("Version").and_then(|v| v.as_str()).unwrap_or("");
                            if let Some(rel) = dev.get("Releases").and_then(|r| r.as_array()).and_then(|a| a.first()) {
                                list.push(RawCandidate {
                                    provider: "fwupd".into(),
                                    category: "firmware".into(),
                                    sub_group: None,
                                    raw_name: name.into(),
                                    summary: rel.get("Summary").and_then(|v| v.as_str()).unwrap_or("Hardware firmware").into(),
                                    current_version: cur.into(),
                                    new_version: rel.get("Version").and_then(|v| v.as_str()).unwrap_or("").into(),
                                    download_bytes: rel.get("Size").and_then(|v| v.as_u64()).unwrap_or(0),
                                    selectable: true,
                                    advisories: Vec::new(),
                                });
                            }
                        }
                    }
                }
                Ok(list)
            }));
        }
    }

    // 4. Runtimes & Developer Toolchains
    if is_active("bun") {
        if let Some(bin) = find_user_tool("bun") {
            tasks.push_back(Box::new(move || Ok(scan_bun_global(&bin))));
        }
    }
    if is_active("npm") {
        if let Some(bin) = find_user_tool("npm") {
            tasks.push_back(Box::new(move || {
                let out = run_low_prio_bounded(&bin, &["-g", "outdated", "--json", "--long"], None, 10).map_err(|e| e.to_string())?;
                Ok(parse_node_outdated_json(&String::from_utf8_lossy(&out.stdout), "npm"))
            }));
        }
    }
    if is_active("pnpm") {
        if let Some(bin) = find_user_tool("pnpm") {
            tasks.push_back(Box::new(move || {
                let out = run_low_prio_bounded(&bin, &["-g", "outdated", "--json"], None, 10).map_err(|e| e.to_string())?;
                Ok(parse_node_outdated_json(&String::from_utf8_lossy(&out.stdout), "pnpm"))
            }));
        }
    }
    if is_active("cargo") {
        if let Some(bin) = find_user_tool("cargo") {
            tasks.push_back(Box::new(move || Ok(scan_cargo_global(&bin))));
        }
    }
    if is_active("rustup") {
        if let Some(bin) = find_user_tool("rustup") {
            tasks.push_back(Box::new(move || {
                let out = run_low_prio_bounded(&bin, &["check"], None, 12).map_err(|e| e.to_string())?;
                let mut list = Vec::new();
                for line in String::from_utf8_lossy(&out.stdout).lines() {
                    if let Some((tc, rest)) = line.split_once(" - Update available : ") {
                        if let Some((old_v, new_v)) = rest.split_once(" -> ") {
                            list.push(RawCandidate {
                                provider: "rustup".into(),
                                category: "developer".into(),
                                sub_group: Some("rust".into()),
                                raw_name: format!("rustup-{}", tc.trim()),
                                summary: format!("Rust toolchain ({})", tc.trim()),
                                current_version: old_v.trim().into(),
                                new_version: new_v.trim().into(),
                                download_bytes: 0,
                                selectable: true,
                                advisories: Vec::new(),
                            });
                        }
                    }
                }
                Ok(list)
            }));
        }
    }
    if is_active("brew") {
        if let Some(bin) = find_user_tool("brew") {
            tasks.push_back(Box::new(move || {
                let out = run_low_prio_bounded(&bin, &["outdated", "--json=v2"], None, 15).map_err(|e| e.to_string())?;
                Ok(parse_brew_outdated_json(&String::from_utf8_lossy(&out.stdout)))
            }));
        }
    }
    if is_active("mise") {
        if let Some(bin) = find_user_tool("mise") {
            tasks.push_back(Box::new(move || {
                let out = run_low_prio_bounded(&bin, &["outdated", "--json"], None, 10).map_err(|e| e.to_string())?;
                Ok(parse_mise_outdated_json(&String::from_utf8_lossy(&out.stdout)))
            }));
        }
    }
    if is_active("composer") {
        if let Some(bin) = find_user_tool("composer") {
            if std::env::var_os("HOME").is_some_and(|h| PathBuf::from(h).join(".config/composer/composer.json").is_file()) {
                tasks.push_back(Box::new(move || {
                    let out = run_low_prio_bounded(&bin, &["global", "outdated", "--format=json"], None, 10).map_err(|e| e.to_string())?;
                    Ok(parse_composer_outdated_json(&String::from_utf8_lossy(&out.stdout)))
                }));
            }
        }
    }
    if is_active("gem") {
        if let Some(bin) = find_user_tool("gem") {
            if std::env::var_os("HOME").is_some_and(|h| PathBuf::from(h).join(".local/share/gem").is_dir()) {
                tasks.push_back(Box::new(move || {
                    let out = run_low_prio_bounded(&bin, &["outdated", "--user-install"], None, 10).map_err(|e| e.to_string())?;
                    Ok(parse_gem_outdated(&String::from_utf8_lossy(&out.stdout)))
                }));
            }
        }
    }
    if is_active("deno") {
        if let Some(bin) = find_user_tool("deno") {
            tasks.push_back(Box::new(move || {
                let out = run_low_prio_bounded(&bin, &["upgrade", "--dry-run"], None, 8).map_err(|e| e.to_string())?;
                let s = String::from_utf8_lossy(&out.stdout);
                if let Some(line) = s.lines().find(|l| l.contains("Found latest version")) {
                    let new_v = line.split_whitespace().last().unwrap_or("latest").trim_start_matches('v');
                    return Ok(vec![RawCandidate {
                        provider: "deno".into(),
                        category: "developer".into(),
                        sub_group: Some("deno".into()),
                        raw_name: "deno".into(),
                        summary: "Deno çalışma zamanı".into(),
                        current_version: "installed".into(),
                        new_version: new_v.into(),
                        download_bytes: 0,
                        selectable: true,
                        advisories: Vec::new(),
                    }]);
                }
                Ok(Vec::new())
            }));
        }
    }

    // Execute provider tasks via bounded worker pool + run Hardware & Harmony audits in parallel!
    let queue = Mutex::new(tasks);
    let raw_all = Mutex::new(Vec::<RawCandidate>::new());
    let errors = Mutex::new(Vec::<String>::new());
    let hw_slot = Mutex::new(None);
    let harmony_slot = Mutex::new(None);

    let worker_count = settings.max_parallel_workers.clamp(1, 8);
    let q_ref = &queue;
    let raw_ref = &raw_all;
    let err_ref = &errors;
    let hw_ref = &hw_slot;
    let harm_ref = &harmony_slot;

    std::thread::scope(|scope| {
        scope.spawn(move || {
            *hw_ref.lock().unwrap() = Some(scan_hardware_and_drivers(settings));
        });
        scope.spawn(move || {
            *harm_ref.lock().unwrap() = Some(run_system_harmony_audit(settings));
        });

        for _ in 0..worker_count {
            scope.spawn(move || loop {
                let next_task = q_ref.lock().unwrap().pop_front();
                let Some(task) = next_task else {
                    break;
                };
                match task() {
                    Ok(list) => raw_ref.lock().unwrap().extend(list),
                    Err(e) => err_ref.lock().unwrap().push(e),
                }
            });
        }
    });

    let mut raw_vec = raw_all.into_inner().unwrap();

    // Active Desktop Icon, Cursor, GTK/Shell Theme & Font inspection (referencing pending OS updates too!)
    let os_pending_names: HashSet<String> = raw_vec.iter().map(|c| c.raw_name.clone()).collect();
    let custom_assets = load_assets_config(&assets_config_default_path());
    let (active_themes, theme_candidates) = scan_active_desktop_themes(settings, &os_pending_names, &custom_assets);
    raw_vec.extend(theme_candidates);

    let mut items: Vec<UpdateItem> = raw_vec
        .into_iter()
        .map(|cand| {
            let dt = icon_resolver.lookup_desktop(&cand.raw_name);
            let urgency = classify_urgency(&cand.provider, &cand.raw_name, &cand.advisories);
            let vdiff = diff_versions(&cand.current_version, &cand.new_version);
            let (display_name, name_source) = if cand.provider == "desktop-themes" {
                if let Some(op_name) = crate::themes::display_name_for_op(&cand.raw_name) {
                    (op_name, "theme_manifest")
                } else {
                    resolve_display_name(&NamingInput {
                        raw_name: &cand.raw_name,
                        appstream_name: None,
                        desktop_name: dt.map(|d| d.name.as_str()),
                        summary: Some(cand.summary.as_str()),
                        description: None,
                        user_overrides: Some(user_overrides),
                    })
                }
            } else {
                resolve_display_name(&NamingInput {
                    raw_name: &cand.raw_name,
                    appstream_name: None,
                    desktop_name: dt.map(|d| d.name.as_str()),
                    summary: Some(if !cand.summary.is_empty() {
                        cand.summary.as_str()
                    } else {
                        dt.map(|d| d.summary.as_str()).unwrap_or("")
                    }),
                    description: None,
                    user_overrides: Some(user_overrides),
                })
            };

            let icon_name = if cand.provider == "desktop-themes" {
                "preferences-desktop-appearance-symbolic".to_string()
            } else {
                icon_resolver.resolve_icon(&cand.raw_name, &cand.category, urgency, dt)
            };

            let full_id = format!("{}:{}", cand.provider, cand.raw_name);
            let held = (cand.provider == "pacman" && ignored_pacman.contains(&cand.raw_name))
                || settings.pinned_package_ids.contains(&full_id);
            UpdateItem {
                id: full_id,
                provider: cand.provider,
                category: cand.category,
                sub_group: cand.sub_group,
                raw_name: cand.raw_name,
                display_name,
                name_source: name_source.to_string(),
                summary: if !cand.summary.is_empty() {
                    cand.summary
                } else {
                    dt.map(|d| d.summary.clone()).unwrap_or_default()
                },
                icon_name,
                current_version: cand.current_version,
                new_version: cand.new_version,
                version_bump: vdiff.bump,
                version_diff: vdiff,
                download_bytes: cand.download_bytes,
                installed_delta_bytes: 0,
                urgency,
                requires_reboot: matches!(urgency, Urgency::CriticalKernel | Urgency::CriticalHardware),
                selectable: cand.selectable,
                held,
                advisories: cand.advisories,
            }
        })
        .collect();

    items.sort_by(|a, b| a.urgency.rank().cmp(&b.urgency.rank()).then(a.display_name.cmp(&b.display_name)));

    let generated_at_epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    UpdateSnapshot {
        generated_at_epoch,
        scan_duration_ms: t0.elapsed().as_millis() as u64,
        detected_providers,
        items,
        errors: errors.into_inner().unwrap(),
        reboot_required: preflight.reboot_required,
        preflight,
        provider_catalog,
        active_themes,
        hardware_audit: hw_slot.into_inner().unwrap().unwrap_or_default(),
        harmony_report: harmony_slot.into_inner().unwrap().unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::VersionBump;
    use crate::rawlog::{export_bug_report, read_log_slice, RawLogRun};
    use crate::storage::RefitStore;

    #[test]
    fn naming_preserves_authentic_apostrophe_without_hallucinating() {
        let with_apo = resolve_display_name(&NamingInput {
            raw_name: "johns-toolbox",
            appstream_name: None,
            desktop_name: None,
            summary: Some("John's Toolbox — fast utilities"),
            description: None,
            user_overrides: None,
        });
        assert_eq!(with_apo, ("John's Toolbox".into(), "description_match"));

        let without_apo = resolve_display_name(&NamingInput {
            raw_name: "johns-toolbox",
            appstream_name: None,
            desktop_name: None,
            summary: Some("Johns Toolbox manager"),
            description: None,
            user_overrides: None,
        });
        assert_eq!(without_apo, ("Johns Toolbox".into(), "description_match"));
    }

    #[test]
    fn version_diff_classifies_bumps() {
        assert_eq!(diff_versions("1.24.3-1", "2.0.0-1").bump, VersionBump::Major);
        assert_eq!(diff_versions("1.24.3-1", "1.25.0-1").bump, VersionBump::Minor);
        assert_eq!(diff_versions("6.18.2-1", "6.18.4-1").bump, VersionBump::Patch);
        assert_eq!(diff_versions("6.18.2-1", "6.18.2-2").bump, VersionBump::Rebuild);
    }

    #[test]
    fn npm_error_and_os_owned_node_modules_are_filtered_out() {
        assert!(parse_node_outdated_json(r#"{"error":{"code":"ENOTFOUND"}}"#, "npm").is_empty());
        let mixed = r#"{
            "@google/gemini-cli": {"current":"0.71.1","latest":"0.72.0","location":"/usr/lib/node_modules/@google/gemini-cli"},
            "typescript": {"current":"5.7.0","latest":"5.8.0","location":"/home/user/.npm-global/lib/node_modules/typescript"}
        }"#;
        let parsed = parse_node_outdated_json(mixed, "npm");
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].raw_name, "typescript");
    }

    #[test]
    fn bun_cargo_composer_gem_and_multi_distro_parsers_work() {
        let bun_tbl = "\
┌─────────┬─────────┬────────┬────────┐
│ Package │ Current │ Update │ Latest │
├─────────┼─────────┼────────┼────────┤
│ vercel  │ 67.0.0  │ 67.1.2 │ 68.0.0 │
└─────────┴─────────┴────────┴────────┘";
        assert_eq!(parse_bun_outdated_table(bun_tbl)[0].raw_name, "vercel");

        let crates2 = r#"{"installs":{"ripgrep 14.1.0 (registry+https://github.com/rust-lang/crates.io-index)":{}}}"#;
        assert_eq!(parse_cargo_crates2_json(crates2), vec![("ripgrep".to_string(), "14.1.0".to_string())]);
        assert_eq!(parse_cargo_search_version("ripgrep = \"14.1.1\" # Fast grep", "ripgrep"), Some("14.1.1".to_string()));
        assert_eq!(parse_gem_outdated("rubocop (1.68.0 < 1.69.1)\n")[0].new_version, "1.69.1");
        assert_eq!(
            parse_composer_outdated_json(r#"{"installed":[{"name":"laravel/installer","version":"5.9.0","latest":"5.10.0"}]}"#)[0].raw_name,
            "laravel/installer"
        );
    }

    #[test]
    fn raw_log_byte_offset_jump_and_sqlite_roundtrip() {
        let tmp = std::env::temp_dir().join(format!("refit-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let mut run = RawLogRun::create(&tmp.join("runs"), "20261128-test").unwrap();
        let off1 = run.append_raw("pacman", "info", "start", b"line1\n").unwrap();
        let off2 = run.append_raw("flatpak", "info", "start", b"\x1b[32mflatpak ok\x1b[0m\n").unwrap();
        let manifest = run.finish("silent", "success", 2, false, vec!["pacman".into(), "flatpak".into()]).unwrap();

        assert_eq!(off1, 0);
        assert_eq!(read_log_slice(&tmp.join("runs/20261128-test"), off2, manifest.log_bytes).unwrap(), "\x1b[32mflatpak ok\x1b[0m\n");
        assert!(export_bug_report(&tmp.join("runs/20261128-test"), true).unwrap().contains("Refit Update Report"));

        let store = RefitStore::open(&tmp.join("refit.db")).unwrap();
        store.save_run(&manifest).unwrap();
        assert_eq!(store.recent_runs(5).unwrap().len(), 1);
        let _ = fs::remove_dir_all(&tmp);
    }
}
