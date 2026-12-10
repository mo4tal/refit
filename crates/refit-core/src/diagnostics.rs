// SPDX-License-Identifier: GPL-3.0-or-later
// Automated Error Analysis, Root-Cause Diagnostics & Safe Self-Healing Engine across all distros.

use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FailureKind {
    TransientNetwork,
    StalePackageLock,
    ActivePackageLock,
    ArchKeyringOutdated,
    ArchMirrorOutOfSync,
    DpkgInterrupted,
    DnfMetadataCorrupt,
    FlatpakRepoCorrupt,
    PolkitCancelled,
    DiskSpaceExhausted,
    FileConflict,
    PackageFileConflict,
    UnexecutableStep,
    SnapAppRunning,
    Unknown,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DiagnosticFinding {
    pub kind: FailureKind,
    pub title: String,
    pub explanation: String,
    /// Safe automatic remediation argv (if 100% safe to auto-execute once before retrying the step)
    pub auto_fix_argv: Option<Vec<String>>,
    /// Delay before retry (ms) for transient network errors
    pub retry_backoff_ms: Option<u64>,
}

/// Checks `/proc` to verify whether any package manager / libalpm process is genuinely running right now,
/// or holds `/var/lib/pacman/db.lck` open. Prevents ever deleting a live lock!
pub fn is_package_manager_process_alive(binaries: &[&str]) -> bool {
    let Ok(entries) = fs::read_dir("/proc") else {
        return true; // Fail safe: assume alive if /proc cannot be read
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        let pid_dir = entry.path();
        if let Ok(comm) = fs::read_to_string(pid_dir.join("comm")) {
            let c = comm.trim();
            if binaries.contains(&c) {
                return true;
            }
        }
        if let Ok(fds) = fs::read_dir(pid_dir.join("fd")) {
            for fd in fds.flatten() {
                if let Ok(target) = fs::read_link(fd.path())
                    && target == Path::new("/var/lib/pacman/db.lck") {
                        return true;
                    }
            }
        }
    }
    false
}

/// Extracts `(new_package, existing_owner_packages)` when pacman/dpkg reports a file conflict against
/// another installed package (e.g. `(sahibi geocode-glib-2)` or `(owned by foo-legacy)`).
fn extract_package_file_conflict(output: &str) -> Option<(String, Vec<String>)> {
    let mut new_pkg: Option<String> = None;
    let mut owners: Vec<String> = Vec::new();
    for line in output.lines() {
        let lower = line.to_ascii_lowercase();
        let owner_part = lower
            .find("(sahibi ")
            .map(|i| &line[i + "(sahibi ".len()..])
            .or_else(|| lower.find("(owned by ").map(|i| &line[i + "(owned by ".len()..]));
        let Some(rest) = owner_part else {
            continue;
        };
        let owner = rest.split(')').next().unwrap_or("").trim();
        if !owner.is_empty() && !owners.iter().any(|o| o == owner) {
            owners.push(owner.to_string());
        }
        if new_pkg.is_none()
            && let Some((left, _)) = line.split_once(':') {
                let candidate = left.trim();
                if !candidate.is_empty() && !candidate.contains(' ') {
                    new_pkg = Some(candidate.to_string());
                }
            }
    }
    if owners.is_empty() {
        None
    } else {
        Some((new_pkg.unwrap_or_else(|| "paket".to_string()), owners))
    }
}

/// Analyzes raw stdout/stderr output + exit code of a failed step and produces an actionable diagnosis
/// and (when safe) an automatic self-healing command.
pub fn analyze_step_failure(provider: &str, exit_code: Option<i32>, output: &str, priv_cmd: &str) -> DiagnosticFinding {
    let lower = output.to_lowercase();

    // 1. User cancelled Polkit authentication dialog (only when Polkit/pkexec actually reports dismissal or 126)
    let is_polkit_msg = lower.contains("dismissed")
        || lower.contains("not authorized")
        || lower.contains("authentication agent")
        || lower.contains("polkit");
    if exit_code == Some(126) || (is_polkit_msg && (lower.contains("authentication failed") || lower.contains("dismissed") || lower.contains("not authorized"))) {
        return DiagnosticFinding {
            kind: FailureKind::PolkitCancelled,
            title: "Kimlik Doğrulaması İptal Edildi".into(),
            explanation: "GNOME Polkit yönetici onayı verilmediği için sistem değişikliği yapılmadı.".into(),
            auto_fix_argv: None,
            retry_backoff_ms: None,
        };
    }

    // 2. Disk Space Exhausted
    if lower.contains("no space left on device") || lower.contains("not enough free disk space") || lower.contains("yeterli disk alanı yok") {
        return DiagnosticFinding {
            kind: FailureKind::DiskSpaceExhausted,
            title: "Disk Alanı Yetersiz".into(),
            explanation: "`/` veya `/boot` bölümünde yeterli boş alan kalmadı. Eski çekirdek veya paket önbelleğini temizledikten sonra tekrar deneyin.".into(),
            auto_fix_argv: None,
            retry_backoff_ms: None,
        };
    }

    // 3. File Conflict (distinguish package-vs-package replacement conflict from untracked file conflict; NEVER auto-overwrite!)
    if lower.contains("exists in filesystem") || lower.contains("dosya sisteminde mevcut") || lower.contains("trying to overwrite") {
        if let Some((new_pkg, owners)) = extract_package_file_conflict(output) {
            let owners_str = if owners.is_empty() {
                "mevcut kurulu paket".to_string()
            } else {
                owners.join(", ")
            };
            return DiagnosticFinding {
                kind: FailureKind::PackageFileConflict,
                title: format!("Paket Çakışması: {new_pkg} ↔ {owners_str}"),
                explanation: format!(
                    "`{new_pkg}` paketi kurulu `{owners_str}` paketiyle aynı dosyalara sahip olduğu için işlem durduruldu. Veri bütünlüğü için otomatik `--overwrite` uygulanmadı; çakışan paketleri terminalde inceleyip çözün."
                ),
                auto_fix_argv: None,
                retry_backoff_ms: None,
            };
        }
        return DiagnosticFinding {
            kind: FailureKind::FileConflict,
            title: "Dosya Çakışması Tespit Edildi".into(),
            explanation: "Güncellenen bir paket sistemde sahipsiz bir dosyayla çakışıyor. Veri kaybını önlemek için otomatik `--overwrite` uygulanmadı; ham logdaki dosya yolunu inceleyin.".into(),
            auto_fix_argv: None,
            retry_backoff_ms: None,
        };
    }

    // 4. Package Lock (Distinguish live process vs stale crash lock!)
    let is_arch_pm = matches!(provider, "pacman" | "paru" | "yay" | "pikaur");
    if lower.contains("unable to lock database")
        || lower.contains("veritabanı kilitlenemedi")
        || lower.contains("could not get lock")
        || lower.contains("waiting for cache lock")
    {
        if is_arch_pm && Path::new("/var/lib/pacman/db.lck").exists()
            && !is_package_manager_process_alive(&[
                "pacman", "paru", "yay", "pikaur", "trizen", "aura", "pamac", "packagekitd", "octopi", "pacseek",
            ]) {
                let rm_bin = crate::preflight::resolve_sys_bin("rm", "/usr/bin/rm");
                return DiagnosticFinding {
                    kind: FailureKind::StalePackageLock,
                    title: "Bayat Pacman Kilidi Temizleniyor".into(),
                    explanation: "`/var/lib/pacman/db.lck` mevcut ama çalışan hiçbir pacman/libalpm süreci yok. Bayat kilit temizlenip işlem tekrar denenecek.".into(),
                    auto_fix_argv: Some(vec![priv_cmd.into(), rm_bin, "-f".into(), "/var/lib/pacman/db.lck".into()]),
                    retry_backoff_ms: Some(500),
                };
            }
        return DiagnosticFinding {
            kind: FailureKind::ActivePackageLock,
            title: "Başka Bir Paket Yöneticisi Çalışıyor".into(),
            explanation: "Arka planda aktif bir paket işlemi tespit edildi. Veri bütünlüğü için aktif kilit silinmedi; diğer işlem bitince tekrar deneyin.".into(),
            auto_fix_argv: None,
            retry_backoff_ms: None,
        };
    }

    // 5. Arch / CachyOS Outdated PGP Keyring
    if is_arch_pm
        && (lower.contains("unknown trust")
            || lower.contains("marginal trust")
            || lower.contains("invalid or corrupted package (pgp signature)")
            || lower.contains("geçersiz ya da bozuk paket (pgp imzası)"))
    {
        let pac_bin = crate::preflight::resolve_sys_bin("pacman", "/usr/bin/pacman");
        let mut fix = vec![
            priv_cmd.into(),
            pac_bin,
            "-Sy".into(),
            "--noconfirm".into(),
            "--needed".into(),
            "archlinux-keyring".into(),
        ];
        if Path::new("/usr/share/pacman/keyrings/cachyos.gpg").exists() {
            fix.push("cachyos-keyring".into());
        }
        return DiagnosticFinding {
            kind: FailureKind::ArchKeyringOutdated,
            title: "PGP Anahtarlığı Güncelleniyor".into(),
            explanation: "Paket imza doğrulaması eski anahtarlık nedeniyle başarısız oldu; önce keyring güncellenip işlem tekrar denenecek.".into(),
            auto_fix_argv: Some(fix),
            retry_backoff_ms: Some(500),
        };
    }

    // 6. Arch Mirror 404 (Out-of-sync mirror database)
    if is_arch_pm && (lower.contains("the requested url returned error: 404") || lower.contains("404 not found")) {
        let pac_bin = crate::preflight::resolve_sys_bin("pacman", "/usr/bin/pacman");
        return DiagnosticFinding {
            kind: FailureKind::ArchMirrorOutOfSync,
            title: "Paket Veritabanı Yeniden Senkronize Ediliyor".into(),
            explanation: "Yansı sunucusunda eski paket sürümü kaldırılmış (404). Paket veritabanları zorla yenilenip (`-Syy`) tekrar denenecek.".into(),
            auto_fix_argv: Some(vec![priv_cmd.into(), pac_bin, "-Syy".into(), "--noconfirm".into()]),
            retry_backoff_ms: Some(500),
        };
    }

    // 7. Flatpak OSTree Repo Repair (scope-aware: --system vs --user)
    if provider == "flatpak" && (lower.contains("corrupt") || lower.contains("fsck") || lower.contains("no such metadata object")) {
        let flatpak_bin = crate::preflight::find_user_tool("flatpak")
            .map(|p| p.display().to_string())
            .unwrap_or_else(|| "/usr/bin/flatpak".to_string());
        let is_system = lower.contains("--system") || lower.contains("/var/lib/flatpak");
        let (flag, argv) = if is_system {
            ("--system", vec![priv_cmd.into(), flatpak_bin, "repair".into(), "--system".into()])
        } else {
            ("--user", vec![flatpak_bin, "repair".into(), "--user".into()])
        };
        return DiagnosticFinding {
            kind: FailureKind::FlatpakRepoCorrupt,
            title: "Flatpak Deposu Onarılıyor".into(),
            explanation: format!("Eksik OSTree nesnesi tespit edildi; `flatpak repair {flag}` çalıştırılıp işlem tekrar denenecek."),
            auto_fix_argv: Some(argv),
            retry_backoff_ms: Some(500),
        };
    }

    // 10. Snap Running App Block
    if provider == "snap" && lower.contains("has running apps") {
        return DiagnosticFinding {
            kind: FailureKind::SnapAppRunning,
            title: "Açık Snap Uygulaması Güncellemeyi Bekletiyor".into(),
            explanation: "İlgili Snap uygulaması şu an açık olduğu için yenilenemedi; uygulamayı kapattığınızda güncellenecektir.".into(),
            auto_fix_argv: None,
            retry_backoff_ms: None,
        };
    }

    // 11. Transient Network Error (safe bounded retry across all ecosystems)
    if [
        "could not resolve host",
        "failed to connect",
        "connection timed out",
        "operation timed out",
        "connection reset",
        "temporary failure in name resolution",
        "502 bad gateway",
        "503 service unavailable",
        "etimedout",
        "econnreset",
    ]
    .iter()
    .any(|pat| lower.contains(pat))
    {
        return DiagnosticFinding {
            kind: FailureKind::TransientNetwork,
            title: "Geçici Ağ Kesintisi — Yeniden Deneniyor".into(),
            explanation: "Sunucu yanıt vermedi veya bağlantı koptu; kısa bekleme sonrası güvenli şekilde tekrar denenecek.".into(),
            auto_fix_argv: None,
            retry_backoff_ms: Some(2500),
        };
    }

    DiagnosticFinding {
        kind: FailureKind::Unknown,
        title: format!("{provider} Adımı Hata Verdi"),
        explanation: "Ayrıntılı çıktı kayıpsız olarak ham loga kaydedildi.".into(),
        auto_fix_argv: None,
        retry_backoff_ms: None,
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum BootHealthStatus {
    Healthy,
    RestrictedMounted { mount_point: String, fs_type: String },
    Critical(String),
}

fn is_efi_linux_dir(dir: &Path) -> bool {
    let Some(last) = dir.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    let Some(parent) = dir.parent().and_then(|p| p.file_name()).and_then(|s| s.to_str()) else {
        return false;
    };
    parent.eq_ignore_ascii_case("EFI") && last.eq_ignore_ascii_case("Linux")
}

fn inspect_boot_health_with(
    roots: &[&Path],
    proc_mounts: &str,
    etc_fstab: &str,
    is_booted_host: bool,
) -> BootHealthStatus {
    let root_strs: Vec<String> = roots.iter().map(|r| r.display().to_string()).collect();

    // 1. Check mounted boot filesystems in /proc/mounts (ro check + fs_type map)
    let mut mounted_fs: HashMap<String, String> = HashMap::new();
    for line in proc_mounts.lines() {
        let mut parts = line.split_whitespace();
        let Some(_src) = parts.next() else { continue };
        let Some(mp) = parts.next() else { continue };
        let Some(fstype) = parts.next() else { continue };
        let opts = parts.next().unwrap_or("");
        if root_strs.iter().any(|r| r == mp) {
            if opts.split(',').any(|o| o == "ro") {
                return BootHealthStatus::Critical(format!(
                    "KRİTİK UYARI: `{mp}` salt-okunur (ro) bağlı! Yeniden başlatmadan önce disk/ESP durumunu kontrol edin."
                ));
            }
            mounted_fs.insert(mp.to_string(), fstype.to_string());
        }
    }

    // 2. Check /etc/fstab for active (non-noauto) boot mounts that are not mounted
    for line in etc_fstab.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let mut parts = trimmed.split_whitespace();
        let Some(_spec) = parts.next() else { continue };
        let Some(mp) = parts.next() else { continue };
        let Some(_fstype) = parts.next() else { continue };
        let opts = parts.next().unwrap_or("");
        if root_strs.iter().any(|r| r == mp)
            && !opts.split(',').any(|o| o == "noauto")
            && !mounted_fs.contains_key(mp)
        {
            return BootHealthStatus::Critical(format!(
                "KRİTİK UYARI: `/etc/fstab` içinde tanımlı `{mp}` bölümü şu an bağlı değil! Yeniden başlatmadan önce `/boot` bağlamasını kontrol edin."
            ));
        }
    }

    // 3. Scan accessible boot roots up to depth 3; track PermissionDenied separately
    let mut has_kernel_or_uki = false;
    let mut any_root_exists = false;
    let mut restricted_mount: Option<(String, String)> = None;

    for root in roots {
        if !root.is_dir() {
            continue;
        }
        any_root_exists = true;
        let root_str = root.display().to_string();

        match fs::read_dir(root) {
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                if restricted_mount.is_none() {
                    let fs_type = mounted_fs
                        .get(&root_str)
                        .cloned()
                        .unwrap_or_else(|| "vfat".into());
                    restricted_mount = Some((root_str, fs_type));
                }
                continue;
            }
            Err(_) => continue,
            Ok(top_entries) => {
                let mut stack: Vec<(PathBuf, u8, Vec<fs::DirEntry>)> = vec![(
                    (*root).to_path_buf(),
                    0,
                    top_entries.flatten().collect(),
                )];
                while let Some((dir, depth, entries)) = stack.pop() {
                    let in_uki_dir = is_efi_linux_dir(&dir);
                    for entry in entries {
                        let Ok(ft) = entry.file_type() else {
                            continue;
                        };
                        if ft.is_symlink() {
                            continue;
                        }
                        let path = entry.path();
                        if ft.is_dir() {
                            if depth < 3
                                && let Ok(sub) = fs::read_dir(&path)
                            {
                                stack.push((path, depth + 1, sub.flatten().collect()));
                            }
                            continue;
                        }
                        if !ft.is_file() {
                            continue;
                        }
                        let name = entry.file_name();
                        let s = name.to_string_lossy();
                        let is_kernel = s.starts_with("vmlinuz")
                            || s == "linux"
                            || (in_uki_dir && s.ends_with(".efi"));
                        let is_initramfs = s.starts_with("initramfs")
                            || s.starts_with("initrd")
                            || s.starts_with("booster");

                        if is_kernel {
                            has_kernel_or_uki = true;
                            if entry.metadata().map(|m| m.len()).unwrap_or(0) == 0 {
                                if in_uki_dir {
                                    return BootHealthStatus::Critical(format!(
                                        "KRİTİK UYARI: `{}/{s}` UKI imajı 0 bayt! Yeniden başlatmadan önce `mkinitcpio`/`limine` kancalarını çalıştırın.",
                                        dir.display()
                                    ));
                                }
                                return BootHealthStatus::Critical(format!(
                                    "KRİTİK UYARI: `{}/{s}` 0 bayt! Yeniden başlatmadan önce çekirdek paketini yeniden kurun.",
                                    dir.display()
                                ));
                            }
                        } else if is_initramfs && entry.metadata().map(|m| m.len()).unwrap_or(0) == 0 {
                            return BootHealthStatus::Critical(format!(
                                "KRİTİK UYARI: `{}/{s}` 0 bayt! Yeniden başlatmadan önce initramfs'i yeniden oluşturun.",
                                dir.display()
                            ));
                        }
                    }
                }
            }
        }
    }

    if has_kernel_or_uki {
        BootHealthStatus::Healthy
    } else if let Some((mount_point, fs_type)) = restricted_mount {
        BootHealthStatus::RestrictedMounted { mount_point, fs_type }
    } else if any_root_exists && is_booted_host {
        BootHealthStatus::Critical(
            "KRİTİK UYARI: `/boot` veya `EFI/Linux` altında geçerli çekirdek/UKI imajı bulunamadı! Yeniden başlatmadan önce `/boot` bağlamasını ve çekirdeği kontrol edin.".into(),
        )
    } else {
        BootHealthStatus::Healthy
    }
}

/// Inspects `/boot`, `/efi`, and `/boot/efi` mount health, permissions, and kernel/initramfs/UKI integrity.
pub fn inspect_boot_health() -> BootHealthStatus {
    let proc_mounts = fs::read_to_string("/proc/mounts").unwrap_or_default();
    let etc_fstab = fs::read_to_string("/etc/fstab").unwrap_or_default();
    let is_booted_host = Path::new("/proc/cmdline").exists() && Path::new("/usr/lib/modules").is_dir();
    inspect_boot_health_with(
        &[Path::new("/boot"), Path::new("/efi"), Path::new("/boot/efi")],
        &proc_mounts,
        &etc_fstab,
        is_booted_host,
    )
}

/// Post-update boot & kernel sanity check: verifies non-empty kernel/initramfs or UKI images across `/boot` & `/efi`!
pub fn verify_post_update_boot_health() -> Option<String> {
    match inspect_boot_health() {
        BootHealthStatus::Critical(msg) => Some(msg),
        BootHealthStatus::Healthy | BootHealthStatus::RestrictedMounted { .. } => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnoses_arch_keyring_and_network_accurately() {
        let kr = analyze_step_failure("pacman", Some(1), "error: foo: signature from \"Bar\" is unknown trust", "/usr/bin/pkexec");
        assert_eq!(kr.kind, FailureKind::ArchKeyringOutdated);
        assert!(kr.auto_fix_argv.is_some());

        let aur_kr = analyze_step_failure("paru", Some(1), "error: foo: signature from \"Bar\" is unknown trust", "/usr/bin/pkexec");
        assert_eq!(aur_kr.kind, FailureKind::ArchKeyringOutdated);

        let http_401 = analyze_step_failure("npm", Some(1), "npm ERR! 401 authentication failed", "/usr/bin/pkexec");
        assert_ne!(http_401.kind, FailureKind::PolkitCancelled);

        let net = analyze_step_failure("npm", Some(1), "npm ERR! code ETIMEDOUT\nConnection timed out", "/usr/bin/pkexec");
        assert_eq!(net.kind, FailureKind::TransientNetwork);
        assert_eq!(net.retry_backoff_ms, Some(2500));

        let conflict = analyze_step_failure("pacman", Some(1), "foo: /usr/bin/bar exists in filesystem", "/usr/bin/pkexec");
        assert_eq!(conflict.kind, FailureKind::FileConflict);
        assert!(conflict.auto_fix_argv.is_none());

        let pkg_conflict_tr = analyze_step_failure(
            "pacman",
            Some(1),
            "geocode-glib: /usr/lib/libgeocode-glib-2.so dosya sisteminde mevcut (sahibi geocode-glib-2)\ngeocode-glib: /usr/share/icons/poi.svg dosya sisteminde mevcut (sahibi geocode-glib-common)",
            "/usr/bin/pkexec",
        );
        assert_eq!(pkg_conflict_tr.kind, FailureKind::PackageFileConflict);
        assert!(pkg_conflict_tr.title.contains("geocode-glib"));
        assert!(pkg_conflict_tr.title.contains("geocode-glib-2"));
        assert!(pkg_conflict_tr.explanation.contains("geocode-glib-common"));

        let pkg_conflict_en = analyze_step_failure(
            "pacman",
            Some(1),
            "foo: /usr/bin/bar exists in filesystem (owned by foo-legacy)",
            "/usr/bin/pkexec",
        );
        assert_eq!(pkg_conflict_en.kind, FailureKind::PackageFileConflict);
        assert!(pkg_conflict_en.title.contains("foo-legacy"));
    }

    struct TempDirGuard(PathBuf);
    impl TempDirGuard {
        fn new(label: &str) -> Self {
            let uniq = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos();
            let p = std::env::temp_dir().join(format!("refit-diag-{label}-{}-{uniq}", std::process::id()));
            fs::create_dir_all(&p).unwrap();
            Self(p)
        }
    }
    impl Drop for TempDirGuard {
        fn drop(&mut self) {
            use std::os::unix::fs::PermissionsExt;
            let _ = fs::set_permissions(&self.0, fs::Permissions::from_mode(0o755));
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn boot_health_handles_standard_nested_zero_byte_ro_unmounted_and_restricted() {
        // 1. Standard top-level kernel + initramfs -> Healthy
        let std_dir = TempDirGuard::new("std");
        fs::write(std_dir.0.join("vmlinuz-linux"), b"kernel-bytes").unwrap();
        fs::write(std_dir.0.join("initramfs-linux.img"), b"initrd-bytes").unwrap();
        assert_eq!(
            inspect_boot_health_with(&[&std_dir.0], "", "", true),
            BootHealthStatus::Healthy
        );

        // 2. Nested Limine/BLS layout -> Healthy
        let bls_dir = TempDirGuard::new("bls");
        let nested = bls_dir.0.join("machine123/linux-cachyos");
        fs::create_dir_all(&nested).unwrap();
        fs::write(nested.join("vmlinuz-linux-cachyos"), b"k").unwrap();
        fs::write(nested.join("initramfs-linux-cachyos"), b"i").unwrap();
        assert_eq!(
            inspect_boot_health_with(&[&bls_dir.0], "", "", true),
            BootHealthStatus::Healthy
        );

        // 3. 0-byte kernel & 0-byte nested initramfs -> Critical
        let zero_k = TempDirGuard::new("zero-k");
        fs::write(zero_k.0.join("vmlinuz-linux"), b"").unwrap();
        assert!(matches!(
            inspect_boot_health_with(&[&zero_k.0], "", "", true),
            BootHealthStatus::Critical(_)
        ));

        let zero_i = TempDirGuard::new("zero-i");
        let znested = zero_i.0.join("machine123/linux-cachyos");
        fs::create_dir_all(&znested).unwrap();
        fs::write(znested.join("vmlinuz-linux-cachyos"), b"k").unwrap();
        fs::write(znested.join("initramfs-linux-cachyos"), b"").unwrap();
        assert!(matches!(
            inspect_boot_health_with(&[&zero_i.0], "", "", true),
            BootHealthStatus::Critical(_)
        ));

        // 4. Mounted ro -> Critical
        let ro_dir = TempDirGuard::new("ro");
        let ro_str = ro_dir.0.display().to_string();
        let ro_mounts = format!("/dev/nvme1n1p1 {ro_str} vfat ro,relatime 0 0\n");
        assert!(matches!(
            inspect_boot_health_with(&[&ro_dir.0], &ro_mounts, "", true),
            BootHealthStatus::Critical(_)
        ));

        // 5. fstab without noauto, not in /proc/mounts -> Critical
        let unmounted = TempDirGuard::new("unmounted");
        let unm_str = unmounted.0.display().to_string();
        let fstab = format!("UUID=1234-5678 {unm_str} vfat defaults,umask=0077 0 2\n");
        assert!(matches!(
            inspect_boot_health_with(&[&unmounted.0], "", &fstab, true),
            BootHealthStatus::Critical(_)
        ));

        // 6. Readable empty /boot on booted host -> Critical
        let empty_dir = TempDirGuard::new("empty");
        assert!(matches!(
            inspect_boot_health_with(&[&empty_dir.0], "", "", true),
            BootHealthStatus::Critical(_)
        ));

        // 7. PermissionDenied (0000) mounted rw vfat -> RestrictedMounted (non-root only)
        if unsafe { libc::geteuid() } != 0 {
            use std::os::unix::fs::PermissionsExt;
            let rest_dir = TempDirGuard::new("restricted");
            fs::set_permissions(&rest_dir.0, fs::Permissions::from_mode(0o000)).unwrap();
            let rest_str = rest_dir.0.display().to_string();
            let rw_mounts = format!("/dev/nvme1n1p1 {rest_str} vfat rw,fmask=0077,dmask=0077 0 0\n");
            let rw_fstab = format!("UUID=5DDE-2A46 {rest_str} vfat defaults,umask=0077 0 2\n");
            let res = inspect_boot_health_with(&[&rest_dir.0], &rw_mounts, &rw_fstab, true);
            let _ = fs::set_permissions(&rest_dir.0, fs::Permissions::from_mode(0o755));
            assert_eq!(
                res,
                BootHealthStatus::RestrictedMounted {
                    mount_point: rest_str,
                    fs_type: "vfat".into(),
                }
            );
        }
    }
}
