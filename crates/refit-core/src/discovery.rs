// SPDX-License-Identifier: GPL-3.0-or-later
// Deep Application Discovery, Ownership Classification, Config Repair & Upstream Radar
// - Scans `.desktop` entries, `~/Applications`, `~/.local/bin`, and `/opt`
// - Resolves package manager ownership in bulk (pacman/dpkg/rpm) with zero per-file subprocess spam
// - Inspects AppImage ELF `.upd_info` / zsync strings and filename versions
// - Detects broken/stale `.desktop` `Exec=` paths and repairs them atomically
// - Runs read-only Upstream Radar (GitHub releases.atom / latest redirect) for distro/foreign apps

use crate::antigravity::is_newer_semver;
use crate::icons::IconResolver;
use crate::model::Urgency;
use crate::preflight::{find_in_path, find_user_tool, run_cmd_timeout};
use crate::providers::RawCandidate;
use crate::settings::RefitSettings;
use crate::storage::RefitStore;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OwnershipKind {
    DistroManaged,
    AurManaged,
    FlatpakManaged,
    SnapManaged,
    AppImageManaged,
    StandaloneManaged,
    OrphanForeign,
    Unknown,
}

impl OwnershipKind {
    pub fn label_tr(self) -> &'static str {
        match self {
            Self::DistroManaged => "Sistem Deposu",
            Self::AurManaged => "AUR",
            Self::FlatpakManaged => "Flatpak",
            Self::SnapManaged => "Snap",
            Self::AppImageManaged => "AppImage",
            Self::StandaloneManaged => "Taşınabilir / Yerel",
            Self::OrphanForeign => "3. Parti Paket",
            Self::Unknown => "Bilinmeyen",
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiscoveredApp {
    pub id: String,
    pub name: String,
    pub ownership: OwnershipKind,
    pub provider_label: String,
    pub installed_version: Option<String>,
    pub exec_path: Option<String>,
    #[serde(default)]
    pub desktop_files: Vec<String>,
    pub upstream_url: Option<String>,
    pub update_channel: String,
    #[serde(default)]
    pub config_issues: Vec<String>,
    #[serde(default)]
    pub icon_name: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpstreamAdvisory {
    pub app_id: String,
    pub app_name: String,
    pub ownership: OwnershipKind,
    pub installed_version: String,
    pub upstream_version: String,
    pub is_prerelease: bool,
    pub source_url: String,
    pub note: String,
    #[serde(default)]
    pub icon_name: String,
}

#[derive(Debug, Clone)]
pub struct AppImageUpdateSpec {
    pub app_id: String,
    pub name: String,
    pub current_path: PathBuf,
    pub current_version: String,
    pub new_version: String,
    pub download_url: String,
    pub sha256_url: Option<String>,
    pub desktop_files: Vec<PathBuf>,
}

#[derive(Debug, Clone)]
struct DesktopEntryInfo {
    path: PathBuf,
    name: String,
    exec_bin: String,
    no_display: bool,
    is_user: bool,
}

fn known_upstream_repo(id_or_name: &str) -> Option<&'static str> {
    let low = id_or_name.to_lowercase();
    if low.contains("heroic") {
        Some("https://github.com/Heroic-Games-Launcher/HeroicGamesLauncher")
    } else if low == "gh" {
        Some("https://github.com/cli/cli")
    } else if low == "spoofdpi" {
        Some("https://github.com/xvzc/SpoofDPI")
    } else if low.contains("helium-browser") {
        Some("https://github.com/imputnet/helium-linux")
    } else if low.contains("codex") {
        Some("https://github.com/openai/codex")
    } else if low.contains("vesktop") {
        Some("https://github.com/Vencord/Vesktop")
    } else if low.contains("prismlauncher") {
        Some("https://github.com/PrismLauncher/PrismLauncher")
    } else {
        None
    }
}

/// Extracts semantic version from filenames like `pdfcraft-0.23.2-linux-x86_64.AppImage`
/// or `photocraft-0.24.0-rc.2-linux-x86_64.AppImage`.
pub fn parse_version_from_filename(filename: &str) -> Option<String> {
    let stem = filename
        .trim_end_matches(".AppImage")
        .trim_end_matches(".appimage");
    let parts: Vec<&str> = stem.split(['-', '_']).collect();
    for (idx, part) in parts.iter().enumerate() {
        let p = part.trim_start_matches('v');
        if p.chars().next().is_some_and(|c| c.is_ascii_digit()) && p.contains('.') {
            // Include prerelease suffix like `-rc.2`, `-beta.1`, `-alpha.3` if immediately following
            if let Some(next) = parts.get(idx + 1) {
                let nl = next.to_ascii_lowercase();
                if nl.starts_with("rc") || nl.starts_with("beta") || nl.starts_with("alpha") {
                    return Some(format!("{p}-{next}"));
                }
            }
            return Some(p.to_string());
        }
    }
    None
}

/// Pure-Rust scan for embedded AppImage update metadata (`gh-releases-zsync|...` or `zsync|...`)
/// inside the binary without needing `appimagetool`.
pub fn extract_appimage_update_info(path: &Path) -> Option<String> {
    let data = fs::read(path).ok()?;
    extract_appimage_update_info_from_bytes(&data)
}

pub fn extract_appimage_update_info_from_bytes(data: &[u8]) -> Option<String> {
    for marker in [b"gh-releases-zsync|".as_slice(), b"zsync|".as_slice()] {
        if let Some(pos) = data.windows(marker.len()).position(|w| w == marker) {
            let tail = &data[pos..data.len().min(pos + 512)];
            let end = tail
                .iter()
                .position(|&b| b == 0 || b == b'\n' || b == b'\r')
                .unwrap_or(tail.len());
            if let Ok(s) = std::str::from_utf8(&tail[..end]) {
                let trimmed = s.trim();
                if trimmed.len() > marker.len() {
                    return Some(trimmed.to_string());
                }
            }
        }
    }
    None
}

fn parse_gh_zsync_repo(upd_info: &str) -> Option<(String, String, String)> {
    // Format: gh-releases-zsync|<owner>|<repo>|<tag_or_latest>|<filename_pattern>
    let rest = upd_info.strip_prefix("gh-releases-zsync|")?;
    let cols: Vec<&str> = rest.split('|').collect();
    if cols.len() >= 4 && !cols[0].is_empty() && !cols[1].is_empty() {
        Some((
            format!("https://github.com/{}/{}", cols[0], cols[1]),
            cols[2].to_string(),
            cols[3].to_string(),
        ))
    } else {
        None
    }
}

fn extract_exec_binary(exec_raw: &str) -> Option<String> {
    let trimmed = exec_raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(rest) = trimmed.strip_prefix('"') {
        let end = rest.find('"')?;
        return Some(rest[..end].to_string());
    }
    let mut parts = trimmed.split_whitespace();
    let first = parts.next()?;
    if first == "env" {
        for tok in parts {
            if !tok.contains('=') {
                return Some(tok.to_string());
            }
        }
        return None;
    }
    Some(first.to_string())
}

fn is_noise_desktop_entry(fname: &str, exec_bin: &str) -> bool {
    let low = fname.to_ascii_lowercase();
    low.starts_with("wine-extension-")
        || low.starts_with("chrome-")
        || exec_bin.contains("--app-id=")
        || exec_bin.starts_with("steam://")
        || exec_bin.contains("xdg-open")
}

fn scan_desktop_entries() -> Vec<DesktopEntryInfo> {
    let mut dirs: Vec<(PathBuf, bool)> = Vec::new();
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        dirs.push((home.join(".local/share/applications"), true));
    }
    dirs.push((PathBuf::from("/usr/local/share/applications"), false));
    dirs.push((PathBuf::from("/usr/share/applications"), false));

    let mut out = Vec::new();
    for (dir, is_user) in dirs {
        let Ok(entries) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if p.extension().and_then(|s| s.to_str()) != Some("desktop") {
                continue;
            }
            let Ok(txt) = fs::read_to_string(&p) else {
                continue;
            };
            let mut in_main = false;
            let mut name = String::new();
            let mut exec_raw = String::new();
            let mut no_display = false;
            for line in txt.lines() {
                let l = line.trim();
                if l.starts_with('[') {
                    in_main = l == "[Desktop Entry]";
                    continue;
                }
                if !in_main || l.starts_with('#') {
                    continue;
                }
                if let Some(v) = l.strip_prefix("Name=") {
                    if name.is_empty() {
                        name = v.trim().to_string();
                    }
                } else if let Some(v) = l.strip_prefix("Exec=") {
                    if exec_raw.is_empty() {
                        exec_raw = v.trim().to_string();
                    }
                } else if let Some(v) = l.strip_prefix("NoDisplay=") {
                    no_display = v.trim().eq_ignore_ascii_case("true");
                }
            }
            let Some(exec_bin) = extract_exec_binary(&exec_raw) else {
                continue;
            };
            let fname = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if is_noise_desktop_entry(fname, &exec_bin) {
                continue;
            }
            if name.is_empty() {
                name = fname.trim_end_matches(".desktop").to_string();
            }
            out.push(DesktopEntryInfo {
                path: p,
                name,
                exec_bin,
                no_display,
                is_user,
            });
        }
    }
    out
}

fn bulk_pacman_foreign_and_urls() -> (HashSet<String>, HashMap<String, (String, Option<String>)>) {
    let mut foreign = HashSet::new();
    let mut installed = HashMap::new();
    let Some(pac) = find_in_path("pacman") else {
        return (foreign, installed);
    };
    if let Ok(out) = run_cmd_timeout(&pac, &["-Qmq"], None, Duration::from_secs(4)) {
        if out.status.success() {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let t = line.trim();
                if !t.is_empty() {
                    foreign.insert(t.to_string());
                }
            }
        }
    }
    if let Ok(out) = run_cmd_timeout(&pac, &["-Qi"], None, Duration::from_secs(6)) {
        if out.status.success() {
            let mut cur_name = String::new();
            let mut cur_ver = String::new();
            let mut cur_url: Option<String> = None;
            let flush = |name: &mut String,
                         ver: &mut String,
                         url: &mut Option<String>,
                         map: &mut HashMap<String, (String, Option<String>)>| {
                if !name.is_empty() {
                    map.insert(name.clone(), (ver.clone(), url.take()));
                }
                name.clear();
                ver.clear();
                *url = None;
            };
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                if line.trim().is_empty() {
                    flush(&mut cur_name, &mut cur_ver, &mut cur_url, &mut installed);
                    continue;
                }
                if let Some((k, v)) = line.split_once(':') {
                    let key = k.trim();
                    let val = v.trim();
                    match key {
                        "Name" => cur_name = val.to_string(),
                        "Version" => cur_ver = val.to_string(),
                        "URL" if val != "None" && (val.starts_with("http://") || val.starts_with("https://")) => {
                            cur_url = Some(val.to_string());
                        }
                        _ => {}
                    }
                }
            }
            flush(&mut cur_name, &mut cur_ver, &mut cur_url, &mut installed);
        }
    }
    (foreign, installed)
}

fn bulk_pacman_owners(paths: &[String]) -> HashMap<String, String> {
    let mut owners = HashMap::new();
    if paths.is_empty() {
        return owners;
    }
    let Some(pac) = find_in_path("pacman") else {
        return owners;
    };
    for chunk in paths.chunks(80) {
        let mut args = vec!["-Qo"];
        for p in chunk {
            args.push(p.as_str());
        }
        if let Ok(out) = run_cmd_timeout(&pac, &args, None, Duration::from_secs(5)) {
            let combined = format!(
                "{}\n{}",
                String::from_utf8_lossy(&out.stdout),
                String::from_utf8_lossy(&out.stderr)
            );
            for line in combined.lines() {
                if let Some((left, right)) = line.split_once(" is owned by ") {
                    let path_part = left.trim();
                    if let Some(pkg) = right.split_whitespace().next() {
                        owners.insert(path_part.to_string(), pkg.to_string());
                    }
                }
            }
        }
    }
    owners
}

fn resolve_command_path(exec_bin: &str) -> Option<PathBuf> {
    let p = Path::new(exec_bin);
    if p.is_absolute() {
        return Some(p.to_path_buf());
    }
    find_user_tool(exec_bin).or_else(|| find_in_path(exec_bin))
}

/// Finds a newer AppImage in the same directory when `.desktop` points to an older missing filename
/// (e.g. `solidcraft-0.53.0-linux-x86_64.AppImage` -> `solidcraft-0.54.1-linux-x86_64.AppImage`).
pub fn find_newer_sibling_appimage(broken_path: &Path) -> Option<PathBuf> {
    let parent = broken_path.parent()?;
    let broken_name = broken_path.file_name()?.to_str()?;
    let prefix = broken_name
        .split(['-', '_'])
        .next()
        .unwrap_or("")
        .to_ascii_lowercase();
    if prefix.len() < 3 {
        return None;
    }
    let mut best: Option<(String, PathBuf)> = None;
    let entries = fs::read_dir(parent).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if !p.is_file() {
            continue;
        }
        let fname = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
        let low = fname.to_ascii_lowercase();
        if !low.ends_with(".appimage") || !low.starts_with(&prefix) {
            continue;
        }
        let ver = parse_version_from_filename(fname).unwrap_or_else(|| "0.0.0".to_string());
        match &best {
            None => best = Some((ver, p)),
            Some((best_ver, _)) if is_newer_semver(best_ver, &ver) => best = Some((ver, p)),
            _ => {}
        }
    }
    best.map(|(_, p)| p)
}

/// Atomically rewrites `Exec=` in a `.desktop` file when the old AppImage path changed.
pub fn repair_desktop_exec_path(desktop_path: &Path, old_exec: &str, new_exec: &Path) -> io::Result<()> {
    let txt = fs::read_to_string(desktop_path)?;
    let new_str = new_exec.display().to_string();
    let updated = txt.replace(old_exec, &new_str);
    if updated == txt {
        return Ok(());
    }
    let tmp = desktop_path.with_extension("desktop.refit-tmp");
    fs::write(&tmp, updated)?;
    fs::rename(&tmp, desktop_path)?;
    if let Some(parent) = desktop_path.parent() {
        if let Some(udd) = find_in_path("update-desktop-database") {
            let _ = Command::new(udd).arg(parent).stdin(Stdio::null()).status();
        }
    }
    Ok(())
}

#[derive(Debug, Clone)]
pub struct ParsedAtomRelease {
    pub tag: String,
    pub title: String,
    pub is_prerelease: bool,
}

fn extract_tag_body<'a>(block: &'a str, tag: &str) -> Option<&'a str> {
    let open = format!("<{tag}>");
    let close = format!("</{tag}>");
    let start = block.find(&open)? + open.len();
    let end = block[start..].find(&close)? + start;
    Some(block[start..end].trim())
}

fn extract_version_token(raw: &str) -> Option<String> {
    for tok in raw.split(|c: char| c.is_whitespace() || matches!(c, '"' | '\'' | '(' | ')' | '[' | ']' | ',')) {
        let clean = tok.trim_start_matches('v').trim_end_matches('.');
        if clean.chars().next().is_some_and(|c| c.is_ascii_digit()) && clean.contains('.') {
            return Some(clean.to_string());
        }
    }
    None
}

pub fn looks_like_prerelease(text: &str) -> bool {
    let low = text.to_ascii_lowercase();
    low.contains("beta")
        || low.contains("alpha")
        || low.contains("-rc")
        || low.contains(" rc")
        || low.contains("preview")
        || low.contains("nightly")
}

/// Parses GitHub/GitLab/Codeberg `releases.atom` feed with zero GitHub API rate-limit cost!
pub fn parse_github_releases_atom(xml: &str) -> Vec<ParsedAtomRelease> {
    let mut out = Vec::new();
    for entry in xml.split("<entry>").skip(1) {
        let Some((body, _)) = entry.split_once("</entry>") else {
            continue;
        };
        let title = extract_tag_body(body, "title").unwrap_or("").to_string();
        let id_tag = extract_tag_body(body, "id").unwrap_or("");
        let raw_tag = id_tag.rsplit('/').next().unwrap_or("").trim();
        let ver = extract_version_token(raw_tag)
            .or_else(|| extract_version_token(&title))
            .unwrap_or_default();
        if ver.is_empty() {
            continue;
        }
        let is_pre = looks_like_prerelease(raw_tag) || looks_like_prerelease(&title);
        out.push(ParsedAtomRelease {
            tag: ver,
            title,
            is_prerelease: is_pre,
        });
    }
    out
}

fn fetch_github_atom_cached(repo_url: &str, store: Option<&RefitStore>) -> Option<Vec<ParsedAtomRelease>> {
    let clean = repo_url.trim_end_matches('/').trim_end_matches(".git");
    if !clean.starts_with("https://github.com/") {
        return None;
    }
    let cache_key = format!("atom_cache:{clean}");
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    if let Some(st) = store {
        if let Ok(Some(cached)) = st.get_meta(&cache_key) {
            if let Some((ts_str, xml)) = cached.split_once('\n') {
                if let Ok(ts) = ts_str.parse::<u64>() {
                    if now.saturating_sub(ts) < 6 * 3600 {
                        return Some(parse_github_releases_atom(xml));
                    }
                }
            }
        }
    }

    let curl = find_in_path("curl")?;
    let atom_url = format!("{clean}/releases.atom");
    let out = run_cmd_timeout(
        &curl,
        &["-fsSL", "--proto", "=https", "--proto-redir", "=https", "--max-time", "4", &atom_url],
        None,
        Duration::from_secs(5),
    )
    .ok()?;
    if !out.status.success() {
        return None;
    }
    let xml = String::from_utf8_lossy(&out.stdout).to_string();
    if let Some(st) = store {
        let _ = st.set_meta(&cache_key, &format!("{now}\n{xml}"));
    }
    Some(parse_github_releases_atom(&xml))
}

fn normalize_distro_version(raw: &str) -> String {
    let no_epoch = raw.split_once(':').map(|(_, r)| r).unwrap_or(raw);
    no_epoch.split('-').next().unwrap_or(no_epoch).to_string()
}

pub fn discover_apps_and_radar(
    settings: &RefitSettings,
    aur_out_of_date: &[(String, String, String)],
    icon_resolver: &IconResolver,
) -> (Vec<DiscoveredApp>, Vec<UpstreamAdvisory>, Vec<RawCandidate>) {
    let mut apps: Vec<DiscoveredApp> = Vec::new();
    let mut advisories: Vec<UpstreamAdvisory> = Vec::new();
    let mut candidates: Vec<RawCandidate> = Vec::new();

    if !settings.check_appimages_and_standalone && !settings.check_upstream_radar {
        return (apps, advisories, candidates);
    }

    let entries = scan_desktop_entries();
    let (foreign_pkgs, installed_pkg_info) = bulk_pacman_foreign_and_urls();

    let mut resolve_paths = Vec::new();
    let mut entry_resolved: Vec<(DesktopEntryInfo, Option<PathBuf>)> = Vec::new();
    for e in entries {
        let rp = resolve_command_path(&e.exec_bin);
        if let Some(ref p) = rp {
            let p_str = p.display().to_string();
            if p_str.starts_with("/usr/") || p_str.starts_with("/opt/") {
                resolve_paths.push(p_str);
            }
        }
        entry_resolved.push((e, rp));
    }
    let owners = bulk_pacman_owners(&resolve_paths);

    // Track AppImages across `.desktop` + `~/Applications` + `~/.local/bin`
    let mut seen_appimage_paths: HashSet<PathBuf> = HashSet::new();
    let mut seen_ids: HashSet<String> = HashSet::new();
    let mut app_groups: HashMap<String, DiscoveredApp> = HashMap::new();

    for (e, resolved) in entry_resolved {
        let exec_low = e.exec_bin.to_ascii_lowercase();
        let is_appimage = exec_low.ends_with(".appimage");

        if is_appimage {
            let p = PathBuf::from(&e.exec_bin);
            let mut config_issues = Vec::new();
            let mut effective_path = p.clone();
            if !p.exists() {
                if let Some(newer) = find_newer_sibling_appimage(&p) {
                    config_issues.push(format!(
                        "{} eski/eksik yola bakıyor ({}) → {} ile onarılabilir",
                        e.path.file_name().and_then(|s| s.to_str()).unwrap_or("desktop"),
                        p.file_name().and_then(|s| s.to_str()).unwrap_or(""),
                        newer.file_name().and_then(|s| s.to_str()).unwrap_or(""),
                    ));
                    effective_path = newer;
                } else {
                    config_issues.push(format!("Hedef AppImage diskte bulunamadı: {}", p.display()));
                }
            }

            let slug = effective_path
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(&e.name)
                .split(['-', '_'])
                .next()
                .unwrap_or(&e.name)
                .to_ascii_lowercase();
            let id = format!("appimage:{slug}");
            seen_appimage_paths.insert(effective_path.clone());

            let inst_ver = effective_path
                .file_name()
                .and_then(|s| s.to_str())
                .and_then(parse_version_from_filename);
            let upd_info = if effective_path.is_file() {
                extract_appimage_update_info(&effective_path)
            } else {
                None
            };
            let custom_url = settings.custom_app_sources.get(&id).cloned();
            let gh_url = upd_info
                .as_deref()
                .and_then(parse_gh_zsync_repo)
                .map(|(u, _, _)| u)
                .or(custom_url);

            let update_channel = if upd_info.is_some() {
                "appimage_zsync"
            } else if gh_url.is_some() {
                "github_release"
            } else {
                "unmonitored"
            };

            let entry_rec = app_groups.entry(id.clone()).or_insert_with(|| DiscoveredApp {
                id: id.clone(),
                name: e.name.clone(),
                ownership: OwnershipKind::AppImageManaged,
                provider_label: "AppImage".to_string(),
                installed_version: inst_ver.clone(),
                exec_path: Some(effective_path.display().to_string()),
                desktop_files: Vec::new(),
                upstream_url: gh_url.clone(),
                update_channel: update_channel.to_string(),
                config_issues: Vec::new(),
                icon_name: String::new(),
            });
            entry_rec.desktop_files.push(e.path.display().to_string());
            entry_rec.config_issues.extend(config_issues);
            continue;
        }

        if e.no_display {
            continue;
        }

        let exec_str = resolved
            .as_ref()
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| e.exec_bin.clone());

        if let Some(pkg) = owners.get(&exec_str) {
            let is_foreign = foreign_pkgs.contains(pkg);
            let (pkg_ver, pkg_url) = installed_pkg_info
                .get(pkg)
                .cloned()
                .unwrap_or_default();
            let ownership = if is_foreign {
                OwnershipKind::AurManaged
            } else {
                OwnershipKind::DistroManaged
            };
            let id = format!("pkg:{pkg}");
            if seen_ids.insert(id.clone()) {
                apps.push(DiscoveredApp {
                    id,
                    name: e.name.clone(),
                    ownership,
                    provider_label: if is_foreign { "AUR / Foreign".into() } else { "Sistem Deposu".into() },
                    installed_version: (!pkg_ver.is_empty()).then_some(pkg_ver),
                    exec_path: Some(exec_str),
                    desktop_files: vec![e.path.display().to_string()],
                    upstream_url: pkg_url.or_else(|| known_upstream_repo(pkg).map(str::to_string)),
                    update_channel: "managed_by_pm".to_string(),
                    config_issues: Vec::new(),
                    icon_name: String::new(),
                });
            }
        } else if e.is_user && (exec_str.contains("/.local/") || exec_str.starts_with("/opt/")) {
            let bin_name = Path::new(&exec_str)
                .file_name()
                .and_then(|s| s.to_str())
                .unwrap_or(&e.name)
                .to_string();
            let id = format!("standalone:{bin_name}");
            if seen_ids.insert(id.clone()) {
                let upstream = settings
                    .custom_app_sources
                    .get(&id)
                    .cloned()
                    .or_else(|| known_upstream_repo(&bin_name).map(str::to_string));
                apps.push(DiscoveredApp {
                    id,
                    name: e.name.clone(),
                    ownership: OwnershipKind::StandaloneManaged,
                    provider_label: "Taşınabilir / Yerel".to_string(),
                    installed_version: None,
                    exec_path: Some(exec_str),
                    desktop_files: vec![e.path.display().to_string()],
                    upstream_url: upstream.clone(),
                    update_channel: if upstream.is_some() { "github_release" } else { "unmonitored" }.to_string(),
                    config_issues: Vec::new(),
                    icon_name: String::new(),
                });
            }
        }
    }

    // Add standalone AppImages in `~/Applications` & `~/.local/bin` not referenced by `.desktop`
    if let Some(home) = std::env::var_os("HOME").map(PathBuf::from) {
        for dir in [home.join("Applications"), home.join(".local/bin")] {
            if let Ok(rd) = fs::read_dir(&dir) {
                for ent in rd.flatten() {
                    let p = ent.path();
                    if !p.is_file() {
                        continue;
                    }
                    let fname = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
                    if !fname.to_ascii_lowercase().ends_with(".appimage") || seen_appimage_paths.contains(&p) {
                        continue;
                    }
                    let slug = fname.split(['-', '_']).next().unwrap_or(fname).to_ascii_lowercase();
                    if slug.contains("antigravity") {
                        continue;
                    }
                    let id = format!("appimage:{slug}");
                    app_groups.entry(id.clone()).or_insert_with(|| DiscoveredApp {
                        id,
                        name: fname.trim_end_matches(".AppImage").to_string(),
                        ownership: OwnershipKind::AppImageManaged,
                        provider_label: "AppImage".to_string(),
                        installed_version: parse_version_from_filename(fname),
                        exec_path: Some(p.display().to_string()),
                        desktop_files: Vec::new(),
                        upstream_url: None,
                        update_channel: "unmonitored".to_string(),
                        config_issues: Vec::new(),
                        icon_name: String::new(),
                    });
                }
            }
        }
    }

    // Also probe notable standalone binaries in `~/.local/bin` (`gh`, `codex`, `spoofdpi`)
    for (bin, label) in [("gh", "GitHub CLI"), ("codex", "OpenAI Codex CLI"), ("spoofdpi", "SpoofDPI")] {
        let id = format!("standalone:{bin}");
        if seen_ids.contains(&id) {
            continue;
        }
        if let Some(bin_path) = find_user_tool(bin) {
            seen_ids.insert(id.clone());
            let upstream = settings
                .custom_app_sources
                .get(&id)
                .cloned()
                .or_else(|| known_upstream_repo(bin).map(str::to_string));
            let cur_ver = run_cmd_timeout(&bin_path, &["--version"], None, Duration::from_secs(2))
                .ok()
                .filter(|o| o.status.success())
                .and_then(|o| extract_version_token(&String::from_utf8_lossy(&o.stdout)));
            apps.push(DiscoveredApp {
                id,
                name: label.to_string(),
                ownership: OwnershipKind::StandaloneManaged,
                provider_label: "Yerel İkili (~/.local/bin)".to_string(),
                installed_version: cur_ver,
                exec_path: Some(bin_path.display().to_string()),
                desktop_files: Vec::new(),
                upstream_url: upstream.clone(),
                update_channel: if upstream.is_some() { "github_release" } else { "unmonitored" }.to_string(),
                config_issues: Vec::new(),
                icon_name: String::new(),
            });
        }
    }

    apps.extend(app_groups.into_values());
    for app in &mut apps {
        let dt = icon_resolver.lookup_desktop(&app.id);
        let cat = if app.ownership == OwnershipKind::StandaloneManaged && app.desktop_files.is_empty() {
            "developer"
        } else {
            "application"
        };
        app.icon_name = icon_resolver.resolve_icon(&app.id, cat, Urgency::Standard, dt);
    }

    // Upstream Radar (read-only) + Unmanaged AppImage GitHub Release checks
    let store = RefitStore::open(&RefitStore::default_db_path()).ok();

    for (pkg, cur_ver, aur_ver) in aur_out_of_date {
        advisories.push(UpstreamAdvisory {
            app_id: format!("pkg:{pkg}"),
            app_name: pkg.clone(),
            ownership: OwnershipKind::AurManaged,
            installed_version: cur_ver.clone(),
            upstream_version: aur_ver.clone(),
            is_prerelease: false,
            source_url: format!("https://aur.archlinux.org/packages/{pkg}"),
            note: format!("AUR paketi bakımcısı tarafından güncel değil (Out-of-Date) işaretlenmiş ({cur_ver})"),
            icon_name: icon_resolver.resolve_icon(pkg, "application", Urgency::Standard, icon_resolver.lookup_desktop(pkg)),
        });
    }

    if settings.check_upstream_radar {
        let mut radar_targets = Vec::new();
        for app in &apps {
            if let Some(ref url) = app.upstream_url {
                if url.starts_with("https://github.com/") && app.installed_version.is_some() {
                    radar_targets.push((app.clone(), url.clone()));
                }
            }
            if radar_targets.len() >= 15 {
                break;
            }
        }

        for (app, url) in radar_targets {
            let Some(cur_raw) = app.installed_version.as_deref() else {
                continue;
            };
            let cur_norm = normalize_distro_version(cur_raw);
            let Some(releases) = fetch_github_atom_cached(&url, store.as_ref()) else {
                continue;
            };

            let best_stable = releases.iter().find(|r| !r.is_prerelease);
            let best_any = releases.first();

            if app.ownership == OwnershipKind::AppImageManaged {
                if let Some(rel) = best_stable {
                    if is_newer_semver(&cur_norm, &rel.tag) {
                        let mut cand = RawCandidate::new(
                            "appimage",
                            "application",
                            Some("appimage".into()),
                            app.id.clone(),
                            format!("AppImage güncellemesi · {}", app.exec_path.as_deref().unwrap_or("")),
                            cur_norm.clone(),
                            rel.tag.clone(),
                            0,
                            false, // Download URL resolution is checked when user binds direct asset or via zsync
                        );
                        cand.preferred_name = Some(app.name.clone());
                        cand.unique_id = Some(app.id.clone());
                        candidates.push(cand);
                    }
                }
                continue;
            }

            if let Some(rel) = best_stable {
                if is_newer_semver(&cur_norm, &rel.tag) {
                    advisories.push(UpstreamAdvisory {
                        app_id: app.id.clone(),
                        app_name: app.name.clone(),
                        ownership: app.ownership,
                        installed_version: cur_norm.clone(),
                        upstream_version: rel.tag.clone(),
                        is_prerelease: false,
                        source_url: url.clone(),
                        note: if app.ownership == OwnershipKind::StandaloneManaged {
                            format!(
                                "Yerel ikili şu an {} sürümünde; upstream {} mevcut",
                                cur_norm, rel.tag
                            )
                        } else {
                            format!(
                                "Upstream kararlı {} mevcut; {} deposu şu an {} sürümünde (depo bekleniyor)",
                                rel.tag, app.provider_label, cur_norm
                            )
                        },
                        icon_name: app.icon_name.clone(),
                    });
                    continue;
                }
            }

            if settings.include_prereleases {
                if let Some(pre) = best_any.filter(|r| r.is_prerelease) {
                    if is_newer_semver(&cur_norm, &pre.tag) || pre.title != cur_norm {
                        advisories.push(UpstreamAdvisory {
                            app_id: app.id.clone(),
                            app_name: app.name.clone(),
                            ownership: app.ownership,
                            installed_version: cur_norm.clone(),
                            upstream_version: pre.title.clone(),
                            is_prerelease: true,
                            source_url: url.clone(),
                            note: format!(
                                "Upstream ön-sürüm (beta/rc) mevcut: {} · Kurulu kararlı: {}",
                                pre.title, cur_norm
                            ),
                            icon_name: app.icon_name.clone(),
                        });
                    }
                }
            }
        }
    }

    apps.sort_by(|a, b| a.name.to_lowercase().cmp(&b.name.to_lowercase()));
    (apps, advisories, candidates)
}

/// Repairs any broken `.desktop` `Exec=` references for discovered AppImages in one call.
pub fn repair_app_desktop_entries(app_id: &str) -> io::Result<String> {
    let entries = scan_desktop_entries();
    let mut repaired = 0usize;
    for e in entries {
        if !e.exec_bin.to_ascii_lowercase().ends_with(".appimage") {
            continue;
        }
        let p = PathBuf::from(&e.exec_bin);
        if p.exists() {
            continue;
        }
        let slug = p
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .split(['-', '_'])
            .next()
            .unwrap_or("")
            .to_ascii_lowercase();
        let id = format!("appimage:{slug}");
        if id != app_id {
            continue;
        }
        if let Some(newer) = find_newer_sibling_appimage(&p) {
            repair_desktop_exec_path(&e.path, &e.exec_bin, &newer)?;
            repaired += 1;
        }
    }
    Ok(format!("{repaired} masaüstü kısayolu onarıldı"))
}

/// Atomically installs a downloaded/verified AppImage and updates associated `.desktop` entries.
pub fn atomic_replace_appimage(
    staged_file: &Path,
    target_file: &Path,
    desktop_files: &[PathBuf],
) -> io::Result<()> {
    if !staged_file.is_file() {
        return Err(io::Error::new(io::ErrorKind::NotFound, "Hazırlanan AppImage bulunamadı"));
    }
    if let Some(parent) = target_file.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::set_permissions(staged_file, fs::Permissions::from_mode(0o755))?;
    let tmp = target_file.with_extension("AppImage.refit-new");
    fs::copy(staged_file, &tmp)?;
    fs::set_permissions(&tmp, fs::Permissions::from_mode(0o755))?;
    fs::rename(&tmp, target_file)?;

    for df in desktop_files {
        if let Ok(txt) = fs::read_to_string(df) {
            for line in txt.lines() {
                if let Some(exec_raw) = line.trim().strip_prefix("Exec=") {
                    if let Some(old_bin) = extract_exec_binary(exec_raw) {
                        if old_bin.to_ascii_lowercase().ends_with(".appimage") && old_bin != target_file.display().to_string() {
                            let _ = repair_desktop_exec_path(df, &old_bin, target_file);
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_appimage_filenames_and_gh_zsync() {
        assert_eq!(
            parse_version_from_filename("pdfcraft-0.23.2-linux-x86_64.AppImage").as_deref(),
            Some("0.23.2")
        );
        assert_eq!(
            parse_version_from_filename("photocraft-0.24.0-rc.2-linux-x86_64.AppImage").as_deref(),
            Some("0.24.0-rc.2")
        );
        let blob = b"\x00\x00gh-releases-zsync|Heroic-Games-Launcher|HeroicGamesLauncher|latest|Heroic-*x86_64.AppImage.zsync\x00";
        let info = extract_appimage_update_info_from_bytes(blob).unwrap();
        let (url, tag, pat) = parse_gh_zsync_repo(&info).unwrap();
        assert_eq!(url, "https://github.com/Heroic-Games-Launcher/HeroicGamesLauncher");
        assert_eq!(tag, "latest");
        assert!(pat.contains("AppImage.zsync"));
    }

    #[test]
    fn parses_github_atom_feed_and_distinguishes_prereleases() {
        let xml = r#"
<feed xmlns="http://www.w3.org/2005/Atom">
  <entry><id>tag:github.com,2008:Repository/1/v3.0.0-beta.2</id><title>Heroic 3.0 Beta 2</title></entry>
  <entry><id>tag:github.com,2008:Repository/1/v2.22.4</id><title>2.22.4 Hotfix 4</title></entry>
</feed>"#;
        let parsed = parse_github_releases_atom(xml);
        assert_eq!(parsed.len(), 2);
        assert!(parsed[0].is_prerelease);
        assert!(!parsed[1].is_prerelease);
        assert_eq!(parsed[1].tag, "2.22.4");
    }

    #[test]
    fn repairs_broken_desktop_appimage_exec_path() {
        let tmp = std::env::temp_dir().join(format!("refit-disc-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        let old_app = tmp.join("solidcraft-0.53.0-linux-x86_64.AppImage");
        let new_app = tmp.join("solidcraft-0.54.1-linux-x86_64.AppImage");
        fs::write(&new_app, b"fake").unwrap();

        let found = find_newer_sibling_appimage(&old_app).unwrap();
        assert_eq!(found, new_app);

        let desktop = tmp.join("solidcraft.desktop");
        fs::write(&desktop, format!("[Desktop Entry]\nName=SolidCraft\nExec=\"{}\" --open-url %u\n", old_app.display())).unwrap();
        repair_desktop_exec_path(&desktop, &old_app.display().to_string(), &new_app).unwrap();
        let after = fs::read_to_string(&desktop).unwrap();
        assert!(after.contains("solidcraft-0.54.1-linux-x86_64.AppImage"));

        let _ = fs::remove_dir_all(&tmp);
    }
}
