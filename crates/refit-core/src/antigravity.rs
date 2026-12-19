// SPDX-License-Identifier: GPL-3.0-or-later
// Universal, Dependency-Free Google Antigravity 2.0 & CLI (`agy`) Detector and Updater
// Supports every Linux installation layout out-of-the-box:
//   - System directory installs (`/opt/antigravity`, `/opt/Antigravity`, `/usr/lib/antigravity`, `/usr/share/antigravity`)
//   - User-local directory installs (`~/.local/opt/antigravity`, `~/.local/share/antigravity`)
//   - Portable AppImage installs (`~/Applications/Antigravity*.AppImage`, `~/.local/bin/Antigravity*.AppImage`)
//   - Both `x86_64` (`latest-x64-linux.yml`) and `aarch64` (`latest-arm64-linux.yml`)
//   - SHA-512 manifest verification (`.deb` and AppImage `--appimage-extract`) + atomic swap with automatic rollback + Polkit (`pkexec`) escalation

use crate::preflight::{find_in_path, find_user_tool, resolve_pkexec_path, run_cmd_timeout};
use std::fs;
use std::io::{self, Read, Seek, SeekFrom};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

const APP_MANIFEST_BASE: &str =
    "https://antigravity-hub-auto-updater-974169037036.us-central1.run.app/manifest";
pub const CLI_UPDATER_URL: &str =
    "https://antigravity-cli-auto-updater-974169037036.us-central1.run.app";

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallOwnership {
    PacmanOwned(String),
    UserLocal,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AntigravityInstall {
    Directory {
        dir: PathBuf,
        version: String,
        requires_root: bool,
        ownership: InstallOwnership,
    },
    AppImage {
        path: PathBuf,
        version: String,
    },
}

impl AntigravityInstall {
    pub fn version(&self) -> &str {
        match self {
            Self::Directory { version, .. } | Self::AppImage { version, .. } => version,
        }
    }

    pub fn location(&self) -> &Path {
        match self {
            Self::Directory { dir, .. } => dir,
            Self::AppImage { path, .. } => path,
        }
    }

    pub fn summary(&self) -> String {
        match self {
            Self::Directory { dir, ownership, .. } => match ownership {
                InstallOwnership::PacmanOwned(pkg) => {
                    format!("Google Antigravity 2.0 (pacman/AUR: {pkg} · {})", dir.display())
                }
                InstallOwnership::UserLocal => {
                    format!("Google Antigravity 2.0 masaüstü uygulaması ({})", dir.display())
                }
            },
            Self::AppImage { path, .. } => {
                format!("Google Antigravity 2.0 AppImage ({})", path.display())
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AntigravityManifest {
    pub version: String,
    pub appimage_url: Option<String>,
    pub appimage_sha512: Option<String>,
    pub appimage_size: u64,
    pub deb_url: Option<String>,
    pub deb_sha512: Option<String>,
    pub deb_size: u64,
    pub tar_gz_url: Option<String>,
}

impl AntigravityManifest {
    pub fn estimated_download_bytes(&self, install: &AntigravityInstall) -> u64 {
        match install {
            AntigravityInstall::AppImage { .. } => self.appimage_size.max(self.deb_size),
            AntigravityInstall::Directory { .. } => {
                if self.deb_size > 0 {
                    self.deb_size
                } else {
                    self.appimage_size
                }
            }
        }
    }
}

pub fn manifest_url_for_arch() -> String {
    let channel = match std::env::consts::ARCH {
        "aarch64" => "latest-arm64-linux.yml",
        _ => "latest-x64-linux.yml",
    };
    format!("{APP_MANIFEST_BASE}/{channel}")
}

pub fn is_newer_semver(current: &str, latest: &str) -> bool {
    crate::util::is_newer_version(current, latest)
}

/// Reads top-level `package.json`'s `"version"` directly from an Electron `app.asar` archive.
pub fn read_asar_package_version(asar_path: &Path) -> Option<String> {
    let mut file = fs::File::open(asar_path).ok()?;
    let mut hdr = [0u8; 16];
    file.read_exact(&mut hdr).ok()?;
    let pickle_size = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]) as u64;
    let json_len = u32::from_le_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]) as usize;
    if json_len == 0 || json_len > 32 * 1024 * 1024 {
        return None;
    }
    let mut header_buf = vec![0u8; json_len];
    file.read_exact(&mut header_buf).ok()?;
    let header: serde_json::Value = serde_json::from_slice(&header_buf).ok()?;
    let pkg = header.get("files")?.get("package.json")?;
    let offset = pkg.get("offset")?.as_str()?.parse::<u64>().ok()?;
    let size = pkg.get("size")?.as_u64()? as usize;
    if size == 0 || size > 1024 * 1024 {
        return None;
    }
    let data_start = 8u64.checked_add(pickle_size)?;
    file.seek(SeekFrom::Start(data_start.checked_add(offset)?)).ok()?;
    let mut pkg_buf = vec![0u8; size];
    file.read_exact(&mut pkg_buf).ok()?;
    let pkg_json: serde_json::Value = serde_json::from_slice(&pkg_buf).ok()?;
    pkg_json
        .get("version")?
        .as_str()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn is_path_writable_by_current_user(path: &Path) -> bool {
    let target = if path.is_dir() {
        path
    } else {
        match path.parent() {
            Some(p) => p,
            None => return false,
        }
    };
    let Ok(cpath) = std::ffi::CString::new(target.to_string_lossy().as_bytes()) else {
        return false;
    };
    unsafe { libc::access(cpath.as_ptr(), libc::W_OK) == 0 }
}

fn detect_pacman_owner(binary_path: &Path) -> Option<String> {
    let p_str = binary_path.display().to_string();
    let pacman = find_in_path("pacman")?;
    let out = run_cmd_timeout(&pacman, &["-Qo", &p_str], None, Duration::from_secs(3)).ok()?;
    if !out.status.success() {
        return None;
    }
    let s = String::from_utf8_lossy(&out.stdout);
    let (_, rhs) = s.trim().rsplit_once("owned by ")?;
    let pkg = rhs.split_whitespace().next()?.trim();
    (!pkg.is_empty()).then(|| pkg.to_string())
}

fn candidate_app_dirs(home: Option<&Path>) -> Vec<PathBuf> {
    let mut dirs = vec![
        PathBuf::from("/opt/antigravity"),
        PathBuf::from("/opt/Antigravity"),
        PathBuf::from("/usr/lib/antigravity"),
        PathBuf::from("/usr/share/antigravity"),
    ];
    if let Some(h) = home {
        dirs.push(h.join(".local/opt/antigravity"));
        dirs.push(h.join(".local/share/antigravity"));
    }
    // Also follow symlink if `antigravity` in PATH points directly inside an install directory
    if let Some(bin) = find_user_tool("antigravity").or_else(|| find_in_path("antigravity"))
        && let Ok(canon) = fs::canonicalize(&bin)
            && let Some(parent) = canon.parent()
                && !dirs.iter().any(|d| d == parent) {
                    dirs.push(parent.to_path_buf());
                }
    dirs
}

fn appimage_version_state_path() -> Option<PathBuf> {
    crate::paths::antigravity_appimage_version_path()
}

fn detect_appimage(home: &Path) -> Option<AntigravityInstall> {
    let search_dirs = [home.join("Applications"), home.join(".local/bin")];
    for dir in &search_dirs {
        let Ok(entries) = fs::read_dir(dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let p = entry.path();
            if !p.is_file() {
                continue;
            }
            let lower = p
                .file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("")
                .to_lowercase();
            if lower.contains("antigravity") && lower.ends_with(".appimage") {
                let version = appimage_version_state_path()
                    .and_then(|vp| fs::read_to_string(vp).ok())
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
                    .or_else(|| {
                        let stem = p.file_stem()?.to_str()?;
                        crate::discovery::parse_version_from_filename(stem)
                    })
                    .unwrap_or_else(|| "0.0.0".to_string());
                return Some(AntigravityInstall::AppImage { path: p, version });
            }
        }
    }
    None
}

/// Detects any standard Linux Antigravity 2.0 installation (directory, pacman, or AppImage), cached for 5s.
pub fn detect_antigravity_app() -> Option<AntigravityInstall> {
    use std::sync::{Mutex, OnceLock};
    use std::time::{Duration, Instant};

    type AntigravityCache = OnceLock<Mutex<Option<(Instant, Option<AntigravityInstall>)>>>;
    static CACHE: AntigravityCache = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(None));
    if let Ok(guard) = cache.lock()
        && let Some((ts, ref cached)) = *guard
            && ts.elapsed() < Duration::from_secs(5) {
                return cached.clone();
            }
    let res = detect_antigravity_app_uncached();
    if let Ok(mut guard) = cache.lock() {
        *guard = Some((Instant::now(), res.clone()));
    }
    res
}

fn detect_antigravity_app_uncached() -> Option<AntigravityInstall> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    for dir in candidate_app_dirs(home.as_deref()) {
        let asar = dir.join("resources/app.asar");
        let bin = dir.join("antigravity");
        if asar.is_file() && bin.is_file()
            && let Some(version) = read_asar_package_version(&asar) {
                let writable = is_path_writable_by_current_user(&dir);
                let ownership = if !writable {
                    detect_pacman_owner(&bin)
                        .map(InstallOwnership::PacmanOwned)
                        .unwrap_or(InstallOwnership::UserLocal)
                } else {
                    InstallOwnership::UserLocal
                };
                return Some(AntigravityInstall::Directory {
                    dir,
                    version,
                    requires_root: !writable,
                    ownership,
                });
            }
    }
    if let Some(ref h) = home
        && let Some(ai) = detect_appimage(h) {
            return Some(ai);
        }
    None
}

/// Parses Google's `latest-{arch}-linux.yml` electron-updater manifest regardless of key order inside `files:` items.
pub fn parse_manifest(yaml: &str) -> Option<AntigravityManifest> {
    let mut version: Option<String> = None;
    let mut appimage_url: Option<String> = None;
    let mut appimage_sha512: Option<String> = None;
    let mut appimage_size: u64 = 0;
    let mut deb_url: Option<String> = None;
    let mut deb_sha512: Option<String> = None;
    let mut deb_size: u64 = 0;

    #[derive(Default)]
    struct PendingFile {
        url: Option<String>,
        sha512: Option<String>,
        size: u64,
    }
    let mut in_files = false;
    let mut pending: Option<PendingFile> = None;

    let flush_item = |item: PendingFile,
                      appimage_url: &mut Option<String>,
                      appimage_sha512: &mut Option<String>,
                      appimage_size: &mut u64,
                      deb_url: &mut Option<String>,
                      deb_sha512: &mut Option<String>,
                      deb_size: &mut u64| {
        let Some(url) = item.url else {
            return;
        };
        if !url.starts_with("https://") {
            return;
        }
        let path_part = url.split(['?', '#']).next().unwrap_or("").to_ascii_lowercase();
        if path_part.ends_with(".appimage") {
            *appimage_url = Some(url);
            if item.sha512.is_some() {
                *appimage_sha512 = item.sha512;
            }
            if item.size > 0 {
                *appimage_size = item.size;
            }
        } else if path_part.ends_with(".deb") {
            *deb_url = Some(url);
            if item.sha512.is_some() {
                *deb_sha512 = item.sha512;
            }
            if item.size > 0 {
                *deb_size = item.size;
            }
        }
    };

    for raw_line in yaml.lines() {
        let trimmed = raw_line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let is_top_level = !raw_line.starts_with(' ') && !raw_line.starts_with('\t') && !trimmed.starts_with('-');
        if is_top_level {
            if let Some(item) = pending.take() {
                flush_item(
                    item,
                    &mut appimage_url,
                    &mut appimage_sha512,
                    &mut appimage_size,
                    &mut deb_url,
                    &mut deb_sha512,
                    &mut deb_size,
                );
            }
            in_files = trimmed == "files:";
            if let Some(rest) = trimmed.strip_prefix("version:") {
                let v = rest.trim().trim_matches(|c| c == '"' || c == '\'');
                if !v.is_empty() {
                    version = Some(v.to_string());
                }
            }
            continue;
        }
        if !in_files {
            continue;
        }
        if let Some(after_dash) = trimmed.strip_prefix("- ") {
            if let Some(item) = pending.take() {
                flush_item(
                    item,
                    &mut appimage_url,
                    &mut appimage_sha512,
                    &mut appimage_size,
                    &mut deb_url,
                    &mut deb_sha512,
                    &mut deb_size,
                );
            }
            let mut item = PendingFile::default();
            if let Some((k, v)) = after_dash.split_once(':') {
                let val = v.trim().trim_matches(|c| c == '"' || c == '\'');
                match k.trim() {
                    "url" if !val.is_empty() => item.url = Some(val.to_string()),
                    "sha512" if !val.is_empty() => item.sha512 = Some(val.to_string()),
                    "size" => item.size = val.parse::<u64>().unwrap_or(0),
                    _ => {}
                }
            }
            pending = Some(item);
        } else if let Some(ref mut item) = pending
            && let Some((k, v)) = trimmed.split_once(':') {
                let val = v.trim().trim_matches(|c| c == '"' || c == '\'');
                match k.trim() {
                    "url" if !val.is_empty() => item.url = Some(val.to_string()),
                    "sha512" if !val.is_empty() => item.sha512 = Some(val.to_string()),
                    "size" => item.size = val.parse::<u64>().unwrap_or(0),
                    _ => {}
                }
            }
    }
    if let Some(item) = pending.take() {
        flush_item(
            item,
            &mut appimage_url,
            &mut appimage_sha512,
            &mut appimage_size,
            &mut deb_url,
            &mut deb_sha512,
            &mut deb_size,
        );
    }

    let tar_gz_url = deb_url
        .as_deref()
        .or(appimage_url.as_deref())
        .and_then(|u| {
            if u.starts_with("https://storage.googleapis.com/antigravity-public/") {
                u.rsplit_once('/').map(|(base, _)| format!("{base}/Antigravity.tar.gz"))
            } else {
                None
            }
        });

    version.map(|v| AntigravityManifest {
        version: v,
        appimage_url,
        appimage_sha512,
        appimage_size,
        deb_url,
        deb_sha512,
        deb_size,
        tar_gz_url,
    })
}

/// Parses `Antigravity CLI auto updater is running! Stable Version: 1.5.22. Rolled out to 100%`.
pub fn parse_cli_version_banner(body: &str) -> Option<String> {
    let marker = "Stable Version:";
    let idx = body.find(marker)?;
    let rest = body[idx + marker.len()..].trim_start();
    let token: String = rest
        .chars()
        .take_while(|c| c.is_ascii_digit() || *c == '.')
        .collect();
    let cleaned = token.trim_end_matches('.');
    if cleaned.is_empty() {
        None
    } else {
        Some(cleaned.to_string())
    }
}

/// Decodes standard Base64 (used for electron-updater `sha512` fields) into raw bytes.
pub fn decode_base64(input: &str) -> Option<Vec<u8>> {
    let clean: Vec<u8> = input
        .bytes()
        .filter(|b| !b.is_ascii_whitespace())
        .collect();
    if !clean.len().is_multiple_of(4) {
        return None;
    }
    let val = |b: u8| -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity((clean.len() / 4) * 3);
    for chunk in clean.as_chunks::<4>().0 {
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            let c = val(chunk[2])?;
            out.push((b << 4) | (c >> 2));
            if chunk[3] != b'=' {
                let d = val(chunk[3])?;
                out.push((c << 6) | d);
            }
        }
    }
    Some(out)
}

fn hex_to_bytes(hex: &str) -> Option<Vec<u8>> {
    let h = hex.trim();
    if !h.len().is_multiple_of(2) {
        return None;
    }
    let mut out = Vec::with_capacity(h.len() / 2);
    for i in (0..h.len()).step_by(2) {
        out.push(u8::from_str_radix(&h[i..i + 2], 16).ok()?);
    }
    Some(out)
}

pub fn verify_file_sha512_base64(path: &Path, expected_b64: &str) -> io::Result<bool> {
    let expected = decode_base64(expected_b64)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Geçersiz SHA-512 base64 değeri"))?;
    let sha512sum = find_in_path("sha512sum")
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "sha512sum bulunamadı"))?;
    let out = run_cmd_timeout(
        &sha512sum,
        &[&path.display().to_string()],
        None,
        Duration::from_secs(30),
    )?;
    if !out.status.success() {
        return Err(io::Error::other("sha512sum çalıştırılamadı"));
    }
    let hex = String::from_utf8_lossy(&out.stdout)
        .split_whitespace()
        .next()
        .unwrap_or("")
        .to_string();
    let actual = hex_to_bytes(&hex)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "sha512sum çıktısı ayrıştırılamadı"))?;
    Ok(actual == expected)
}

fn fetch_manifest_live(curl: &Path) -> io::Result<AntigravityManifest> {
    let url = manifest_url_for_arch();
    let out = run_cmd_timeout(
        curl,
        &[
            "-fsSL",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--max-time",
            "15",
            "-H",
            "x-app-version: 0.0.0",
            &url,
        ],
        None,
        Duration::from_secs(20),
    )?;
    if !out.status.success() {
        return Err(io::Error::other(format!(
            "Antigravity güncelleme manifesti alınamadı: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    let yaml = String::from_utf8_lossy(&out.stdout);
    parse_manifest(&yaml)
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidData, "Antigravity manifesti ayrıştırılamadı"))
}

fn download_https_file(curl: &Path, url: &str, dest: &Path) -> io::Result<()> {
    if !url.starts_with("https://") {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "HTTPS olmayan indirme bağlantısı reddedildi",
        ));
    }
    let status = Command::new(curl)
        .args([
            "-fSL",
            "--proto",
            "=https",
            "--proto-redir",
            "=https",
            "--retry",
            "2",
            "--connect-timeout",
            "15",
            "-o",
            &dest.display().to_string(),
            url,
        ])
        .stdin(Stdio::null())
        .status()?;
    if !status.success() {
        return Err(io::Error::other(format!("İndirme başarısız ({url})")));
    }
    Ok(())
}

fn find_extracted_app_root(root: &Path, depth: usize) -> Option<PathBuf> {
    if depth > 5 {
        return None;
    }
    if root.join("antigravity").is_file() && root.join("resources/app.asar").is_file() {
        return Some(root.to_path_buf());
    }
    let entries = fs::read_dir(root).ok()?;
    for entry in entries.flatten() {
        let p = entry.path();
        if p.is_dir()
            && let Some(found) = find_extracted_app_root(&p, depth + 1) {
                return Some(found);
            }
    }
    None
}

fn extract_deb_payload(deb_path: &Path, work_dir: &Path) -> io::Result<PathBuf> {
    let ar = find_in_path("ar")
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "ar (binutils) bulunamadı"))?;
    let tar = find_in_path("tar")
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "tar bulunamadı"))?;

    let ar_dir = work_dir.join("deb-ar");
    fs::create_dir_all(&ar_dir)?;
    let st = Command::new(&ar)
        .args(["x", &deb_path.display().to_string()])
        .current_dir(&ar_dir)
        .stdin(Stdio::null())
        .status()?;
    if !st.success() {
        return Err(io::Error::other("Antigravity.deb ar ile açılamadı"));
    }

    let data_tar = fs::read_dir(&ar_dir)?
        .flatten()
        .map(|e| e.path())
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("data.tar"))
        })
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "data.tar.* pakette bulunamadı"))?;

    let payload_dir = work_dir.join("deb-payload");
    fs::create_dir_all(&payload_dir)?;
    let st = Command::new(&tar)
        .args([
            "-xf",
            &data_tar.display().to_string(),
            "-C",
            &payload_dir.display().to_string(),
        ])
        .stdin(Stdio::null())
        .status()?;
    if !st.success() {
        return Err(io::Error::other("data.tar.* çıkarılamadı"));
    }

    find_extracted_app_root(&payload_dir, 0)
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Çıkarılan .deb içinde Antigravity bulunamadı"))
}

fn normalize_appimage_extract_root(squash_root: &Path) -> io::Result<PathBuf> {
    if !squash_root.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::NotFound,
            "Çıkarılan AppImage içinde squashfs-root bulunamadı",
        ));
    }

    // Electron AppImage bundles the main binary as `antigravity-app`; normalize to `antigravity`
    // so standard directory installs (`/opt/antigravity/antigravity`) and launchers keep working.
    let canonical_bin = squash_root.join("antigravity");
    let appimage_bin = squash_root.join("antigravity-app");
    if !canonical_bin.is_file() && appimage_bin.is_file() {
        fs::rename(&appimage_bin, &canonical_bin)?;
    }

    // Remove AppImage-only wrapper artifacts so the installed directory stays clean.
    for extra in [
        "AppRun",
        ".DirIcon",
        "antigravity-app.desktop",
        "antigravity-app.png",
    ] {
        let p = squash_root.join(extra);
        if p.symlink_metadata().is_ok() {
            let _ = fs::remove_file(&p);
        }
    }
    let usr_dir = squash_root.join("usr");
    if usr_dir.is_dir() {
        let _ = fs::remove_dir_all(&usr_dir);
    }

    find_extracted_app_root(squash_root, 0).ok_or_else(|| {
        io::Error::new(
            io::ErrorKind::NotFound,
            "Çıkarılan AppImage içinde Antigravity bulunamadı",
        )
    })
}

fn extract_appimage_payload(appimage_path: &Path, work_dir: &Path) -> io::Result<PathBuf> {
    fs::set_permissions(appimage_path, fs::Permissions::from_mode(0o755))?;
    let extract_dir = work_dir.join("appimage-extract");
    fs::create_dir_all(&extract_dir)?;

    let out = run_cmd_timeout(
        appimage_path,
        &["--appimage-extract"],
        Some(&extract_dir),
        Duration::from_secs(120),
    )?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let detail = stderr.trim();
        return Err(io::Error::other(if detail.is_empty() {
            format!("Antigravity.AppImage açılamadı (çıkış: {:?})", out.status.code())
        } else {
            format!("Antigravity.AppImage açılamadı: {detail}")
        }));
    }

    normalize_appimage_extract_root(&extract_dir.join("squashfs-root"))
}

fn shell_single_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

fn atomic_swap_directory_user(payload: &Path, target: &Path) -> io::Result<()> {
    let parent = target
        .parent()
        .ok_or_else(|| io::Error::new(io::ErrorKind::InvalidInput, "Geçersiz hedef dizin"))?;
    fs::create_dir_all(parent)?;
    let pid = std::process::id();
    let new_dir = parent.join(format!(
        ".{}.new.{pid}",
        target.file_name().and_then(|n| n.to_str()).unwrap_or("antigravity")
    ));
    let old_dir = parent.join(format!(
        ".{}.old.{pid}",
        target.file_name().and_then(|n| n.to_str()).unwrap_or("antigravity")
    ));
    let _ = fs::remove_dir_all(&new_dir);
    let _ = fs::remove_dir_all(&old_dir);

    let cp = find_in_path("cp")
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "cp bulunamadı"))?;
    let st = Command::new(&cp)
        .args(["-a", &payload.display().to_string(), &new_dir.display().to_string()])
        .stdin(Stdio::null())
        .status()?;
    if !st.success() {
        let _ = fs::remove_dir_all(&new_dir);
        return Err(io::Error::other("Yeni sürüm kopyalanamadı"));
    }

    if target.exists() {
        fs::rename(target, &old_dir)?;
    }
    if let Err(e) = fs::rename(&new_dir, target) {
        if old_dir.exists() {
            let _ = fs::rename(&old_dir, target);
        }
        let _ = fs::remove_dir_all(&new_dir);
        return Err(e);
    }
    let _ = fs::remove_dir_all(&old_dir);
    Ok(())
}

fn atomic_swap_directory_root(payload: &Path, target: &Path, work_dir: &Path) -> io::Result<()> {
    let script_path = work_dir.join("refit-antigravity-update.sh");
    let q_src = shell_single_quote(&payload.display().to_string());
    let q_dst = shell_single_quote(&target.display().to_string());
    let script = format!(
        r#"#!/usr/bin/env bash
set -euo pipefail
SRC={q_src}
DST={q_dst}
NEW="${{DST}}.new.$$"
OLD="${{DST}}.old.$$"
cleanup() {{ rm -rf "${{NEW}}"; }}
trap cleanup EXIT
rm -rf "${{NEW}}" "${{OLD}}"
cp -a "${{SRC}}" "${{NEW}}"
chown -R root:root "${{NEW}}"
chmod -R a+rX "${{NEW}}"
chmod 0755 "${{NEW}}" "${{NEW}}/antigravity"
[[ -f "${{NEW}}/resources/bin/language_server" ]] && chmod 0755 "${{NEW}}/resources/bin/language_server"
[[ -f "${{NEW}}/chrome-sandbox" ]] && chmod 4755 "${{NEW}}/chrome-sandbox"
if [[ -e "${{DST}}" ]]; then
  mv "${{DST}}" "${{OLD}}"
fi
if ! mv "${{NEW}}" "${{DST}}"; then
  [[ -e "${{OLD}}" ]] && mv "${{OLD}}" "${{DST}}"
  exit 1
fi
rm -rf "${{OLD}}"
command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database /usr/share/applications || true
command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -f -t /usr/share/icons/hicolor || true
"#
    );
    fs::write(&script_path, script)?;
    fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755))?;

    let pkexec = resolve_pkexec_path();
    let bash = find_in_path("bash").unwrap_or_else(|| PathBuf::from("/usr/bin/bash"));
    let st = Command::new(&pkexec)
        .args([&bash.display().to_string(), &script_path.display().to_string()])
        .stdin(Stdio::null())
        .status()?;
    if !st.success() {
        return Err(io::Error::other(format!(
            "Polkit yetkili güncelleme başarısız (çıkış: {:?})",
            st.code()
        )));
    }
    Ok(())
}

/// Downloads, verifies (SHA-512), and atomically updates the detected Antigravity 2.0 installation.
pub fn apply_antigravity_app_update<F>(mut on_log: F) -> io::Result<()>
where
    F: FnMut(&str),
{
    let install = detect_antigravity_app()
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Sistemde kurulu Antigravity 2.0 bulunamadı"))?;
    let curl = find_in_path("curl")
        .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "curl bulunamadı"))?;

    on_log("[antigravity] Resmi Google güncelleme manifesti kontrol ediliyor…\n");
    let manifest = fetch_manifest_live(&curl)?;
    if !is_newer_semver(install.version(), &manifest.version) {
        on_log(&format!(
            "[antigravity] Zaten en güncel sürümde ({}).\n",
            install.version()
        ));
        return Ok(());
    }

    on_log(&format!(
        "[antigravity] Yeni sürüm bulundu: {} → {}\n",
        install.version(),
        manifest.version
    ));

    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let work_dir = std::env::temp_dir().join(format!("refit-antigravity-{}-{stamp}", std::process::id()));
    let _ = fs::remove_dir_all(&work_dir);
    fs::create_dir_all(&work_dir)?;
    fs::set_permissions(&work_dir, fs::Permissions::from_mode(0o700))?;

    let result = (|| -> io::Result<()> {
        match &install {
            AntigravityInstall::AppImage { path, .. } => {
                let url = manifest
                    .appimage_url
                    .as_deref()
                    .ok_or_else(|| io::Error::new(io::ErrorKind::NotFound, "Manifestte AppImage bağlantısı yok"))?;
                let dest = work_dir.join("Antigravity.AppImage");
                on_log(&format!("[antigravity] Resmi AppImage indiriliyor: {url}\n"));
                download_https_file(&curl, url, &dest)?;
                if let Some(ref sha) = manifest.appimage_sha512 {
                    on_log("[antigravity] SHA-512 bütünlük doğrulaması yapılıyor…\n");
                    if !verify_file_sha512_base64(&dest, sha)? {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "AppImage SHA-512 doğrulaması başarısız!",
                        ));
                    }
                }
                fs::set_permissions(&dest, fs::Permissions::from_mode(0o755))?;
                let tmp_target = path.with_extension("AppImage.refit-new");
                fs::copy(&dest, &tmp_target)?;
                fs::set_permissions(&tmp_target, fs::Permissions::from_mode(0o755))?;
                fs::rename(&tmp_target, path)?;
                if let Some(vp) = appimage_version_state_path() {
                    if let Some(p) = vp.parent() {
                        let _ = fs::create_dir_all(p);
                    }
                    let _ = fs::write(&vp, format!("{}\n", manifest.version));
                }
                on_log(&format!(
                    "[antigravity] AppImage başarıyla {} sürümüne güncellendi.\n",
                    manifest.version
                ));
                Ok(())
            }
            AntigravityInstall::Directory {
                dir,
                requires_root,
                ownership,
                ..
            } => {
                if let InstallOwnership::PacmanOwned(pkg) = ownership {
                    return Err(io::Error::other(format!(
                        "`{}` dizini pacman/AUR paketi (`{pkg}`) tarafından yönetiliyor; .deb ile üzerine yazılmadı. Güncellemek için `pacman`/`paru` kullanın.",
                        dir.display()
                    )));
                }

                // Prefer SHA-512 verified .deb extraction (`ar` + `tar`), then SHA-512 verified AppImage extraction
                let payload = if let (Some(deb_url), Some(_)) = (&manifest.deb_url, find_in_path("ar")) {
                    let deb_path = work_dir.join("Antigravity.deb");
                    on_log(&format!(
                        "[antigravity] Resmi paket indiriliyor (SHA-512 doğrulamalı): {deb_url}\n"
                    ));
                    download_https_file(&curl, deb_url, &deb_path)?;
                    if let Some(ref sha) = manifest.deb_sha512 {
                        on_log("[antigravity] SHA-512 bütünlük doğrulaması yapılıyor…\n");
                        if !verify_file_sha512_base64(&deb_path, sha)? {
                            return Err(io::Error::new(
                                io::ErrorKind::InvalidData,
                                "Antigravity.deb SHA-512 doğrulaması başarısız!",
                            ));
                        }
                    }
                    on_log("[antigravity] Paket içeriği çıkarılıyor…\n");
                    extract_deb_payload(&deb_path, &work_dir)?
                } else if let (Some(appimage_url), Some(appimage_sha)) =
                    (&manifest.appimage_url, &manifest.appimage_sha512)
                {
                    let appimage_path = work_dir.join("Antigravity.AppImage");
                    on_log(&format!(
                        "[antigravity] Resmi AppImage indiriliyor (SHA-512 doğrulamalı): {appimage_url}\n"
                    ));
                    download_https_file(&curl, appimage_url, &appimage_path)?;
                    on_log("[antigravity] SHA-512 bütünlük doğrulaması yapılıyor…\n");
                    if !verify_file_sha512_base64(&appimage_path, appimage_sha)? {
                        return Err(io::Error::new(
                            io::ErrorKind::InvalidData,
                            "Antigravity.AppImage SHA-512 doğrulaması başarısız!",
                        ));
                    }
                    on_log("[antigravity] AppImage içeriği çıkarılıyor…\n");
                    extract_appimage_payload(&appimage_path, &work_dir)?
                } else {
                    return Err(io::Error::new(
                        io::ErrorKind::NotFound,
                        "SHA-512 doğrulamalı kurulum için manifestte geçerli .deb veya AppImage bağlantısı bulunamadı",
                    ));
                };

                if *requires_root {
                    on_log(&format!(
                        "[antigravity] Polkit onayı ile {} atomik olarak güncelleniyor…\n",
                        dir.display()
                    ));
                    atomic_swap_directory_root(&payload, dir, &work_dir)?;
                } else {
                    on_log(&format!(
                        "[antigravity] {} atomik olarak güncelleniyor…\n",
                        dir.display()
                    ));
                    atomic_swap_directory_user(&payload, dir)?;
                }

                on_log(&format!(
                    "[antigravity] Antigravity 2.0 başarıyla {} sürümüne güncellendi!\n",
                    manifest.version
                ));
                Ok(())
            }
        }
    })();

    let _ = fs::remove_dir_all(&work_dir);
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_manifest_derives_tar_gz_and_verifies_base64_sha512() {
        let yaml = "\
version: 2.38.0
files:
  - url: https://storage.googleapis.com/antigravity-public/antigravity-hub/2.38.0-123/linux-x64/Antigravity.AppImage
    sha512: dGVzdA==
    size: 223212330
  - url: https://storage.googleapis.com/antigravity-public/antigravity-hub/2.38.0-123/linux-x64/Antigravity.deb
    sha512: YWJjZA==
    size: 183932080
";
        let m = parse_manifest(yaml).unwrap();
        assert_eq!(m.version, "2.38.0");
        assert_eq!(m.deb_size, 183_932_080);
        assert_eq!(m.appimage_size, 223_212_330);
        assert_eq!(
            m.tar_gz_url.as_deref(),
            Some("https://storage.googleapis.com/antigravity-public/antigravity-hub/2.38.0-123/linux-x64/Antigravity.tar.gz")
        );
        assert_eq!(decode_base64("dGVzdA==").as_deref(), Some(b"test".as_slice()));
        assert_eq!(decode_base64("YWJjZA==").as_deref(), Some(b"abcd".as_slice()));

        assert!(is_newer_semver("2.37.0", "2.38.0"));
        assert!(!is_newer_semver("2.38.0", "2.38.0"));
        assert!(!is_newer_semver("2.39.0", "2.38.0"));
        assert_eq!(
            parse_cli_version_banner("Antigravity CLI auto updater is running! Stable Version: 1.5.24. Rolled out to 100%"),
            Some("1.5.24".to_string())
        );
    }

    #[test]
    fn verify_sha512_matches_real_file_digest() {
        let tmp = std::env::temp_dir().join(format!("refit-sha512-test-{}", std::process::id()));
        fs::write(&tmp, b"refit-antigravity-sha512").unwrap();
        // SHA-512("refit-antigravity-sha512") checked dynamically via sha512sum
        if let Some(sha_bin) = find_in_path("sha512sum") {
            let out = Command::new(sha_bin).arg(&tmp).output().unwrap();
            let hex = String::from_utf8_lossy(&out.stdout).split_whitespace().next().unwrap().to_string();
            let raw = hex_to_bytes(&hex).unwrap();
            // Encode raw to base64
            const ALPHA: &[u8] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
            let mut b64 = String::new();
            for chunk in raw.chunks(3) {
                let n = ((chunk[0] as u32) << 16)
                    | ((*chunk.get(1).unwrap_or(&0) as u32) << 8)
                    | (*chunk.get(2).unwrap_or(&0) as u32);
                b64.push(ALPHA[((n >> 18) & 63) as usize] as char);
                b64.push(ALPHA[((n >> 12) & 63) as usize] as char);
                if chunk.len() > 1 {
                    b64.push(ALPHA[((n >> 6) & 63) as usize] as char);
                } else {
                    b64.push('=');
                }
                if chunk.len() > 2 {
                    b64.push(ALPHA[(n & 63) as usize] as char);
                } else {
                    b64.push('=');
                }
            }
            assert!(verify_file_sha512_base64(&tmp, &b64).unwrap());
            assert!(!verify_file_sha512_base64(&tmp, "AAAA").unwrap());
        }
        let _ = fs::remove_file(&tmp);
    }

    #[test]
    fn user_directory_atomic_swap_replaces_and_cleans_temp_dirs() {
        let base = std::env::temp_dir().join(format!("refit-ag-swap-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let payload = base.join("payload");
        let target = base.join("antigravity");
        fs::create_dir_all(&payload).unwrap();
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("version"), "old").unwrap();
        fs::write(payload.join("version"), "new").unwrap();

        atomic_swap_directory_user(&payload, &target).unwrap();
        assert_eq!(fs::read_to_string(target.join("version")).unwrap(), "new");
        let leftovers: Vec<_> = fs::read_dir(&base)
            .unwrap()
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().contains(".old.") || e.file_name().to_string_lossy().contains(".new."))
            .collect();
        assert!(leftovers.is_empty());
        let _ = fs::remove_dir_all(&base);
    }

    #[test]
    fn parses_appimage_only_manifest() {
        let yaml = "\
version: 2.42.0
files:
  - url: https://storage.googleapis.com/antigravity-public/antigravity-hub/2.42.0-6194469217894400/linux-x64/Antigravity.AppImage
    sha512: dGVzdA==
    size: 244057424
path: Antigravity.AppImage
sha512: dGVzdA==
";
        let m = parse_manifest(yaml).unwrap();
        assert_eq!(m.version, "2.42.0");
        assert!(m.deb_url.is_none());
        assert_eq!(
            m.appimage_url.as_deref(),
            Some("https://storage.googleapis.com/antigravity-public/antigravity-hub/2.42.0-6194469217894400/linux-x64/Antigravity.AppImage")
        );
        assert_eq!(m.appimage_sha512.as_deref(), Some("dGVzdA=="));
        assert_eq!(m.appimage_size, 244_057_424);
    }

    #[test]
    fn normalizes_appimage_extract_root_binary_and_cleans_wrapper_files() {
        let base = std::env::temp_dir().join(format!("refit-ag-appimage-norm-{}", std::process::id()));
        let _ = fs::remove_dir_all(&base);
        let squash = base.join("squashfs-root");
        fs::create_dir_all(squash.join("resources")).unwrap();
        fs::create_dir_all(squash.join("usr/share/icons")).unwrap();
        fs::write(squash.join("antigravity-app"), b"bin").unwrap();
        fs::write(squash.join("resources/app.asar"), b"asar").unwrap();
        fs::write(squash.join("AppRun"), b"run").unwrap();
        fs::write(squash.join("antigravity-app.desktop"), b"[Desktop Entry]").unwrap();
        let _ = std::os::unix::fs::symlink("usr/share/icons/app.png", squash.join(".DirIcon"));
        let _ = std::os::unix::fs::symlink("usr/share/icons/app.png", squash.join("antigravity-app.png"));

        let root = normalize_appimage_extract_root(&squash).unwrap();
        assert_eq!(root, squash);
        assert!(squash.join("antigravity").is_file());
        assert!(!squash.join("antigravity-app").exists());
        assert!(!squash.join("AppRun").exists());
        assert!(!squash.join("antigravity-app.desktop").exists());
        assert!(squash.join(".DirIcon").symlink_metadata().is_err());
        assert!(squash.join("antigravity-app.png").symlink_metadata().is_err());
        assert!(!squash.join("usr").exists());

        let _ = fs::remove_dir_all(&base);
    }
}
