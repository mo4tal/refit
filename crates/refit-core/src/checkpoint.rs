// SPDX-License-Identifier: GPL-3.0-or-later
// Universal Pre-Update Checkpoint & Rollback Engine across Linux distributions and user ecosystems.

use crate::model::UpdateItem;
use crate::preflight::{find_in_path, run_cmd_timeout};
use serde::{Deserialize, Serialize};
use std::fs::{self, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PackageStateRecord {
    pub provider: String,
    pub raw_name: String,
    pub display_name: String,
    pub previous_version: String,
    pub target_version: String,
    /// Flatpak OSTree commit hash before update (enables exact `flatpak update --commit=...`)
    pub previous_commit: Option<String>,
    /// Flatpak installation scope (`"system"` or `"user"`)
    #[serde(default)]
    pub flatpak_scope: Option<String>,
    /// Exact Flatpak short ref (`app_id/arch/branch`)
    #[serde(default)]
    pub flatpak_ref: Option<String>,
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
    crate::paths::default_checkpoints_dir()
}

fn parse_flatpak_item_id(id: &str, raw_name: &str) -> (String, String) {
    if let Some(rest) = id.strip_prefix("flatpak:system:") {
        if !rest.is_empty() {
            return ("system".into(), rest.to_string());
        }
    } else if let Some(rest) = id.strip_prefix("flatpak:user:")
        && !rest.is_empty() {
            return ("user".into(), rest.to_string());
        }
    ("system".into(), raw_name.to_string())
}

fn query_flatpak_commit(scope: &str, short_ref: &str) -> Option<String> {
    let fp = find_in_path("flatpak")?;
    let scope_flag = if scope == "user" { "--user" } else { "--system" };
    let out = run_cmd_timeout(
        &fp,
        &["info", scope_flag, "--show-commit", short_ref],
        None,
        Duration::from_secs(4),
    )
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
    // 1. Snapper last snapshot number (bounded timeout, non-blocking)
    if let Some(snapper) = find_in_path("snapper")
        && let Ok(out) = crate::preflight::run_cmd_timeout(
            &snapper,
            &["--csvout", "list"],
            None,
            std::time::Duration::from_secs(3),
        )
            && out.status.success()
                && let Some(last) = String::from_utf8_lossy(&out.stdout).lines().last() {
                    let num = last.split(',').nth(2).unwrap_or("").trim();
                    if !num.is_empty() && num.chars().all(|c| c.is_ascii_digit()) {
                        return Some(SystemSnapshotRef {
                            kind: "snapper".into(),
                            identifier: num.to_string(),
                            description: format!("Btrfs Snapper #{num}"),
                        });
                    }
                }

    // 2. Timeshift last snapshot tag
    if let Some(ts) = find_in_path("timeshift")
        && let Ok(out) = crate::preflight::run_cmd_timeout(
            &ts,
            &["--list"],
            None,
            std::time::Duration::from_secs(3),
        )
            && out.status.success() {
                for line in String::from_utf8_lossy(&out.stdout).lines().rev() {
                    let cols: Vec<&str> = line.split_whitespace().collect();
                    if cols.len() >= 3 && cols[0].chars().all(|c| c.is_ascii_digit()) {
                        return Some(SystemSnapshotRef {
                            kind: "timeshift".into(),
                            identifier: cols[2].to_string(),
                            description: format!("Timeshift {}", cols[2]),
                        });
                    }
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
        let (flatpak_scope, flatpak_ref, previous_commit) = if item.provider == "flatpak" {
            let (sc, rf) = parse_flatpak_item_id(&item.id, &item.raw_name);
            let cm = query_flatpak_commit(&sc, &rf);
            (Some(sc), Some(rf), cm)
        } else {
            (None, None, None)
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
            flatpak_scope,
            flatpak_ref,
            cached_archive,
        });
    }

    let cp = UpdateCheckpoint {
        checkpoint_id: checkpoint_id.to_string(),
        created_at_epoch,
        mode: mode.to_string(),
        distro_id: crate::util::detect_distro_id(),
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
    let _ = prune_old_checkpoints(checkpoints_root, 20);
    Ok(cp)
}

pub fn prune_old_checkpoints(checkpoints_root: &Path, keep: usize) -> io::Result<usize> {
    let mut all = list_checkpoints(checkpoints_root, 500);
    if all.len() <= keep {
        return Ok(0);
    }
    let mut removed = 0usize;
    for cp in all.drain(keep..) {
        let json_p = checkpoints_root.join(format!("{}.json", cp.checkpoint_id));
        if fs::remove_file(&json_p).is_ok() {
            removed += 1;
        }
        let themes_dir = checkpoints_root.join(format!("themes-{}", cp.checkpoint_id));
        if themes_dir.is_dir() {
            let _ = fs::remove_dir_all(&themes_dir);
        }
    }
    Ok(removed)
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
        if let Ok(txt) = fs::read_to_string(&p)
            && let Ok(cp) = serde_json::from_str::<UpdateCheckpoint>(&txt) {
                out.push(cp);
            }
    }
    out.sort_by_key(|a| std::cmp::Reverse(a.created_at_epoch));
    out.truncate(limit);
    out
}

/// Builds safe, concrete rollback commands for a given checkpoint across distros and user ecosystems.
pub fn build_rollback_plan(cp: &UpdateCheckpoint, priv_cmd: &str) -> Vec<(String, Vec<String>)> {
    let mut plan: Vec<(String, Vec<String>)> = Vec::new();

    // 1. System-level rollback (Btrfs Snapper / Timeshift)
    if let Some(ref snap) = cp.system_snapshot {
        match snap.kind.as_str() {
            "snapper" => {
                let snapper = crate::preflight::resolve_sys_bin("snapper", "/usr/bin/snapper");
                plan.push((
                    format!("Btrfs Snapper anlık görüntüsü #{} geri yükle", snap.identifier),
                    vec![priv_cmd.into(), snapper, "rollback".into(), snap.identifier.clone()],
                ));
            }
            "timeshift" => {
                let ts = crate::preflight::resolve_sys_bin("timeshift", "/usr/bin/timeshift");
                plan.push((
                    format!("Timeshift anlık görüntüsü ({}) geri yükle", snap.identifier),
                    vec![priv_cmd.into(), ts, "--restore".into(), "--snapshot".into(), snap.identifier.clone(), "--yes".into()],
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
        let pac_bin = crate::preflight::resolve_sys_bin("pacman", "/usr/bin/pacman");
        let mut argv = vec![priv_cmd.into(), pac_bin, "-U".into(), "--noconfirm".into()];
        argv.extend(pacman_archives.clone());
        plan.push((
            format!("Pacman önbelleğinden {} paketi önceki sürüme döndür", pacman_archives.len()),
            argv,
        ));
    }

    // 2. Flatpak commit rollback
    for pkg in cp.packages.iter().filter(|p| p.provider == "flatpak") {
        if let Some(ref commit) = pkg.previous_commit {
            let scope_flag = if pkg.flatpak_scope.as_deref() == Some("user") {
                "--user"
            } else {
                "--system"
            };
            let target_ref = pkg.flatpak_ref.as_deref().unwrap_or(&pkg.raw_name);
            let fp_bin = crate::preflight::resolve_sys_bin("flatpak", "/usr/bin/flatpak");
            let mut argv = vec![fp_bin, "update".into(), scope_flag.into(), "-y".into(), format!("--commit={commit}"), target_ref.into()];
            if scope_flag == "--system" {
                argv.insert(0, priv_cmd.into());
            }
            plan.push((
                format!("Flatpak {} -> önceki commit ({})", pkg.display_name, &commit[..commit.len().min(8)]),
                argv,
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
                if let Some(ref spec) = pkg.cached_archive
                    && let Some((archive_p, target_dir)) = spec.split_once('|')
                        && Path::new(archive_p).is_file()
                            && let Some(parent) = Path::new(target_dir).parent() {
                                let tar_bin = crate::preflight::resolve_sys_bin("tar", "/usr/bin/tar");
                                let sh_bin = crate::preflight::resolve_sys_bin("sh", "/bin/sh");
                                let q = |s: &str| format!("'{}'", s.replace('\'', "'\\''"));
                                let script = format!(
                                    "rm -rf {} && {} --zstd -xf {} -C {}",
                                    q(target_dir),
                                    q(&tar_bin),
                                    q(archive_p),
                                    q(&parent.display().to_string()),
                                );
                                plan.push((
                                    format!("İkon/İmleç/Tema yedeğini temiz geri yükle: {}", pkg.display_name),
                                    vec![sh_bin, "-c".into(), script],
                                ));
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

        let fp_cp = UpdateCheckpoint {
            checkpoint_id: "cp-fp".into(),
            created_at_epoch: 1,
            mode: "gui".into(),
            distro_id: "cachyos".into(),
            system_snapshot: None,
            packages: vec![PackageStateRecord {
                provider: "flatpak".into(),
                raw_name: "org.gnome.Platform".into(),
                display_name: "GNOME Platform".into(),
                previous_version: "50".into(),
                target_version: "50".into(),
                previous_commit: Some("deadbeef1234".into()),
                flatpak_scope: Some("user".into()),
                flatpak_ref: Some("org.gnome.Platform/x86_64/50".into()),
                cached_archive: None,
            }],
        };
        let fp_plan = build_rollback_plan(&fp_cp, "/usr/bin/pkexec");
        assert!(fp_plan[0].1.contains(&"--user".to_string()));
        assert!(fp_plan[0].1.contains(&"org.gnome.Platform/x86_64/50".to_string()));

        let _ = fs::remove_dir_all(&tmp);
    }
}
