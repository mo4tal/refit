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
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, PermissionsExt};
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
    let mut seen_inodes: HashSet<(u64, u64)> = HashSet::new();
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
                if meta.nlink() > 1 && !seen_inodes.insert((meta.dev(), meta.ino())) {
                    continue;
                }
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
        .or_else(|| fname.strip_suffix(".pkg.tar.gz"))
        .or_else(|| fname.strip_suffix(".pkg.tar.lz4"))
        .or_else(|| fname.strip_suffix(".pkg.tar.bz2"))
        .or_else(|| fname.strip_suffix(".pkg.tar"))?;
    // Format: <name>-<pkgver>-<pkgrel>-<arch>
    let (rest1, _arch) = base.rsplit_once('-')?;
    let (rest2, _pkgrel) = rest1.rsplit_once('-')?;
    let (name, _pkgver) = rest2.rsplit_once('-')?;
    let ver = &base[name.len() + 1..rest1.len()];
    Some((name, ver))
}

fn load_installed_pacman_versions() -> HashMap<String, (String, u64)> {
    let mut map = HashMap::new();
    let Ok(rd) = fs::read_dir("/var/lib/pacman/local") else {
        return map;
    };
    for entry in rd.flatten() {
        if !entry.path().is_dir() {
            continue;
        }
        let dname = entry.file_name().to_string_lossy().to_string();
        let parts: Vec<&str> = dname.rsplitn(3, '-').collect();
        if parts.len() < 3 {
            continue;
        }
        let pkg = parts[2].to_string();
        let ver = format!("{}-{}", parts[1], parts[0]);
        let mut size_bytes = 0u64;
        if let Ok(desc) = fs::read_to_string(entry.path().join("desc")) {
            let mut next_is_size = false;
            for line in desc.lines() {
                let t = line.trim();
                if t == "%SIZE%" {
                    next_is_size = true;
                    continue;
                }
                if next_is_size {
                    size_bytes = t.parse::<u64>().unwrap_or(0);
                    break;
                }
            }
        }
        map.insert(pkg, (ver, size_bytes));
    }
    map
}

/// Pure-Rust rollback-safe collector for `/var/cache/pacman/pkg`:
/// keeps `keep_versions` newest versions per installed package (always preserving the currently installed version!)
/// and flags uninstalled package archives (`-ruk0`) when `include_uninstalled` is true.
fn collect_old_pacman_archives(cache_dir: &Path, keep_versions: usize) -> (u64, usize, Vec<PathBuf>) {
    let Ok(rd) = fs::read_dir(cache_dir) else {
        return (0, 0, Vec::new());
    };
    let installed = if cache_dir == Path::new("/var/cache/pacman/pkg") {
        load_installed_pacman_versions()
    } else {
        HashMap::new()
    };
    let mut by_pkg: HashMap<String, Vec<(String, u64, PathBuf)>> = HashMap::new();
    let mut part_bytes = 0u64;
    let mut part_count = 0usize;
    let mut old_paths = Vec::new();

    for entry in rd.flatten() {
        let p = entry.path();
        let Some(fname) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if fname.ends_with(".sig") {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&p) else {
            continue;
        };
        if fname.ends_with(".part") {
            part_bytes = part_bytes.saturating_add(meta.len());
            part_count += 1;
            old_paths.push(p);
            continue;
        }
        let Some((pkg_name, pkg_ver)) = split_pacman_pkg_filename(fname) else {
            continue;
        };
        let sig_len = fs::metadata(format!("{}.sig", p.display())).map(|m| m.len()).unwrap_or(0);
        by_pkg
            .entry(pkg_name.to_string())
            .or_default()
            .push((pkg_ver.to_string(), meta.len().saturating_add(sig_len), p));
    }

    let mut bytes = part_bytes;
    let mut count = part_count;
    for (pkg, mut vers) in by_pkg {
        let inst_ver = installed.get(&pkg).map(|(v, _)| v.as_str());
        if inst_ver.is_none() && !installed.is_empty() {
            // Uninstalled package (`paccache -ruk0`)
            for (_, sz, p) in vers {
                bytes = bytes.saturating_add(sz);
                count += 1;
                let sig = PathBuf::from(format!("{}.sig", p.display()));
                old_paths.push(p);
                if sig.is_file() {
                    old_paths.push(sig);
                }
            }
            continue;
        }
        if vers.len() <= keep_versions {
            continue;
        }
        vers.sort_by(|a, b| crate::version::compare_versions(&b.0, &a.0));
        let mut kept = 0usize;
        for (ver, sz, p) in vers {
            let is_cur = inst_ver == Some(ver.as_str());
            if is_cur || kept < keep_versions {
                kept += 1;
                continue;
            }
            bytes = bytes.saturating_add(sz);
            count += 1;
            let sig = PathBuf::from(format!("{}.sig", p.display()));
            old_paths.push(p);
            if sig.is_file() {
                old_paths.push(sig);
            }
        }
    }
    (bytes, count, old_paths)
}

/// Pure-Rust rollback-safe estimator for `/var/cache/pacman/pkg`: keeps `keep_versions` newest archives per package.
pub fn estimate_pacman_cache_reclaimable(cache_dir: &Path, keep_versions: usize) -> (u64, usize) {
    let (bytes, count, _) = collect_old_pacman_archives(cache_dir, keep_versions);
    (bytes, count)
}

/// Parses `flatpak uninstall --unused` interactive prompt output (when given `"n\n"` on stdin),
/// preserving `(app_id, branch)` pairs so multi-branch runtimes don't collide.
pub fn parse_flatpak_unused_prompt(stdout: &str) -> Vec<String> {
    let mut out = Vec::new();
    for raw in stdout.lines() {
        let line = raw.trim();
        let Some((idx_part, rest)) = line.split_once('.') else {
            continue;
        };
        if !idx_part.trim().chars().all(|c| c.is_ascii_digit()) || idx_part.trim().is_empty() {
            continue;
        }
        let mut cols = rest.split_whitespace();
        let id_tok = cols.next().unwrap_or("").trim();
        let branch = cols.next().unwrap_or("").trim();
        if id_tok.contains('.') {
            let key = if !branch.is_empty() && !branch.starts_with('<') {
                format!("{id_tok}/{branch}")
            } else {
                id_tok.to_string()
            };
            if !out.iter().any(|x| x == &key) {
                out.push(key);
            }
        }
    }
    out
}

fn query_flatpak_installed_sizes(flatpak_bin: &Path, scope_flag: &str) -> HashMap<String, u64> {
    let mut map = HashMap::new();
    if let Ok(out) = run_cmd_timeout(
        flatpak_bin,
        &["list", scope_flag, "--columns=application,branch,size"],
        None,
        Duration::from_secs(4),
    )
        && out.status.success() {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let cols: Vec<&str> = line.split('\t').collect();
                if cols.len() >= 3 {
                    let key = format!("{}/{}", cols[0].trim(), cols[1].trim());
                    let bytes = crate::util::parse_human_size_bytes(cols[2].trim());
                    map.insert(key, bytes);
                }
            }
        }
    map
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
    let out_pipe = child.stdout.take();
    let out_t = std::thread::spawn(move || {
        let mut s = String::new();
        if let Some(mut r) = out_pipe {
            let _ = r.read_to_string(&mut s);
        }
        s
    });
    let deadline = std::time::Instant::now() + Duration::from_secs(6);
    loop {
        match child.try_wait() {
            Ok(Some(_)) => break,
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                let _ = out_t.join();
                return Vec::new();
            }
        }
    }
    let stdout_buf = out_t.join().unwrap_or_default();
    parse_flatpak_unused_prompt(&stdout_buf)
}

fn is_other_pid_alive_in_name(fname: &str) -> bool {
    for part in fname.split(['-', '.']) {
        if !part.is_empty() && part.chars().all(|c| c.is_ascii_digit())
            && let Ok(pid) = part.parse::<u32>()
                && pid != std::process::id() && Path::new(&format!("/proc/{pid}")).exists() {
                    return true;
                }
    }
    false
}

fn find_stale_user_binaries_and_tmp(home: Option<&Path>) -> (Vec<PathBuf>, u64) {
    let mut files = Vec::new();
    let mut bytes = 0u64;

    if let Some(h) = home {
        let bin_dir = h.join(".local/bin");
        if let Ok(rd) = fs::read_dir(&bin_dir) {
            for entry in rd.flatten() {
                let p = entry.path();
                if p.symlink_metadata().map(|m| m.file_type().is_symlink() || !m.is_file()).unwrap_or(true) {
                    continue;
                }
                let fname = p.file_name().and_then(|s| s.to_str()).unwrap_or("");
                if (fname.ends_with(".old") || fname.ends_with(".refit-new"))
                    && let Ok(meta) = fs::symlink_metadata(&p) {
                        bytes = bytes.saturating_add(meta.len());
                        files.push(p);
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
            if !fname.starts_with("refit-") || fname.contains(&my_pid_tag) || is_other_pid_alive_in_name(fname) {
                continue;
            }
            if let Ok(meta) = fs::symlink_metadata(&p) {
                if meta.file_type().is_symlink() {
                    continue;
                }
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

fn find_old_hatter_releases(home: Option<&Path>) -> (Vec<PathBuf>, u64) {
    let Some(h) = home else {
        return (Vec::new(), 0);
    };
    let hatter_dir = h.join(".local/share/hatter");
    let rel_dir = hatter_dir.join("releases");
    if !rel_dir.is_dir() {
        return (Vec::new(), 0);
    }
    let mut keep_canon: HashSet<PathBuf> = HashSet::new();
    for link_name in ["current", "previous"] {
        if let Ok(c) = fs::canonicalize(hatter_dir.join(link_name)) {
            keep_canon.insert(c);
        }
    }
    let mut candidates: Vec<(SystemTime, PathBuf)> = Vec::new();
    if let Ok(rd) = fs::read_dir(&rel_dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.symlink_metadata().map(|m| m.is_dir() && !m.file_type().is_symlink()).unwrap_or(false) {
                let canon = fs::canonicalize(&p).unwrap_or_else(|_| p.clone());
                if !keep_canon.contains(&canon) {
                    let mtime = p.metadata().and_then(|m| m.modified()).unwrap_or(UNIX_EPOCH);
                    candidates.push((mtime, p));
                }
            }
        }
    }
    // Sort newest first; keep 1 extra fallback release beyond current/previous
    candidates.sort_by_key(|a| std::cmp::Reverse(a.0));
    let mut old = Vec::new();
    let mut bytes = 0u64;
    for (_, p) in candidates.into_iter().skip(1) {
        let (sz, _) = dir_size_bytes(&p);
        bytes = bytes.saturating_add(sz);
        old.push(p);
    }
    (old, bytes)
}

fn parse_journal_usage_bytes(stdout: &str) -> u64 {
    // e.g. "Archived and active journals take up 45.6M in the file system."
    for tok in stdout.split_whitespace() {
        let b = crate::util::parse_human_size_bytes(tok);
        if b > 0 && tok.chars().next().is_some_and(|c| c.is_ascii_digit()) {
            return b;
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

    // 2. Hatter old icon releases (Safe, user-space — preserves `current`, `previous`, and 1 fallback)
    let (old_hatter_dirs, old_hatter_bytes) = find_old_hatter_releases(home.as_deref());
    if !old_hatter_dirs.is_empty() && old_hatter_bytes > 0 {
        categories.push(CleanupCategory {
            id: "hatter_old_releases".into(),
            title: format!("Eski Hatter İkon Sürümleri ({} sürüm)", old_hatter_dirs.len()),
            description: "~/.local/share/hatter/releases içindeki aktif ve bir önceki sürüm dışındaki eski kurulumları temizler.".into(),
            tier: CleanupTier::Safe,
            reclaimable_bytes: old_hatter_bytes,
            item_count: old_hatter_dirs.len(),
            details: old_hatter_dirs
                .iter()
                .filter_map(|p| p.file_name().map(|n| n.to_string_lossy().to_string()))
                .collect(),
            needs_root: false,
            default_selected: true,
            safety_note: "Aktif (`current`), bir önceki (`previous`) ve en yeni yedek sürüm korunur.".into(),
        });
    }

    // 3. Unused Flatpak runtimes (Safe, real size lookup)
    if settings.is_provider_enabled("flatpak-unused")
        && let Some(fp) = find_in_path("flatpak") {
            let mut unused = Vec::new();
            let mut total_fp_bytes = 0u64;
            for (scope_lbl, scope_flag) in [("system", "--system"), ("user", "--user")] {
                let found = probe_flatpak_unused_scope(&fp, scope_flag);
                if !found.is_empty() {
                    let sizes = query_flatpak_installed_sizes(&fp, scope_flag);
                    for u in found {
                        let sz = sizes.get(&u).copied().unwrap_or(96 * 1024 * 1024);
                        total_fp_bytes = total_fp_bytes.saturating_add(sz);
                        let tagged = format!("{u} ({scope_lbl})");
                        if !unused.contains(&tagged) {
                            unused.push(tagged);
                        }
                    }
                }
            }
            if !unused.is_empty() {
                categories.push(CleanupCategory {
                    id: "flatpak_unused".into(),
                    title: "Kullanılmayan Flatpak Çalışma Zamanları".into(),
                    description: "Hiçbir uygulamanın kullanmadığı eski Flatpak runtime ve uzantıları.".into(),
                    tier: CleanupTier::Safe,
                    reclaimable_bytes: total_fp_bytes,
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

    // 5. Systemd coredumps (Safe, root)
    let coredump_dir = Path::new("/var/lib/systemd/coredump");
    if coredump_dir.is_dir() {
        let (bytes, count) = dir_size_bytes(coredump_dir);
        if bytes > 16 * 1024 * 1024 && count > 0 {
            categories.push(CleanupCategory {
                id: "systemd_coredumps".into(),
                title: format!("Systemd Çökme Dökümleri ({count} dosya)"),
                description: "/var/lib/systemd/coredump altındaki eski çekirdek dökümlerini temizler.".into(),
                tier: CleanupTier::Safe,
                reclaimable_bytes: bytes,
                item_count: count,
                details: vec![coredump_dir.display().to_string()],
                needs_root: true,
                default_selected: true,
                safety_note: "Eski uygulama çökme dökümleridir; çalışan sistemi etkilemez.".into(),
            });
        }
    }

    // 6. Caution Tier: Paru & Yay AUR build caches (NEVER auto-wiped in AutoSafeOnly so `--devel` clones survive!)
    let xdg_cache = crate::paths::xdg_cache_dir();
    for (id, title, rel) in [
        ("paru_cache", "Paru AUR Derleme Önbelleği", "paru/clone"),
        ("yay_cache", "Yay AUR Derleme Önbelleği", "yay"),
    ] {
        let dir = xdg_cache.join(rel);
        if dir.is_dir() {
            let (bytes, count) = dir_size_bytes(&dir);
            if bytes > 16 * 1024 * 1024 {
                categories.push(CleanupCategory {
                    id: id.into(),
                    title: title.into(),
                    description: format!("{} altındaki indirilmiş kaynak ve git klonları.", dir.display()),
                    tier: CleanupTier::Caution,
                    reclaimable_bytes: bytes,
                    item_count: count,
                    details: vec![dir.display().to_string()],
                    needs_root: false,
                    default_selected: false,
                    safety_note: "İsteğe bağlıdır: silinirse `-git` paketlerinin kaynak klonları sonraki güncellemede yeniden indirilir.".into(),
                });
            }
        }
    }

    // 7. Caution Tier: Pacman Orphans (`pacman -Qdttq`, preserving optdepends!) with real `%SIZE%`
    if let Some(pac) = find_in_path("pacman")
        && let Ok(out) = run_cmd_timeout(&pac, &["-Qdttq"], None, Duration::from_secs(4))
            && out.status.success() {
                let orphans: Vec<String> = String::from_utf8_lossy(&out.stdout)
                    .lines()
                    .filter_map(|l| l.split_whitespace().next())
                    .map(str::to_string)
                    .collect();
                if !orphans.is_empty() {
                    let installed_sizes = load_installed_pacman_versions();
                    let real_bytes: u64 = orphans
                        .iter()
                        .map(|pkg| installed_sizes.get(pkg).map(|(_, sz)| *sz).unwrap_or(0))
                        .sum();
                    categories.push(CleanupCategory {
                        id: "pacman_orphans".into(),
                        title: format!("Yetim Paketler ({} paket)", orphans.len()),
                        description: "Hiçbir paketin (isteğe bağlı dahil) bağımlı olmadığı paketler. dkms veya geliştirme araçları gibi işinize yarayanlar olabilir.".into(),
                        tier: CleanupTier::Caution,
                        reclaimable_bytes: real_bytes,
                        item_count: orphans.len(),
                        details: orphans,
                        needs_root: true,
                        default_selected: false,
                        safety_note: "Varsayılan kapalıdır: yalnızca gerçekten istemediğiniz paketleri işaretleyin.".into(),
                    });
                }
            }

    // 8. Caution Tier: User Trash & Developer Package Caches
    let trash_dir = crate::paths::xdg_data_dir().join("Trash/files");
    if trash_dir.is_dir() {
        let (bytes, count) = dir_size_bytes(&trash_dir);
        if bytes > 16 * 1024 * 1024 && count > 0 {
            categories.push(CleanupCategory {
                id: "user_trash".into(),
                title: format!("Çöp Kutusu ({count} öğe)"),
                description: "~/.local/share/Trash/files içindeki silinmiş dosyaları kalıcı olarak boşaltır.".into(),
                tier: CleanupTier::Caution,
                reclaimable_bytes: bytes,
                item_count: count,
                details: vec![trash_dir.display().to_string()],
                needs_root: false,
                default_selected: false,
                safety_note: "Kalıcı silme işlemi geri alınamaz.".into(),
            });
        }
    }

    if let Some(ref h) = home {
        let dev_dirs = [
            h.join(".cargo/registry/cache"),
            xdg_cache.join("uv"),
            xdg_cache.join("pip"),
            h.join(".bun/install/cache"),
            h.join(".npm/_cacache"),
        ];
        let mut dev_bytes = 0u64;
        let mut dev_count = 0usize;
        let mut dev_details = Vec::new();
        for d in dev_dirs {
            if d.is_dir() {
                let (b, c) = dir_size_bytes(&d);
                if b > 32 * 1024 * 1024 {
                    dev_bytes = dev_bytes.saturating_add(b);
                    dev_count += c;
                    dev_details.push(format!("{} ({} MiB)", d.display(), b / (1024 * 1024)));
                }
            }
        }
        if dev_bytes > 0 {
            categories.push(CleanupCategory {
                id: "dev_caches".into(),
                title: "Geliştirici İndirme Önbellekleri (Cargo/uv/pip/Bun/npm)".into(),
                description: "Tekrar indirilebilir derleme ve paket arşivi önbellekleri.".into(),
                tier: CleanupTier::Caution,
                reclaimable_bytes: dev_bytes,
                item_count: dev_count,
                details: dev_details,
                needs_root: false,
                default_selected: false,
                safety_note: "Kurulu araçları etkilemez; sonraki derlemede gereken paketler yeniden indirilir.".into(),
            });
        }
    }

    // 7. Caution Tier: Systemd Journal (> 500 MiB)
    if let Some(jctl) = find_in_path("journalctl")
        && let Ok(out) = run_cmd_timeout(&jctl, &["--disk-usage"], None, Duration::from_secs(3))
            && out.status.success() {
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
    let low_disk_space = [Path::new("/"), Path::new("/var"), home.as_deref().unwrap_or(Path::new("/"))]
        .into_iter()
        .any(|p| p.is_dir() && free_bytes_on(p).is_some_and(|f| f < 10 * 1024 * 1024 * 1024));
    let recommends_pre_cleanup = total_safe_bytes >= threshold_bytes || (low_disk_space && total_safe_bytes > 0);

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
        let xdg_cache = crate::paths::xdg_cache_dir();
        if path == xdg_cache.join("paru/clone") || path == xdg_cache.join("yay") {
            return true;
        }
        if path == crate::paths::xdg_data_dir().join("Trash/files") {
            return true;
        }
        if path.starts_with(h.join(".local/share/hatter/releases")) {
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
    on_line: F,
) -> io::Result<CleanupResult>
where
    F: FnMut(&str, &str),
{
    execute_cleanup_streaming_with_report(settings, selected_categories, selected_orphans, None, on_line)
}

/// Executes selected cleanup categories using an optional pre-scanned `CleanupReport` to avoid redundant scans.
pub fn execute_cleanup_streaming_with_report<F>(
    settings: &RefitSettings,
    selected_categories: &[String],
    selected_orphans: &[String],
    cached_report: Option<&CleanupReport>,
    mut on_line: F,
) -> io::Result<CleanupResult>
where
    F: FnMut(&str, &str),
{
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let keep = settings.cleanup_cache_keep_versions.clamp(1, 5);
    let owned_report;
    let report = match cached_report {
        Some(r) => r,
        None => {
            owned_report = scan_cleanup_candidates(settings);
            &owned_report
        }
    };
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
            let res = if p.symlink_metadata().map(|m| m.is_dir() && !m.file_type().is_symlink()).unwrap_or(false) {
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

    if is_sel("hatter_old_releases") {
        let (old_dirs, old_bytes) = find_old_hatter_releases(home.as_deref());
        let mut ok = true;
        for d in old_dirs {
            if is_allowed_user_cleanup_path(&d, home.as_deref()) {
                let msg = format!("[temizlik] Eski Hatter sürümü siliniyor: {}\n", d.display());
                on_line("cleanup", &msg);
                let _ = raw_log.append_raw("cleanup", "info", "hatter_prune", msg.as_bytes());
                if let Err(e) = fs::remove_dir_all(&d) {
                    ok = false;
                    on_line("cleanup", &format!("[temizlik] Silinemedi ({}): {e}\n", d.display()));
                }
            }
        }
        if ok {
            reclaimed = reclaimed.saturating_add(old_bytes);
            succeeded.push("hatter_old_releases".into());
        } else {
            failed.push("hatter_old_releases".into());
        }
    }

    if is_sel("user_trash") {
        let trash_dir = crate::paths::xdg_data_dir().join("Trash/files");
        if trash_dir.is_dir() && is_allowed_user_cleanup_path(&trash_dir, home.as_deref()) {
            let (bytes, _) = dir_size_bytes(&trash_dir);
            let mut ok = true;
            if let Ok(rd) = fs::read_dir(&trash_dir) {
                for entry in rd.flatten() {
                    let p = entry.path();
                    let r = if p.symlink_metadata().map(|m| m.is_dir() && !m.file_type().is_symlink()).unwrap_or(false) {
                        fs::remove_dir_all(&p)
                    } else {
                        fs::remove_file(&p)
                    };
                    if r.is_err() {
                        ok = false;
                    }
                }
            }
            if ok {
                reclaimed = reclaimed.saturating_add(bytes);
                succeeded.push("user_trash".into());
            } else {
                failed.push("user_trash".into());
            }
        }
    }

    if is_sel("dev_caches")
        && let Some(ref h) = home {
            let xdg_cache = crate::paths::xdg_cache_dir();
            let dev_dirs = [
                h.join(".cargo/registry/cache"),
                xdg_cache.join("uv"),
                xdg_cache.join("pip"),
                h.join(".bun/install/cache"),
                h.join(".npm/_cacache"),
            ];
            let mut ok = true;
            let mut dev_reclaimed = 0u64;
            for d in dev_dirs {
                if d.is_dir() {
                    let (b, _) = dir_size_bytes(&d);
                    if b > 32 * 1024 * 1024 {
                        on_line("cleanup", &format!("[temizlik] Geliştirici önbelleği temizleniyor: {}\n", d.display()));
                        if fs::remove_dir_all(&d).is_ok() {
                            dev_reclaimed = dev_reclaimed.saturating_add(b);
                        } else {
                            ok = false;
                        }
                    }
                }
            }
            if ok {
                reclaimed = reclaimed.saturating_add(dev_reclaimed);
                succeeded.push("dev_caches".into());
            } else {
                failed.push("dev_caches".into());
            }
        }

    let xdg_cache = crate::paths::xdg_cache_dir();
    for (cat_id, dir) in [
        ("paru_cache", xdg_cache.join("paru/clone")),
        ("yay_cache", xdg_cache.join("yay")),
    ] {
        if !is_sel(cat_id) {
            continue;
        }
        if dir.is_dir() && is_allowed_user_cleanup_path(&dir, home.as_deref()) {
            let (bytes, _) = dir_size_bytes(&dir);
            let msg = format!("[temizlik] AUR derleme önbelleği temizleniyor: {}\n", dir.display());
            on_line("cleanup", &msg);
            let _ = raw_log.append_raw("cleanup", "info", "aur_cache", msg.as_bytes());
            if let Ok(rd) = fs::read_dir(&dir) {
                let mut all_ok = true;
                for entry in rd.flatten() {
                    let p = entry.path();
                    let r = if p.symlink_metadata().map(|m| m.is_dir() && !m.file_type().is_symlink()).unwrap_or(false) {
                        fs::remove_dir_all(&p)
                    } else {
                        fs::remove_file(&p)
                    };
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

    if is_sel("flatpak_unused")
        && let Some(fp) = find_in_path("flatpak") {
            let mut any_ok = false;
            let mut any_err = false;
            for scope in ["--system", "--user"] {
                let argv = vec![
                    fp.display().to_string(),
                    "uninstall".into(),
                    scope.into(),
                    "--unused".into(),
                    "-y".into(),
                    "--noninteractive".into(),
                ];
                match run_argv_streaming("flatpak-unused", &argv, false, &mut raw_log, &mut on_line) {
                    Ok((st, _)) if st.success() => any_ok = true,
                    _ => any_err = true,
                }
            }
            if any_ok && !any_err {
                if let Some(cat) = report.categories.iter().find(|c| c.id == "flatpak_unused") {
                    reclaimed = reclaimed.saturating_add(cat.reclaimable_bytes);
                }
                succeeded.push("flatpak_unused".into());
            } else if any_ok {
                succeeded.push("flatpak_unused".into());
            } else {
                failed.push("flatpak_unused".into());
            }
        }

    // 2. Root cleanups bundled into ONE atomic pkexec script with independent per-category exit markers
    let mut root_blocks: Vec<(String, String)> = Vec::new();

    if is_sel("pacman_cache") {
        if let Some(pc) = find_in_path("paccache") {
            let p = pc.display().to_string().replace('\'', "'\\''");
            root_blocks.push((
                "pacman_cache".into(),
                format!("'{p}' -rk{keep} && '{p}' -ruk0"),
            ));
        } else {
            let (_, _, old_paths) = collect_old_pacman_archives(Path::new("/var/cache/pacman/pkg"), keep as usize);
            if !old_paths.is_empty() {
                let mut cmds = Vec::new();
                for chunk in old_paths.chunks(64) {
                    let quoted: Vec<String> = chunk
                        .iter()
                        .map(|p| format!("'{}'", p.display().to_string().replace('\'', "'\\''")))
                        .collect();
                    cmds.push(format!("/usr/bin/rm -f {}", quoted.join(" ")));
                }
                root_blocks.push(("pacman_cache".into(), cmds.join(" && ")));
            }
        }
    }
    if is_sel("systemd_coredumps") && Path::new("/var/lib/systemd/coredump").is_dir() {
        root_blocks.push((
            "systemd_coredumps".into(),
            "/usr/bin/find /var/lib/systemd/coredump -mindepth 1 -mtime +3 -delete".into(),
        ));
    }
    if is_sel("pacman_orphans") && !selected_orphans.is_empty() {
        let valid_orphans: Vec<&str> = selected_orphans
            .iter()
            .map(String::as_str)
            .filter(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '+')))
            .collect();
        if !valid_orphans.is_empty() {
            root_blocks.push((
                "pacman_orphans".into(),
                format!("/usr/bin/pacman -Rns --noconfirm {}", valid_orphans.join(" ")),
            ));
        }
    }
    if is_sel("systemd_journal") && find_in_path("journalctl").is_some() {
        root_blocks.push((
            "systemd_journal".into(),
            "/usr/bin/journalctl --vacuum-size=200M".into(),
        ));
    }

    if !root_blocks.is_empty() {
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let work_dir = std::env::temp_dir().join(format!("refit-cleanup-{}-{nanos}", std::process::id()));
        fs::DirBuilder::new().recursive(true).mode(0o700).create(&work_dir)?;
        let script_path = work_dir.join("cleanup.sh");
        let mut script_lines = vec!["#!/usr/bin/env bash".to_string(), "set -u".to_string()];
        for (cat_id, cmd) in &root_blocks {
            script_lines.push(format!(
                "({cmd}); echo \"__REFIT_CLEANUP_RC:{cat_id}:$?__\""
            ));
        }
        fs::write(&script_path, format!("{}\n", script_lines.join("\n")))?;
        fs::set_permissions(&script_path, fs::Permissions::from_mode(0o700))?;

        let bash = find_in_path("bash").unwrap_or_else(|| PathBuf::from("/usr/bin/bash"));
        let argv = vec![
            resolve_pkexec_path(),
            bash.display().to_string(),
            script_path.display().to_string(),
        ];
        let res = run_argv_streaming("cleanup", &argv, true, &mut raw_log, &mut on_line);
        let _ = fs::remove_dir_all(&work_dir);

        match res {
            Ok((st, out_txt)) => {
                let installed_sizes = load_installed_pacman_versions();
                for (c, _) in root_blocks {
                    let marker_ok = format!("__REFIT_CLEANUP_RC:{c}:0__");
                    let ok = out_txt.contains(&marker_ok) || (st.success() && !out_txt.contains(&format!("__REFIT_CLEANUP_RC:{c}:")));
                    if ok {
                        if c == "pacman_orphans" {
                            let orphan_reclaimed: u64 = selected_orphans
                                .iter()
                                .map(|pkg| installed_sizes.get(pkg).map(|(_, sz)| *sz).unwrap_or(0))
                                .sum();
                            reclaimed = reclaimed.saturating_add(orphan_reclaimed);
                        } else if let Some(cat) = report.categories.iter().find(|x| x.id == c) {
                            reclaimed = reclaimed.saturating_add(cat.reclaimable_bytes);
                        }
                        succeeded.push(c);
                    } else {
                        failed.push(c);
                    }
                }
            }
            _ => {
                for (c, _) in root_blocks {
                    failed.push(c);
                }
            }
        }
    }

    let status = if failed.is_empty() {
        "success"
    } else if !succeeded.is_empty() {
        "partial"
    } else {
        "failed"
    };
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
            vec![
                "org.freedesktop.Platform/24.08".to_string(),
                "org.gnome.Platform/47".to_string()
            ]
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
