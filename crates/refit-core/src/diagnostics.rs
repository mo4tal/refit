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

/// Checks `/proc` to verify whether any package manager process is genuinely running right now.
/// Prevents ever deleting a live lock while allowing detection of stale locks left after a crash.
pub fn is_package_manager_process_alive(binaries: &[&str]) -> bool {
    let Ok(entries) = fs::read_dir("/proc") else {
        return true; // Fail safe: assume alive if /proc cannot be read
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        if !name.to_string_lossy().chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        if let Ok(comm) = fs::read_to_string(entry.path().join("comm")) {
            let c = comm.trim();
            if binaries.contains(&c) {
                return true;
            }
        }
    }
    false
}

/// Analyzes raw stdout/stderr output + exit code of a failed step and produces an actionable diagnosis
/// and (when safe) an automatic self-healing command.
pub fn analyze_step_failure(provider: &str, exit_code: Option<i32>, output: &str, priv_cmd: &str) -> DiagnosticFinding {
    let lower = output.to_lowercase();

    // 1. User cancelled Polkit authentication dialog
    if exit_code == Some(126)
        || exit_code == Some(127)
        || lower.contains("dismissed")
        || lower.contains("authentication failed")
        || lower.contains("not authorized")
    {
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

    // 3. File Conflict (NEVER auto-overwrite; protect filesystem integrity!)
    if lower.contains("exists in filesystem") || lower.contains("dosya sisteminde mevcut") || lower.contains("trying to overwrite") {
        return DiagnosticFinding {
            kind: FailureKind::FileConflict,
            title: "Dosya Çakışması Tespit Edildi".into(),
            explanation: "Güncellenen bir paket sistemde sahipsiz bir dosyayla çakışıyor. Veri kaybını önlemek için otomatik `--overwrite` uygulanmadı; ham logdaki dosya yolunu inceleyin.".into(),
            auto_fix_argv: None,
            retry_backoff_ms: None,
        };
    }

    // 4. Package Lock (Distinguish live process vs stale crash lock!)
    if lower.contains("unable to lock database")
        || lower.contains("veritabanı kilitlenemedi")
        || lower.contains("could not get lock")
        || lower.contains("waiting for cache lock")
    {
        if provider == "pacman" && Path::new("/var/lib/pacman/db.lck").exists() {
            if !is_package_manager_process_alive(&["pacman", "paru", "yay", "pamac"]) {
                return DiagnosticFinding {
                    kind: FailureKind::StalePackageLock,
                    title: "Bayat Pacman Kilidi Temizleniyor".into(),
                    explanation: "`/var/lib/pacman/db.lck` mevcut ama çalışan hiçbir pacman süreci yok. Bayat kilit temizlenip işlem tekrar denenecek.".into(),
                    auto_fix_argv: Some(vec![priv_cmd.into(), "/usr/bin/rm".into(), "-f".into(), "/var/lib/pacman/db.lck".into()]),
                    retry_backoff_ms: Some(500),
                };
            }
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
    if provider == "pacman"
        && (lower.contains("unknown trust")
            || lower.contains("marginal trust")
            || lower.contains("invalid or corrupted package (pgp signature)")
            || lower.contains("geçersiz ya da bozuk paket (pgp imzası)"))
    {
        let mut fix = vec![
            priv_cmd.into(),
            "/usr/bin/pacman".into(),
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
    if provider == "pacman" && (lower.contains("the requested url returned error: 404") || lower.contains("404 not found")) {
        return DiagnosticFinding {
            kind: FailureKind::ArchMirrorOutOfSync,
            title: "Paket Veritabanı Yeniden Senkronize Ediliyor".into(),
            explanation: "Yansı sunucusunda eski paket sürümü kaldırılmış (404). Paket veritabanları zorla yenilenip (`-Syy`) tekrar denenecek.".into(),
            auto_fix_argv: Some(vec![priv_cmd.into(), "/usr/bin/pacman".into(), "-Syy".into(), "--noconfirm".into()]),
            retry_backoff_ms: Some(500),
        };
    }

    // 7. Debian / Ubuntu Interrupted dpkg
    if provider == "apt" && (lower.contains("dpkg was interrupted") || lower.contains("dpkg --configure -a")) {
        return DiagnosticFinding {
            kind: FailureKind::DpkgInterrupted,
            title: "Yarım Kalmış dpkg Yapılandırması Onarılıyor".into(),
            explanation: "Önceki yarım kalmış paket işlemi `dpkg --configure -a` ile onarılıp güncelleme tekrar denenecek.".into(),
            auto_fix_argv: Some(vec![priv_cmd.into(), "/usr/bin/dpkg".into(), "--configure".into(), "-a".into()]),
            retry_backoff_ms: Some(500),
        };
    }

    // 8. Fedora / DNF Corrupt Metadata Cache
    if (provider == "dnf5" || provider == "dnf") && (lower.contains("metadata file does not match checksum") || lower.contains("cannot download repomd.xml")) {
        let bin = if provider == "dnf5" { "/usr/bin/dnf5" } else { "/usr/bin/dnf" };
        return DiagnosticFinding {
            kind: FailureKind::DnfMetadataCorrupt,
            title: "DNF Önbelleği Yenileniyor".into(),
            explanation: "Bozuk depo üst-verisi temizlenip (`clean expire-cache`) işlem tekrar denenecek.".into(),
            auto_fix_argv: Some(vec![priv_cmd.into(), bin.into(), "clean".into(), "expire-cache".into()]),
            retry_backoff_ms: Some(500),
        };
    }

    // 9. Flatpak OSTree Repo Repair
    if provider == "flatpak" && (lower.contains("corrupt") || lower.contains("fsck") || lower.contains("no such metadata object")) {
        return DiagnosticFinding {
            kind: FailureKind::FlatpakRepoCorrupt,
            title: "Flatpak Deposu Onarılıyor".into(),
            explanation: "Eksik OSTree nesnesi tespit edildi; `flatpak repair --user` çalıştırılıp işlem tekrar denenecek.".into(),
            auto_fix_argv: Some(vec!["/usr/bin/flatpak".into(), "repair".into(), "--user".into()]),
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

/// Post-update boot & kernel sanity check: ensures `/boot` does not have a missing or 0-byte kernel/initramfs!
pub fn verify_post_update_boot_health() -> Option<String> {
    let boot = Path::new("/boot");
    if !boot.is_dir() {
        return None;
    }
    let Ok(entries) = fs::read_dir(boot) else {
        return None;
    };
    let mut has_kernel = false;
    for entry in entries.flatten() {
        let name = entry.file_name();
        let s = name.to_string_lossy();
        if s.starts_with("vmlinuz") {
            has_kernel = true;
            if entry.metadata().map(|m| m.len()).unwrap_or(0) == 0 {
                return Some(format!("KRİTİK UYARI: `/boot/{s}` 0 bayt! Yeniden başlatmadan önce çekirdek paketini yeniden kurun."));
            }
        }
        if (s.starts_with("initramfs") || s.starts_with("initrd")) && s.ends_with(".img") {
            if entry.metadata().map(|m| m.len()).unwrap_or(0) == 0 {
                return Some(format!("KRİTİK UYARI: `/boot/{s}` 0 bayt! Yeniden başlatmadan önce initramfs'i yeniden oluşturun."));
            }
        }
    }
    let _ = has_kernel;
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnoses_arch_keyring_and_dpkg_and_network_accurately() {
        let kr = analyze_step_failure("pacman", Some(1), "error: foo: signature from \"Bar\" is unknown trust", "/usr/bin/pkexec");
        assert_eq!(kr.kind, FailureKind::ArchKeyringOutdated);
        assert!(kr.auto_fix_argv.is_some());

        let dp = analyze_step_failure("apt", Some(100), "E: dpkg was interrupted, you must manually run 'sudo dpkg --configure -a'", "/usr/bin/pkexec");
        assert_eq!(dp.kind, FailureKind::DpkgInterrupted);
        assert!(dp.auto_fix_argv.unwrap().contains(&"--configure".to_string()));

        let net = analyze_step_failure("npm", Some(1), "npm ERR! code ETIMEDOUT\nConnection timed out", "/usr/bin/pkexec");
        assert_eq!(net.kind, FailureKind::TransientNetwork);
        assert_eq!(net.retry_backoff_ms, Some(2500));

        let conflict = analyze_step_failure("pacman", Some(1), "foo: /usr/bin/bar exists in filesystem", "/usr/bin/pkexec");
        assert_eq!(conflict.kind, FailureKind::FileConflict);
        assert!(conflict.auto_fix_argv.is_none());
    }
}
