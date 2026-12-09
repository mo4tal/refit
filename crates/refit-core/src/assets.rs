// SPDX-License-Identifier: GPL-3.0-or-later
// Custom User Assets Engine (Icons, Cursors, Fonts, GTK/Shell Themes, AppImages)
// Features: URL auto-detection, zip-slip/path-traversal protection, atomic swap + rollback, cache refresh.

use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Component, Path, PathBuf};
use std::process::Command;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetKind {
    IconTheme,
    CursorTheme,
    Font,
    Theme,
    AppImage,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    GithubRelease,
    GitlabRelease,
    CodebergRelease,
    GitRepo,
    DirectArchive,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomAssetSpec {
    pub id: String,
    pub name: String,
    pub url: String,
    pub source_kind: SourceKind,
    pub asset_kind: AssetKind,
    pub installed_version: Option<String>,
    pub target_dir: PathBuf,
}

pub fn default_target_dir(kind: AssetKind, slug: &str) -> PathBuf {
    let home = std::env::var_os("HOME")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    match kind {
        AssetKind::IconTheme | AssetKind::CursorTheme => home.join(".local/share/icons").join(slug),
        AssetKind::Font => home.join(".local/share/fonts").join(slug),
        AssetKind::Theme => home.join(".local/share/themes").join(slug),
        AssetKind::AppImage => home.join("Applications").join(format!("{slug}.AppImage")),
    }
}

/// Automatically infers source type, asset kind, and clean target name from a pasted URL.
pub fn infer_asset_from_url(url: &str) -> Option<CustomAssetSpec> {
    let trimmed = url.trim().trim_end_matches('/');
    if !(trimmed.starts_with("https://") || trimmed.starts_with("http://")) {
        return None;
    }

    let lower = trimmed.to_lowercase();
    let source_kind = if lower.contains("github.com/") {
        SourceKind::GithubRelease
    } else if lower.contains("gitlab.com/") {
        SourceKind::GitlabRelease
    } else if lower.contains("codeberg.org/") {
        SourceKind::CodebergRelease
    } else if lower.ends_with(".git") {
        SourceKind::GitRepo
    } else {
        SourceKind::DirectArchive
    };

    let last_seg = trimmed.rsplit('/').next()?;
    let mut slug_raw = last_seg;
    for ext in [".git", ".tar.xz", ".tar.gz", ".tar.bz2", ".tar.zst", ".tgz", ".txz", ".zip", ".appimage"] {
        if slug_raw.to_ascii_lowercase().ends_with(ext) {
            slug_raw = &slug_raw[..slug_raw.len() - ext.len()];
            break;
        }
    }
    if slug_raw.is_empty() {
        return None;
    }

    let asset_kind = if lower.contains("cursor") {
        AssetKind::CursorTheme
    } else if lower.contains("font") || lower.contains("nerd-fonts") {
        AssetKind::Font
    } else if lower.contains("icon") || lower.contains("papirus") || lower.contains("hatter") {
        AssetKind::IconTheme
    } else if lower.ends_with(".appimage") {
        AssetKind::AppImage
    } else {
        AssetKind::Theme
    };

    let slug: String = slug_raw
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    if slug.is_empty() {
        return None;
    }

    let display_name = slug
        .split(['-', '_'])
        .filter(|s| !s.is_empty())
        .map(|w| {
            let mut ch = w.chars();
            match ch.next() {
                Some(f) => f.to_uppercase().collect::<String>() + ch.as_str(),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ");

    Some(CustomAssetSpec {
        id: format!("asset:{slug}"),
        name: display_name,
        url: trimmed.to_string(),
        source_kind,
        asset_kind,
        installed_version: None,
        target_dir: default_target_dir(asset_kind, &slug),
    })
}

/// Strict zip-slip / path-traversal guard: rejects `..`, absolute roots, backslashes, or NUL bytes.
pub fn validate_archive_entry(entry: &str) -> Result<PathBuf, String> {
    if entry.is_empty() || entry.contains('\0') || entry.contains('\\') {
        return Err(format!("Unsafe archive entry path: {entry}"));
    }
    let path = Path::new(entry);
    let mut clean = PathBuf::new();
    for comp in path.components() {
        match comp {
            Component::Normal(seg) => clean.push(seg),
            Component::CurDir => {}
            Component::ParentDir | Component::RootDir | Component::Prefix(_) => {
                return Err(format!("Path traversal blocked: {entry}"));
            }
        }
    }
    if clean.as_os_str().is_empty() {
        // Root entry "." or "./" in tar archives is benign
        return Ok(PathBuf::from("."));
    }
    Ok(clean)
}

/// Validates staged directory structure before touching the live user directory.
pub fn validate_staged_asset(staged_dir: &Path, kind: AssetKind) -> Result<(), String> {
    if !staged_dir.is_dir() {
        return Err("Staged asset is not a directory".into());
    }
    match kind {
        AssetKind::IconTheme => {
            if !staged_dir.join("index.theme").is_file() {
                return Err("Icon theme missing required index.theme".into());
            }
        }
        AssetKind::CursorTheme => {
            if !staged_dir.join("cursors").is_dir() {
                return Err("Cursor theme missing required cursors/ directory".into());
            }
        }
        AssetKind::Font => {
            let has_font = fs::read_dir(staged_dir)
                .map_err(|e| e.to_string())?
                .flatten()
                .any(|e| {
                    matches!(
                        e.path().extension().and_then(|s| s.to_str()).map(str::to_lowercase).as_deref(),
                        Some("ttf" | "otf" | "woff2")
                    )
                });
            if !has_font {
                return Err("Font package contains no .ttf/.otf/.woff2 files".into());
            }
        }
        AssetKind::Theme | AssetKind::AppImage => {}
    }
    Ok(())
}

/// Atomically swaps `staged_dir` into `target_dir` with automatic rollback on failure.
pub fn atomic_install_asset(staged_dir: &Path, target_dir: &Path, kind: AssetKind, run_cache_refresh: bool) -> io::Result<()> {
    validate_staged_asset(staged_dir, kind).map_err(|msg| io::Error::new(io::ErrorKind::InvalidData, msg))?;

    if let Some(parent) = target_dir.parent() {
        fs::create_dir_all(parent)?;
    }

    let backup_dir = PathBuf::from(format!("{}.refit-previous", target_dir.display()));
    let _ = fs::remove_dir_all(&backup_dir);
    let had_previous = target_dir.symlink_metadata().is_ok();
    if had_previous {
        fs::rename(target_dir, &backup_dir)?;
    }

    if let Err(err) = fs::rename(staged_dir, target_dir) {
        if had_previous {
            let _ = fs::rename(&backup_dir, target_dir);
        }
        return Err(err);
    }

    if had_previous {
        let _ = fs::remove_dir_all(&backup_dir);
    }

    if run_cache_refresh {
        match kind {
            AssetKind::IconTheme => {
                let _ = Command::new("gtk-update-icon-cache")
                    .args(["-f", "-t"])
                    .arg(target_dir)
                    .status();
            }
            AssetKind::Font => {
                let _ = Command::new("fc-cache").arg("-f").status();
            }
            _ => {}
        }
    }

    Ok(())
}

pub fn save_assets_config(path: &Path, specs: &[CustomAssetSpec]) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    let data = serde_json::to_string_pretty(specs).map_err(io::Error::other)?;
    fs::write(&tmp, data)?;
    fs::rename(&tmp, path)?;
    Ok(())
}

pub fn load_assets_config(path: &Path) -> Vec<CustomAssetSpec> {
    fs::read_to_string(path)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn url_auto_detection_classifies_icons_cursors_and_fonts() {
        let icon = infer_asset_from_url("https://github.com/PapirusDevelopmentTeam/papirus-icon-theme").unwrap();
        assert_eq!(icon.asset_kind, AssetKind::IconTheme);
        assert_eq!(icon.source_kind, SourceKind::GithubRelease);
        assert_eq!(icon.name, "Papirus Icon Theme");

        let cursor = infer_asset_from_url("https://github.com/ful1e5/Bibata_Cursor").unwrap();
        assert_eq!(cursor.asset_kind, AssetKind::CursorTheme);

        let font = infer_asset_from_url("https://github.com/ryanoasis/nerd-fonts").unwrap();
        assert_eq!(font.asset_kind, AssetKind::Font);
    }

    #[test]
    fn zip_slip_and_path_traversal_are_blocked() {
        assert!(validate_archive_entry("../../etc/passwd").is_err());
        assert!(validate_archive_entry("/etc/shadow").is_err());
        assert!(validate_archive_entry("icons\\..\\evil").is_err());
        assert_eq!(
            validate_archive_entry("Papirus/index.theme").unwrap(),
            PathBuf::from("Papirus/index.theme")
        );
    }

    #[test]
    fn atomic_install_and_invalid_staging_preserves_existing_asset() {
        let tmp = std::env::temp_dir().join(format!("refit-asset-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let staged_v1 = tmp.join("staged-v1");
        let target = tmp.join("icons/MyIcons");
        fs::create_dir_all(&staged_v1).unwrap();
        fs::write(staged_v1.join("index.theme"), "[Icon Theme]\nName=MyIcons v1\n").unwrap();

        atomic_install_asset(&staged_v1, &target, AssetKind::IconTheme, false).unwrap();
        assert!(target.join("index.theme").is_file());

        // Attempt broken update (missing index.theme) -> must fail and preserve v1 intact
        let staged_bad = tmp.join("staged-bad");
        fs::create_dir_all(&staged_bad).unwrap();
        assert!(atomic_install_asset(&staged_bad, &target, AssetKind::IconTheme, false).is_err());
        assert!(fs::read_to_string(target.join("index.theme")).unwrap().contains("v1"));

        let _ = fs::remove_dir_all(&tmp);
    }
}
