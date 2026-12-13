// SPDX-License-Identifier: GPL-3.0-or-later
// Universal 39-Provider Parallel Scanner + Active Desktop Themes + Hardware/Driver + Harmony Engine
// Uses a bounded work-stealing worker pool (`ionice -c 3 nice -n 19` + per-command timeouts)
// so runtime stays fast (< 1s typical) and never freezes GNOME Shell or the desktop.

use crate::assets::load_assets_config;
use crate::catalog::probe_all_providers;
use crate::hardware::{scan_hardware_and_drivers, HardwareAuditReport};
use crate::harmony::{run_system_harmony_audit, HarmonyReport};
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

#[derive(Default)]
struct PacmanIgnores {
    pkg_globs: Vec<String>,
    group_globs: Vec<String>,
}

impl PacmanIgnores {
    fn matches_pkg(&self, pkg_name: &str) -> bool {
        if self.pkg_globs.iter().any(|g| glob_match(g, pkg_name)) {
            return true;
        }
        if !self.group_globs.is_empty()
            && let Some(groups) = pacman_local_groups(pkg_name) {
                return groups
                    .iter()
                    .any(|grp| self.group_globs.iter().any(|g| glob_match(g, grp)));
            }
        false
    }
}

fn pacman_local_groups(pkg_name: &str) -> Option<Vec<String>> {
    let entries = fs::read_dir("/var/lib/pacman/local").ok()?;
    let prefix = format!("{pkg_name}-");
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().to_string();
        if !name.starts_with(&prefix) {
            continue;
        }
        // Verify exact pkgname (second-to-last dash separates pkgname from pkgver)
        let parts: Vec<&str> = name.rsplitn(3, '-').collect();
        if parts.len() == 3 && parts[2] == pkg_name {
            let desc = fs::read_to_string(entry.path().join("desc")).ok()?;
            let mut in_groups = false;
            let mut groups = Vec::new();
            for line in desc.lines() {
                let t = line.trim();
                if t.starts_with('%') {
                    in_groups = t == "%GROUPS%";
                    continue;
                }
                if in_groups && !t.is_empty() {
                    groups.push(t.to_string());
                }
            }
            return Some(groups);
        }
    }
    None
}

fn read_pacman_ignores() -> PacmanIgnores {
    let mut out = PacmanIgnores::default();
    let Ok(txt) = fs::read_to_string("/etc/pacman.conf") else {
        return out;
    };
    for raw in txt.lines() {
        let no_comment = raw.split('#').next().unwrap_or("").trim();
        if no_comment.is_empty() {
            continue;
        }
        if let Some(rest) = no_comment.strip_prefix("IgnorePkg") {
            if let Some((_, val)) = rest.split_once('=') {
                for pkg in val.split_whitespace() {
                    out.pkg_globs.push(pkg.to_string());
                }
            }
        } else if let Some(rest) = no_comment.strip_prefix("IgnoreGroup")
            && let Some((_, val)) = rest.split_once('=') {
                for grp in val.split_whitespace() {
                    out.group_globs.push(grp.to_string());
                }
            }
    }
    out
}

pub use crate::util::parse_human_size_bytes;

fn run_low_prio_bounded(program: &Path, args: &[&str], cwd: Option<&Path>, timeout_secs: u64) -> std::io::Result<std::process::Output> {
    run_cmd_timeout(program, args, cwd, Duration::from_secs(timeout_secs))
}

#[derive(Debug, Clone)]
pub struct RawCandidate {
    pub provider: String,
    pub category: String,
    pub sub_group: Option<String>,
    pub raw_name: String,
    pub unique_id: Option<String>,
    pub preferred_name: Option<String>,
    pub summary: String,
    pub current_version: String,
    pub new_version: String,
    pub download_bytes: u64,
    pub selectable: bool,
    pub advisories: Vec<String>,
}

impl RawCandidate {
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn new(
        provider: impl Into<String>,
        category: impl Into<String>,
        sub_group: Option<String>,
        raw_name: impl Into<String>,
        summary: impl Into<String>,
        current_version: impl Into<String>,
        new_version: impl Into<String>,
        download_bytes: u64,
        selectable: bool,
    ) -> Self {
        Self {
            provider: provider.into(),
            category: category.into(),
            sub_group,
            raw_name: raw_name.into(),
            unique_id: None,
            preferred_name: None,
            summary: summary.into(),
            current_version: current_version.into(),
            new_version: new_version.into(),
            download_bytes,
            selectable,
            advisories: Vec::new(),
        }
    }
}

fn format_cmd_error(provider: &str, out: &std::process::Output) -> String {
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
    let stdout = String::from_utf8_lossy(&out.stdout).trim().to_string();
    let detail = if !stderr.is_empty() {
        stderr.lines().next().unwrap_or("").trim().to_string()
    } else if !stdout.is_empty() {
        stdout.lines().next().unwrap_or("").trim().to_string()
    } else {
        format!("exit {}", out.status.code().unwrap_or(-1))
    };
    format!("{provider}: {detail}")
}

// Re-exported `parse_human_size_bytes` lives in `crate::util`.

fn strip_flatpak_ref_kind(ref_str: &str) -> &str {
    ref_str
        .strip_prefix("app/")
        .or_else(|| ref_str.strip_prefix("runtime/"))
        .unwrap_or(ref_str)
}

fn normalize_flatpak_scope(raw: &str) -> &'static str {
    if raw.trim().to_ascii_lowercase().starts_with("user") {
        "user"
    } else {
        "system"
    }
}

/// Parses `flatpak list --columns=application:f,version:f,branch:f,active:f,installation:f,ref:f`.
/// Returns `(scope, short_ref) -> (installed_version, active_commit)`.
pub fn parse_flatpak_installed(stdout: &str) -> HashMap<(String, String), (String, String)> {
    let mut map = HashMap::new();
    for line in stdout.lines() {
        let cols: Vec<&str> = line.split('\t').collect();
        if cols.len() < 5 {
            continue;
        }
        let app_id = cols[0].trim();
        if app_id.is_empty()
            || app_id.eq_ignore_ascii_case("application id")
            || app_id.eq_ignore_ascii_case("application")
        {
            continue;
        }
        let version = cols[1].trim().to_string();
        let branch = cols[2].trim();
        let active = cols[3].trim().to_string();
        let scope = normalize_flatpak_scope(cols[4]).to_string();
        let short_ref = cols
            .get(5)
            .map(|r| strip_flatpak_ref_kind(r.trim()))
            .filter(|r| !r.is_empty())
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("{app_id}/{branch}"));
        map.insert((scope.clone(), short_ref), (version.clone(), active.clone()));
        // Also store fallback key `(scope, app_id/branch)` in case arch differs or ref omitted
        map.entry((scope, format!("{app_id}/{branch}")))
            .or_insert((version, active));
    }
    map
}

// ---------------------------------------------------------------------------
// Pure, Unit-Tested Parsers across OS & Developer Ecosystems
// ---------------------------------------------------------------------------

pub fn parse_pacman_like(stdout: &str, provider: &str) -> Vec<RawCandidate> {
    let mut out = Vec::new();
    for line in stdout.lines() {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 4 && parts[2] == "->" {
            out.push(RawCandidate::new(
                provider,
                "system",
                None,
                parts[0],
                "",
                parts[1],
                parts[3],
                0,
                provider != "pacman",
            ));
        }
    }
    out
}

/// Parses `flatpak remote-ls` columns.
/// cross-referenced with `parse_flatpak_installed(...)` for true current->new version & commit diffs and download sizes.
pub fn parse_flatpak_remote_updates(
    stdout: &str,
    scope: &str,
    installed: &HashMap<(String, String), (String, String)>,
) -> Vec<RawCandidate> {
    let norm_scope = normalize_flatpak_scope(scope);
    let mut out = Vec::new();
    for line in stdout.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let cols: Vec<&str> = line.split('\t').collect();
        let app_id = cols.first().copied().unwrap_or("").trim();
        if app_id.is_empty()
            || app_id.eq_ignore_ascii_case("application id")
            || app_id.eq_ignore_ascii_case("application")
        {
            continue;
        }

        // Support both 8-column `remote-ls` format and legacy 4-column test format
        let (display_name, remote_ver, branch, remote_commit, full_ref, dl_bytes, origin) = if cols.len() >= 6 {
            (
                cols.get(1).copied().unwrap_or("").trim(),
                cols.get(2).copied().unwrap_or("").trim(),
                cols.get(3).copied().unwrap_or("").trim(),
                cols.get(4).copied().unwrap_or("").trim(),
                cols.get(5).copied().unwrap_or("").trim(),
                parse_human_size_bytes(cols.get(6).copied().unwrap_or("")),
                cols.get(7).copied().unwrap_or("").trim(),
            )
        } else {
            (
                "",
                cols.get(1).copied().unwrap_or("").trim(),
                cols.get(2).copied().unwrap_or("").trim(),
                "",
                "",
                0,
                "",
            )
        };

        let is_runtime = full_ref.starts_with("runtime/");
        let short_ref = if !full_ref.is_empty() {
            strip_flatpak_ref_kind(full_ref).to_string()
        } else if !branch.is_empty() {
            format!("{app_id}/{branch}")
        } else {
            app_id.to_string()
        };

        let (inst_ver, inst_commit) = installed
            .get(&(norm_scope.to_string(), short_ref.clone()))
            .or_else(|| installed.get(&(norm_scope.to_string(), format!("{app_id}/{branch}"))))
            .cloned()
            .unwrap_or_default();

        let old_hash = &inst_commit[..inst_commit.len().min(8)];
        let new_hash = &remote_commit[..remote_commit.len().min(8)];

        let (current_version, new_version) = if !remote_ver.is_empty() {
            if !inst_ver.is_empty() && inst_ver != remote_ver {
                (inst_ver, remote_ver.to_string())
            } else if !inst_ver.is_empty() && inst_ver == remote_ver && !new_hash.is_empty() && old_hash != new_hash {
                let old_lbl = if !old_hash.is_empty() {
                    format!("{inst_ver} ({old_hash})")
                } else {
                    inst_ver
                };
                (old_lbl, format!("{remote_ver} ({new_hash})"))
            } else {
                let fallback_cur = if !inst_ver.is_empty() {
                    inst_ver
                } else if !branch.is_empty() {
                    branch.to_string()
                } else {
                    "installed".to_string()
                };
                (fallback_cur, remote_ver.to_string())
            }
        } else {
            let base = if !branch.is_empty() { branch } else { "installed" };
            let cur_lbl = if !old_hash.is_empty() {
                format!("{base} ({old_hash})")
            } else {
                base.to_string()
            };
            let new_lbl = if !new_hash.is_empty() {
                format!("{base} ({new_hash})")
            } else {
                "latest".to_string()
            };
            (cur_lbl, new_lbl)
        };

        let summary = if is_runtime {
            if !origin.is_empty() {
                format!("Flatpak çalışma zamanı · {origin} ({norm_scope} · {branch})")
            } else {
                format!("Flatpak çalışma zamanı ({norm_scope} · {branch})")
            }
        } else if !origin.is_empty() {
            format!("Flatpak uygulaması · {origin} ({norm_scope})")
        } else {
            format!("Flatpak uygulaması ({norm_scope})")
        };

        let mut cand = RawCandidate::new(
            "flatpak",
            "application",
            Some(if is_runtime { "flatpak-runtime" } else { norm_scope }.to_string()),
            app_id,
            summary,
            current_version,
            new_version,
            dl_bytes,
            true,
        );
        cand.unique_id = Some(format!("flatpak:{norm_scope}:{short_ref}"));
        if !display_name.is_empty() {
            cand.preferred_name = Some(display_name.to_string());
        }
        out.push(cand);
    }
    out
}

pub fn parse_flatpak_updates(stdout: &str) -> Vec<RawCandidate> {
    parse_flatpak_remote_updates(stdout, "system", &HashMap::new())
}

fn is_benign_flatpak_scope_err(stderr: &str) -> bool {
    let low = stderr.to_ascii_lowercase();
    low.contains("no remote refs")
        || low.contains("no remotes")
        || low.contains("no remote configured")
        || low.contains("not configured")
}

fn scan_flatpak_updates(bin: &Path) -> Result<Vec<RawCandidate>, String> {
    let mut inst_res = None;
    let mut sys_res = None;
    let mut usr_res = None;

    std::thread::scope(|s| {
        s.spawn(|| {
            inst_res = run_low_prio_bounded(
                bin,
                &[
                    "list",
                    "--columns=application:f,version:f,branch:f,active:f,installation:f,ref:f",
                ],
                None,
                10,
            )
            .ok();
        });
        s.spawn(|| {
            sys_res = Some(run_low_prio_bounded(
                bin,
                &[
                    "remote-ls",
                    "--system",
                    "--updates",
                    "--columns=application:f,name:f,version:f,branch:f,commit:f,ref:f,download-size:f,origin:f",
                ],
                None,
                20,
            ));
        });
        s.spawn(|| {
            usr_res = Some(run_low_prio_bounded(
                bin,
                &[
                    "remote-ls",
                    "--user",
                    "--updates",
                    "--columns=application:f,name:f,version:f,branch:f,commit:f,ref:f,download-size:f,origin:f",
                ],
                None,
                20,
            ));
        });
    });

    let installed = inst_res
        .filter(|o| o.status.success())
        .map(|o| parse_flatpak_installed(&String::from_utf8_lossy(&o.stdout)))
        .unwrap_or_default();

    let mut combined = Vec::new();
    let mut seen_ids = HashSet::new();
    let mut hard_errors = Vec::new();

    for (scope, res) in [("system", sys_res.unwrap()), ("user", usr_res.unwrap())] {
        match res {
            Ok(out) if out.status.success() => {
                for item in parse_flatpak_remote_updates(&String::from_utf8_lossy(&out.stdout), scope, &installed) {
                    let key = item
                        .unique_id
                        .clone()
                        .unwrap_or_else(|| format!("flatpak:{scope}:{}", item.raw_name));
                    if seen_ids.insert(key) {
                        combined.push(item);
                    }
                }
            }
            Ok(out) => {
                let stderr = String::from_utf8_lossy(&out.stderr);
                if !is_benign_flatpak_scope_err(&stderr) {
                    hard_errors.push(format_cmd_error(&format!("flatpak({scope})"), &out));
                }
            }
            Err(e) => {
                hard_errors.push(format!("flatpak({scope}): {e}"));
            }
        }
    }

    if combined.is_empty() && !hard_errors.is_empty() {
        return Err(hard_errors.join("; "));
    }
    Ok(combined)
}

pub fn is_os_managed_node_pkg(pkg_name: &str, location_hint: Option<&str>) -> bool {
    if let Some(loc) = location_hint.map(str::trim).filter(|s| !s.is_empty()) {
        // Trust npm's reported location directly: user prefixes (e.g. ~/.npm-global/...)
        // must NOT be hidden even if a separate OS-managed copy exists in /usr/lib/node_modules/.
        return loc.starts_with("/usr/lib/")
            || loc.starts_with("/usr/lib64/")
            || loc.starts_with("/usr/local/lib/")
            || loc.starts_with("/lib/");
    }
    for base in ["/usr/lib/node_modules", "/usr/lib64/node_modules", "/usr/local/lib/node_modules"] {
        let sys_pkg_dir = Path::new(base).join(pkg_name);
        if sys_pkg_dir.exists() {
            let current_uid = unsafe { libc::geteuid() };
            if current_uid != 0
                && let Ok(meta) = fs::metadata(&sys_pkg_dir)
                    && meta.uid() == 0 {
                        return true;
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
            if cur_ver.is_empty() || !crate::util::is_newer_version(cur_ver, new_ver) {
                continue;
            }
            let loc = p.get("location").and_then(|v| v.as_str());
            if is_os_managed_node_pkg(name, loc) {
                continue;
            }
            out.push(RawCandidate::new(
                provider,
                "developer",
                Some("node".to_string()),
                name,
                "",
                cur_ver,
                new_ver,
                0,
                true,
            ));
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
        if cur_ver.is_empty() || !crate::util::is_newer_version(cur_ver, new_ver) {
            continue;
        }
        let loc = info.get("location").and_then(|v| v.as_str());
        if is_os_managed_node_pkg(name, loc) {
            continue;
        }
        out.push(RawCandidate::new(
            provider,
            "developer",
            Some("node".to_string()),
            name.clone(),
            "",
            cur_ver,
            new_ver,
            0,
            true,
        ));
    }
    out
}

fn strip_ansi(input: &str) -> String {
    crate::util::strip_ansi(input)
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
        out.push(RawCandidate::new(
            "bun",
            "developer",
            Some("bun".into()),
            pkg,
            "Bun global CLI paketi",
            cur,
            latest,
            0,
            true,
        ));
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
        let Some((name, ver_part)) = left.split_once('=') else {
            continue;
        };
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
            let mut installed: Vec<&str> = f
                .get("installed_versions")
                .and_then(|v| v.as_array())
                .map(|a| a.iter().filter_map(|x| x.as_str()).collect())
                .unwrap_or_default();
            installed.sort_by(|a, b| crate::version::compare_versions(a, b));
            let cur = installed.last().copied().unwrap_or("");
            let new_v = f.get("current_version").and_then(|v| v.as_str()).unwrap_or("");
            if !new_v.is_empty() && (cur.is_empty() || crate::util::is_newer_version(cur, new_v)) {
                out.push(RawCandidate::new(
                    "brew",
                    "developer",
                    Some("brew".into()),
                    name,
                    "Homebrew paketi",
                    cur,
                    new_v,
                    0,
                    true,
                ));
            }
        }
    }
    if let Some(arr) = val.get("casks").and_then(|v| v.as_array()) {
        for c in arr {
            let Some(name) = c.get("name").and_then(|v| v.as_str()) else {
                continue;
            };
            let cur = c
                .get("installed_versions")
                .and_then(|v| {
                    v.as_array()
                        .and_then(|a| a.iter().filter_map(|x| x.as_str()).max_by(|a, b| crate::version::compare_versions(a, b)))
                        .or_else(|| v.as_str())
                })
                .unwrap_or("");
            let new_v = c.get("current_version").and_then(|v| v.as_str()).unwrap_or("");
            if !new_v.is_empty() && (cur.is_empty() || crate::util::is_newer_version(cur, new_v)) {
                out.push(RawCandidate::new(
                    "brew",
                    "application",
                    Some("brew".into()),
                    name,
                    "Homebrew Cask uygulaması",
                    cur,
                    new_v,
                    0,
                    true,
                ));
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
        if cur.is_empty() || crate::util::is_newer_version(cur, latest) {
            out.push(RawCandidate::new(
                "mise",
                "developer",
                Some("mise".into()),
                name.clone(),
                "mise çalışma zamanı aracı",
                cur,
                latest,
                0,
                true,
            ));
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
            if !latest.is_empty() && (cur.is_empty() || crate::util::is_newer_version(cur, latest)) {
                out.push(RawCandidate::new(
                    "composer",
                    "developer",
                    Some("php".into()),
                    name,
                    "Composer global PHP aracı",
                    cur,
                    latest,
                    0,
                    true,
                ));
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
        out.push(RawCandidate::new(
            "gem",
            "developer",
            Some("ruby".into()),
            pkg,
            "RubyGems paketi",
            cur.trim(),
            latest,
            0,
            true,
        ));
    }
    out
}

fn decode_http_chunked(body: &str) -> Option<String> {
    let mut out = String::new();
    let mut rest = body;
    loop {
        let line_end = rest.find("\r\n")?;
        let size_hex = rest[..line_end].split(';').next()?.trim();
        let size = usize::from_str_radix(size_hex, 16).ok()?;
        rest = &rest[line_end + 2..];
        if size == 0 {
            break;
        }
        if rest.len() < size {
            return None;
        }
        out.push_str(&rest[..size]);
        rest = &rest[size..];
        if let Some(after) = rest.strip_prefix("\r\n") {
            rest = after;
        }
    }
    Some(out)
}

fn query_snapd_socket() -> Result<Vec<RawCandidate>, String> {
    if !Path::new("/run/snapd.socket").exists() {
        return Ok(Vec::new());
    }
    let mut stream = UnixStream::connect("/run/snapd.socket").map_err(|e| format!("snapd: {e}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(4)));
    stream
        .write_all(b"GET /v2/find?select=refresh HTTP/1.1\r\nHost: localhost\r\nConnection: close\r\n\r\n")
        .map_err(|e| format!("snapd: {e}"))?;
    let mut raw = String::new();
    let _ = stream.read_to_string(&mut raw);
    let Some((headers, raw_body)) = raw.split_once("\r\n\r\n") else {
        return Err("snapd: geçersiz HTTP yanıtı".into());
    };
    let is_chunked = headers.to_ascii_lowercase().contains("transfer-encoding: chunked");
    let decoded;
    let body = if is_chunked {
        decoded = decode_http_chunked(raw_body).ok_or_else(|| "snapd: chunked yanıt çözülemedi".to_string())?;
        decoded.as_str()
    } else {
        raw_body
    };
    let val = serde_json::from_str::<serde_json::Value>(body).map_err(|e| format!("snapd JSON: {e}"))?;
    let mut out = Vec::new();
    if let Some(arr) = val.get("result").and_then(|r| r.as_array()) {
        for s in arr {
            let Some(name) = s.get("name").and_then(|v| v.as_str()) else {
                continue;
            };
            let cur_v = s
                .get("installed-version")
                .or_else(|| s.get("installed_version"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            out.push(RawCandidate::new(
                "snap",
                "application",
                None,
                name,
                s.get("summary").and_then(|v| v.as_str()).unwrap_or(""),
                cur_v,
                s.get("version").and_then(|v| v.as_str()).unwrap_or(""),
                s.get("download-size").and_then(|v| v.as_u64()).unwrap_or(0),
                true,
            ));
        }
    }
    Ok(out)
}

fn scan_bun_global(bun_bin: &Path) -> Result<Vec<RawCandidate>, String> {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return Ok(Vec::new());
    };
    let global_dir = home.join(".bun/install/global");
    let pkg_json = global_dir.join("package.json");
    let Ok(txt) = fs::read_to_string(&pkg_json) else {
        return Ok(Vec::new());
    };
    let Ok(val) = serde_json::from_str::<serde_json::Value>(&txt) else {
        return Ok(Vec::new());
    };
    if val.get("dependencies").and_then(|d| d.as_object()).is_none_or(|d| d.is_empty()) {
        return Ok(Vec::new());
    }

    let out = run_low_prio_bounded(bun_bin, &["outdated", "--no-progress"], Some(&global_dir), 12)
        .map_err(|e| format!("bun: {e}"))?;
    let parsed = parse_bun_outdated_table(&String::from_utf8_lossy(&out.stdout));
    if !parsed.is_empty() || out.status.code() == Some(0) {
        return Ok(parsed);
    }
    if out.status.code() == Some(1) && String::from_utf8_lossy(&out.stderr).trim().is_empty() {
        return Ok(parsed);
    }
    Err(format_cmd_error("bun", &out))
}

fn crates_io_sparse_url(crate_name: &str) -> String {
    let low = crate_name.to_ascii_lowercase();
    match low.len() {
        1 => format!("https://index.crates.io/1/{low}"),
        2 => format!("https://index.crates.io/2/{low}"),
        3 => format!("https://index.crates.io/3/{}/{low}", &low[..1]),
        _ => format!("https://index.crates.io/{}/{}/{low}", &low[..2], &low[2..4]),
    }
}

fn fetch_crates_io_latest(curl: &Path, crate_name: &str) -> Option<String> {
    let url = crates_io_sparse_url(crate_name);
    let out = run_low_prio_bounded(
        curl,
        &["-fsSL", "--proto", "=https", "--proto-redir", "=https", "--max-time", "5", &url],
        None,
        6,
    )
    .ok()?;
    if !out.status.success() {
        return None;
    }
    let body = String::from_utf8_lossy(&out.stdout);
    let mut best: Option<String> = None;
    for line in body.lines() {
        let Ok(v) = serde_json::from_str::<serde_json::Value>(line) else {
            continue;
        };
        if v.get("yanked").and_then(|y| y.as_bool()).unwrap_or(false) {
            continue;
        }
        let Some(vers) = v.get("vers").and_then(|x| x.as_str()) else {
            continue;
        };
        // Skip pre-release versions
        if vers.contains('-') {
            continue;
        }
        if best
            .as_deref()
            .is_none_or(|cur_best| crate::util::is_newer_version(cur_best, vers))
        {
            best = Some(vers.to_string());
        }
    }
    best
}

fn scan_cargo_global(cargo_bin: &Path) -> Result<Vec<RawCandidate>, String> {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return Ok(Vec::new());
    };
    let crates2 = home.join(".cargo/.crates2.json");
    let Ok(txt) = fs::read_to_string(&crates2) else {
        return Ok(Vec::new());
    };
    let installed = parse_cargo_crates2_json(&txt);
    if installed.is_empty() {
        return Ok(Vec::new());
    }
    let curl = find_in_path("curl");
    let queue = Mutex::new(installed.into_iter().take(60).collect::<VecDeque<_>>());
    let out = Mutex::new(Vec::new());
    std::thread::scope(|scope| {
        for _ in 0..4 {
            let q = &queue;
            let o = &out;
            let curl_ref = &curl;
            scope.spawn(move || loop {
                let Some((crate_name, cur_ver)) = q.lock().unwrap().pop_front() else {
                    break;
                };
                let latest = if let Some(c) = curl_ref {
                    fetch_crates_io_latest(c, &crate_name)
                } else {
                    None
                }
                .or_else(|| {
                    run_low_prio_bounded(cargo_bin, &["search", &crate_name, "--limit", "1"], None, 6)
                        .ok()
                        .filter(|r| r.status.success())
                        .and_then(|r| parse_cargo_search_version(&String::from_utf8_lossy(&r.stdout), &crate_name))
                });
                if let Some(latest) = latest
                    && crate::util::is_newer_version(&cur_ver, &latest) {
                        o.lock().unwrap().push(RawCandidate::new(
                            "cargo",
                            "developer",
                            Some("rust".into()),
                            crate_name,
                            "Cargo global Rust ikilisi",
                            cur_ver,
                            latest,
                            0,
                            true,
                        ));
                    }
            });
        }
    });
    Ok(out.into_inner().unwrap())
}

pub fn parse_uv_tool_list(stdout: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for raw in stdout.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('-') || line.starts_with("No tools") {
            continue;
        }
        let mut parts = line.split_whitespace();
        if let (Some(name), Some(ver_tok)) = (parts.next(), parts.next()) {
            let ver = ver_tok.trim_start_matches('v').trim();
            if !name.is_empty() && ver.chars().next().is_some_and(|c| c.is_ascii_digit()) {
                out.push((name.to_string(), ver.to_string()));
            }
        }
    }
    out
}

fn parse_pypi_latest_from_json(body: &str, include_prereleases: bool) -> Option<String> {
    let val: serde_json::Value = serde_json::from_str(body).ok()?;
    if let Some(releases) = val.get("releases").and_then(|r| r.as_object()) {
        let mut versions: Vec<&str> = releases
            .iter()
            .filter_map(|(ver, files)| {
                let arr = files.as_array()?;
                if arr.is_empty() {
                    return None;
                }
                let all_yanked = arr.iter().all(|f| f.get("yanked").and_then(|y| y.as_bool()).unwrap_or(false));
                if all_yanked {
                    return None;
                }
                if !include_prereleases
                    && let Some(pv) = crate::version::ParsedVersion::parse(ver)
                        && pv.pre.is_some() {
                            return None;
                        }
                Some(ver.as_str())
            })
            .collect();
        versions.sort_by(|a, b| crate::version::compare_versions(a, b));
        if let Some(&best) = versions.last() {
            return Some(best.to_string());
        }
    }
    val.get("info")
        .and_then(|i| i.get("version"))
        .and_then(|v| v.as_str())
        .map(str::to_string)
}

fn scan_uv_tools(uv_bin: &Path, include_prereleases: bool) -> Result<Vec<RawCandidate>, String> {
    let out = run_low_prio_bounded(uv_bin, &["tool", "list"], None, 8).map_err(|e| format!("uv: {e}"))?;
    if !out.status.success() {
        return Err(format_cmd_error("uv", &out));
    }
    let tools: Vec<(String, String)> = parse_uv_tool_list(&String::from_utf8_lossy(&out.stdout))
        .into_iter()
        .take(40)
        .collect();
    if tools.is_empty() {
        return Ok(Vec::new());
    }
    let urls: Vec<String> = tools
        .iter()
        .filter_map(|(pkg, _)| {
            let base = pkg.split('[').next().unwrap_or(pkg).trim();
            (!base.is_empty()).then(|| format!("https://pypi.org/pypi/{base}/json"))
        })
        .collect();
    let responses = crate::http::http_get_batch(&urls, 6, 1800, 5);
    let mut cands = Vec::new();
    for (pkg, cur_ver) in tools {
        let base = pkg.split('[').next().unwrap_or(&pkg).trim();
        let url = format!("https://pypi.org/pypi/{base}/json");
        if let Some(body) = responses.get(&url)
            && let Some(latest) = parse_pypi_latest_from_json(body, include_prereleases)
                && crate::util::is_newer_version(&cur_ver, &latest) {
                    cands.push(RawCandidate::new(
                        "uv",
                        "developer",
                        Some("python".into()),
                        pkg,
                        "uv izole Python CLI aracı",
                        cur_ver,
                        latest,
                        0,
                        true,
                    ));
                }
    }
    Ok(cands)
}

fn scan_pipx_tools(pipx_bin: &Path, include_prereleases: bool) -> Result<Vec<RawCandidate>, String> {
    let out = run_low_prio_bounded(pipx_bin, &["list", "--json"], None, 8).map_err(|e| format!("pipx: {e}"))?;
    if !out.status.success() {
        return Err(format_cmd_error("pipx", &out));
    }
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(&out.stdout) else {
        return Ok(Vec::new());
    };
    let Some(venvs) = val.get("venvs").and_then(|v| v.as_object()) else {
        return Ok(Vec::new());
    };
    let mut items: Vec<(String, String)> = Vec::new();
    for (name, info) in venvs.iter().take(40) {
        let cur_ver = info
            .get("metadata")
            .and_then(|m| m.get("main_package"))
            .and_then(|p| p.get("package_version"))
            .and_then(|v| v.as_str())
            .unwrap_or("");
        if !cur_ver.is_empty() {
            items.push((name.clone(), cur_ver.to_string()));
        }
    }
    if items.is_empty() {
        return Ok(Vec::new());
    }
    let urls: Vec<String> = items
        .iter()
        .map(|(n, _)| format!("https://pypi.org/pypi/{n}/json"))
        .collect();
    let responses = crate::http::http_get_batch(&urls, 6, 1800, 5);
    let mut cands = Vec::new();
    for (name, cur_ver) in items {
        let url = format!("https://pypi.org/pypi/{name}/json");
        if let Some(body) = responses.get(&url)
            && let Some(latest) = parse_pypi_latest_from_json(body, include_prereleases)
                && crate::util::is_newer_version(&cur_ver, &latest) {
                    cands.push(RawCandidate::new(
                        "pipx",
                        "developer",
                        Some("python".into()),
                        name,
                        "pipx Python CLI uygulaması",
                        cur_ver,
                        latest,
                        0,
                        true,
                    ));
                }
    }
    Ok(cands)
}

pub fn parse_dotnet_tool_list(stdout: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    for raw in stdout.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with("Package Id") || line.starts_with("---") {
            continue;
        }
        let cols: Vec<&str> = line.split_whitespace().collect();
        if cols.len() >= 2 && cols[1].chars().next().is_some_and(|c| c.is_ascii_digit()) {
            out.push((cols[0].to_string(), cols[1].to_string()));
        }
    }
    out
}

fn scan_dotnet_global(dotnet_bin: &Path) -> Result<Vec<RawCandidate>, String> {
    let out = run_low_prio_bounded(dotnet_bin, &["tool", "list", "-g"], None, 8).map_err(|e| format!("dotnet: {e}"))?;
    if !out.status.success() {
        return Err(format_cmd_error("dotnet", &out));
    }
    let tools: Vec<(String, String)> = parse_dotnet_tool_list(&String::from_utf8_lossy(&out.stdout))
        .into_iter()
        .take(30)
        .collect();
    if tools.is_empty() {
        return Ok(Vec::new());
    }
    let urls: Vec<String> = tools
        .iter()
        .map(|(id, _)| format!("https://api.nuget.org/v3-flatcontainer/{}/index.json", id.to_ascii_lowercase()))
        .collect();
    let responses = crate::http::http_get_batch(&urls, 6, 1800, 5);
    let mut cands = Vec::new();
    for (id, cur_ver) in tools {
        let url = format!("https://api.nuget.org/v3-flatcontainer/{}/index.json", id.to_ascii_lowercase());
        if let Some(body) = responses.get(&url)
            && let Ok(val) = serde_json::from_str::<serde_json::Value>(body) {
                let mut stable_vers: Vec<&str> = val
                    .get("versions")
                    .and_then(|v| v.as_array())
                    .map(|arr| {
                        arr.iter()
                            .filter_map(|x| x.as_str())
                            .filter(|s| !s.contains('-'))
                            .collect()
                    })
                    .unwrap_or_default();
                stable_vers.sort_by(|a, b| crate::version::compare_versions(a, b));
                if let Some(&latest) = stable_vers.last()
                    && crate::util::is_newer_version(&cur_ver, latest) {
                        cands.push(RawCandidate::new(
                            "dotnet",
                            "developer",
                            Some("dotnet".into()),
                            id,
                            ".NET global CLI aracı",
                            cur_ver,
                            latest,
                            0,
                            true,
                        ));
                    }
            }
    }
    Ok(cands)
}

/// Read-only Widevine CDM version check (never invokes mutating `helium-widevine-update` during scan!).
fn scan_widevine_readonly() -> Result<Vec<RawCandidate>, String> {
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return Ok(Vec::new());
    };
    let arch_plat = if std::env::consts::ARCH == "aarch64" { "linux_arm64" } else { "linux_x64" };
    let has_helium_updater = find_user_tool("helium-widevine-update").is_some();
    let mut manifest_paths = Vec::new();
    if has_helium_updater {
        if let Ok(rd) = fs::read_dir(home.join(".config/net.imput.helium/WidevineCdm")) {
            for e in rd.flatten() {
                manifest_paths.push(e.path().join(format!("_platform_specific/{arch_plat}/manifest.json")));
                manifest_paths.push(e.path().join("manifest.json"));
            }
        }
        manifest_paths.push(home.join(".local/share/helium-widevine/WidevineCdm/manifest.json"));
        manifest_paths.push(PathBuf::from("/opt/helium-browser-bin/WidevineCdm/manifest.json"));
    } else {
        manifest_paths.push(home.join(".local/lib/WidevineCdm/manifest.json"));
        manifest_paths.push(home.join(".local/share/helium-widevine/WidevineCdm/manifest.json"));
        manifest_paths.push(PathBuf::from("/opt/helium-browser-bin/WidevineCdm/manifest.json"));
        if let Ok(rd) = fs::read_dir(home.join(".config/net.imput.helium/WidevineCdm")) {
            for e in rd.flatten() {
                manifest_paths.push(e.path().join(format!("_platform_specific/{arch_plat}/manifest.json")));
                manifest_paths.push(e.path().join("manifest.json"));
            }
        }
    }

    let mut installed_ver: Option<String> = None;
    for mp in manifest_paths {
        if let Ok(txt) = fs::read_to_string(&mp)
            && let Ok(val) = serde_json::from_str::<serde_json::Value>(&txt)
                && let Some(v) = val.get("version").and_then(|x| x.as_str()) {
                    installed_ver = Some(v.to_string());
                    break;
                }
    }
    let Some(cur_ver) = installed_ver else {
        return Ok(Vec::new());
    };
    let Some(curl) = find_in_path("curl") else {
        return Ok(Vec::new());
    };
    let res = run_low_prio_bounded(
        &curl,
        &["-fsSL", "--proto", "=https", "--proto-redir", "=https", "--max-time", "5", "https://dl.google.com/widevine-cdm/versions.txt"],
        None,
        6,
    )
    .map_err(|e| format!("widevine: {e}"))?;
    if !res.status.success() {
        return Err(format_cmd_error("widevine", &res));
    }
    let latest = String::from_utf8_lossy(&res.stdout)
        .lines()
        .map(str::trim).rfind(|l| !l.is_empty())
        .unwrap_or("")
        .to_string();
    if !latest.is_empty() && crate::util::is_newer_version(&cur_ver, &latest) {
        let mut c = RawCandidate::new(
            "widevine",
            "application",
            Some("widevine".into()),
            "widevine-cdm",
            "Tarayıcı Widevine CDM DRM bileşeni",
            cur_ver,
            latest,
            0,
            true,
        );
        c.preferred_name = Some("Widevine CDM".to_string());
        return Ok(vec![c]);
    }
    Ok(Vec::new())
}

pub fn parse_gnome_extensions_update_info(
    json_body: &str,
    installed_meta: &HashMap<String, (String, String)>,
) -> Vec<RawCandidate> {
    let Ok(val) = serde_json::from_str::<serde_json::Value>(json_body) else {
        return Vec::new();
    };
    let Some(obj) = val.as_object() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (uuid, action) in obj {
        if action.as_str() != Some("upgrade") {
            continue;
        }
        let (name, cur_ver) = installed_meta
            .get(uuid)
            .cloned()
            .unwrap_or_else(|| (uuid.clone(), "installed".to_string()));
        let mut c = RawCandidate::new(
            "gnome-extensions",
            "application",
            Some("gnome-shell".into()),
            uuid.clone(),
            "GNOME Shell uzantısı (extensions.gnome.org)",
            cur_ver,
            "yeni sürüm",
            0,
            true,
        );
        c.preferred_name = Some(name);
        out.push(c);
    }
    out
}

fn percent_encode_query_val(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 2);
    for b in s.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(b as char),
            _ => out.push_str(&format!("%{b:02X}")),
        }
    }
    out
}

fn scan_gnome_extensions() -> Result<Vec<RawCandidate>, String> {
    if find_in_path("gnome-extensions").is_none() {
        return Ok(Vec::new());
    }
    let Some(home) = std::env::var_os("HOME").map(PathBuf::from) else {
        return Ok(Vec::new());
    };
    let ext_dir = home.join(".local/share/gnome-shell/extensions");
    if !ext_dir.is_dir() {
        return Ok(Vec::new());
    }
    let shell_ver = crate::util::detect_gnome_shell_major();

    let mut installed_payload = serde_json::Map::new();
    let mut meta_map: HashMap<String, (String, String)> = HashMap::new();

    if let Ok(rd) = fs::read_dir(&ext_dir) {
        for entry in rd.flatten() {
            let mf = entry.path().join("metadata.json");
            let Ok(txt) = fs::read_to_string(&mf) else {
                continue;
            };
            let Ok(val) = serde_json::from_str::<serde_json::Value>(&txt) else {
                continue;
            };
            let Some(uuid) = val.get("uuid").and_then(|v| v.as_str()) else {
                continue;
            };
            if uuid.ends_with("@local") {
                continue;
            }
            let Some(ver_num) = val
                .get("version")
                .and_then(|v| v.as_u64().or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok())))
            else {
                continue;
            };
            let name = val
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or(uuid)
                .to_string();
            let ver_display = val
                .get("version-name")
                .and_then(|v| v.as_str())
                .map(str::to_string)
                .unwrap_or_else(|| format!("v{ver_num}"));
            meta_map.insert(uuid.to_string(), (name, ver_display));
            installed_payload.insert(uuid.to_string(), serde_json::json!({ "version": ver_num }));
        }
    }

    if installed_payload.is_empty() {
        return Ok(Vec::new());
    }
    let Some(curl) = find_in_path("curl") else {
        return Ok(Vec::new());
    };
    let json_str = serde_json::to_string(&serde_json::Value::Object(installed_payload)).unwrap_or_default();
    let url = format!(
        "https://extensions.gnome.org/update-info/?shell_version={}",
        percent_encode_query_val(&shell_ver)
    );
    let out = run_low_prio_bounded(
        &curl,
        &[
            "-fsSL",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--max-time",
            "6",
            "-X",
            "POST",
            "-H",
            "Content-Type: application/json",
            "-d",
            &json_str,
            &url,
        ],
        None,
        8,
    )
    .map_err(|e| format!("gnome-extensions: {e}"))?;
    if !out.status.success() {
        return Err(format_cmd_error("gnome-extensions", &out));
    }
    Ok(parse_gnome_extensions_update_info(
        &String::from_utf8_lossy(&out.stdout),
        &meta_map,
    ))
}

fn scan_aur_out_of_date() -> Vec<(String, String, String)> {
    let Some(pac) = find_in_path("pacman") else {
        return Vec::new();
    };
    let Some(curl) = find_in_path("curl") else {
        return Vec::new();
    };
    let Ok(qm) = run_low_prio_bounded(&pac, &["-Qm"], None, 4) else {
        return Vec::new();
    };
    if !qm.status.success() {
        return Vec::new();
    }
    let mut local_pkgs = Vec::new();
    for line in String::from_utf8_lossy(&qm.stdout).lines() {
        let mut p = line.split_whitespace();
        if let (Some(name), Some(ver)) = (p.next(), p.next()) {
            local_pkgs.push((name.to_string(), ver.to_string()));
        }
    }
    if local_pkgs.is_empty() {
        return Vec::new();
    }
    let mut aur_map: HashMap<String, (String, bool)> = HashMap::new();
    for chunk in local_pkgs.chunks(50) {
        let query: String = chunk
            .iter()
            .map(|(n, _)| format!("arg[]={}", percent_encode_query_val(n)))
            .collect::<Vec<_>>()
            .join("&");
        let url = format!("https://aur.archlinux.org/rpc/v5/info?{query}");
        let Ok(res) = run_low_prio_bounded(
            &curl,
            &["-fsSL", "--proto", "=https", "--proto-redir", "=https", "--max-time", "6", &url],
            None,
            7,
        ) else {
            continue;
        };
        if !res.status.success() {
            continue;
        }
        let Ok(val) = serde_json::from_slice::<serde_json::Value>(&res.stdout) else {
            continue;
        };
        if let Some(arr) = val.get("results").and_then(|r| r.as_array()) {
            for r in arr {
                if let (Some(n), Some(v)) = (
                    r.get("Name").and_then(|x| x.as_str()),
                    r.get("Version").and_then(|x| x.as_str()),
                ) {
                    let ood = r.get("OutOfDate").is_some_and(|x| !x.is_null());
                    aur_map.insert(n.to_string(), (v.to_string(), ood));
                }
            }
        }
    }
    let mut out = Vec::new();
    for (name, cur) in local_pkgs {
        if let Some((aur_v, ood)) = aur_map.get(&name)
            && *ood {
                out.push((name, cur, aur_v.clone()));
            }
    }
    out
}

fn assets_config_default_path() -> PathBuf {
    crate::paths::default_assets_path()
}

/// Runs a full parallel read-only scan using the user's saved `RefitSettings` (`~/.config/refit/settings.json`).
fn scan_antigravity_updates() -> Result<Vec<RawCandidate>, String> {
    let Some(curl) = find_in_path("curl") else {
        return Ok(Vec::new());
    };
    let mut out_items = Vec::new();
    let mut errs = Vec::new();

    std::thread::scope(|s| {
        let h_app = s.spawn(|| -> (Option<RawCandidate>, Option<String>) {
            let Some(install) = crate::antigravity::detect_antigravity_app() else {
                return (None, None);
            };
            let manifest_url = crate::antigravity::manifest_url_for_arch();
            let res = run_low_prio_bounded(
                &curl,
                &[
                    "-fsSL",
                    "--proto",
                    "=https",
                    "--proto-redir",
                    "=https",
                    "--max-time",
                    "8",
                    "-H",
                    "x-app-version: 0.0.0",
                    &manifest_url,
                ],
                None,
                10,
            );
            match res {
                Ok(out) if out.status.success() => {
                    let yaml = String::from_utf8_lossy(&out.stdout);
                    if let Some(manifest) = crate::antigravity::parse_manifest(&yaml)
                        && crate::antigravity::is_newer_semver(install.version(), &manifest.version) {
                            let size_bytes = manifest.estimated_download_bytes(&install);
                            let mut c = RawCandidate::new(
                                "antigravity",
                                "application",
                                Some("antigravity".into()),
                                "antigravity-app",
                                install.summary(),
                                install.version().to_string(),
                                manifest.version,
                                size_bytes,
                                true,
                            );
                            c.preferred_name = Some("Antigravity 2.0".to_string());
                            return (Some(c), None);
                        }
                    (None, None)
                }
                Ok(out) => (None, Some(format_cmd_error("antigravity-app", &out))),
                Err(e) => (None, Some(format!("antigravity-app: {e}"))),
            }
        });

        let h_cli = s.spawn(|| -> (Option<RawCandidate>, Option<String>) {
            let Some(agy_bin) = find_user_tool("agy").or_else(|| find_in_path("agy")) else {
                return (None, None);
            };
            let Ok(ver_out) = run_low_prio_bounded(&agy_bin, &["--version"], None, 4) else {
                return (None, None);
            };
            if !ver_out.status.success() {
                return (None, None);
            }
            let raw_ver = String::from_utf8_lossy(&ver_out.stdout);
            let cur_cli_ver = crate::antigravity::parse_cli_version_banner(&raw_ver)
                .unwrap_or_else(|| raw_ver.lines().next().unwrap_or("").trim().trim_start_matches('v').to_string());
            if cur_cli_ver.is_empty() {
                return (None, None);
            }
            if let Some(body) = crate::http::http_get_cached(crate::antigravity::CLI_UPDATER_URL, 1800, false, 8, None)
                && let Some(latest_cli) = crate::antigravity::parse_cli_version_banner(&body)
                    && crate::antigravity::is_newer_semver(&cur_cli_ver, &latest_cli) {
                        let mut c = RawCandidate::new(
                            "antigravity",
                            "developer",
                            Some("antigravity".into()),
                            "antigravity-cli",
                            "Google Antigravity komut satırı arayüzü (agy)",
                            cur_cli_ver,
                            latest_cli,
                            0,
                            true,
                        );
                        c.preferred_name = Some("Antigravity CLI (agy)".to_string());
                        return (Some(c), None);
                    }
            (None, None)
        });

        if let Ok((cand, err)) = h_app.join() {
            if let Some(c) = cand {
                out_items.push(c);
            }
            if let Some(e) = err {
                errs.push(e);
            }
        }
        if let Ok((cand, err)) = h_cli.join() {
            if let Some(c) = cand {
                out_items.push(c);
            }
            if let Some(e) = err {
                errs.push(e);
            }
        }
    });

    if out_items.is_empty() && !errs.is_empty() {
        Err(errs.join("; "))
    } else {
        Ok(out_items)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ScanScope {
    Full,
    UpdatesOnly,
    Providers(HashSet<String>),
}

pub fn scan_all(user_overrides: &HashMap<String, String>) -> UpdateSnapshot {
    let settings = RefitSettings::load();
    scan_all_with_settings(user_overrides, &settings)
}

/// Runs a bounded-concurrency, idle-priority scan across all enabled & detected providers,
/// plus active desktop icon/cursor/theme/font updates, wired/wireless/Bluetooth hardware & drivers, and System Harmony.
pub fn scan_all_with_settings(user_overrides: &HashMap<String, String>, settings: &RefitSettings) -> UpdateSnapshot {
    scan_all_scoped(user_overrides, settings, ScanScope::Full, None)
}

pub fn scan_all_scoped(
    user_overrides: &HashMap<String, String>,
    settings: &RefitSettings,
    scope: ScanScope,
    previous: Option<&UpdateSnapshot>,
) -> UpdateSnapshot {
    let t0 = Instant::now();
    let preflight = run_preflight();
    let icon_resolver = IconResolver::build_cached();
    let ignored_pacman = read_pacman_ignores();
    let provider_catalog = probe_all_providers(settings);

    let detected_providers: Vec<String> = provider_catalog
        .iter()
        .filter(|p| p.detected && p.enabled)
        .map(|p| p.id.clone())
        .collect();

    type TaskFn = Box<dyn FnOnce() -> Result<Vec<RawCandidate>, String> + Send>;
    let mut tasks: VecDeque<TaskFn> = VecDeque::new();

    let filter_set = match &scope {
        ScanScope::Providers(set) => Some(set),
        _ => None,
    };
    let is_active = |id: &str| {
        provider_catalog.iter().any(|p| p.id == id && p.detected && p.enabled)
            && filter_set.is_none_or(|s| s.contains(id))
    };

    // 1. Primary OS Provider (Arch / CachyOS pacman)
    if is_active("pacman") {
        if let Some(bin) = find_in_path("checkupdates") {
            tasks.push_back(Box::new(move || match run_low_prio_bounded(&bin, &[], None, 25) {
                Ok(out) if out.status.code() == Some(0) || out.status.code() == Some(2) => {
                    Ok(parse_pacman_like(&String::from_utf8_lossy(&out.stdout), "pacman"))
                }
                Ok(out) => Err(format_cmd_error("pacman (checkupdates)", &out)),
                Err(e) => Err(format!("pacman: {e}")),
            }));
        } else if let Some(pac) = find_in_path("pacman") {
            tasks.push_back(Box::new(move || {
                let out = run_low_prio_bounded(&pac, &["-Qu"], None, 10).map_err(|e| format!("pacman: {e}"))?;
                if out.status.code() == Some(0)
                    || (out.status.code() == Some(1) && String::from_utf8_lossy(&out.stderr).trim().is_empty())
                {
                    Ok(parse_pacman_like(&String::from_utf8_lossy(&out.stdout), "pacman"))
                } else {
                    Err(format_cmd_error("pacman", &out))
                }
            }));
        }
    }

    // 2. AUR (deduplicated: first enabled of paru / yay / pikaur)
    let check_aur_devel = settings.check_aur_devel;
    for aur_name in ["paru", "yay", "pikaur"] {
        if is_active(aur_name)
            && let Some(bin) = find_in_path(aur_name) {
                tasks.push_back(Box::new(move || {
                    let args: &[&str] = if check_aur_devel && matches!(aur_name, "paru" | "yay") {
                        &["-Qua", "--devel"]
                    } else {
                        &["-Qua"]
                    };
                    let out = run_low_prio_bounded(&bin, args, None, 22)
                        .map_err(|e| format!("{aur_name}: {e}"))?;
                    if out.status.code() == Some(0)
                        || (out.status.code() == Some(1) && String::from_utf8_lossy(&out.stderr).trim().is_empty())
                    {
                        Ok(parse_pacman_like(&String::from_utf8_lossy(&out.stdout), aur_name))
                    } else {
                        Err(format_cmd_error(aur_name, &out))
                    }
                }));
                break;
            }
    }

    // 3. Universal Apps & Firmware (flatpak, snap, fwupd, brew)
    if is_active("flatpak")
        && let Some(bin) = find_in_path("flatpak") {
            tasks.push_back(Box::new(move || scan_flatpak_updates(&bin)));
        }
    if is_active("snap") {
        tasks.push_back(Box::new(query_snapd_socket));
    }
    if is_active("fwupd")
        && let Some(bin) = find_in_path("fwupdmgr") {
            tasks.push_back(Box::new(move || {
                let out = run_low_prio_bounded(&bin, &["get-updates", "--json"], None, 10)
                    .map_err(|e| format!("fwupd: {e}"))?;
                // fwupdmgr exits 2 when there are no firmware updates available
                if !matches!(out.status.code(), Some(0) | Some(2)) {
                    return Err(format_cmd_error("fwupd", &out));
                }
                let mut list = Vec::new();
                if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&out.stdout)
                    && let Some(devs) = val.get("Devices").and_then(|d| d.as_array()) {
                        for dev in devs {
                            let name = dev.get("Name").and_then(|v| v.as_str()).unwrap_or("Firmware");
                            let cur = dev.get("Version").and_then(|v| v.as_str()).unwrap_or("");
                            if let Some(rel) = dev.get("Releases").and_then(|r| r.as_array()).and_then(|a| a.first()) {
                                list.push(RawCandidate::new(
                                    "fwupd",
                                    "firmware",
                                    None,
                                    name,
                                    rel.get("Summary").and_then(|v| v.as_str()).unwrap_or("Hardware firmware"),
                                    cur,
                                    rel.get("Version").and_then(|v| v.as_str()).unwrap_or(""),
                                    rel.get("Size").and_then(|v| v.as_u64()).unwrap_or(0),
                                    true,
                                ));
                            }
                        }
                    }
                Ok(list)
            }));
        }

    // 4. Runtimes & Developer Toolchains
    if is_active("bun")
        && let Some(bin) = find_user_tool("bun") {
            tasks.push_back(Box::new(move || scan_bun_global(&bin)));
        }
    if is_active("npm")
        && let Some(bin) = find_user_tool("npm") {
            tasks.push_back(Box::new(move || {
                let out = run_low_prio_bounded(&bin, &["-g", "outdated", "--json", "--long"], None, 12)
                    .map_err(|e| format!("npm: {e}"))?;
                let stdout = String::from_utf8_lossy(&out.stdout);
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(&stdout)
                    && let Some(err_obj) = val.get("error").and_then(|e| e.as_object()) {
                        let code = err_obj.get("code").and_then(|v| v.as_str()).unwrap_or("ERR");
                        let sum = err_obj.get("summary").and_then(|v| v.as_str()).unwrap_or("outdated failed");
                        return Err(format!("npm: {code} {sum}"));
                    }
                if !matches!(out.status.code(), Some(0) | Some(1)) {
                    return Err(format_cmd_error("npm", &out));
                }
                Ok(parse_node_outdated_json(&stdout, "npm"))
            }));
        }
    if is_active("pnpm")
        && let Some(bin) = find_user_tool("pnpm") {
            tasks.push_back(Box::new(move || {
                let out = run_low_prio_bounded(&bin, &["-g", "outdated", "--json"], None, 12)
                    .map_err(|e| format!("pnpm: {e}"))?;
                let stdout = String::from_utf8_lossy(&out.stdout);
                if let Ok(val) = serde_json::from_str::<serde_json::Value>(&stdout)
                    && let Some(err_obj) = val.get("error").and_then(|e| e.as_object()) {
                        let code = err_obj.get("code").and_then(|v| v.as_str()).unwrap_or("ERR");
                        let sum = err_obj.get("summary").and_then(|v| v.as_str()).unwrap_or("outdated failed");
                        return Err(format!("pnpm: {code} {sum}"));
                    }
                if !matches!(out.status.code(), Some(0) | Some(1)) {
                    return Err(format_cmd_error("pnpm", &out));
                }
                Ok(parse_node_outdated_json(&stdout, "pnpm"))
            }));
        }
    if is_active("cargo")
        && let Some(bin) = find_user_tool("cargo") {
            tasks.push_back(Box::new(move || scan_cargo_global(&bin)));
        }
    if is_active("rustup")
        && let Some(bin) = find_user_tool("rustup") {
            tasks.push_back(Box::new(move || {
                let out = run_low_prio_bounded(&bin, &["check"], None, 12)
                    .map_err(|e| format!("rustup: {e}"))?;
                if !out.status.success() {
                    return Err(format_cmd_error("rustup", &out));
                }
                let mut list = Vec::new();
                for line in String::from_utf8_lossy(&out.stdout).lines() {
                    if let Some((tc, rest)) = line.split_once(" - Update available : ")
                        && let Some((old_v, new_v)) = rest.split_once(" -> ") {
                            list.push(RawCandidate::new(
                                "rustup",
                                "developer",
                                Some("rust".into()),
                                format!("rustup-{}", tc.trim()),
                                format!("Rust toolchain ({})", tc.trim()),
                                old_v.trim(),
                                new_v.trim(),
                                0,
                                true,
                            ));
                        }
                }
                Ok(list)
            }));
        }
    if is_active("brew")
        && let Some(bin) = find_user_tool("brew") {
            tasks.push_back(Box::new(move || {
                let out = run_low_prio_bounded(&bin, &["outdated", "--json=v2"], None, 15)
                    .map_err(|e| format!("brew: {e}"))?;
                if !out.status.success() {
                    return Err(format_cmd_error("brew", &out));
                }
                Ok(parse_brew_outdated_json(&String::from_utf8_lossy(&out.stdout)))
            }));
        }
    if is_active("mise")
        && let Some(bin) = find_user_tool("mise") {
            tasks.push_back(Box::new(move || {
                let out = run_low_prio_bounded(&bin, &["outdated", "--json"], None, 10)
                    .map_err(|e| format!("mise: {e}"))?;
                if !out.status.success() {
                    return Err(format_cmd_error("mise", &out));
                }
                Ok(parse_mise_outdated_json(&String::from_utf8_lossy(&out.stdout)))
            }));
        }
    if is_active("composer")
        && let Some(bin) = find_user_tool("composer")
            && std::env::var_os("HOME").is_some_and(|h| PathBuf::from(h).join(".config/composer/composer.json").is_file()) {
                tasks.push_back(Box::new(move || {
                    let out = run_low_prio_bounded(&bin, &["global", "outdated", "--format=json"], None, 10)
                        .map_err(|e| format!("composer: {e}"))?;
                    if !out.status.success() {
                        return Err(format_cmd_error("composer", &out));
                    }
                    Ok(parse_composer_outdated_json(&String::from_utf8_lossy(&out.stdout)))
                }));
            }
    if is_active("gem")
        && let Some(bin) = find_user_tool("gem") {
            let has_gem_dir = std::env::var_os("HOME").is_some_and(|h| {
                let p = PathBuf::from(h);
                p.join(".local/share/gem").is_dir() || p.join(".gem").is_dir()
            });
            if has_gem_dir {
                tasks.push_back(Box::new(move || {
                    let out = run_low_prio_bounded(&bin, &["outdated", "--user-install"], None, 10)
                        .map_err(|e| format!("gem: {e}"))?;
                    if !out.status.success() {
                        return Err(format_cmd_error("gem", &out));
                    }
                    Ok(parse_gem_outdated(&String::from_utf8_lossy(&out.stdout)))
                }));
            }
        }
    if is_active("deno")
        && let Some(bin) = find_user_tool("deno") {
            tasks.push_back(Box::new(move || {
                let out = run_low_prio_bounded(&bin, &["upgrade", "--dry-run"], None, 10)
                    .map_err(|e| format!("deno: {e}"))?;
                if !out.status.success() {
                    return Err(format_cmd_error("deno", &out));
                }
                let combined = format!(
                    "{}\n{}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                );
                if let Some(line) = combined.lines().find(|l| l.contains("Found latest version")) {
                    let new_v = line
                        .split_whitespace()
                        .last()
                        .unwrap_or("latest")
                        .trim_start_matches('v')
                        .trim_end_matches('.');
                    if let Some(cur_v) = run_low_prio_bounded(&bin, &["--version"], None, 4)
                        .ok()
                        .and_then(|o| {
                            String::from_utf8_lossy(&o.stdout)
                                .lines()
                                .next()
                                .and_then(|l| l.split_whitespace().nth(1))
                                .map(str::to_string)
                        })
                        && crate::util::is_newer_version(&cur_v, new_v) {
                        return Ok(vec![RawCandidate::new(
                            "deno",
                            "developer",
                            Some("deno".into()),
                            "deno",
                            "Deno çalışma zamanı",
                            cur_v,
                            new_v,
                            0,
                            true,
                        )]);
                        }
                }
                Ok(Vec::new())
            }));
        }

    // 4b. Google Antigravity Desktop App & CLI
    if is_active("antigravity") {
        tasks.push_back(Box::new(scan_antigravity_updates));
    }

    // 4c. Python (uv, pipx), .NET (dotnet), Widevine CDM (read-only), and GNOME Shell Extensions
    let include_pre = settings.include_prereleases;
    if is_active("uv")
        && let Some(bin) = find_user_tool("uv") {
            tasks.push_back(Box::new(move || scan_uv_tools(&bin, include_pre)));
        }
    if is_active("pipx")
        && let Some(bin) = find_user_tool("pipx") {
            tasks.push_back(Box::new(move || scan_pipx_tools(&bin, include_pre)));
        }
    if is_active("dotnet")
        && let Some(bin) = find_user_tool("dotnet") {
            tasks.push_back(Box::new(move || scan_dotnet_global(&bin)));
        }
    if is_active("widevine") {
        tasks.push_back(Box::new(scan_widevine_readonly));
    }
    if is_active("gnome-extensions") && settings.check_gnome_extensions {
        tasks.push_back(Box::new(scan_gnome_extensions));
    }

    // Execute provider tasks via bounded worker pool + run Hardware & Harmony audits in parallel!
    let queue = Mutex::new(tasks);
    let raw_all = Mutex::new(Vec::<RawCandidate>::new());
    let errors = Mutex::new(Vec::<String>::new());
    let hw_slot = Mutex::new(None);
    let harmony_slot = Mutex::new(None);
    let cleanup_slot = Mutex::new(None);
    let discovery_slot = Mutex::new(None);

    let theme_slot = Mutex::new(None);
    let custom_assets = load_assets_config(&assets_config_default_path());
    let run_themes = filter_set.is_none_or(|s| s.contains("desktop-themes") || s.contains("hatter"));
    let has_aur = is_active("paru") || is_active("yay") || is_active("pikaur");
    let worker_count = queue.lock().unwrap().len().clamp(1, 8);

    let q_ref = &queue;
    let raw_ref = &raw_all;
    let err_ref = &errors;
    let hw_ref = &hw_slot;
    let harm_ref = &harmony_slot;
    let clean_ref = &cleanup_slot;
    let disc_ref = &discovery_slot;
    let theme_ref = &theme_slot;
    let assets_ref = &custom_assets;
    let icon_ref = &icon_resolver;

    std::thread::scope(|scope_th| {
        if matches!(scope, ScanScope::Full) {
            scope_th.spawn(move || {
                *hw_ref.lock().unwrap() = Some(scan_hardware_and_drivers(settings));
            });
            scope_th.spawn(move || {
                *harm_ref.lock().unwrap() = Some(run_system_harmony_audit(settings));
            });
            scope_th.spawn(move || {
                *clean_ref.lock().unwrap() = Some(crate::cleanup::scan_cleanup_candidates(settings));
            });
            scope_th.spawn(move || {
                let aur_ood = if has_aur { scan_aur_out_of_date() } else { Vec::new() };
                *disc_ref.lock().unwrap() = Some(crate::discovery::discover_apps_and_radar(settings, &aur_ood, icon_ref));
            });
        }
        if run_themes {
            scope_th.spawn(move || {
                let empty_os = HashSet::new();
                *theme_ref.lock().unwrap() = Some(scan_active_desktop_themes(settings, &empty_os, assets_ref));
            });
        }

        for _ in 0..worker_count {
            scope_th.spawn(move || loop {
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
    let (discovered_apps, upstream_advisories) = if matches!(scope, ScanScope::Full) {
        let (da, ua, appimage_cands) = discovery_slot
            .into_inner()
            .unwrap()
            .unwrap_or_default();
        raw_vec.extend(appimage_cands);
        (da, ua)
    } else if let Some(prev) = previous {
        (prev.discovered_apps.clone(), prev.upstream_advisories.clone())
    } else {
        (Vec::new(), Vec::new())
    };

    // Merge theme scan results (and correlate pending OS theme packages if any)
    let os_pending_names: HashSet<String> = raw_vec.iter().map(|c| c.raw_name.clone()).collect();
    let (mut active_themes, theme_candidates) = if let Some(res) = theme_slot.into_inner().unwrap() {
        res
    } else if let Some(prev) = previous {
        (prev.active_themes.clone(), Vec::new())
    } else {
        (Vec::new(), Vec::new())
    };
    for th in &mut active_themes {
        if th.source_kind == "system_package"
            && let Some((_, pkg_name)) = th.owner_detail.split_once(':')
                && os_pending_names.contains(pkg_name) {
                    th.update_available = true;
                    th.latest_version = Some("depo güncellemesi hazır".into());
                    th.update_item_id = Some(format!("pacman:{pkg_name}"));
                }
    }
    raw_vec.extend(theme_candidates);

    let haskell_bloat = crate::cleanup::analyze_haskell_bloat();

    let mut items: Vec<UpdateItem> = raw_vec
        .into_iter()
        .map(|mut cand| {
            if cand.provider == "pacman"
                && let Some(ref hb) = haskell_bloat
                && (cand.raw_name.starts_with("haskell-")
                    || cand.raw_name.starts_with("hslua-")
                    || cand.raw_name == "ghc-libs"
                    || hb.anchor_packages.contains(&cand.raw_name))
            {
                let anchors = hb.anchor_packages.join(", ");
                if cand.sub_group.is_none() {
                    cand.sub_group = Some(format!("Haskell Kütüphane Yığını ({anchors})"));
                }
                cand.advisories.push(format!(
                    "Bu paket `{anchors}` nedeniyle kurulu (toplam {} Haskell paketi · ~{} MiB). İhtiyacınız yoksa Sistem Uyumu veya Temizlik sekmesinden tüm Haskell yığınını tek tıkla kaldırabilirsiniz.",
                    hb.haskell_pkg_count,
                    hb.total_bytes / (1024 * 1024)
                ));
            }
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
                    appstream_name: cand.preferred_name.as_deref(),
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

            let full_id = cand
                .unique_id
                .unwrap_or_else(|| format!("{}:{}", cand.provider, cand.raw_name));
            let held = (cand.provider == "pacman" && ignored_pacman.matches_pkg(&cand.raw_name))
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

    if let ScanScope::Providers(ref target_set) = scope
        && let Some(prev) = previous {
            for old_item in &prev.items {
                if !target_set.contains(&old_item.provider) {
                    items.push(old_item.clone());
                }
            }
        }

    items.sort_by(|a, b| a.urgency.rank().cmp(&b.urgency.rank()).then(a.display_name.cmp(&b.display_name)));

    let generated_at_epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let (hardware_audit, harmony_report, cleanup_report) = if scope == ScanScope::Full {
        (
            hw_slot.into_inner().unwrap().unwrap_or_default(),
            harmony_slot.into_inner().unwrap().unwrap_or_default(),
            cleanup_slot.into_inner().unwrap().unwrap_or_default(),
        )
    } else if let Some(prev) = previous {
        (
            prev.hardware_audit.clone(),
            prev.harmony_report.clone(),
            prev.cleanup_report.clone(),
        )
    } else {
        (
            HardwareAuditReport::default(),
            HarmonyReport::default(),
            crate::cleanup::CleanupReport::default(),
        )
    };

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
        hardware_audit,
        harmony_report,
        discovered_apps,
        upstream_advisories,
        cleanup_report,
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

        // User-prefix location must NEVER be hidden even if a separate system copy exists
        assert!(!is_os_managed_node_pkg(
            "@google/gemini-cli",
            Some("/home/mo4tal/.npm-global/lib/node_modules/@google/gemini-cli")
        ));
        assert!(is_os_managed_node_pkg(
            "@google/gemini-cli",
            Some("/usr/lib/node_modules/@google/gemini-cli")
        ));
    }

    #[test]
    fn uv_dotnet_and_gnome_extension_parsers_work() {
        let uv_out = "ruff v0.8.0\nblack v24.10.0\n- extra\n";
        assert_eq!(
            parse_uv_tool_list(uv_out),
            vec![
                ("ruff".to_string(), "0.8.0".to_string()),
                ("black".to_string(), "24.10.0".to_string()),
            ]
        );

        let dn_out = "Package Id      Version      Commands\n-------------------------------------\ndotnet-ef       8.0.10       dotnet-ef\n";
        assert_eq!(
            parse_dotnet_tool_list(dn_out),
            vec![("dotnet-ef".to_string(), "8.0.10".to_string())]
        );

        let mut meta = HashMap::new();
        meta.insert("blur-my-shell@aunetx".to_string(), ("Blur my Shell".to_string(), "v78".to_string()));
        let ego_json = r#"{"blur-my-shell@aunetx":"upgrade","caffeine@patapon.info":"none"}"#;
        let parsed = parse_gnome_extensions_update_info(ego_json, &meta);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].provider, "gnome-extensions");
        assert_eq!(parsed[0].preferred_name.as_deref(), Some("Blur my Shell"));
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
        assert_eq!(
            parse_cargo_search_version("warning: custom registry\nripgrep = \"14.1.1\" # Fast grep", "ripgrep"),
            Some("14.1.1".to_string())
        );
        assert_eq!(parse_gem_outdated("rubocop (1.68.0 < 1.69.1)\n")[0].new_version, "1.69.1");
        assert_eq!(
            parse_composer_outdated_json(r#"{"installed":[{"name":"laravel/installer","version":"5.9.0","latest":"5.10.0"}]}"#)[0].raw_name,
            "laravel/installer"
        );
    }

    #[test]
    fn flatpak_multi_branch_commit_diff_and_human_size_parse_cleanly() {
        assert_eq!(parse_human_size_bytes("131.3\u{00a0}MB"), 131_300_000);
        assert_eq!(parse_human_size_bytes("15,7 MB"), 15_700_000);
        assert_eq!(parse_human_size_bytes("282.8 kB"), 282_800);
        assert_eq!(parse_human_size_bytes("1.5 GiB"), 1_610_612_736);

        let installed_tsv = "\
dev.vencord.Vesktop\t1.7.0\tstable\t0affde7d8f2b\tsystem\tdev.vencord.Vesktop/x86_64/stable
moe.kopuz.kopuz\t1.0.1\tstable\t83ade9071e80\tsystem\tmoe.kopuz.kopuz/x86_64/stable
org.freedesktop.Platform.GL.default\t26.2.7\t26.08\taaaa11112222\tsystem\torg.freedesktop.Platform.GL.default/x86_64/26.08
org.freedesktop.Platform.GL.default\t26.2.7\t26.08-extra\tbbbb33334444\tsystem\torg.freedesktop.Platform.GL.default/x86_64/26.08-extra
org.freedesktop.Platform.codecs-extra\t\t26.08-extra\tcccc55556666\tsystem\torg.freedesktop.Platform.codecs-extra/x86_64/26.08-extra
";
        let installed = parse_flatpak_installed(installed_tsv);

        let remote_tsv = "\
dev.vencord.Vesktop\tVesktop\t1.7.2\tstable\t4deb8aaa0873\tapp/dev.vencord.Vesktop/x86_64/stable\t131.3\u{00a0}MB\tflathub
moe.kopuz.kopuz\tKopuz\t1.0.1\tstable\t01f356be17ab\tapp/moe.kopuz.kopuz/x86_64/stable\t74.9\u{00a0}MB\tflathub
org.freedesktop.Platform.GL.default\tMesa\t26.2.8\t26.08\t90422795ed84\truntime/org.freedesktop.Platform.GL.default/x86_64/26.08\t150.5\u{00a0}MB\tflathub
org.freedesktop.Platform.GL.default\tMesa (Extra)\t26.2.8\t26.08-extra\tb813cff50f1c\truntime/org.freedesktop.Platform.GL.default/x86_64/26.08-extra\t150.6\u{00a0}MB\tflathub
org.freedesktop.Platform.codecs-extra\tCodecs Extra Extension\t\t26.08-extra\tef2593c3ffc5\truntime/org.freedesktop.Platform.codecs-extra/x86_64/26.08-extra\t15.7\u{00a0}MB\tflathub
";
        let parsed = parse_flatpak_remote_updates(remote_tsv, "system", &installed);
        assert_eq!(parsed.len(), 5);

        // Normal version bump
        assert_eq!(parsed[0].raw_name, "dev.vencord.Vesktop");
        assert_eq!(parsed[0].preferred_name.as_deref(), Some("Vesktop"));
        assert_eq!(parsed[0].current_version, "1.7.0");
        assert_eq!(parsed[0].new_version, "1.7.2");
        assert_eq!(parsed[0].download_bytes, 131_300_000);
        assert_eq!(parsed[0].unique_id.as_deref(), Some("flatpak:system:dev.vencord.Vesktop/x86_64/stable"));

        // Commit-only rebuild with same version string
        assert_eq!(parsed[1].current_version, "1.0.1 (83ade907)");
        assert_eq!(parsed[1].new_version, "1.0.1 (01f356be)");

        // Two branches of the same runtime ID MUST NOT collide!
        assert_ne!(parsed[2].unique_id, parsed[3].unique_id);
        assert_eq!(parsed[2].preferred_name.as_deref(), Some("Mesa"));
        assert_eq!(parsed[3].preferred_name.as_deref(), Some("Mesa (Extra)"));

        // Empty remote version falls back to branch + commit hash
        assert_eq!(parsed[4].current_version, "26.08-extra (cccc5555)");
        assert_eq!(parsed[4].new_version, "26.08-extra (ef2593c3)");
    }

    #[test]
    fn node_brew_and_snapd_chunked_parsers_avoid_downgrades() {
        let npm_next = r#"{"vite":{"current":"6.0.0-next.1","latest":"5.4.0"}}"#;
        assert!(parse_node_outdated_json(npm_next, "npm").is_empty());

        let brew_json = r#"{"formulae":[{"name":"ripgrep","installed_versions":["14.1.0"],"current_version":"14.1.1"}],"casks":[{"name":"ghostty","installed_versions":["1.0.0"],"current_version":"1.1.0"}]}"#;
        let brew = parse_brew_outdated_json(brew_json);
        assert_eq!(brew.len(), 2);
        assert_eq!(brew[1].raw_name, "ghostty");
        assert_eq!(brew[1].category, "application");

        let chunked = "4\r\n{\"re\r\n9\r\nsult\":[]}\r\n0\r\n\r\n";
        assert_eq!(decode_http_chunked(chunked).as_deref(), Some("{\"result\":[]}"));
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
