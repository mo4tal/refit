// SPDX-License-Identifier: GPL-3.0-or-later
// Comprehensive Active & Installed Icon, Cursor, GTK/Shell Theme & Font Observatory
// - Scans BOTH active desktop selections AND all installed user icon/cursor/GTK/font packs.
// - Uses `git ls-remote` (zero GitHub 60/hr API rate limit!), `.refit-manifest.json`, `hatter-update --check`,
//   Git Blob SHA-1 (`git hash-object`) content comparison, and GitHub Release asset resolution.
// - Emits SELECTABLE (`selectable: true`), executable update items backed by `theme_updater.rs`.

use crate::assets::CustomAssetSpec;
use crate::preflight::{find_in_path, find_user_tool, run_cmd_timeout};
use crate::providers::RawCandidate;
use crate::settings::RefitSettings;
use crate::theme_updater::{git_blob_sha1_hex, inspect_xcursor_sizes, strip_size_suffix, ThemeInstallManifest};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ActiveThemeStatus {
    /// "icon_theme" | "cursor_theme" | "gtk_theme" | "shell_theme" | "ui_font" | "monospace_font" | "user_font"
    pub role: String,
    pub role_label: String,
    pub active_name: String,
    #[serde(default)]
    pub is_active: bool,
    pub resolved_path: Option<String>,
    /// "hatter_managed" | "system_package" | "git_repo" | "release_archive" | "source_tarball" | "generated_local" | "user_local" | "builtin"
    pub source_kind: String,
    pub owner_detail: String,
    pub current_version: String,
    pub latest_version: Option<String>,
    pub update_available: bool,
    pub suggested_upstream_url: Option<String>,
    #[serde(default)]
    pub inherits: Vec<String>,
    #[serde(default)]
    pub missing_inherits: Vec<String>,
    #[serde(default)]
    pub variants: Vec<String>,
    #[serde(default)]
    pub cursor_sizes: Vec<u32>,
    #[serde(default)]
    pub file_count: usize,
    #[serde(default)]
    pub cache_valid: bool,
    /// Matches `UpdateItem.id` (`desktop-themes:...`) when an executable update is ready!
    #[serde(default)]
    pub update_item_id: Option<String>,
}

/// Encoded action payload serialized inside `UpdateItem` / `RawCandidate` or resolved via `ThemeUpdatePlan`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum ThemeUpdateOp {
    HatterManaged {
        target_commit: String,
    },
    GitPull {
        repo_dir: String,
    },
    ArchiveInstall {
        theme_name: String,
        target_dir: String,
        download_url: String,
        source_repo_url: String,
        new_version: String,
        new_commit: Option<String>,
    },
}

struct UpstreamDef {
    needle: &'static str,
    repo_url: &'static str,
    prefer_releases: bool,
}

const KNOWN_THEME_UPSTREAMS: &[UpstreamDef] = &[
    UpstreamDef { needle: "hatter", repo_url: "https://github.com/Mibea/Hatter", prefer_releases: false },
    UpstreamDef { needle: "googledot", repo_url: "https://github.com/ful1e5/Google_Cursor", prefer_releases: true },
    UpstreamDef { needle: "bibata", repo_url: "https://github.com/ful1e5/Bibata_Cursor", prefer_releases: true },
    UpstreamDef { needle: "apple_cursor", repo_url: "https://github.com/ful1e5/apple_cursor", prefer_releases: true },
    UpstreamDef { needle: "fuchsia", repo_url: "https://github.com/ful1e5/fuchsia-cursor", prefer_releases: true },
    UpstreamDef { needle: "breeze_snow", repo_url: "https://github.com/ful1e5/BreezeX_Cursor", prefer_releases: true },
    UpstreamDef { needle: "breezex", repo_url: "https://github.com/ful1e5/BreezeX_Cursor", prefer_releases: true },
    UpstreamDef { needle: "papirus", repo_url: "https://github.com/PapirusDevelopmentTeam/papirus-icon-theme", prefer_releases: false },
    UpstreamDef { needle: "morewaita", repo_url: "https://github.com/somepaulo/MoreWaita", prefer_releases: false },
    UpstreamDef { needle: "whitesur-cursors", repo_url: "https://github.com/vinceliuice/WhiteSur-cursors", prefer_releases: false },
    UpstreamDef { needle: "whitesur", repo_url: "https://github.com/vinceliuice/WhiteSur-icon-theme", prefer_releases: false },
    UpstreamDef { needle: "tela-circle", repo_url: "https://github.com/vinceliuice/Tela-circle-icon-theme", prefer_releases: false },
    UpstreamDef { needle: "tela", repo_url: "https://github.com/vinceliuice/Tela-icon-theme", prefer_releases: false },
    UpstreamDef { needle: "colloid", repo_url: "https://github.com/vinceliuice/Colloid-icon-theme", prefer_releases: false },
    UpstreamDef { needle: "qogir", repo_url: "https://github.com/vinceliuice/Qogir-icon-theme", prefer_releases: false },
    UpstreamDef { needle: "vimix", repo_url: "https://github.com/vinceliuice/vimix-icon-theme", prefer_releases: false },
    UpstreamDef { needle: "fluent", repo_url: "https://github.com/vinceliuice/Fluent-icon-theme", prefer_releases: false },
    UpstreamDef { needle: "orafire", repo_url: "https://github.com/oranchelo-team/oranchelo-icon-theme", prefer_releases: false },
    UpstreamDef { needle: "reversal", repo_url: "https://github.com/yeyushengfan258/Reversal-icon-theme", prefer_releases: false },
    UpstreamDef { needle: "kora", repo_url: "https://github.com/bikass/kora", prefer_releases: false },
    UpstreamDef { needle: "catppuccin-mocha", repo_url: "https://github.com/catppuccin/cursors", prefer_releases: true },
    UpstreamDef { needle: "catppuccin", repo_url: "https://github.com/catppuccin/gtk", prefer_releases: true },
    UpstreamDef { needle: "zafiro", repo_url: "https://github.com/zayronxio/Zafiro-icons", prefer_releases: false },
    UpstreamDef { needle: "candy-icons", repo_url: "https://github.com/EliverLara/candy-icons", prefer_releases: false },
    UpstreamDef { needle: "nordzy", repo_url: "https://github.com/alvatip/Nordzy-icon", prefer_releases: false },
    UpstreamDef { needle: "gruvbox-plus", repo_url: "https://github.com/SylEleuth/gruvbox-plus-icon-pack", prefer_releases: true },
    UpstreamDef { needle: "adw-gtk3", repo_url: "https://github.com/lassekongo83/adw-gtk3", prefer_releases: true },
];

fn query_gsetting(schema: &str, key: &str) -> Option<String> {
    let bin = find_in_path("gsettings")?;
    let out = run_cmd_timeout(&bin, &["get", schema, key], None, Duration::from_millis(1500)).ok()?;
    if !out.status.success() {
        return None;
    }
    let raw = String::from_utf8_lossy(&out.stdout).trim().to_string();
    if raw.is_empty() || raw.starts_with('@') {
        return None;
    }
    let unquoted = raw.trim_matches('\'').trim_matches('"').trim().to_string();
    (!unquoted.is_empty()).then_some(unquoted)
}

fn query_gtk_ini(key: &str) -> Option<String> {
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    for rel in [".config/gtk-4.0/settings.ini", ".config/gtk-3.0/settings.ini"] {
        if let Ok(txt) = fs::read_to_string(home.join(rel)) {
            for line in txt.lines() {
                let l = line.trim();
                if l.starts_with('#') {
                    continue;
                }
                if let Some((k, v)) = l.split_once('=') {
                    if k.trim() == key {
                        let clean = v.trim().trim_matches('"').trim_matches('\'').to_string();
                        if !clean.is_empty() {
                            return Some(clean);
                        }
                    }
                }
            }
        }
    }
    None
}

pub fn strip_font_size(font_desc: &str) -> String {
    let without_axes = font_desc.split('@').next().unwrap_or(font_desc).trim();
    let mut tokens: Vec<&str> = without_axes.split_whitespace().collect();
    while tokens.len() > 1 {
        let last = tokens.last().copied().unwrap_or("");
        let is_size = last.chars().all(|c| c.is_ascii_digit() || c == '.');
        let is_weight = matches!(
            last.to_lowercase().as_str(),
            "regular" | "medium" | "bold" | "semibold" | "light" | "thin" | "heavy" | "black" | "italic"
        );
        if is_size || is_weight {
            tokens.pop();
        } else {
            break;
        }
    }
    tokens.join(" ")
}

fn find_icon_dir_anywhere(name: &str) -> Option<PathBuf> {
    let mut bases = Vec::new();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        bases.push(home.join(".local/share/icons"));
        bases.push(home.join(".icons"));
    }
    bases.push(PathBuf::from("/usr/local/share/icons"));
    bases.push(PathBuf::from("/usr/share/icons"));
    for b in bases {
        let cand = b.join(name);
        if cand.is_dir() {
            return Some(cand);
        }
    }
    None
}

fn find_theme_dir_anywhere(name: &str) -> Option<PathBuf> {
    let mut bases = Vec::new();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        bases.push(home.join(".local/share/themes"));
        bases.push(home.join(".themes"));
    }
    bases.push(PathBuf::from("/usr/local/share/themes"));
    bases.push(PathBuf::from("/usr/share/themes"));
    for b in bases {
        let cand = b.join(name);
        if cand.is_dir() {
            return Some(cand);
        }
    }
    None
}

fn resolve_font_file(family: &str) -> Option<PathBuf> {
    let fc = find_in_path("fc-match")?;
    let out = run_cmd_timeout(&fc, &["-f", "%{file}\n", family], None, Duration::from_millis(1500)).ok()?;
    if !out.status.success() {
        return None;
    }
    let p = PathBuf::from(String::from_utf8_lossy(&out.stdout).lines().next()?.trim());
    p.is_file().then_some(p)
}

/// Parses `Inherits=Adwaita,hicolor` from `index.theme` and checks whether any inherited pack is missing on disk!
fn parse_index_theme_inherits(dir: &Path) -> (Vec<String>, Vec<String>) {
    let Ok(txt) = fs::read_to_string(dir.join("index.theme")) else {
        return (Vec::new(), Vec::new());
    };
    let mut inherits = Vec::new();
    for line in txt.lines() {
        if let Some(rest) = line.trim().strip_prefix("Inherits=") {
            for item in rest.split(',') {
                let clean = item.trim().trim_matches('"').trim_matches('\'');
                if !clean.is_empty() && !inherits.iter().any(|x: &String| x == clean) {
                    inherits.push(clean.to_string());
                }
            }
            break;
        }
    }
    let missing = inherits
        .iter()
        .filter(|inh| *inh != "default" && find_icon_dir_anywhere(inh).is_none())
        .cloned()
        .collect();
    (inherits, missing)
}

/// Extracts embedded GitHub/GitLab/Codeberg repository URL from `index.theme`, `AUTHORS`, or `README*` inside `dir`.
fn discover_embedded_repo_url(dir: &Path) -> Option<String> {
    for fname in ["index.theme", "AUTHORS", "README.md", "README", "COPYING"] {
        let Ok(txt) = fs::read_to_string(dir.join(fname)) else {
            continue;
        };
        for word in txt.split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | '[' | ']' | '<' | '>' | '"' | '\'')) {
            if word.starts_with("https://github.com/")
                || word.starts_with("https://gitlab.com/")
                || word.starts_with("https://codeberg.org/")
            {
                let trimmed = word.trim_end_matches('.').trim_end_matches('/').trim_end_matches(".git");
                let segs: Vec<&str> = trimmed.split('/').collect();
                if segs.len() >= 5 && !segs[3].is_empty() && !segs[4].is_empty() {
                    return Some(format!("{}//{}/{}/{}", segs[0], segs[2], segs[3], segs[4]));
                }
            }
        }
    }
    None
}

fn quick_theme_stats(dir: &Path) -> (usize, Vec<u32>, bool) {
    let cursor_sizes = fs::read(dir.join("cursors/default"))
        .or_else(|_| fs::read(dir.join("cursors/left_ptr")))
        .ok()
        .map(|b| inspect_xcursor_sizes(&b))
        .unwrap_or_default();

    let cache_valid = dir.join("icon-theme.cache").is_file() || dir.join("cursors").is_dir();

    // Fast bounded count (max 4000 entries so large themes take < 3ms)
    let mut count = 0usize;
    let mut stack = vec![dir.to_path_buf()];
    while let Some(cur) = stack.pop() {
        if count >= 4000 {
            break;
        }
        let Ok(rd) = fs::read_dir(&cur) else {
            continue;
        };
        for e in rd.flatten() {
            count += 1;
            if count >= 4000 {
                break;
            }
            if e.file_type().map(|t| t.is_dir()).unwrap_or(false) {
                stack.push(e.path());
            }
        }
    }
    (count, cursor_sizes, cache_valid)
}

fn query_os_package_owner(path: &Path) -> Option<(String, String, String)> {
    let p_str = path.to_str()?;
    if let Some(pac) = find_in_path("pacman") {
        if let Ok(out) = run_cmd_timeout(&pac, &["-Qo", p_str], None, Duration::from_millis(1500)) {
            if out.status.success() {
                let s = String::from_utf8_lossy(&out.stdout);
                if let Some((_, rhs)) = s.trim().rsplit_once("owned by ") {
                    let mut parts = rhs.split_whitespace();
                    if let (Some(pkg), Some(ver)) = (parts.next(), parts.next()) {
                        return Some(("pacman".into(), pkg.to_string(), ver.to_string()));
                    }
                }
            }
        }
    }
    if let Some(dpkg) = find_in_path("dpkg") {
        if let Ok(out) = run_cmd_timeout(&dpkg, &["-S", p_str], None, Duration::from_millis(1500)) {
            if out.status.success() {
                let s = String::from_utf8_lossy(&out.stdout);
                if let Some((pkg, _)) = s.lines().next().unwrap_or("").split_once(':') {
                    return Some(("apt".into(), pkg.trim().to_string(), "installed".into()));
                }
            }
        }
    }
    if let Some(rpm) = find_in_path("rpm") {
        if let Ok(out) = run_cmd_timeout(&rpm, &["-qf", "--qf", "%{NAME} %{VERSION}-%{RELEASE}\n", p_str], None, Duration::from_millis(1500)) {
            if out.status.success() {
                let s = String::from_utf8_lossy(&out.stdout);
                let mut parts = s.split_whitespace();
                if let (Some(pkg), Some(ver)) = (parts.next(), parts.next()) {
                    return Some(("rpm".into(), pkg.to_string(), ver.to_string()));
                }
            }
        }
    }
    None
}

/// Queries `git ls-remote <repo>.git HEAD` (fast ~300ms, ZERO GitHub REST API rate-limit!).
fn git_ls_remote_head(repo_url: &str) -> Option<String> {
    let git = find_user_tool("git")?;
    let git_url = format!("{}.git", repo_url.trim_end_matches('/').trim_end_matches(".git"));
    let out = run_cmd_timeout(&git, &["ls-remote", &git_url, "HEAD"], None, Duration::from_millis(4000)).ok()?;
    if !out.status.success() {
        return None;
    }
    let sha = String::from_utf8_lossy(&out.stdout).split_whitespace().next()?.trim().to_string();
    (sha.len() == 40 && sha.chars().all(|c| c.is_ascii_hexdigit())).then_some(sha)
}

/// Queries `git ls-remote --tags --refs <repo>.git` to get the latest semantic version tag without REST API rate limits!
fn git_ls_remote_latest_tag(repo_url: &str) -> Option<String> {
    let git = find_user_tool("git")?;
    let git_url = format!("{}.git", repo_url.trim_end_matches('/').trim_end_matches(".git"));
    let out = run_cmd_timeout(&git, &["ls-remote", "--tags", "--refs", &git_url], None, Duration::from_millis(4000)).ok()?;
    if !out.status.success() {
        return None;
    }
    let mut tags: Vec<String> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|l| l.split_whitespace().nth(1))
        .filter_map(|r| r.strip_prefix("refs/tags/"))
        .filter(|t| {
            let low = t.to_lowercase();
            !low.contains("alpha") && !low.contains("beta") && !low.contains("rc") && !low.contains("continuous")
        })
        .map(str::to_string)
        .collect();

    if tags.is_empty() {
        return None;
    }
    // Natural numeric version sort (`v1.9.0` < `v1.10.0` < `v2.0.1`)
    tags.sort_by(|a, b| {
        let nums = |s: &str| -> Vec<u64> {
            s.split(|c: char| !c.is_ascii_digit())
                .filter(|p| !p.is_empty())
                .filter_map(|p| p.parse::<u64>().ok())
                .collect()
        };
        nums(a).cmp(&nums(b)).then_with(|| a.cmp(b))
    });
    tags.pop()
}

/// Resolves the exact downloadable `.tar.xz`/`.tar.gz`/`.zip` asset URL on GitHub Releases for `theme_name` at `tag`.
fn resolve_github_release_asset_url(repo_url: &str, tag: &str, theme_name: &str) -> Option<String> {
    let owner_repo = repo_url.strip_prefix("https://github.com/")?.trim_end_matches('/');
    let (base_variant, _) = strip_size_suffix(theme_name);
    let curl = find_in_path("curl")?;

    // Try fast GitHub release-by-tag JSON first to get exact asset filename
    let api_url = format!("https://api.github.com/repos/{owner_repo}/releases/tags/{tag}");
    if let Ok(out) = run_cmd_timeout(
        &curl,
        &["-fsSL", "--max-time", "4", "-H", "Accept: application/vnd.github+json", "-H", "User-Agent: Refit-Updater", &api_url],
        None,
        Duration::from_millis(4500),
    ) {
        if out.status.success() {
            if let Ok(val) = serde_json::from_slice::<serde_json::Value>(&out.stdout) {
                if let Some(assets) = val.get("assets").and_then(|a| a.as_array()) {
                    let b_low = base_variant.to_lowercase();
                    // 1. Exact `<base_variant>.tar.(xz|gz|bz2)` or `.zip`
                    for a in assets {
                        let aname = a.get("name").and_then(|v| v.as_str()).unwrap_or("");
                        let alow = aname.to_lowercase();
                        let dl = a.get("browser_download_url").and_then(|v| v.as_str()).unwrap_or("");
                        let is_arch = alow.ends_with(".tar.xz") || alow.ends_with(".tar.gz") || alow.ends_with(".tgz") || alow.ends_with(".zip");
                        if is_arch && (alow.starts_with(&format!("{b_low}.")) || alow == format!("{b_low}.zip")) {
                            return Some(dl.to_string());
                        }
                    }
                    // 2. Prefix/contains match (`All.tar.gz` excluded unless single asset)
                    for a in assets {
                        let aname = a.get("name").and_then(|v| v.as_str()).unwrap_or("");
                        let alow = aname.to_lowercase();
                        let dl = a.get("browser_download_url").and_then(|v| v.as_str()).unwrap_or("");
                        let is_arch = alow.ends_with(".tar.xz") || alow.ends_with(".tar.gz") || alow.ends_with(".tgz") || alow.ends_with(".zip");
                        if is_arch && alow.contains(&b_low) && !alow.contains("windows") {
                            return Some(dl.to_string());
                        }
                    }
                }
            }
        }
    }

    // Fallback when GitHub API is rate-limited: probe direct deterministic download URL via HTTP HEAD (`-I`)!
    for ext in ["tar.gz", "tar.xz", "zip"] {
        let direct = format!("https://github.com/{owner_repo}/releases/download/{tag}/{base_variant}.{ext}");
        if let Ok(head) = run_cmd_timeout(&curl, &["-fsSLI", "--max-time", "3", "-o", "/dev/null", &direct], None, Duration::from_millis(3500)) {
            if head.status.success() {
                return Some(direct);
            }
        }
    }
    None
}

/// Checks if a non-git local icon/GTK theme's `index.theme` Git blob SHA-1 matches upstream `HEAD`!
fn check_github_source_tree_differs(repo_url: &str, head_sha: &str, local_dir: &Path, theme_name: &str) -> bool {
    // If `.refit-manifest.json` already records `installed_commit == Some(head_sha)`, it's 100% up-to-date!
    if let Ok(mtxt) = fs::read_to_string(local_dir.join(".refit-manifest.json")) {
        if let Ok(m) = serde_json::from_str::<ThemeInstallManifest>(&mtxt) {
            if m.installed_commit.as_deref() == Some(head_sha) {
                return false;
            }
            if m.installed_commit.is_some() {
                return true;
            }
        }
    }

    // Compare actual Git Blob SHA-1 of `index.theme` against GitHub raw `HEAD` file (zero REST API rate limit on `raw.githubusercontent.com`!)
    let Some(owner_repo) = repo_url.strip_prefix("https://github.com/").map(|s| s.trim_end_matches('/')) else {
        return false;
    };
    let Ok(local_idx_bytes) = fs::read(local_dir.join("index.theme")) else {
        return false;
    };
    let local_blob = git_blob_sha1_hex(&local_idx_bytes);

    let Some(curl) = find_in_path("curl") else {
        return false;
    };
    for rel_path in ["index.theme", &format!("{theme_name}/index.theme")] {
        let raw_url = format!("https://raw.githubusercontent.com/{owner_repo}/{head_sha}/{rel_path}");
        if let Ok(out) = run_cmd_timeout(&curl, &["-fsSL", "--max-time", "3", &raw_url], None, Duration::from_millis(3500)) {
            if out.status.success() && !out.stdout.is_empty() {
                let remote_blob = git_blob_sha1_hex(&out.stdout);
                return remote_blob != local_blob;
            }
        }
    }
    false
}

fn encode_op_id(op: &ThemeUpdateOp) -> String {
    let json = serde_json::to_string(op).unwrap_or_default();
    // Hex-encode JSON so `raw_name` has zero whitespace/newlines and decodes 100% losslessly in `executor.rs`!
    let mut hex = String::with_capacity(json.len() * 2 + 3);
    hex.push_str("op:");
    for b in json.as_bytes() {
        hex.push_str(&format!("{b:02x}"));
    }
    hex
}

pub fn decode_op_id(raw_name: &str) -> Option<ThemeUpdateOp> {
    let hex = raw_name.strip_prefix("op:")?;
    if hex.len() % 2 != 0 {
        return None;
    }
    let mut bytes = Vec::with_capacity(hex.len() / 2);
    for i in (0..hex.len()).step_by(2) {
        bytes.push(u8::from_str_radix(&hex[i..i + 2], 16).ok()?);
    }
    serde_json::from_slice(&bytes).ok()
}

pub fn display_name_for_op(raw_name: &str) -> Option<String> {
    match decode_op_id(raw_name)? {
        ThemeUpdateOp::HatterManaged { .. } => Some("Hatter İkon Ailesi".into()),
        ThemeUpdateOp::GitPull { repo_dir } => Path::new(&repo_dir)
            .file_name()
            .map(|s| s.to_string_lossy().to_string()),
        ThemeUpdateOp::ArchiveInstall { theme_name, .. } => Some(theme_name),
    }
}

fn lookup_upstream(name: &str, dir: &Path, settings: &RefitSettings, custom_assets: &[CustomAssetSpec]) -> Option<(String, bool)> {
    if let Some(custom_url) = settings.custom_theme_urls.get(name) {
        let low = custom_url.to_lowercase();
        let pref_rel = low.contains("cursor") || dir.join("cursors").is_dir();
        return Some((custom_url.clone(), pref_rel));
    }
    if let Ok(mtxt) = fs::read_to_string(dir.join(".refit-manifest.json")) {
        if let Ok(m) = serde_json::from_str::<ThemeInstallManifest>(&mtxt) {
            return Some((m.source_url, m.strategy == "release_archive"));
        }
    }
    if let Some(a) = custom_assets.iter().find(|a| a.target_dir == dir || a.name.eq_ignore_ascii_case(name)) {
        return Some((a.url.clone(), dir.join("cursors").is_dir()));
    }
    let low = name.to_lowercase();
    for def in KNOWN_THEME_UPSTREAMS {
        if low.contains(def.needle) {
            return Some((def.repo_url.to_string(), def.prefer_releases));
        }
    }
    if let Some(embedded) = discover_embedded_repo_url(dir) {
        return Some((embedded, dir.join("cursors").is_dir()));
    }
    None
}

#[allow(clippy::too_many_arguments)]
fn evaluate_theme_pack(
    role: &str,
    role_label: &str,
    name: &str,
    is_active: bool,
    path: PathBuf,
    variants: Vec<String>,
    settings: &RefitSettings,
    os_pending_names: &HashSet<String>,
    custom_assets: &[CustomAssetSpec],
    candidates_out: &mut Vec<RawCandidate>,
) -> ActiveThemeStatus {
    let (inherits, missing_inherits) = if path.is_dir() {
        parse_index_theme_inherits(&path)
    } else {
        (Vec::new(), Vec::new())
    };
    let (file_count, cursor_sizes, cache_valid) = if path.is_dir() {
        quick_theme_stats(&path)
    } else {
        (1, Vec::new(), true)
    };

    // 1. Dedicated Hatter Atomic Release Engine (`~/.local/share/hatter/current/...`)
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        let hatter_root = home.join(".local/share/hatter");
        if let Ok(canon) = fs::canonicalize(&path) {
            if canon.starts_with(&hatter_root) {
                let manifest_path = hatter_root.join("current/manifest.json");
                let cur_commit = fs::read_to_string(&manifest_path)
                    .ok()
                    .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
                    .and_then(|v| v.get("commit").and_then(|c| c.as_str()).map(str::to_string))
                    .unwrap_or_else(|| "unknown".into());
                let cur_short = cur_commit.chars().take(8).collect::<String>();
                let remote_full = git_ls_remote_head("https://github.com/Mibea/Hatter");
                let rem_short = remote_full.as_deref().map(|s| s.chars().take(8).collect::<String>());

                let has_upd = remote_full
                    .as_deref()
                    .is_some_and(|r| r != cur_commit && cur_commit != "unknown");

                let mut update_item_id = None;
                if has_upd && settings.is_provider_enabled("hatter") {
                    if let Some(ref r_sha) = remote_full {
                        let op = ThemeUpdateOp::HatterManaged {
                            target_commit: r_sha.clone(),
                        };
                        let encoded = encode_op_id(&op);
                        let id = format!("desktop-themes:{encoded}");
                        update_item_id = Some(id);
                        candidates_out.push(RawCandidate {
                            provider: "desktop-themes".into(),
                            category: "application".into(),
                            sub_group: Some("icon_theme".into()),
                            raw_name: encoded,
                            summary: format!("Hatter İkon Paketi ve {} renk varyantı (atomik SHA-256 kurulum)", variants.len().max(1)),
                            current_version: cur_short.clone(),
                            new_version: rem_short.clone().unwrap_or_default(),
                            download_bytes: 0,
                            selectable: true,
                            advisories: Vec::new(),
                        });
                    }
                }

                return ActiveThemeStatus {
                    role: role.into(),
                    role_label: role_label.into(),
                    active_name: name.into(),
                    is_active,
                    resolved_path: Some(canon.display().to_string()),
                    source_kind: "hatter_managed".into(),
                    owner_detail: format!("Atomik Hatter Motoru ({} varyant · https://github.com/Mibea/Hatter)", variants.len().max(1)),
                    current_version: cur_short,
                    latest_version: rem_short,
                    update_available: has_upd,
                    suggested_upstream_url: Some("https://github.com/Mibea/Hatter".into()),
                    inherits,
                    missing_inherits,
                    variants,
                    cursor_sizes,
                    file_count,
                    cache_valid,
                    update_item_id,
                };
            }
        }
    }

    // 2. Dynamically generated local accent/wallpaper themes (e.g. `rewaita*`, `gradience*`, `matugen*`, `*-gtk-*-dark/light`) — protected from external overwrite!
    let low_name = name.to_lowercase();
    let is_dynamic_accent = low_name.starts_with("rewaita")
        || low_name.starts_with("gradience")
        || low_name.starts_with("matugen")
        || low_name.starts_with("oomox")
        || (low_name.contains("-gtk-") && (low_name.ends_with("-dark") || low_name.ends_with("-light")));
    if is_dynamic_accent && !path.join(".git").exists() && settings.custom_theme_urls.get(name).is_none() {
        return ActiveThemeStatus {
            role: role.into(),
            role_label: role_label.into(),
            active_name: name.into(),
            is_active,
            resolved_path: Some(path.display().to_string()),
            source_kind: "generated_local".into(),
            owner_detail: "Yerel dinamik vurgu/renk motoru tarafından üretildi".into(),
            current_version: "dinamik".into(),
            latest_version: None,
            update_available: false,
            suggested_upstream_url: None,
            inherits,
            missing_inherits,
            variants,
            cursor_sizes,
            file_count,
            cache_valid,
            update_item_id: None,
        };
    }

    // 3. OS Package Ownership (`/usr/share/icons/...`, `/usr/share/fonts/...`)
    if path.starts_with("/usr") {
        if let Some((pm, pkg_name, pkg_ver)) = query_os_package_owner(&path) {
            let upd = os_pending_names.contains(&pkg_name);
            return ActiveThemeStatus {
                role: role.into(),
                role_label: role_label.into(),
                active_name: name.into(),
                is_active,
                resolved_path: Some(path.display().to_string()),
                source_kind: "system_package".into(),
                owner_detail: format!("{pm}:{pkg_name}"),
                current_version: pkg_ver,
                latest_version: upd.then(|| "depo güncellemesi hazır".into()),
                update_available: upd,
                suggested_upstream_url: None,
                inherits,
                missing_inherits,
                variants,
                cursor_sizes,
                file_count,
                cache_valid,
                update_item_id: upd.then(|| format!("{pm}:{pkg_name}")),
            };
        }
    }

    // 4. Local `.git` Repository (`~/.local/share/icons/Foo/.git`)
    let git_dir = if path.is_dir() { Some(path.as_path()) } else { path.parent() };
    if let Some(gdir) = git_dir {
        if gdir.join(".git").exists() {
            if let Some(git) = find_user_tool("git") {
                let loc = run_cmd_timeout(&git, &["rev-parse", "HEAD"], Some(gdir), Duration::from_millis(1500))
                    .ok()
                    .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
                    .unwrap_or_default();
                let rem = run_cmd_timeout(&git, &["ls-remote", "origin", "HEAD"], Some(gdir), Duration::from_millis(4000))
                    .ok()
                    .and_then(|o| String::from_utf8_lossy(&o.stdout).split_whitespace().next().map(str::to_string));
                let loc_s = loc.chars().take(8).collect::<String>();
                let rem_s = rem.as_deref().map(|s| s.chars().take(8).collect::<String>());
                let has_upd = rem.as_deref().is_some_and(|r| !loc.is_empty() && r != loc);
                let mut update_item_id = None;
                if has_upd {
                    let op = ThemeUpdateOp::GitPull {
                        repo_dir: gdir.display().to_string(),
                    };
                    let enc = encode_op_id(&op);
                    update_item_id = Some(format!("desktop-themes:{enc}"));
                    candidates_out.push(RawCandidate {
                        provider: "desktop-themes".into(),
                        category: "application".into(),
                        sub_group: Some("theme".into()),
                        raw_name: enc,
                        summary: format!("{role_label}: {name} (Git deposu güncellemesi)"),
                        current_version: loc_s.clone(),
                        new_version: rem_s.clone().unwrap_or_default(),
                        download_bytes: 0,
                        selectable: true,
                        advisories: Vec::new(),
                    });
                }
                return ActiveThemeStatus {
                    role: role.into(),
                    role_label: role_label.into(),
                    active_name: name.into(),
                    is_active,
                    resolved_path: Some(path.display().to_string()),
                    source_kind: "git_repo".into(),
                    owner_detail: format!("Git deposu ({})", gdir.display()),
                    current_version: loc_s,
                    latest_version: rem_s,
                    update_available: has_upd,
                    suggested_upstream_url: None,
                    inherits,
                    missing_inherits,
                    variants,
                    cursor_sizes,
                    file_count,
                    cache_valid,
                    update_item_id,
                };
            }
        }
    }

    // 5. Release-Archive or Source-Tarball Upstream Resolution (`GoogleDot-Black-14`, `Bibata`, `MoreWaita`, `Papirus`, etc.)
    if path.is_dir() {
        if let Some((repo_url, prefer_releases)) = lookup_upstream(name, &path, settings, custom_assets) {
            let saved_manifest = fs::read_to_string(path.join(".refit-manifest.json"))
                .ok()
                .and_then(|t| serde_json::from_str::<ThemeInstallManifest>(&t).ok());

            // 5a. Release-tag archive strategy (Cursors, Catppuccin, Gruvbox, Nerd Fonts, adw-gtk3)
            if prefer_releases {
                if let Some(latest_tag) = git_ls_remote_latest_tag(&repo_url) {
                    let cur_ver = saved_manifest
                        .as_ref()
                        .map(|m| m.installed_version.clone())
                        .unwrap_or_else(|| "yerel-eski".into());
                    let has_upd = cur_ver != latest_tag;
                    let mut update_item_id = None;

                    if has_upd {
                        if let Some(dl_url) = resolve_github_release_asset_url(&repo_url, &latest_tag, name) {
                            let size_note = if cursor_sizes.iter().any(|&s| s < 22) {
                                " · özel piksel boyutları korunur"
                            } else {
                                ""
                            };
                            let op = ThemeUpdateOp::ArchiveInstall {
                                theme_name: name.to_string(),
                                target_dir: path.display().to_string(),
                                download_url: dl_url,
                                source_repo_url: repo_url.clone(),
                                new_version: latest_tag.clone(),
                                new_commit: None,
                            };
                            let enc = encode_op_id(&op);
                            update_item_id = Some(format!("desktop-themes:{enc}"));
                            candidates_out.push(RawCandidate {
                                provider: "desktop-themes".into(),
                                category: "application".into(),
                                sub_group: Some("theme".into()),
                                raw_name: enc,
                                summary: format!("{role_label}: {name} ({repo_url}{size_note})"),
                                current_version: cur_ver.clone(),
                                new_version: latest_tag.clone(),
                                download_bytes: 0,
                                selectable: true,
                                advisories: Vec::new(),
                            });
                        }
                    }

                    return ActiveThemeStatus {
                        role: role.into(),
                        role_label: role_label.into(),
                        active_name: name.into(),
                        is_active,
                        resolved_path: Some(path.display().to_string()),
                        source_kind: "release_archive".into(),
                        owner_detail: format!("GitHub Sürüm Arşivi ({repo_url})"),
                        current_version: cur_ver,
                        latest_version: Some(latest_tag),
                        update_available: update_item_id.is_some(),
                        suggested_upstream_url: Some(repo_url),
                        inherits,
                        missing_inherits,
                        variants,
                        cursor_sizes,
                        file_count,
                        cache_valid,
                        update_item_id,
                    };
                }
            }

            // 5b. Branch HEAD source-tarball + Git Blob SHA-1 verification (Icon & GTK themes without `.git`)
            if let Some(head_sha) = git_ls_remote_head(&repo_url) {
                let short_head = head_sha.chars().take(8).collect::<String>();
                let cur_ver = saved_manifest
                    .as_ref()
                    .and_then(|m| m.installed_commit.as_deref())
                    .map(|c| c.chars().take(8).collect::<String>())
                    .unwrap_or_else(|| "yerel".into());
                let differs = check_github_source_tree_differs(&repo_url, &head_sha, &path, name);
                let mut update_item_id = None;

                if differs {
                    if let Some(owner_repo) = repo_url.strip_prefix("https://github.com/").map(|s| s.trim_end_matches('/')) {
                        let codeload = format!("https://codeload.github.com/{owner_repo}/tar.gz/{head_sha}");
                        let op = ThemeUpdateOp::ArchiveInstall {
                            theme_name: name.to_string(),
                            target_dir: path.display().to_string(),
                            download_url: codeload,
                            source_repo_url: repo_url.clone(),
                            new_version: short_head.clone(),
                            new_commit: Some(head_sha.clone()),
                        };
                        let enc = encode_op_id(&op);
                        update_item_id = Some(format!("desktop-themes:{enc}"));
                        candidates_out.push(RawCandidate {
                            provider: "desktop-themes".into(),
                            category: "application".into(),
                            sub_group: Some("icon_theme".into()),
                            raw_name: enc,
                            summary: format!("{role_label}: {name} ({repo_url})"),
                            current_version: cur_ver.clone(),
                            new_version: short_head.clone(),
                            download_bytes: 0,
                            selectable: true,
                            advisories: Vec::new(),
                        });
                    }
                }

                return ActiveThemeStatus {
                    role: role.into(),
                    role_label: role_label.into(),
                    active_name: name.into(),
                    is_active,
                    resolved_path: Some(path.display().to_string()),
                    source_kind: "source_tarball".into(),
                    owner_detail: format!("GitHub Kaynak Ağacı ({repo_url})"),
                    current_version: if differs { cur_ver } else { short_head.clone() },
                    latest_version: Some(short_head),
                    update_available: differs,
                    suggested_upstream_url: Some(repo_url),
                    inherits,
                    missing_inherits,
                    variants,
                    cursor_sizes,
                    file_count,
                    cache_valid,
                    update_item_id,
                };
            }
        }
    }

    ActiveThemeStatus {
        role: role.into(),
        role_label: role_label.into(),
        active_name: name.into(),
        is_active,
        resolved_path: Some(path.display().to_string()),
        source_kind: "user_local".into(),
        owner_detail: "Kullanıcı dizininde yerel kurulum (URL bağlanarak izlenebilir)".into(),
        current_version: "yerel".into(),
        latest_version: None,
        update_available: false,
        suggested_upstream_url: None,
        inherits,
        missing_inherits,
        variants,
        cursor_sizes,
        file_count,
        cache_valid,
        update_item_id: None,
    }
}

/// Scans BOTH active selections AND all installed user icon, cursor, GTK/Shell & font packs!
pub fn scan_active_desktop_themes(
    settings: &RefitSettings,
    os_pending_names: &HashSet<String>,
    custom_assets: &[CustomAssetSpec],
) -> (Vec<ActiveThemeStatus>, Vec<RawCandidate>) {
    let mut statuses = Vec::new();
    let mut candidates = Vec::new();

    if !settings.is_provider_enabled("desktop-themes") {
        return (statuses, candidates);
    }

    let active_icon = query_gsetting("org.gnome.desktop.interface", "icon-theme")
        .or_else(|| query_gtk_ini("gtk-icon-theme-name"))
        .unwrap_or_default();
    let active_cursor = query_gsetting("org.gnome.desktop.interface", "cursor-theme")
        .or_else(|| query_gtk_ini("gtk-cursor-theme-name"))
        .unwrap_or_default();
    let active_gtk = query_gsetting("org.gnome.desktop.interface", "gtk-theme")
        .or_else(|| query_gtk_ini("gtk-theme-name"))
        .unwrap_or_default();
    let active_shell = query_gsetting("org.gnome.shell.extensions.user-theme", "name").unwrap_or_default();

    let mut seen_canon: HashSet<PathBuf> = HashSet::new();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let hatter_releases = home.as_ref().and_then(|h| fs::canonicalize(h.join(".local/share/hatter/releases")).ok());
    let mut hatter_variants: Vec<String> = Vec::new();
    let mut hatter_rep_path: Option<(String, PathBuf, bool)> = None;

    // Collect all user-installed + active icon & cursor directories
    let mut icon_dirs_to_scan: Vec<(String, PathBuf)> = Vec::new();
    if !active_icon.is_empty() {
        if let Some(d) = find_icon_dir_anywhere(&active_icon) {
            icon_dirs_to_scan.push((active_icon.clone(), d));
        }
    }
    if !active_cursor.is_empty() {
        if let Some(d) = find_icon_dir_anywhere(&active_cursor) {
            icon_dirs_to_scan.push((active_cursor.clone(), d));
        }
    }
    if let Some(ref h) = home {
        for base in [h.join(".local/share/icons"), h.join(".icons")] {
            if let Ok(rd) = fs::read_dir(base) {
                let mut entries: Vec<_> = rd.flatten().collect();
                entries.sort_by_key(|e| e.file_name());
                for e in entries {
                    let fname = e.file_name().to_string_lossy().to_string();
                    if matches!(fname.as_str(), "hicolor" | "locolor" | "default" | "scalable") || fname.starts_with('.') {
                        continue;
                    }
                    if e.path().is_dir() {
                        icon_dirs_to_scan.push((fname, e.path()));
                    }
                }
            }
        }
    }

    for (name, dir_path) in icon_dirs_to_scan {
        let Ok(canon) = fs::canonicalize(&dir_path) else {
            continue;
        };
        // Group Hatter 20-variant family cleanly into one unified Hatter family entry!
        if let Some(ref hr) = hatter_releases {
            if canon.starts_with(hr) {
                if !hatter_variants.contains(&name) {
                    hatter_variants.push(name.clone());
                }
                let is_act = name == active_icon;
                if hatter_rep_path.is_none() || is_act {
                    hatter_rep_path = Some((name, dir_path, is_act));
                }
                continue;
            }
        }
        if !seen_canon.insert(canon) {
            continue;
        }
        let is_cursor = dir_path.join("cursors").is_dir() && !dir_path.join("scalable").is_dir() && !dir_path.join("16x16").is_dir();
        if is_cursor && !settings.check_active_cursor_theme {
            continue;
        }
        if !is_cursor && !settings.check_active_icon_theme {
            continue;
        }
        let is_act = if is_cursor { name == active_cursor } else { name == active_icon };
        let (role, rlabel) = if is_cursor {
            ("cursor_theme", "İmleç (Cursor) Paketi")
        } else {
            ("icon_theme", "İkon Paketi")
        };
        statuses.push(evaluate_theme_pack(
            role,
            rlabel,
            &name,
            is_act,
            dir_path,
            Vec::new(),
            settings,
            os_pending_names,
            custom_assets,
            &mut candidates,
        ));
    }

    if settings.check_active_icon_theme {
        if let Some((rep_name, rep_dir, is_act)) = hatter_rep_path {
            hatter_variants.sort();
            statuses.push(evaluate_theme_pack(
                "icon_theme",
                "İkon Paketi Ailesi",
                &rep_name,
                is_act || hatter_variants.iter().any(|v| v == &active_icon),
                rep_dir,
                hatter_variants,
                settings,
                os_pending_names,
                custom_assets,
                &mut candidates,
            ));
        }
    }

    // GTK & GNOME Shell Themes (active + user-installed `~/.local/share/themes` & `~/.themes`)
    if settings.check_active_gtk_shell_theme {
        let mut theme_dirs: Vec<(String, PathBuf, &'static str, &'static str, bool)> = Vec::new();
        if !active_gtk.is_empty() {
            if let Some(d) = find_theme_dir_anywhere(&active_gtk) {
                theme_dirs.push((active_gtk.clone(), d, "gtk_theme", "GTK Uygulama Teması", true));
            }
        }
        if !active_shell.is_empty() && active_shell != "Default" && active_shell != active_gtk {
            if let Some(d) = find_theme_dir_anywhere(&active_shell) {
                theme_dirs.push((active_shell.clone(), d, "shell_theme", "GNOME Kabuk Teması", true));
            }
        }
        if let Some(ref h) = home {
            for base in [h.join(".local/share/themes"), h.join(".themes")] {
                if let Ok(rd) = fs::read_dir(base) {
                    for e in rd.flatten() {
                        let fname = e.file_name().to_string_lossy().to_string();
                        if fname.starts_with('.') || !e.path().is_dir() {
                            continue;
                        }
                        // Group non-active dynamically generated accent variants so list stays crisp
                        let low = fname.to_lowercase();
                        let dyn_variant = low.starts_with("rewaita")
                            || low.starts_with("gradience")
                            || low.starts_with("matugen")
                            || (low.contains("-gtk-") && (low.ends_with("-dark") || low.ends_with("-light")));
                        if dyn_variant && fname != active_gtk && fname != active_shell {
                            continue;
                        }
                        let is_act = fname == active_gtk || fname == active_shell;
                        theme_dirs.push((fname, e.path(), "gtk_theme", "GTK / Kabuk Teması", is_act));
                    }
                }
            }
        }
        for (name, d, role, rlabel, is_act) in theme_dirs {
            if let Ok(canon) = fs::canonicalize(&d) {
                if !seen_canon.insert(canon) {
                    continue;
                }
            }
            statuses.push(evaluate_theme_pack(
                role,
                rlabel,
                &name,
                is_act,
                d,
                Vec::new(),
                settings,
                os_pending_names,
                custom_assets,
                &mut candidates,
            ));
        }
    }

    // Active UI, Document & Monospace Fonts + User `~/.local/share/fonts` families
    if settings.check_active_fonts {
        let mut font_queries: Vec<(&str, &str, String)> = Vec::new();
        if let Some(ui_f) = query_gsetting("org.gnome.desktop.interface", "font-name").or_else(|| query_gtk_ini("gtk-font-name")) {
            font_queries.push(("ui_font", "Arayüz Yazı Tipi", strip_font_size(&ui_f)));
        }
        if let Some(mono_f) = query_gsetting("org.gnome.desktop.interface", "monospace-font-name") {
            font_queries.push(("monospace_font", "Eş Aralıklı (Monospace) Font", strip_font_size(&mono_f)));
        }
        for (role, rlabel, fam) in font_queries {
            if let Some(fpath) = resolve_font_file(&fam) {
                statuses.push(evaluate_theme_pack(
                    role,
                    rlabel,
                    &fam,
                    true,
                    fpath,
                    Vec::new(),
                    settings,
                    os_pending_names,
                    custom_assets,
                    &mut candidates,
                ));
            }
        }
        if let Some(ref h) = home {
            if let Ok(rd) = fs::read_dir(h.join(".local/share/fonts")) {
                for e in rd.flatten() {
                    let fname = e.file_name().to_string_lossy().to_string();
                    if !fname.starts_with('.') && e.path().is_dir() {
                        statuses.push(evaluate_theme_pack(
                            "user_font",
                            "Kullanıcı Font Paketi",
                            &fname,
                            false,
                            e.path(),
                            Vec::new(),
                            settings,
                            os_pending_names,
                            custom_assets,
                            &mut candidates,
                        ));
                    }
                }
            }
        }
    }

    // Sort: Updates available first -> Active selections next -> Alphabetical
    statuses.sort_by(|a, b| {
        b.update_available
            .cmp(&a.update_available)
            .then_with(|| b.is_active.cmp(&a.is_active))
            .then_with(|| a.active_name.cmp(&b.active_name))
    });

    // Deduplicate candidate IDs if two variants share the same op
    let mut seen_cand = HashMap::new();
    candidates.retain(|c| seen_cand.insert(c.raw_name.clone(), ()).is_none());

    (statuses, candidates)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn font_size_stripping_handles_opentype_axes_and_weights() {
        assert_eq!(strip_font_size("Adwaita Sans Medium 11 @wght=500"), "Adwaita Sans");
        assert_eq!(strip_font_size("JetBrainsMono Nerd Font SemiBold 10.5"), "JetBrainsMono Nerd Font");
    }

    #[test]
    fn theme_update_op_hex_roundtrip_is_lossless() {
        let op = ThemeUpdateOp::ArchiveInstall {
            theme_name: "GoogleDot-Black-14".into(),
            target_dir: "/home/user/.icons/GoogleDot-Black-14".into(),
            download_url: "https://github.com/ful1e5/Google_Cursor/releases/download/v2.0.0/GoogleDot-Black.tar.gz".into(),
            source_repo_url: "https://github.com/ful1e5/Google_Cursor".into(),
            new_version: "v2.0.0".into(),
            new_commit: None,
        };
        let encoded = encode_op_id(&op);
        let decoded = decode_op_id(&encoded).unwrap();
        match decoded {
            ThemeUpdateOp::ArchiveInstall { theme_name, new_version, .. } => {
                assert_eq!(theme_name, "GoogleDot-Black-14");
                assert_eq!(new_version, "v2.0.0");
            }
            _ => panic!("wrong variant"),
        }
    }
}
