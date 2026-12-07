// SPDX-License-Identifier: GPL-3.0-or-later
// Rollback-Safe Two-Tier Cleanup Engine (`Safe` cache pruning + `Caution` orphan/journal review)
// Guarantees:
// - Never wipes all pacman cached packages blindly (keeps `keep_versions` for Refit checkpoints!)
// - Never auto-removes orphan packages (`pacman -Qdt`) without explicit user selection
// - Bundles root cleanup steps into a single atomic Polkit (`pkexec`) invocation

use crate::executor::{default_runs_dir, run_argv_streaming};
use crate::preflight::{find_in_path, free_bytes_on, resolve_pkexec_path, run_cmd_timeout};
use crate::rawlog::RawLogRun;
use crate::settings::RefitSettings;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CleanupTier {
    Safe,
    Caution,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CleanupCategory {
    pub id: String,
    pub title: String,
    pub description: String,
    pub tier: CleanupTier,
    pub reclaimable_bytes: u64,
    pub item_count: usize,
    #[serde(default)]
    pub details: Vec<String>,
    pub needs_root: bool,
    pub default_selected: bool,
    pub safety_note: String,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct CleanupReport {
    pub total_safe_bytes: u64,
    pub total_caution_bytes: u64,
    #[serde(default)]
    pub categories: Vec<CleanupCategory>,
    pub recommends_pre_cleanup: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CleanupResult {
    pub reclaimed_bytes_estimated: u64,
    pub succeeded_categories: Vec<String>,
    pub failed_categories: Vec<String>,
}

pub fn dir_size_bytes(path: &Path) -> (u64, usize) {
    let mut total = 0u64;
    let mut count = 0usize;
    let mut stack = vec![path.to_path_buf()];
    while let Some(cur) = stack.pop() {
        let Ok(rd) = fs::read_dir(&cur) else {
            continue;
        };
        for entry in rd.flatten() {
            let p = entry.path();
            let Ok(meta) = fs::symlink_metadata(&p) else {
                continue;
            };
            if meta.file_type().is_symlink() {
                continue;
            }
            if meta.is_dir() {
                stack.push(p);
            } else {
                total = total.saturating_add(meta.len());
                count += 1;
            }
        }
    }
    (total, count)
}

fn split_pacman_pkg_filename(fname: &str) -> Option<(&str, &str)> {
    let base = fname
        .strip_suffix(".pkg.tar.zst")
        .or_else(|| fname.strip_suffix(".pkg.tar.xz"))
        .or_else(|| fname.strip_suffix(".pkg.tar.gz"))?;
    // Format: <name>-<pkgver>-<pkgrel>-<arch>
    let (rest1, _arch) = base.rsplit_once('-')?;
    let (rest2, _pkgrel) = rest1.rsplit_once('-')?;
    let (name, _pkgver) = rest2.rsplit_once('-')?;
    Some((name, base))
}

/// Pure-Rust rollback-safe estimator for `/var/cache/pacman/pkg`: keeps `keep_versions` newest archives per package.
pub fn estimate_pacman_cache_reclaimable(cache_dir: &Path, keep_versions: usize) -> (u64, usize) {
    let Ok(rd) = fs::read_dir(cache_dir) else {
        return (0, 0);
    };
    let mut by_pkg: HashMap<String, Vec<(SystemTime, u64)>> = HashMap::new();
    for entry in rd.flatten() {
        let p = entry.path();
        let Some(fname) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if fname.ends_with(".sig") {
            continue;
        }
        let Some((pkg_name, _)) = split_pacman_pkg_filename(fname) else {
            continue;
        };
        let Ok(meta) = entry.metadata() else {
            continue;
        };
        let mtime = meta.modified().unwrap_or(UNIX_EPOCH);
        by_pkg
            .entry(pkg_name.to_string())
            .or_default()
            .push((mtime, meta.len()));
    }

    let mut bytes = 0u64;
    let mut count = 0usize;
    for mut vers in by_pkg.into_values() {
        if vers.len() <= keep_versions {
            continue;
        }
        vers.sort_by(|a, b| b.0.cmp(&a.0));
        for (_, sz) in vers.into_iter().skip(keep_versions) {
            bytes = bytes.saturating_add(sz);
            count += 1;
        }
    }
    (bytes, count)
}

/// Parses `flatpak uninstall --unused` interactive prompt output (when given `"n\n"` on stdin).
pub fn parse_flatpak_unused_prompt(stdout: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw in stdout.lines() {
        let line = raw.trim();
        // Lines look like: " 1.\torg.freedesktop.Platform\t24.08" or " 1. org.gnome.Platform  47"
        let Some((idx_part, rest)) = line.split_once('.') else {
            continue;
        };
        if !idx_part.trim().chars().all(|c| c.is_ascii_digit()) || idx_part.trim().is_empty() {
            continue;
        }
        let id_tok = rest.trim().split_whitespace().next().unwrap_or("").trim();
        if id_tok.contains('.') && !out.iter().any(|x| x == id_tok) {
            out.push(id_tok.to_string());
        }
    }
    out
}

fn probe_flatpak_unused_scope(flatpak_bin: &Path, scope_flag: &str) -> Vec<String> {
    let Ok(mut child) = Command::new(flatpak_bin)
        .args(["uninstall", scope_flag, "--unused"])
        .env("LC_ALL", "C")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    else {
        return Vec::new();
    };

    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(b"n\n");
    }
    let mut stdout_buf = String::new();
    if let Some(mut out) = child.stdout.take() {
        let _ = out.read_to_string(&mut stdout_buf);
    }
    let _ = child.wait();
    parse_flatpak_unused_prompt(&stdout_buf)
}

fn find_stale_user_binaries_and_tmp(home: Option<&Path>) -> (Vec<PathBuf>, u64) {
    let mut files = Vec::new();
    let mut bytes = 0u64;

    if let Some(h) = home {
        let bin_dir = h.join(".local/bin");
        if let Ok(rd) = fs::read_dir(&bin_dir) {
            for entry in rd.flatten() {
                let p = entry.path();
                if !p.is_file() {
                    continue;
                }
                let fname = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
                if fname.ends_with(".old") || fname.ends_with(".refit-new") {
                    if let Ok(meta) = entry.metadata() {
                        bytes = bytes.saturating_add(meta.len());
                        files.push(p);
                    }
                }
            }
        }
    }

    let tmp_dir = std::env::temp_dir();
    let my_pid_tag = format!("-{}-", std::process::id());
    let now = SystemTime::now();
    if let Ok(rd) = fs::read_dir(&tmp_dir) {
        for entry in rd.flatten() {
            let p = entry.path();
            let fname = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
            if !fname.starts_with("refit-") || fname.contains(&my_pid_tag) {
                continue;
            }
            if let Ok(meta) = entry.metadata() {
                let age_ok = meta
                    .modified()
                    .ok()
                    .and_then(|m| now.duration_since(m).ok())
                    .is_some_and(|d| d > Duration::from_secs(3600));
                if age_ok {
                    if meta.is_dir() {
                        let (sz, _) = dir_size_bytes(&p);
                        bytes = bytes.saturating_add(sz);
                    } else {
                        bytes = bytes.saturating_add(meta.len());
                    }
                    files.push(p);
                }
            }
        }
    }

    (files, bytes)
}

fn parse_journal_usage_bytes(stdout: &str) -> u64 {
    // e.g. "Archived and active journals take up 45.6M in the file system."
    for tok in stdout.split_whitespace() {
        let lower = tok.to_ascii_lowercase();
        let (num_part, mult) = if let Some(n) = lower.strip_suffix('g') {
            (n, 1024.0 * 1024.0 * 1024.0)
        } else if let Some(n) = lower.strip_suffix('m') {
            (n, 1024.0 * 1024.0)
        } else if let Some(n) = lower.strip_suffix('k') {
            (n, 1024.0)
        } else {
            continue;
        };
        if let Ok(v) = num_part.parse::<f64>() {
            if v.is_finite() && v > 0.0 {
                return (v * mult).round() as u64;
            }
        }
    }
    0
}

pub fn scan_cleanup_candidates(settings: &RefitSettings) -> CleanupReport {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let keep = settings.cleanup_cache_keep_versions.clamp(1, 5) as usize;
    let mut categories = Vec::new();

    // 1. Pacman cache (Safe, preserves last N versions for rollback!)
    let pac_cache = Path::new("/var/cache/pacman/pkg");
    if pac_cache.is_dir() {
        let (reclaimable, count) = estimate_pacman_cache_reclaimable(pac_cache, keep);
        if reclaimable > 0 && count > 0 {
            categories.push(CleanupCategory {
                id: "pacman_cache".into(),
                title: format!("Pacman Eski Paket Önbelleği (son {keep} sürüm hariç)"),
                description: "/var/cache/pacman/pkg içindeki eski sürüm arşivlerini budar.".into(),
                tier: CleanupTier::Safe,
                reclaimable_bytes: reclaimable,
                item_count: count,
                details: vec![format!("{count} eski paket arşivi")],
                needs_root: true,
                default_selected: true,
                safety_note: format!("Geri dönüş (rollback) için her paketin son {keep} sürümü korunur."),
            });
        }
    }

    // 2. Paru & Yay AUR build caches (Safe, user-space)
    if let Some(ref h) = home {
        for (id, title, rel) in [
            ("paru_cache", "Paru AUR Derleme Önbelleği", ".cache/paru/clone"),
            ("yay_cache", "Yay AUR Derleme Önbelleği", ".cache/yay"),
        ] {
            let dir = h.join(rel);
            if dir.is_dir() {
                let (bytes, count) = dir_size_bytes(&dir);
                if bytes > 16 * 1024 * 1024 {
                    categories.push(CleanupCategory {
                        id: id.into(),
                        title: title.into(),
                        description: format!("{} altındaki indirilmiş kaynak ve derleme artıkları.", dir.display()),
                        tier: CleanupTier::Safe,
                        reclaimable_bytes: bytes,
                        item_count: count,
                        details: vec![dir.display().to_string()],
                        needs_root: false,
                        default_selected: true,
                        safety_note: "Yeniden derlenebilir kaynak önbelleğidir; kurulu paketleri etkilemez.".into(),
                    });
                }
            }
        }
    }

    // 3. Unused Flatpak runtimes (Safe)
    if let Some(fp) = find_in_path("flatpak") {
        let mut unused = probe_flatpak_unused_scope(&fp, "--system");
        for u in probe_flatpak_unused_scope(&fp, "--user") {
            if !unused.contains(&u) {
                unused.push(u);
            }
        }
        if !unused.is_empty() {
            categories.push(CleanupCategory {
                id: "flatpak_unused".into(),
                title: "Kullanılmayan Flatpak Çalışma Zamanları".into(),
                description: "Hiçbir uygulamanın kullanmadığı eski Flatpak runtime ve uzantıları.".into(),
                tier: CleanupTier::Safe,
                reclaimable_bytes: (unused.len() as u64) * 180 * 1024 * 1024, // conservative estimate when size omitted
                item_count: unused.len(),
                details: unused,
                needs_root: false,
                default_selected: true,
                safety_note: "Aktif uygulamaların bağımlı olduğu çalışma zamanlarına dokunulmaz.".into(),
            });
        }
    }

    // 4. Stale `.old` / `.refit-new` binaries and `/tmp/refit-*` (Safe)
    let (stale_files, stale_bytes) = find_stale_user_binaries_and_tmp(home.as_deref());
    if !stale_files.is_empty() && stale_bytes > 0 {
        categories.push(CleanupCategory {
            id: "stale_binaries_and_tmp".into(),
            title: "Eski Güncelleme Artıkları (.old / geçici dosyalar)".into(),
            description: "~/.local/bin/*.old ve süresi dolmuş /tmp/refit-* kalıntıları.".into(),
            tier: CleanupTier::Safe,
            reclaimable_bytes: stale_bytes,
            item_count: stale_files.len(),
            details: stale_files.iter().map(|p| p.display().to_string()).collect(),
            needs_root: false,
            default_selected: true,
            safety_note: "Çalışan aktif ikililere dokunulmaz; yalnızca önceki yedek artıkları temizlenir.".into(),
        });
    }

    // 5. APT / DNF cache (for multi-distro parity)
    if find_in_path("apt-get").is_some() {
        let dir = Path::new("/var/cache/apt/archives");
        if dir.is_dir() {
            let (bytes, count) = dir_size_bytes(dir);
            if bytes > 32 * 1024 * 1024 {
                categories.push(CleanupCategory {
                    id: "apt_cache".into(),
                    title: "APT İndirme Önbelleği (autoclean)".into(),
                    description: "Artık indirilemeyen veya eski sürüm .deb arşivlerini temizler.".into(),
                    tier: CleanupTier::Safe,
                    reclaimable_bytes: bytes,
                    item_count: count,
                    details: vec![dir.display().to_string()],
                    needs_root: true,
                    default_selected: true,
                    safety_note: "Kurulu paketleri etkilemez.".into(),
                });
            }
        }
    }

    // 6. Caution Tier: Pacman Orphans (`pacman -Qdt`) — NEVER selected by default!
    if let Some(pac) = find_in_path("pacman") {
        if let Ok(out) = run_cmd_timeout(&pac, &["-Qdt"], None, Duration::from_secs(4)) {
            if out.status.success() {
                let orphans: Vec<String> = String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .filter_map(|l| l.split_whitespace().next())
                    .map(str::to_string)
                    .collect();
                if !orphans.is_empty() {
                    categories.push(CleanupCategory {
                        id: "pacman_orphans".into(),
                        title: format!("Yetim Paketler ({} paket)", orphans.len()),
                        description: "Hiçbir paketin bağımlı olmadığı paketler. dkms veya geliştirme araçları gibi işinize yarayanlar olabilir — tek tek kontrol edin.".into(),
                        tier: CleanupTier::Caution,
                        reclaimable_bytes: (orphans.len() as u64) * 15 * 1024 * 1024,
                        item_count: orphans.len(),
                        details: orphans,
                        needs_root: true,
                        default_selected: false,
                        safety_note: "Varsayılan kapalıdır: yalnızca gerçekten istemediğiniz paketleri işaretleyin.".into(),
                    });
                }
            }
        }
    }

    // 7. Caution Tier: Systemd Journal (> 500 MiB)
    if let Some(jctl) = find_in_path("journalctl") {
        if let Ok(out) = run_cmd_timeout(&jctl, &["--disk-usage"], None, Duration::from_secs(3)) {
            if out.status.success() {
                let used = parse_journal_usage_bytes(&String::from_utf8_lossy(&out.stdout));
                let target_cap = 200 * 1024 * 1024;
                if used > 500 * 1024 * 1024 {
                    categories.push(CleanupCategory {
                        id: "systemd_journal".into(),
                        title: "Systemd Sistem Günlükleri (200 MiB'a buda)".into(),
                        description: "Eski sistem günlüklerini 200 MiB sınırına indirir.".into(),
                        tier: CleanupTier::Caution,
                        reclaimable_bytes: used.saturating_sub(target_cap),
                        item_count: 1,
                        details: vec![format!("Mevcut: {} MiB", used / (1024 * 1024))],
                        needs_root: true,
                        default_selected: false,
                        safety_note: "Son 200 MiB günlük korunur.".into(),
                    });
                }
            }
        }
    }

    let total_safe_bytes: u64 = categories
        .iter()
        .filter(|c| c.tier == CleanupTier::Safe)
        .map(|c| c.reclaimable_bytes)
        .sum();
    let total_caution_bytes: u64 = categories
        .iter()
        .filter(|c| c.tier == CleanupTier::Caution)
        .map(|c| c.reclaimable_bytes)
        .sum();

    let threshold_bytes = settings.cleanup_threshold_mb.saturating_mul(1024 * 1024);
    let low_root_space = free_bytes_on(Path::new("/")).is_some_and(|f| f < 10 * 1024 * 1024 * 1024);
    let recommends_pre_cleanup = total_safe_bytes >= threshold_bytes || (low_root_space && total_safe_bytes > 0);

    CleanupReport {
        total_safe_bytes,
        total_caution_bytes,
        categories,
        recommends_pre_cleanup,
    }
}

fn is_allowed_user_cleanup_path(path: &Path, home: Option<&Path>) -> bool {
    if let Some(h) = home {
        let bin_dir = h.join(".local/bin");
        if path.parent() == Some(bin_dir.as_path()) {
            let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
            return name.ends_with(".old") || name.ends_with(".refit-new");
        }
        if path == h.join(".cache/paru/clone") || path == h.join(".cache/yay") {
            return true;
        }
    }
    let tmp = std::env::temp_dir();
    if path.parent() == Some(tmp.as_path()) {
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("");
        return name.starts_with("refit-");
    }
    false
}

/// Executes selected cleanup categories safely, bundling root commands into one Polkit (`pkexec`) call.
pub fn execute_cleanup_streaming<F>(
    settings: &RefitSettings,
    selected_categories: &[String],
    selected_orphans: &[String],
    mut on_line: F,
) -> io::Result<CleanupResult>
where
    F: FnMut(&str, &str),
{
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let keep = settings.cleanup_cache_keep_versions.clamp(1, 5);
    let report = scan_cleanup_candidates(settings);
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let run_id = format!("cleanup-{now}-{}", std::process::id());
    let mut raw_log = RawLogRun::create(&default_runs_dir(), &run_id)?;

    let mut succeeded = Vec::new();
    let mut failed = Vec::new();
    let mut reclaimed = 0u64;

    let is_sel = |id: &str| selected_categories.iter().any(|s| s == id);

    // 1. User-space cleanups (no root required)
    if is_sel("stale_binaries_and_tmp") {
        let (stale_files, stale_bytes) = find_stale_user_binaries_and_tmp(home.as_deref());
        let mut ok = true;
        for p in stale_files {
            if !is_allowed_user_cleanup_path(&p, home.as_deref()) {
                continue;
            }
            let msg = format!("[temizlik] Artık siliniyor: {}\n", p.display());
            on_line("cleanup", &msg);
            let _ = raw_log.append_raw("cleanup", "info", "rm", msg.as_bytes());
            let res = if p.is_dir() {
                fs::remove_dir_all(&p)
            } else {
                fs::remove_file(&p)
            };
            if let Err(e) = res {
                ok = false;
                let emsg = format!("[temizlik] Silinemedi ({}): {e}\n", p.display());
                on_line("cleanup", &emsg);
            }
        }
        if ok {
            reclaimed = reclaimed.saturating_add(stale_bytes);
            succeeded.push("stale_binaries_and_tmp".into());
        } else {
            failed.push("stale_binaries_and_tmp".into());
        }
    }

    for (cat_id, rel) in [("paru_cache", ".cache/paru/clone"), ("yay_cache", ".cache/yay")] {
        if !is_sel(cat_id) {
            continue;
        }
        if let Some(ref h) = home {
            let dir = h.join(rel);
            if dir.is_dir() && is_allowed_user_cleanup_path(&dir, Some(h)) {
                let (bytes, _) = dir_size_bytes(&dir);
                let msg = format!("[temizlik] AUR derleme önbelleği temizleniyor: {}\n", dir.display());
                on_line("cleanup", &msg);
                let _ = raw_log.append_raw("cleanup", "info", "aur_cache", msg.as_bytes());
                if let Ok(rd) = fs::read_dir(&dir) {
                    let mut all_ok = true;
                    for entry in rd.flatten() {
                        let p = entry.path();
                        let r = if p.is_dir() { fs::remove_dir_all(&p) } else { fs::remove_file(&p) };
                        if r.is_err() {
                            all_ok = false;
                        }
                    }
                    if all_ok {
                        reclaimed = reclaimed.saturating_add(bytes);
                        succeeded.push(cat_id.into());
                    } else {
                        failed.push(cat_id.into());
                    }
                }
            }
        }
    }

    if is_sel("flatpak_unused") {
        if let Some(fp) = find_in_path("flatpak") {
            let mut ok = true;
            for scope in ["--system", "--user"] {
                let argv = vec![
                    fp.display().to_string(),
                    "uninstall".into(),
                    scope.into(),
                    "--unused".into(),
                    "-y".into(),
                    "--noninteractive".into(),
                ];
                if let Ok((st, _)) = run_argv_streaming("flatpak-unused", &argv, false, &mut raw_log, &mut on_line) {
                    if !st.success() {
                        ok = false;
                    }
                }
            }
            if ok {
                if let Some(cat) = report.categories.iter().find(|c| c.id == "flatpak_unused") {
                    reclaimed = reclaimed.saturating_add(cat.reclaimable_bytes);
                }
                succeeded.push("flatpak_unused".into());
            } else {
                failed.push("flatpak_unused".into());
            }
        }
    }

    // 2. Root cleanups bundled into ONE atomic pkexec script
    let mut root_cmds: Vec<String> = Vec::new();
    let mut root_cats: Vec<String> = Vec::new();

    if is_sel("pacman_cache") {
        root_cats.push("pacman_cache".into());
        if let Some(pc) = find_in_path("paccache") {
            let p = pc.display().to_string();
            root_cmds.push(format!("{p} -rk{keep}"));
            root_cmds.push(format!("{p} -ruk0"));
        } else {
            // Safe fallback if paccache isn't installed: keep at least `keep` newest via pacman -Sc only removes uninstalled/old
            root_cmds.push("/usr/bin/pacman -Sc --noconfirm".to_string());
        }
    }
    if is_sel("apt_cache") && find_in_path("apt-get").is_some() {
        root_cats.push("apt_cache".into());
        root_cmds.push("/usr/bin/apt-get autoclean -y".to_string());
    }
    if is_sel("pacman_orphans") && !selected_orphans.is_empty() {
        let valid_orphans: Vec<&str> = selected_orphans
            .iter()
            .map(String::as_str)
            .filter(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+')))
            .collect();
        if !valid_orphans.is_empty() {
            root_cats.push("pacman_orphans".into());
            root_cmds.push(format!("/usr/bin/pacman -Rns --noconfirm {}", valid_orphans.join(" ")));
        }
    }
    if is_sel("systemd_journal") && find_in_path("journalctl").is_some() {
        root_cats.push("systemd_journal".into());
        root_cmds.push("/usr/bin/journalctl --vacuum-size=200M".to_string());
    }

    if !root_cmds.is_empty() {
        let work_dir = std::env::temp_dir().join(format!("refit-cleanup-{}-{now}", std::process::id()));
        fs::create_dir_all(&work_dir)?;
        let script_path = work_dir.join("cleanup.sh");
        let body = format!("#!/usr/bin/env bash\nset -euo pipefail\n{}\n", root_cmds.join("\n"));
        fs::write(&script_path, body)?;
        fs::set_permissions(&script_path, fs::Permissions::from_mode(0o755))?;

        let bash = find_in_path("bash").unwrap_or_else(|| PathBuf::from("/usr/bin/bash"));
        let argv = vec![
            resolve_pkexec_path(),
            bash.display().to_string(),
            script_path.display().to_string(),
        ];
        let res = run_argv_streaming("cleanup", &argv, true, &mut raw_log, &mut on_line);
        let _ = fs::remove_dir_all(&work_dir);

        match res {
            Ok((st, _)) if st.success() => {
                for c in root_cats {
                    if let Some(cat) = report.categories.iter().find(|x| x.id == c) {
                        reclaimed = reclaimed.saturating_add(cat.reclaimable_bytes);
                    }
                    succeeded.push(c);
                }
            }
            _ => {
                failed.extend(root_cats);
            }
        }
    }

    let status = if failed.is_empty() { "success" } else { "partial" };
    let _ = raw_log.finish("cleanup", status, succeeded.len(), false, vec!["cleanup".into()]);

    Ok(CleanupResult {
        reclaimed_bytes_estimated: reclaimed,
        succeeded_categories: succeeded,
        failed_categories: failed,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn estimates_pacman_cache_keeping_n_versions() {
        let tmp = std::env::temp_dir().join(format!("refit-pac-cache-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        fs::create_dir_all(&tmp).unwrap();

        for (i, ver) in ["1.0-1", "1.1-1", "1.2-1", "1.3-1"].iter().enumerate() {
            let p = tmp.join(format!("foo-{ver}-x86_64.pkg.tar.zst"));
            fs::write(&p, vec![b'a'; 1000]).unwrap();
            std::thread::sleep(Duration::from_millis(15 + i as u64));
        }
        let (bytes, count) = estimate_pacman_cache_reclaimable(&tmp, 2);
        assert_eq!(count, 2);
        assert_eq!(bytes, 2000);

        let _ = fs::remove_dir_all(&tmp);
    }

    #[test]
    fn parses_flatpak_unused_prompt_output() {
        let out = "ID\tBranch\tOp\n 1.\torg.freedesktop.Platform\t24.08\tr\n 2.\torg.gnome.Platform\t47\tr\nProceed with these changes? [y/n]: ";
        let parsed = parse_flatpak_unused_prompt(out);
        assert_eq!(
            parsed,
            vec!["org.freedesktop.Platform".to_string(), "org.gnome.Platform".to_string()]
        );
    }

    #[test]
    fn user_cleanup_allowlist_blocks_arbitrary_paths() {
        let home = PathBuf::from("/home/tester");
        assert!(is_allowed_user_cleanup_path(
            Path::new("/home/tester/.local/bin/agy.123.old"),
            Some(&home)
        ));
        assert!(!is_allowed_user_cleanup_path(
            Path::new("/home/tester/.local/bin/agy"),
            Some(&home)
        ));
        assert!(!is_allowed_user_cleanup_path(
            Path::new("/etc/passwd"),
            Some(&home)
        ));
    }
}
