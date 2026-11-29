// SPDX-License-Identifier: GPL-3.0-or-later
// Universal Pre-Update Checkpoint & Rollback Engine across Linux distributions and user ecosystems.

use crate::model::UpdateItem;
use crate::preflight::find_in_path;
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackageStateRecord {
    pub provider: String,
    pub raw_name: String,
    pub display_name: String,
    pub previous_version: String,
    pub target_version: String,
    /// Flatpak OSTree commit hash before update (enables exact `flatpak update --commit=...`)
    pub previous_commit: Option<String>,
    /// Cached package archive path (e.g. `/var/cache/pacman/pkg/...`) when available locally
    pub cached_archive: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SystemSnapshotRef {
    pub kind: String, // "snapper" | "timeshift" | "rpm-ostree" | "nixos-generation" | "dnf-history"
    pub identifier: String,
    pub description: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateCheckpoint {
    pub checkpoint_id: String,
    pub created_at_epoch: u64,
    pub mode: String,
    pub distro_id: String,
    pub system_snapshot: Option<SystemSnapshotRef>,
    pub packages: Vec<PackageStateRecord>,
}

pub fn default_checkpoints_dir() -> PathBuf {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/state")))
        .unwrap_or_else(|| PathBuf::from("/tmp"));
    base.join("refit").join("checkpoints")
}

fn detect_distro_id() -> String {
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

fn query_flatpak_commit(app_id: &str) -> Option<String> {
    let out = Command::new("flatpak")
        .args(["info", "--show-commit", app_id])
        .env("LC_ALL", "C")
        .output()
        .ok()?;
    if !out.status.success() {
        return None;
    }
    let commit = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (!commit.is_empty()).then_some(commit)
}

fn find_pacman_cached_archive(pkg_name: &str, prev_version: &str) -> Option<String> {
    let cache_dir = Path::new("/var/cache/pacman/pkg");
    let prefix = format!("{pkg_name}-{prev_version}-");
    let entries = fs::read_dir(cache_dir).ok()?;
    for entry in entries.flatten() {
        let fname = entry.file_name();
        let s = fname.to_string_lossy();
        if s.starts_with(&prefix) && (s.ends_with(".pkg.tar.zst") || s.ends_with(".pkg.tar.xz")) && !s.ends_with(".sig") {
            return Some(entry.path().display().to_string());
        }
    }
    None
}

fn detect_current_system_snapshot() -> Option<SystemSnapshotRef> {
    // 1. NixOS current system generation symlink
    if let Ok(link) = fs::read_link("/nix/var/nix/profiles/system") {
        return Some(SystemSnapshotRef {
            kind: "nixos-generation".into(),
            identifier: link.display().to_string(),
            description: "NixOS sistem profili nesli".into(),
        });
    }

    // 2. Snapper last snapshot number (read-only if accessible without root, otherwise marker)
    if find_in_path("snapper").is_some() {
        if let Ok(out) = Command::new("snapper").args(["--csvout", "list"]).env("LC_ALL", "C").output() {
            if out.status.success() {
                if let Some(last) = String::from_utf8_lossy(&out.stdout).lines().last() {
                    let num = last.split(',').nth(2).unwrap_or("").trim();
                    if !num.is_empty() && num.chars().all(|c| c.is_ascii_digit()) {
                        return Some(SystemSnapshotRef {
                            kind: "snapper".into(),
                            identifier: num.to_string(),
                            description: format!("Btrfs Snapper #{num}"),
                        });
                    }
                }
            }
        }
    }

    // 3. DNF5 / DNF last transaction ID
    for dnf in ["dnf5", "dnf"] {
        if find_in_path(dnf).is_some() {
            if let Ok(out) = Command::new(dnf).args(["history", "list"]).env("LC_ALL", "C").output() {
                if let Some(line) = String::from_utf8_lossy(&out.stdout).lines().nth(2) {
                    if let Some(id) = line.split_whitespace().next() {
                        if id.chars().all(|c| c.is_ascii_digit()) {
                            return Some(SystemSnapshotRef {
                                kind: "dnf-history".into(),
                                identifier: id.to_string(),
                                description: format!("{dnf} işlem kimliği #{id}"),
                            });
                        }
                    }
                }
            }
            break;
        }
    }

    None
}

/// Captures a complete pre-update checkpoint on disk (`0600`) before any package mutation starts.
pub fn create_checkpoint(checkpoints_root: &Path, checkpoint_id: &str, mode: &str, items: &[UpdateItem]) -> io::Result<UpdateCheckpoint> {
    fs::DirBuilder::new().recursive(true).mode(0o700).create(checkpoints_root)?;

    let created_at_epoch = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);

    let mut packages = Vec::with_capacity(items.len());
    for item in items.iter().filter(|i| !i.held) {
        let previous_commit = if item.provider == "flatpak" {
            query_flatpak_commit(&item.raw_name)
        } else {
            None
        };
        let cached_archive = if item.provider == "pacman" {
            find_pacman_cached_archive(&item.raw_name, &item.current_version)
        } else if item.provider == "desktop-themes" {
            match crate::themes::decode_op_id(&item.raw_name) {
                Some(crate::themes::ThemeUpdateOp::ArchiveInstall { theme_name, target_dir, .. }) => {
                    let bak = checkpoints_root.join(format!("themes-{checkpoint_id}")).join(format!("{theme_name}.tar.zst"));
                    Some(format!("{}|{}", bak.display(), target_dir))
                }
                Some(crate::themes::ThemeUpdateOp::GitPull { repo_dir }) => {
                    let tname = Path::new(&repo_dir).file_name().map(|s| s.to_string_lossy().to_string()).unwrap_or_else(|| "theme".into());
                    let bak = checkpoints_root.join(format!("themes-{checkpoint_id}")).join(format!("{tname}.tar.zst"));
                    Some(format!("{}|{}", bak.display(), repo_dir))
                }
                _ => None,
            }
        } else {
            None
        };

        packages.push(PackageStateRecord {
            provider: item.provider.clone(),
            raw_name: item.raw_name.clone(),
            display_name: item.display_name.clone(),
            previous_version: item.current_version.clone(),
            target_version: item.new_version.clone(),
            previous_commit,
            cached_archive,
        });
    }

    let cp = UpdateCheckpoint {
        checkpoint_id: checkpoint_id.to_string(),
        created_at_epoch,
        mode: mode.to_string(),
        distro_id: detect_distro_id(),
        system_snapshot: detect_current_system_snapshot(),
        packages,
    };

    let path = checkpoints_root.join(format!("{checkpoint_id}.json"));
    let mut f = OpenOptions::new()
        .create(true)
        .write(true)
        .truncate(true)
        .mode(0o600)
        .open(path)?;
    let json = serde_json::to_string_pretty(&cp).map_err(io::Error::other)?;
    f.write_all(json.as_bytes())?;
    f.flush()?;
    Ok(cp)
}

pub fn list_checkpoints(checkpoints_root: &Path, limit: usize) -> Vec<UpdateCheckpoint> {
    let Ok(entries) = fs::read_dir(checkpoints_root) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for entry in entries.flatten() {
        let p = entry.path();
        if p.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        if let Ok(txt) = fs::read_to_string(&p) {
            if let Ok(cp) = serde_json::from_str::<UpdateCheckpoint>(&txt) {
                out.push(cp);
            }
        }
    }
    out.sort_by(|a, b| b.created_at_epoch.cmp(&a.created_at_epoch));
    out.truncate(limit);
    out
}

/// Builds safe, concrete rollback commands for a given checkpoint across distros and user ecosystems.
pub fn build_rollback_plan(cp: &UpdateCheckpoint, priv_cmd: &str) -> Vec<(String, Vec<String>)> {
    let mut plan: Vec<(String, Vec<String>)> = Vec::new();

    // 1. System-level rollback
    if let Some(ref snap) = cp.system_snapshot {
        match snap.kind.as_str() {
            "nixos-generation" => {
                plan.push((
                    "NixOS önceki nesle geri dönüş".into(),
                    vec![priv_cmd.into(), "/run/current-system/sw/bin/nixos-rebuild".into(), "switch".into(), "--rollback".into()],
                ));
            }
            "dnf-history" => {
                let dnf_bin = if Path::new("/usr/bin/dnf5").is_file() { "/usr/bin/dnf5" } else { "/usr/bin/dnf" };
                plan.push((
                    format!("DNF işlem geçmişi #{} geri dönüşü", snap.identifier),
                    vec![priv_cmd.into(), dnf_bin.into(), "history".into(), "rollback".into(), snap.identifier.clone(), "-y".into()],
                ));
            }
            _ => {}
        }
    }

    // Pacman cached archive downgrade (for all recorded archives that still exist on disk)
    let pacman_archives: Vec<String> = cp
        .packages
        .iter()
        .filter(|p| p.provider == "pacman")
        .filter_map(|p| p.cached_archive.clone())
        .filter(|path| Path::new(path).is_file())
        .collect();
    if !pacman_archives.is_empty() {
        let mut argv = vec![priv_cmd.into(), "/usr/bin/pacman".into(), "-U".into(), "--noconfirm".into()];
        argv.extend(pacman_archives.clone());
        plan.push((
            format!("Pacman önbelleğinden {} paketi önceki sürüme döndür", pacman_archives.len()),
            argv,
        ));
    }

    // 2. Flatpak commit rollback
    for pkg in cp.packages.iter().filter(|p| p.provider == "flatpak") {
        if let Some(ref commit) = pkg.previous_commit {
            plan.push((
                format!("Flatpak {} -> önceki commit ({})", pkg.display_name, &commit[..commit.len().min(8)]),
                vec![priv_cmd.into(), "/usr/bin/flatpak".into(), "update".into(), "-y".into(), format!("--commit={commit}"), pkg.raw_name.clone()],
            ));
        }
    }

    // 3. Developer ecosystems exact version pin rollback (bun, npm, pnpm, cargo)
    for pkg in &cp.packages {
        if pkg.previous_version.is_empty() {
            continue;
        }
        match pkg.provider.as_str() {
            "bun" => {
                if let Some(bun) = crate::executor::find_user_tool("bun") {
                    plan.push((
                        format!("Bun global: {}@{}", pkg.raw_name, pkg.previous_version),
                        vec![bun.display().to_string(), "add".into(), "-g".into(), format!("{}@{}", pkg.raw_name, pkg.previous_version)],
                    ));
                }
            }
            "npm" => {
                if let Some(npm) = crate::executor::find_user_tool("npm") {
                    plan.push((
                        format!("npm global: {}@{}", pkg.raw_name, pkg.previous_version),
                        vec![npm.display().to_string(), "install".into(), "-g".into(), format!("{}@{}", pkg.raw_name, pkg.previous_version)],
                    ));
                }
            }
            "pnpm" => {
                if let Some(pnpm) = crate::executor::find_user_tool("pnpm") {
                    plan.push((
                        format!("pnpm global: {}@{}", pkg.raw_name, pkg.previous_version),
                        vec![pnpm.display().to_string(), "add".into(), "-g".into(), format!("{}@{}", pkg.raw_name, pkg.previous_version)],
                    ));
                }
            }
            "cargo" => {
                if let Some(cargo) = crate::executor::find_user_tool("cargo") {
                    plan.push((
                        format!("Cargo crate: {} v{}", pkg.raw_name, pkg.previous_version),
                        vec![cargo.display().to_string(), "install".into(), pkg.raw_name.clone(), "--version".into(), pkg.previous_version.clone(), "--locked".into()],
                    ));
                }
            }
            "desktop-themes" => {
                if let Some(ref spec) = pkg.cached_archive {
                    if let Some((archive_p, target_dir)) = spec.split_once('|') {
                        if Path::new(archive_p).is_file() {
                            if let Some(parent) = Path::new(target_dir).parent() {
                                plan.push((
                                    format!("İkon/İmleç/Tema yedeğini geri yükle: {}", pkg.display_name),
                                    vec![
                                        "/usr/bin/tar".into(),
                                        "--zstd".into(),
                                        "-xf".into(),
                                        archive_p.to_string(),
                                        "-C".into(),
                                        parent.display().to_string(),
                                    ],
                                ));
                            }
                        }
                    }
                }
            }
            _ => {}
        }
    }

    plan
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Urgency, VersionBump, VersionDiff};

    #[test]
    fn checkpoint_roundtrip_and_rollback_plan_generation() {
        let tmp = std::env::temp_dir().join(format!("refit-cp-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);

        let items = vec![UpdateItem {
            id: "npm:typescript".into(),
            provider: "npm".into(),
            category: "developer".into(),
            sub_group: Some("node".into()),
            raw_name: "typescript".into(),
            display_name: "TypeScript".into(),
            name_source: "fallback".into(),
            summary: String::new(),
            icon_name: "utilities-terminal-symbolic".into(),
            current_version: "5.7.0".into(),
            new_version: "5.8.0".into(),
            version_bump: VersionBump::Minor,
            version_diff: VersionDiff {
                bump: VersionBump::Minor,
                common_prefix: "5.".into(),
                old_diff: "7.0".into(),
                new_diff: "8.0".into(),
            },
            download_bytes: 0,
            installed_delta_bytes: 0,
            urgency: Urgency::Standard,
            requires_reboot: false,
            selectable: true,
            held: false,
            advisories: Vec::new(),
        }];

        let cp = create_checkpoint(&tmp, "cp-1", "gui", &items).unwrap();
        let listed = list_checkpoints(&tmp, 10);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].packages[0].previous_version, "5.7.0");

        let plan = build_rollback_plan(&cp, "/usr/bin/pkexec");
        if crate::executor::find_user_tool("npm").is_some() {
            assert!(plan.iter().any(|(_, argv)| argv.iter().any(|a| a == "typescript@5.7.0")));
        }

        let _ = fs::remove_dir_all(&tmp);
    }
}
