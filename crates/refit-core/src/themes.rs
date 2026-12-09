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

#[derive(Clone, Copy, PartialEq, Eq)]
enum ThemeRoleFilter {
    Icon,
    Cursor,
    GtkShell,
}

struct UpstreamDef {
    role: ThemeRoleFilter,
    needle: &'static str,
    repo_url: &'static str,
    prefer_releases: bool,
}

const KNOWN_THEME_UPSTREAMS: &[UpstreamDef] = &[
    UpstreamDef { role: ThemeRoleFilter::Icon, needle: "hatter", repo_url: "https://github.com/Mibea/Hatter", prefer_releases: false },
    UpstreamDef { role: ThemeRoleFilter::Cursor, needle: "googledot", repo_url: "https://github.com/ful1e5/Google_Cursor", prefer_releases: true },
    UpstreamDef { role: ThemeRoleFilter::Cursor, needle: "bibata", repo_url: "https://github.com/ful1e5/Bibata_Cursor", prefer_releases: true },
    UpstreamDef { role: ThemeRoleFilter::Cursor, needle: "apple_cursor", repo_url: "https://github.com/ful1e5/apple_cursor", prefer_releases: true },
    UpstreamDef { role: ThemeRoleFilter::Cursor, needle: "fuchsia", repo_url: "https://github.com/ful1e5/fuchsia-cursor", prefer_releases: true },
    UpstreamDef { role: ThemeRoleFilter::Cursor, needle: "breeze_snow", repo_url: "https://github.com/ful1e5/BreezeX_Cursor", prefer_releases: true },
    UpstreamDef { role: ThemeRoleFilter::Cursor, needle: "breezex", repo_url: "https://github.com/ful1e5/BreezeX_Cursor", prefer_releases: true },
    UpstreamDef { role: ThemeRoleFilter::Cursor, needle: "whitesur-cursors", repo_url: "https://github.com/vinceliuice/WhiteSur-cursors", prefer_releases: false },
    UpstreamDef { role: ThemeRoleFilter::Cursor, needle: "catppuccin", repo_url: "https://github.com/catppuccin/cursors", prefer_releases: true },
    UpstreamDef { role: ThemeRoleFilter::Icon, needle: "papirus", repo_url: "https://github.com/PapirusDevelopmentTeam/papirus-icon-theme", prefer_releases: false },
    UpstreamDef { role: ThemeRoleFilter::Icon, needle: "morewaita", repo_url: "https://github.com/somepaulo/MoreWaita", prefer_releases: false },
    UpstreamDef { role: ThemeRoleFilter::Icon, needle: "whitesur", repo_url: "https://github.com/vinceliuice/WhiteSur-icon-theme", prefer_releases: false },
    UpstreamDef { role: ThemeRoleFilter::Icon, needle: "tela-circle", repo_url: "https://github.com/vinceliuice/Tela-circle-icon-theme", prefer_releases: false },
    UpstreamDef { role: ThemeRoleFilter::Icon, needle: "tela", repo_url: "https://github.com/vinceliuice/Tela-icon-theme", prefer_releases: false },
    UpstreamDef { role: ThemeRoleFilter::Icon, needle: "colloid", repo_url: "https://github.com/vinceliuice/Colloid-icon-theme", prefer_releases: false },
    UpstreamDef { role: ThemeRoleFilter::Icon, needle: "qogir", repo_url: "https://github.com/vinceliuice/Qogir-icon-theme", prefer_releases: false },
    UpstreamDef { role: ThemeRoleFilter::Icon, needle: "vimix", repo_url: "https://github.com/vinceliuice/vimix-icon-theme", prefer_releases: false },
    UpstreamDef { role: ThemeRoleFilter::Icon, needle: "fluent", repo_url: "https://github.com/vinceliuice/Fluent-icon-theme", prefer_releases: false },
    UpstreamDef { role: ThemeRoleFilter::Icon, needle: "oranchelo", repo_url: "https://github.com/oranchelo-team/oranchelo-icon-theme", prefer_releases: false },
    UpstreamDef { role: ThemeRoleFilter::Icon, needle: "reversal", repo_url: "https://github.com/yeyushengfan258/Reversal-icon-theme", prefer_releases: false },
    UpstreamDef { role: ThemeRoleFilter::Icon, needle: "kora", repo_url: "https://github.com/bikass/kora", prefer_releases: false },
    UpstreamDef { role: ThemeRoleFilter::Icon, needle: "zafiro", repo_url: "https://github.com/zayronxio/Zafiro-icons", prefer_releases: false },
    UpstreamDef { role: ThemeRoleFilter::Icon, needle: "candy-icons", repo_url: "https://github.com/EliverLara/candy-icons", prefer_releases: false },
    UpstreamDef { role: ThemeRoleFilter::Icon, needle: "nordzy", repo_url: "https://github.com/alvatip/Nordzy-icon", prefer_releases: false },
    UpstreamDef { role: ThemeRoleFilter::Icon, needle: "gruvbox-plus", repo_url: "https://github.com/SylEleuth/gruvbox-plus-icon-pack", prefer_releases: true },
    UpstreamDef { role: ThemeRoleFilter::GtkShell, needle: "catppuccin", repo_url: "https://github.com/catppuccin/gtk", prefer_releases: true },
    UpstreamDef { role: ThemeRoleFilter::GtkShell, needle: "adw-gtk3", repo_url: "https://github.com/lassekongo83/adw-gtk3", prefer_releases: true },
    UpstreamDef { role: ThemeRoleFilter::GtkShell, needle: "whitesur", repo_url: "https://github.com/vinceliuice/WhiteSur-gtk-theme", prefer_releases: false },
    UpstreamDef { role: ThemeRoleFilter::GtkShell, needle: "colloid", repo_url: "https://github.com/vinceliuice/Colloid-gtk-theme", prefer_releases: false },
];

fn theme_name_matches_needle(name_lower: &str, needle: &str) -> bool {
    if name_lower == needle || name_lower.starts_with(&format!("{needle}-")) || name_lower.starts_with(&format!("{needle}_")) {
        return true;
    }
    name_lower
        .split(['-', '_', ' ', '.'])
        .any(|tok| tok == needle)
}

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
                if let Some((k, v)) = l.split_once('=')
                    && k.trim() == key {
                        let clean = v.trim().trim_matches('"').trim_matches('\'').to_string();
                        if !clean.is_empty() {
                            return Some(clean);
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

/// Extracts embedded GitHub/GitLab/Codeberg repository URL from `index.theme` or `AUTHORS` / `README*` inside `dir`.
fn discover_embedded_repo_url(dir: &Path) -> Option<String> {
    for fname in ["index.theme", "AUTHORS", "README.md", "README", "COPYING"] {
        let Ok(txt) = fs::read_to_string(dir.join(fname)) else {
            continue;
        };
        for word in txt.split(|c: char| c.is_whitespace() || matches!(c, '(' | ')' | '[' | ']' | '<' | '>' | '"' | '\'' | ',' | ';' | '`')) {
            if word.starts_with("https://github.com/")
                || word.starts_with("https://gitlab.com/")
                || word.starts_with("https://codeberg.org/")
            {
                let clean_q = word.split(['?', '#']).next().unwrap_or(word);
                let trimmed = clean_q.trim_end_matches('.').trim_end_matches('/').trim_end_matches(".git");
                let segs: Vec<&str> = trimmed.split('/').collect();
                if segs.len() >= 5 && !segs[3].is_empty() && !segs[4].is_empty() {
                    return Some(format!("{}//{}/{}/{}", segs[0], segs[2], segs[3], segs[4]));
                }
            }
        }
    }
    None
}

fn quick_theme_stats(dir: &Path, is_cursor: bool) -> (usize, Vec<u32>, bool) {
    let cursor_sizes = fs::read(dir.join("cursors/default"))
        .or_else(|_| fs::read(dir.join("cursors/left_ptr")))
        .ok()
        .map(|b| inspect_xcursor_sizes(&b))
        .unwrap_or_default();

    let cache_valid = if is_cursor {
        !cursor_sizes.is_empty()
            || fs::read_dir(dir.join("cursors"))
                .ok()
                .and_then(|mut rd| rd.next())
                .is_some()
    } else {
        let cache_file = dir.join("icon-theme.cache");
        if let Ok(cm) = fs::metadata(&cache_file).and_then(|m| m.modified()) {
            let dir_m = fs::metadata(dir).and_then(|m| m.modified()).ok();
            let idx_m = fs::metadata(dir.join("index.theme")).and_then(|m| m.modified()).ok();
            dir_m.is_none_or(|dm| cm >= dm) && idx_m.is_none_or(|im| cm >= im)
        } else {
            false
        }
    };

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
    let pac = find_in_path("pacman")?;
    let out = run_cmd_timeout(&pac, &["-Qo", p_str], None, Duration::from_millis(1500)).ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout);
    let (_, rhs) = s.trim().rsplit_once("owned by ")?;
    let mut parts = rhs.split_whitespace();
    let (pkg, ver) = (parts.next()?, parts.next()?);
    Some(("pacman".into(), pkg.to_string(), ver.to_string()))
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

fn is_prerelease_tag(tag: &str) -> bool {
    let low = tag.to_ascii_lowercase();
    low.split(|c: char| !c.is_ascii_alphanumeric())
        .any(|tok| matches!(tok, "alpha" | "beta" | "rc" | "dev" | "pre" | "draft" | "nightly" | "snapshot" | "continuous"))
        || low.contains("-rc")
        || low.contains(".rc")
        || low.contains("_rc")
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
        .filter(|t| !is_prerelease_tag(t))
        .map(str::to_string)
        .collect();

    if tags.is_empty() {
        return None;
    }
    tags.sort_by(|a, b| crate::version::compare_versions(a, b).then_with(|| a.cmp(b)));
    tags.pop()
}

/// Resolves the exact downloadable `.tar.xz`/`.tar.gz`/`.zip` asset URL on GitHub Releases for `theme_name` at `tag`.
fn resolve_github_release_asset_url(repo_url: &str, tag: &str, theme_name: &str) -> Option<String> {
    let owner_repo = repo_url.strip_prefix("https://github.com/")?.trim_end_matches('/');
    let (base_variant, _) = strip_size_suffix(theme_name);
    let curl = find_in_path("curl")?;

    // Try fast GitHub release-by-tag JSON first (ETag-cached) to get exact asset filename
    let api_url = format!("https://api.github.com/repos/{owner_repo}/releases/tags/{tag}");
    if let Some(body) = crate::http::http_get_cached(&api_url, 3600, false, 4, None)
        && let Ok(val) = serde_json::from_str::<serde_json::Value>(&body)
            && let Some(assets) = val.get("assets").and_then(|a| a.as_array()) {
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

    // Fallback when GitHub API is rate-limited: probe direct deterministic download URL via HTTP HEAD (`-I`)!
    for ext in ["tar.gz", "tar.xz", "zip"] {
        let direct = format!("https://github.com/{owner_repo}/releases/download/{tag}/{base_variant}.{ext}");
        if let Ok(head) = run_cmd_timeout(&curl, &["-fsSLI", "--max-time", "3", "-o", "/dev/null", &direct], None, Duration::from_millis(3500))
            && head.status.success() {
                return Some(direct);
            }
    }
    None
}

/// Checks if a non-git local icon/GTK theme differs from upstream `HEAD`!
/// Returns `Some(true)` = differs, `Some(false)` = verified identical, `None` = could not verify.
fn check_github_source_tree_differs(repo_url: &str, head_sha: &str, local_dir: &Path, theme_name: &str) -> Option<bool> {
    if let Ok(mtxt) = fs::read_to_string(local_dir.join(".refit-manifest.json"))
        && let Ok(m) = serde_json::from_str::<ThemeInstallManifest>(&mtxt) {
            if m.installed_commit.as_deref() == Some(head_sha) {
                return Some(false);
            }
            if m.installed_commit.is_some() {
                return Some(true);
            }
        }

    let owner_repo = repo_url.strip_prefix("https://github.com/").map(|s| s.trim_end_matches('/'))?;

    // Collect `index.theme` + up to 3 deterministic sample `.svg` files from the local theme
    let mut sample_rels: Vec<PathBuf> = Vec::new();
    if local_dir.join("index.theme").is_file() {
        sample_rels.push(PathBuf::from("index.theme"));
    }
    for sub in ["scalable/apps", "apps/scalable", "48x48/apps", "gtk-4.0", "gtk-3.0"] {
        let sd = local_dir.join(sub);
        if let Ok(rd) = fs::read_dir(&sd) {
            let mut files: Vec<PathBuf> = rd
                .flatten()
                .map(|e| e.path())
                .filter(|p| p.is_file() && p.symlink_metadata().map(|m| !m.file_type().is_symlink()).unwrap_or(false))
                .collect();
            files.sort();
            for f in files.into_iter().take(2) {
                if let Ok(rel) = f.strip_prefix(local_dir) {
                    sample_rels.push(rel.to_path_buf());
                }
                if sample_rels.len() >= 4 {
                    break;
                }
            }
        }
        if sample_rels.len() >= 4 {
            break;
        }
    }

    let mut verified_any = false;
    for rel in sample_rels {
        let Ok(local_bytes) = fs::read(local_dir.join(&rel)) else {
            continue;
        };
        let local_blob = git_blob_sha1_hex(&local_bytes);
        let rel_s = rel.to_string_lossy();
        for candidate_path in [rel_s.to_string(), format!("{theme_name}/{rel_s}")] {
            let raw_url = format!("https://raw.githubusercontent.com/{owner_repo}/{head_sha}/{candidate_path}");
            if let Some(body) = crate::http::http_get_cached(&raw_url, 1800, false, 3, None)
                && !body.is_empty() {
                    verified_any = true;
                    if git_blob_sha1_hex(body.as_bytes()) != local_blob {
                        return Some(true);
                    }
                    break;
                }
        }
    }
    verified_any.then_some(false)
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

fn lookup_upstream(
    role: &str,
    name: &str,
    dir: &Path,
    settings: &RefitSettings,
    custom_assets: &[CustomAssetSpec],
) -> Option<(String, bool)> {
    if let Some(custom_url) = settings.custom_theme_urls.get(name) {
        let low = custom_url.to_lowercase();
        let pref_rel = role == "cursor_theme" || low.contains("cursor");
        return Some((custom_url.clone(), pref_rel));
    }
    if let Ok(mtxt) = fs::read_to_string(dir.join(".refit-manifest.json"))
        && let Ok(m) = serde_json::from_str::<ThemeInstallManifest>(&mtxt) {
            return Some((m.source_url, m.strategy == "release_archive"));
        }
    let low = name.to_lowercase();
    let (base_name, _) = if role == "cursor_theme" {
        strip_size_suffix(&low)
    } else {
        (low.as_str(), None)
    };
    if let Some(a) = custom_assets.iter().find(|a| {
        a.target_dir == dir
            || a.name.eq_ignore_ascii_case(name)
            || a.url.to_lowercase().contains(base_name)
            || (base_name.starts_with("googledot") && a.url.to_lowercase().contains("google_cursor"))
    }) {
        return Some((a.url.clone(), role == "cursor_theme"));
    }
    let role_filter = match role {
        "cursor_theme" => Some(ThemeRoleFilter::Cursor),
        "icon_theme" => Some(ThemeRoleFilter::Icon),
        "gtk_theme" | "shell_theme" => Some(ThemeRoleFilter::GtkShell),
        _ => None,
    };
    if let Some(rf) = role_filter {
        for def in KNOWN_THEME_UPSTREAMS {
            if def.role == rf && theme_name_matches_needle(base_name, def.needle) {
                return Some((def.repo_url.to_string(), def.prefer_releases));
            }
        }
    }
    if let Some(embedded) = discover_embedded_repo_url(dir) {
        return Some((embedded, role == "cursor_theme"));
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
    let is_cursor_role = role == "cursor_theme";
    let (file_count, cursor_sizes, cache_valid) = if path.is_dir() {
        quick_theme_stats(&path, is_cursor_role)
    } else {
        (1, Vec::new(), true)
    };

    // 1. Dedicated Hatter Atomic Release Engine (`~/.local/share/hatter/current/...`)
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        let hatter_root = home.join(".local/share/hatter");
        if let Ok(canon) = fs::canonicalize(&path)
            && canon.starts_with(&hatter_root) {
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
                if has_upd && settings.is_provider_enabled("hatter")
                    && let Some(ref r_sha) = remote_full {
                        let op = ThemeUpdateOp::HatterManaged {
                            target_commit: r_sha.clone(),
                        };
                        let encoded = encode_op_id(&op);
                        let id = format!("desktop-themes:{encoded}");
                        update_item_id = Some(id);
                        candidates_out.push(RawCandidate::new(
                            "desktop-themes",
                            "application",
                            Some("icon_theme".into()),
                            encoded,
                            format!("Hatter İkon Paketi ve {} renk varyantı (atomik SHA-256 kurulum)", variants.len().max(1)),
                            cur_short.clone(),
                            rem_short.clone().unwrap_or_default(),
                            0,
                            true,
                        ));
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

    // 2. Dynamically generated local accent/wallpaper themes (e.g. `rewaita*`, `gradience*`, `matugen*`, `*-gtk-*-dark/light`) — protected from external overwrite!
    let low_name = name.to_lowercase();
    let is_dynamic_accent = low_name.starts_with("rewaita")
        || low_name.starts_with("gradience")
        || low_name.starts_with("matugen")
        || low_name.starts_with("oomox")
        || (low_name.contains("-gtk-") && (low_name.ends_with("-dark") || low_name.ends_with("-light")));
    if is_dynamic_accent && !path.join(".git").exists() && !settings.custom_theme_urls.contains_key(name) {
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
    if path.starts_with("/usr")
        && let Some((pm, pkg_name, pkg_ver)) = query_os_package_owner(&path) {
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

    // 4. Local `.git` Repository (`~/.local/share/icons/Foo/.git`)
    let git_dir = if path.is_dir() { Some(path.as_path()) } else { path.parent() };
    if let Some(gdir) = git_dir
        && gdir.join(".git").exists()
            && let Some(git) = find_user_tool("git") {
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
                    candidates_out.push(RawCandidate::new(
                        "desktop-themes",
                        "application",
                        Some("theme".into()),
                        enc,
                        format!("{role_label}: {name} (Git deposu güncellemesi)"),
                        loc_s.clone(),
                        rem_s.clone().unwrap_or_default(),
                        0,
                        true,
                    ));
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

    // 5. Release-Archive or Source-Tarball Upstream Resolution (`GoogleDot-Black-14`, `Bibata`, `MoreWaita`, `Papirus`, etc.)
    if path.is_dir() && !matches!(role, "ui_font" | "monospace_font" | "user_font")
        && let Some((repo_url, prefer_releases)) = lookup_upstream(role, name, &path, settings, custom_assets) {
            let saved_manifest = fs::read_to_string(path.join(".refit-manifest.json"))
                .ok()
                .and_then(|t| serde_json::from_str::<ThemeInstallManifest>(&t).ok());

            // 5a. Release-tag archive strategy (Cursors, Catppuccin, Gruvbox, adw-gtk3)
            if prefer_releases
                && let Some(latest_tag) = git_ls_remote_latest_tag(&repo_url) {
                    let cur_ver = saved_manifest
                        .as_ref()
                        .map(|m| m.installed_version.clone())
                        .unwrap_or_else(|| "yerel (izlenmiyor)".into());
                    let has_upd = saved_manifest.is_some()
                        && crate::version::is_newer_version(&cur_ver, &latest_tag);
                    let mut update_item_id = None;

                    if has_upd
                        && let Some(dl_url) = resolve_github_release_asset_url(&repo_url, &latest_tag, name) {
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
                            candidates_out.push(RawCandidate::new(
                                "desktop-themes",
                                "application",
                                Some("theme".into()),
                                enc,
                                format!("{role_label}: {name} ({repo_url}{size_note})"),
                                cur_ver.clone(),
                                latest_tag.clone(),
                                0,
                                true,
                            ));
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

            // 5b. Branch HEAD source-tarball + Git Blob SHA-1 verification (Icon & GTK themes without `.git`)
            // 5b. Branch HEAD source-tarball + Git Blob SHA-1 verification (Icon & GTK themes without `.git`)
            if let Some(head_sha) = git_ls_remote_head(&repo_url) {
                let short_head = head_sha.chars().take(8).collect::<String>();
                let cur_ver = saved_manifest
                    .as_ref()
                    .and_then(|m| m.installed_commit.as_deref())
                    .map(|c| c.chars().take(8).collect::<String>())
                    .unwrap_or_else(|| "yerel".into());
                let check_res = check_github_source_tree_differs(&repo_url, &head_sha, &path, name);
                let differs = check_res == Some(true);
                let verified_match = check_res == Some(false);
                let mut update_item_id = None;

                if differs
                    && let Some(owner_repo) = repo_url.strip_prefix("https://github.com/").map(|s| s.trim_end_matches('/')) {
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
                        candidates_out.push(RawCandidate::new(
                            "desktop-themes",
                            "application",
                            Some("icon_theme".into()),
                            enc,
                            format!("{role_label}: {name} ({repo_url})"),
                            cur_ver.clone(),
                            short_head.clone(),
                            0,
                            true,
                        ));
                    }

                return ActiveThemeStatus {
                    role: role.into(),
                    role_label: role_label.into(),
                    active_name: name.into(),
                    is_active,
                    resolved_path: Some(path.display().to_string()),
                    source_kind: "source_tarball".into(),
                    owner_detail: format!("GitHub Kaynak Ağacı ({repo_url})"),
                    current_version: if verified_match { short_head.clone() } else { cur_ver },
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
    let candidates = Vec::new();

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

    let mut seen_icon_canon: HashSet<PathBuf> = HashSet::new();
    let mut seen_cursor_canon: HashSet<PathBuf> = HashSet::new();
    let mut seen_theme_canon: HashSet<PathBuf> = HashSet::new();
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let hatter_releases = home.as_ref().and_then(|h| fs::canonicalize(h.join(".local/share/hatter/releases")).ok());
    let mut hatter_variants: Vec<String> = Vec::new();
    let mut hatter_rep_path: Option<(String, PathBuf, bool)> = None;

    struct PendingThemeEval {
        role: &'static str,
        role_label: &'static str,
        name: String,
        is_active: bool,
        dir_path: PathBuf,
        variants: Vec<String>,
    }
    let mut pending_evals: Vec<PendingThemeEval> = Vec::new();

    // Collect all user-installed + active icon & cursor directories
    let mut icon_dirs_to_scan: Vec<(String, PathBuf)> = Vec::new();
    if !active_icon.is_empty()
        && let Some(d) = find_icon_dir_anywhere(&active_icon) {
            icon_dirs_to_scan.push((active_icon.clone(), d));
        }
    if !active_cursor.is_empty()
        && let Some(d) = find_icon_dir_anywhere(&active_cursor) {
            icon_dirs_to_scan.push((active_cursor.clone(), d));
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
        if let Some(ref hr) = hatter_releases
            && canon.starts_with(hr) {
                if !hatter_variants.contains(&name) {
                    hatter_variants.push(name.clone());
                }
                let is_act = name == active_icon;
                if hatter_rep_path.is_none() || is_act {
                    hatter_rep_path = Some((name, dir_path, is_act));
                }
                continue;
            }

        let has_cursors = dir_path.join("cursors").is_dir();
        let has_icons = dir_path.join("index.theme").is_file()
            && (dir_path.join("scalable").is_dir()
                || dir_path.join("16x16").is_dir()
                || dir_path.join("48x48").is_dir()
                || dir_path.join("apps").is_dir()
                || !has_cursors);

        // Evaluate cursor role independently (hybrid themes like Adwaita/Breeze/WhiteSur support both!)
        if has_cursors && settings.check_active_cursor_theme && seen_cursor_canon.insert(canon.clone()) {
            let is_act = name == active_cursor;
            if is_act || !has_icons {
                pending_evals.push(PendingThemeEval {
                    role: "cursor_theme",
                    role_label: "İmleç (Cursor) Paketi",
                    name: name.clone(),
                    is_active: is_act,
                    dir_path: dir_path.clone(),
                    variants: Vec::new(),
                });
            }
        }
        // Evaluate icon role independently
        if has_icons && settings.check_active_icon_theme && seen_icon_canon.insert(canon) {
            let is_act = name == active_icon;
            pending_evals.push(PendingThemeEval {
                role: "icon_theme",
                role_label: "İkon Paketi",
                name,
                is_active: is_act,
                dir_path,
                variants: Vec::new(),
            });
        }
    }

    if settings.check_active_icon_theme
        && let Some((rep_name, rep_dir, is_act)) = hatter_rep_path {
            hatter_variants.sort();
            pending_evals.push(PendingThemeEval {
                role: "icon_theme",
                role_label: "İkon Paketi Ailesi",
                name: rep_name,
                is_active: is_act || hatter_variants.iter().any(|v| v == &active_icon),
                dir_path: rep_dir,
                variants: hatter_variants,
            });
        }

    // GTK & GNOME Shell Themes (active + user-installed `~/.local/share/themes` & `~/.themes`)
    if settings.check_active_gtk_shell_theme {
        let mut theme_dirs: Vec<(String, PathBuf, &'static str, &'static str, bool)> = Vec::new();
        if !active_gtk.is_empty()
            && let Some(d) = find_theme_dir_anywhere(&active_gtk) {
                theme_dirs.push((active_gtk.clone(), d, "gtk_theme", "GTK Uygulama Teması", true));
            }
        if !active_shell.is_empty() && active_shell != "Default" && active_shell != active_gtk
            && let Some(d) = find_theme_dir_anywhere(&active_shell) {
                theme_dirs.push((active_shell.clone(), d, "shell_theme", "GNOME Kabuk Teması", true));
            }
        if let Some(ref h) = home {
            for base in [h.join(".local/share/themes"), h.join(".themes")] {
                if let Ok(rd) = fs::read_dir(base) {
                    for e in rd.flatten() {
                        let fname = e.file_name().to_string_lossy().to_string();
                        if fname.starts_with('.') || !e.path().is_dir() {
                            continue;
                        }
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
            if let Ok(canon) = fs::canonicalize(&d)
                && !seen_theme_canon.insert(canon) {
                    continue;
                }
            pending_evals.push(PendingThemeEval {
                role,
                role_label: rlabel,
                name,
                is_active: is_act,
                dir_path: d,
                variants: Vec::new(),
            });
        }
    }

    // Active UI & Monospace Fonts + User `~/.local/share/fonts` families
    if settings.check_active_fonts {
        let mut font_queries: Vec<(&'static str, &'static str, String)> = Vec::new();
        if let Some(ui_f) = query_gsetting("org.gnome.desktop.interface", "font-name").or_else(|| query_gtk_ini("gtk-font-name")) {
            font_queries.push(("ui_font", "Arayüz Yazı Tipi", strip_font_size(&ui_f)));
        }
        if let Some(mono_f) = query_gsetting("org.gnome.desktop.interface", "monospace-font-name") {
            font_queries.push(("monospace_font", "Eş Aralıklı (Monospace) Font", strip_font_size(&mono_f)));
        }
        for (role, rlabel, fam) in font_queries {
            if let Some(fpath) = resolve_font_file(&fam) {
                pending_evals.push(PendingThemeEval {
                    role,
                    role_label: rlabel,
                    name: fam,
                    is_active: true,
                    dir_path: fpath,
                    variants: Vec::new(),
                });
            }
        }
        if let Some(ref h) = home
            && let Ok(rd) = fs::read_dir(h.join(".local/share/fonts")) {
                for e in rd.flatten() {
                    let fname = e.file_name().to_string_lossy().to_string();
                    if !fname.starts_with('.') && e.path().is_dir() {
                        statuses.push(ActiveThemeStatus {
                            role: "user_font".into(),
                            role_label: "Kullanıcı Font Paketi".into(),
                            active_name: fname,
                            is_active: false,
                            resolved_path: Some(e.path().display().to_string()),
                            source_kind: "user_local".into(),
                            owner_detail: "Kullanıcı dizininde yerel yazı tipi".into(),
                            current_version: "yerel".into(),
                            latest_version: None,
                            update_available: false,
                            suggested_upstream_url: None,
                            inherits: Vec::new(),
                            missing_inherits: Vec::new(),
                            variants: Vec::new(),
                            cursor_sizes: Vec::new(),
                            file_count: 1,
                            cache_valid: true,
                            update_item_id: None,
                        });
                    }
                }
            }
    }

    // Evaluate all theme packs concurrently (parallel `git ls-remote` / `curl` checks)
    let eval_queue = std::sync::Mutex::new(pending_evals);
    let statuses_out = std::sync::Mutex::new(statuses);
    let cands_out = std::sync::Mutex::new(candidates);
    let workers = 4usize;
    std::thread::scope(|s| {
        for _ in 0..workers {
            s.spawn(|| loop {
                let next = eval_queue.lock().unwrap().pop();
                let Some(ev) = next else {
                    break;
                };
                let mut local_cands = Vec::new();
                let st = evaluate_theme_pack(
                    ev.role,
                    ev.role_label,
                    &ev.name,
                    ev.is_active,
                    ev.dir_path,
                    ev.variants,
                    settings,
                    os_pending_names,
                    custom_assets,
                    &mut local_cands,
                );
                statuses_out.lock().unwrap().push(st);
                if !local_cands.is_empty() {
                    cands_out.lock().unwrap().extend(local_cands);
                }
            });
        }
    });
    let mut statuses = statuses_out.into_inner().unwrap();
    let mut candidates = cands_out.into_inner().unwrap();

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

    #[test]
    fn role_aware_upstream_and_prerelease_tag_filters_work() {
        assert!(!is_prerelease_tag("v2.0.0"));
        assert!(!is_prerelease_tag("arc-theme-1.0"));
        assert!(!is_prerelease_tag("cursor-v1.5.0"));
        assert!(is_prerelease_tag("v2.0.0-rc1"));
        assert!(is_prerelease_tag("v2.0.0-alpha.2"));

        let s = RefitSettings::default();
        let gtk_cat = lookup_upstream("gtk_theme", "catppuccin-mocha-blue", Path::new("/tmp"), &s, &[]);
        assert_eq!(gtk_cat.as_ref().map(|x| x.0.as_str()), Some("https://github.com/catppuccin/gtk"));
        let cur_cat = lookup_upstream("cursor_theme", "catppuccin-mocha-dark-cursors", Path::new("/tmp"), &s, &[]);
        assert_eq!(cur_cat.as_ref().map(|x| x.0.as_str()), Some("https://github.com/catppuccin/cursors"));
        assert!(lookup_upstream("icon_theme", "Stella", Path::new("/tmp"), &s, &[]).is_none());
    }
}
