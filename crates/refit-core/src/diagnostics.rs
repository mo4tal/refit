// SPDX-License-Identifier: GPL-3.0-or-later
// Automated Error Analysis, Root-Cause Diagnostics & Safe Self-Healing Engine across all distros.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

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

/// Post-update boot & kernel sanity check: verifies non-empty kernel/initramfs or UKI images across `/boot` & `/efi`!
pub fn verify_post_update_boot_health() -> Option<String> {
    let mut has_kernel_or_uki = false;
    for root in [Path::new("/boot"), Path::new("/efi"), Path::new("/boot/efi")] {
        if !root.is_dir() {
            continue;
        }
        if let Ok(entries) = fs::read_dir(root) {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let s = name.to_string_lossy();
                if s.starts_with("vmlinuz") {
                    has_kernel_or_uki = true;
                    if entry.metadata().map(|m| m.len()).unwrap_or(0) == 0 {
                        return Some(format!(
                            "KRİTİK UYARI: `{}/{s}` 0 bayt! Yeniden başlatmadan önce çekirdek paketini yeniden kurun.",
                            root.display()
                        ));
                    }
                }
                if (s.starts_with("initramfs") || s.starts_with("initrd") || s.starts_with("booster")) && s.ends_with(".img")
                    && entry.metadata().map(|m| m.len()).unwrap_or(0) == 0 {
                        return Some(format!(
                            "KRİTİK UYARI: `{}/{s}` 0 bayt! Yeniden başlatmadan önce initramfs'i yeniden oluşturun.",
                            root.display()
                        ));
                    }
            }
        }
        let uki_dir = root.join("EFI/Linux");
        if let Ok(ukis) = fs::read_dir(&uki_dir) {
            for entry in ukis.flatten() {
                let s = entry.file_name().to_string_lossy().to_string();
                if s.ends_with(".efi") {
                    has_kernel_or_uki = true;
                    if entry.metadata().map(|m| m.len()).unwrap_or(0) == 0 {
                        return Some(format!(
                            "KRİTİK UYARI: `{}/{s}` UKI imajı 0 bayt! Yeniden başlatmadan önce `mkinitcpio`/`limine` kancalarını çalıştırın.",
                            uki_dir.display()
                        ));
                    }
                }
            }
        }
    }
    if Path::new("/boot").is_dir() && !has_kernel_or_uki {
        // Only warn if we're on a real booted kernel (not inside minimal container without /boot images)
        if Path::new("/proc/cmdline").exists() && Path::new("/usr/lib/modules").is_dir() {
            return Some("KRİTİK UYARI: `/boot` veya `EFI/Linux` altında geçerli çekirdek/UKI imajı bulunamadı! Yeniden başlatmadan önce `/boot` bağlamasını ve çekirdeği kontrol edin.".into());
        }
    }
    None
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
}
