// SPDX-License-Identifier: GPL-3.0-or-later
// Shared deterministic mock snapshot for `--smoke-test` and `--showcase` across TUI & GUI.

use crate::catalog::probe_all_providers;
use crate::model::{PreflightReport, UpdateItem, UpdateSnapshot, Urgency};
use crate::naming::diff_versions;
use crate::settings::RefitSettings;

pub fn mock_snapshot() -> UpdateSnapshot {
    let settings = RefitSettings::default();
    let mk = |id: &str, prov: &str, cat: &str, raw: &str, disp: &str, sum: &str, old_v: &str, new_v: &str, dl: u64, urg: Urgency, sel: bool| {
        let vdiff = diff_versions(old_v, new_v);
        UpdateItem {
            id: id.into(),
            provider: prov.into(),
            category: cat.into(),
            sub_group: None,
            raw_name: raw.into(),
            display_name: disp.into(),
            name_source: "appstream".into(),
            summary: sum.into(),
            icon_name: "package-x-generic-symbolic".into(),
            current_version: old_v.into(),
            new_version: new_v.into(),
            version_bump: vdiff.bump,
            version_diff: vdiff,
            download_bytes: dl,
            installed_delta_bytes: 0,
            urgency: urg,
            requires_reboot: matches!(urg, Urgency::CriticalHardware | Urgency::CriticalKernel),
            selectable: sel,
            held: false,
            advisories: Vec::new(),
        }
    };
    UpdateSnapshot {
        generated_at_epoch: 0,
        scan_duration_ms: 340,
        detected_providers: vec![
            "pacman".into(),
            "paru".into(),
            "fwupd".into(),
            "flatpak".into(),
            "cargo".into(),
            "bun".into(),
            "desktop-themes".into(),
        ],
        items: vec![
            mk("fwupd:uefi", "fwupd", "firmware", "uefi-system-firmware", "UEFI System Firmware", "Anakart BIOS/UEFI ve PCIe kararlılık yamaları", "1.12.0", "1.14.0", 16_800_000, Urgency::CriticalHardware, true),
            mk("pacman:linux", "pacman", "system", "linux", "Linux Kernel", "Çekirdek imajı, DRM/KMS ve donanım sürücüleri", "6.14.1-1", "6.14.2-1", 138_400_000, Urgency::CriticalKernel, false),
            mk("pacman:mesa", "pacman", "system", "mesa", "Mesa 3D Graphics", "RADV / ANV Vulkan sürücüleri", "25.0.2-1", "25.0.3-1", 24_600_000, Urgency::Standard, false),
            mk("desktop-themes:bibata", "desktop-themes", "application", "Bibata-Modern-Ice-14", "Bibata-Modern-Ice-14", "İmleç (Xcursor) paketi · 14×14 px otomatik sentez + .tar.zst yedek", "v2.0.6", "v2.0.7", 4_200_000, Urgency::Standard, true),
            mk("cargo:ripgrep", "cargo", "developer", "ripgrep", "Ripgrep (rg)", "Cargo global Rust ikilisi", "14.1.0", "14.1.1", 0, Urgency::Standard, true),
            mk("bun:typescript", "bun", "developer", "typescript", "TypeScript Compiler", "Bun global CLI paketi", "5.7.3", "5.8.2", 0, Urgency::Standard, true),
        ],
        errors: Vec::new(),
        reboot_required: false,
        preflight: PreflightReport {
            ok: true,
            root_free_bytes: 148 * 1024 * 1024 * 1024,
            root_total_bytes: 512 * 1024 * 1024 * 1024,
            boot_free_bytes: Some(1536 * 1024 * 1024),
            boot_total_bytes: Some(2048 * 1024 * 1024),
            low_battery_warning: false,
            active_locks: Vec::new(),
            snapshot_tool: Some("snapper".into()),
            reboot_required: false,
            pending_config_files: Vec::new(),
            warnings: Vec::new(),
        },
        provider_catalog: probe_all_providers(&settings),
        active_themes: Vec::new(),
        hardware_audit: Default::default(),
        harmony_report: Default::default(),
        discovered_apps: Vec::new(),
        upstream_advisories: Vec::new(),
        cleanup_report: Default::default(),
    }
}
