// SPDX-License-Identifier: GPL-3.0-or-later
// Universal Wired, 2.4GHz Wireless, Bluetooth, Display DRM/EDID, NVMe & PCIe Hardware + Missing Driver Analyzer
// 100% read-only, bounded-timeout, zero-false-positive hardware & low-level telemetry inspection.

use crate::preflight::{find_in_path, run_cmd_timeout};
use crate::settings::RefitSettings;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::Path;
use std::time::Duration;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct HardwareDeviceEntry {
    pub id: String,
    pub name: String,
    /// "Ekran Bağlantısı (DRM)" | "PCIe / Anakart" | "PCIe Kablosuz (Wi-Fi)" | "NVMe / Depolama" | "Kablolu USB" | "Kablosuz 2.4GHz Alıcı" | "Bluetooth" | "Bluetooth Bağdaştırıcı"
    pub connection_type: String,
    /// "display" | "gpu" | "network" | "audio" | "storage" | "input" | "wireless_receiver" | "bluetooth" | "usb_controller" | "peripheral"
    pub category: String,
    pub vendor_product_id: String,
    pub driver: Option<String>,
    pub firmware_version: Option<String>,
    pub battery_percent: Option<u8>,
    pub connected: bool,
    pub fwupd_supported: bool,
    /// "ok" | "missing_driver" | "fallback_driver" | "update_available" | "usb_required_for_fw"
    pub status: String,
    pub note: String,
    /// Deep key-value technical telemetry (`PCIe Hattı`, `VRAM`, `Sıcaklık`, `EDID Modları`, `NVMe Firmware`, `USB Hızı`, `Güç Kipi`, `Profiller`...)
    #[serde(default)]
    pub details: Vec<(String, String)>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DriverDiagnostic {
    pub device_id: String,
    pub device_name: String,
    /// "error" | "warning" | "info"
    pub severity: String,
    pub title: String,
    pub explanation: String,
    pub recommended_packages: Vec<String>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct HardwareAuditReport {
    pub devices: Vec<HardwareDeviceEntry>,
    pub driver_diagnostics: Vec<DriverDiagnostic>,
}

fn read_trimmed(p: &Path) -> Option<String> {
    fs::read_to_string(p)
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn read_hwmon_temp_c(sys_dir: &Path) -> Option<String> {
    let hwmon_root = sys_dir.join("hwmon");
    let entries = fs::read_dir(hwmon_root).ok()?;
    for e in entries.flatten() {
        if let Some(milli) = read_trimmed(&e.path().join("temp1_input")).and_then(|s| s.parse::<i64>().ok())
            && (0..=150_000).contains(&milli) {
                return Some(format!("{:.1} °C", (milli as f64) / 1000.0));
            }
    }
    None
}

fn read_hwmon_power_w(sys_dir: &Path) -> Option<String> {
    let hwmon_root = sys_dir.join("hwmon");
    let entries = fs::read_dir(hwmon_root).ok()?;
    for e in entries.flatten() {
        let p = e.path();
        let micro = read_trimmed(&p.join("power1_average"))
            .or_else(|| read_trimmed(&p.join("power1_input")))
            .and_then(|s| s.parse::<u64>().ok());
        if let Some(uw) = micro
            && uw > 0 {
                return Some(format!("{:.1} W", (uw as f64) / 1_000_000.0));
            }
    }
    None
}

fn format_bytes_gib(bytes: u64) -> String {
    if bytes >= 1024 * 1024 * 1024 {
        format!("{:.2} GiB", (bytes as f64) / (1024.0 * 1024.0 * 1024.0))
    } else {
        format!("{} MiB", bytes / (1024 * 1024))
    }
}

/// Pure-Rust EDID 1.3/1.4 binary parser (`128+` bytes) — extracts monitor manufacturer PNP ID, monitor name (`0xFC`),
/// physical screen dimensions (cm), and manufacture year without spawning `edid-decode`!
pub fn decode_edid_summary(edid: &[u8]) -> Option<(String, Option<String>, Option<String>)> {
    if edid.len() < 128 || edid[0..8] != [0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00] {
        return None;
    }
    let mfg_raw = u16::from_be_bytes([edid[8], edid[9]]);
    let c1 = (((mfg_raw >> 10) & 0x1F) as u8 + b'A' - 1) as char;
    let c2 = (((mfg_raw >> 5) & 0x1F) as u8 + b'A' - 1) as char;
    let c3 = ((mfg_raw & 0x1F) as u8 + b'A' - 1) as char;
    let pnp = if c1.is_ascii_uppercase() && c2.is_ascii_uppercase() && c3.is_ascii_uppercase() {
        format!("{c1}{c2}{c3}")
    } else {
        String::new()
    };

    let width_cm = edid[21];
    let height_cm = edid[22];
    let phys_size = if width_cm > 0 && height_cm > 0 {
        let diag_in = (((width_cm as f64).powi(2) + (height_cm as f64).powi(2)).sqrt()) / 2.54;
        Some(format!("{width_cm}×{height_cm} cm (~{diag_in:.1}\")"))
    } else {
        None
    };

    let year = (edid[17] as u32) + 1990;
    let mfg_year = (1995..=2040).contains(&year).then(|| year.to_string());

    let mut model_name = String::new();
    for blk in [54usize, 72, 90, 108] {
        if edid[blk..blk + 3] == [0x00, 0x00, 0x00] && edid[blk + 3] == 0xFC {
            let txt: String = edid[blk + 5..blk + 18]
                .iter()
                .copied()
                .take_while(|&b| b != 0x0A && b != 0x00)
                .filter(|b| b.is_ascii_graphic() || *b == b' ')
                .map(char::from)
                .collect();
            if !txt.trim().is_empty() {
                model_name = txt.trim().to_string();
                break;
            }
        }
    }

    let full_title = match (pnp.is_empty(), model_name.is_empty()) {
        (false, false) => {
            if model_name.to_uppercase().starts_with(&pnp) {
                model_name
            } else {
                format!("{pnp} {model_name}")
            }
        }
        (true, false) => model_name,
        (false, true) => format!("{pnp} Ekran"),
        (true, true) => return None,
    };

    Some((full_title, phys_size, mfg_year))
}

fn parse_lspci_names() -> HashMap<String, String> {
    let mut map = HashMap::new();
    let Some(lspci) = find_in_path("lspci") else {
        return map;
    };
    let Ok(out) = run_cmd_timeout(&lspci, &["-D"], None, Duration::from_millis(1500)) else {
        return map;
    };
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if let Some((slot, rest)) = line.split_once(' ')
            && let Some((_, desc)) = rest.split_once(": ") {
                map.insert(slot.trim().to_string(), desc.trim().to_string());
            }
    }
    map
}

struct FwupdInfo {
    version: String,
    updatable: bool,
    note: String,
    guid: String,
}

fn query_fwupd_device_map() -> HashMap<String, FwupdInfo> {
    let mut map = HashMap::new();
    let Some(bin) = find_in_path("fwupdmgr") else {
        return map;
    };
    let Ok(out) = run_cmd_timeout(&bin, &["get-devices", "--json"], None, Duration::from_millis(5000)) else {
        return map;
    };
    let Ok(val) = serde_json::from_slice::<serde_json::Value>(&out.stdout) else {
        return map;
    };
    if let Some(devs) = val.get("Devices").and_then(|v| v.as_array()) {
        for d in devs {
            let name = d.get("Name").and_then(|v| v.as_str()).unwrap_or("").to_lowercase();
            if name.is_empty() {
                continue;
            }
            let ver = d.get("Version").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let guid = d
                .get("Guid")
                .and_then(|g| g.as_array())
                .and_then(|a| a.first())
                .and_then(|x| x.as_str())
                .unwrap_or("")
                .to_string();
            let flags: Vec<&str> = d
                .get("Flags")
                .and_then(|f| f.as_array())
                .map(|arr| arr.iter().filter_map(|x| x.as_str()).collect())
                .unwrap_or_default();
            let updatable = flags.contains(&"updatable") || flags.contains(&"updatable-hidden");
            let needs_usb = flags.contains(&"updatable-hidden") || flags.contains(&"needs-bootloader");
            let note = if needs_usb {
                "LVFS destekli (firmware güncellemesi için kablolu/alıcı modu gerekebilir)".to_string()
            } else if updatable {
                "LVFS / fwupd üzerinden doğrudan güncellenebilir".to_string()
            } else {
                String::new()
            };
            map.insert(
                name,
                FwupdInfo {
                    version: ver,
                    updatable,
                    note,
                    guid,
                },
            );
        }
    }
    map
}

fn suggest_pci_driver_packages(vendor: &str, class_prefix: &str) -> Vec<String> {
    match (vendor, class_prefix) {
        ("0x10de", "0x03") => vec!["nvidia-open".into(), "nvidia-utils".into(), "vulkan-icd-loader".into()],
        ("0x1002", "0x03") => vec!["mesa".into(), "vulkan-radeon".into(), "libva-mesa-driver".into(), "linux-firmware".into()],
        ("0x8086", "0x03") => vec!["mesa".into(), "vulkan-intel".into(), "intel-media-driver".into(), "linux-firmware".into()],
        ("0x14e4", "0x02") => vec!["broadcom-wl-dkms".into(), "linux-firmware".into()],
        ("0x10ec", "0x02") => vec!["linux-firmware".into(), "r8168".into()],
        ("0x8086", "0x04") => vec!["sof-firmware".into(), "alsa-ucm-conf".into()],
        _ => vec!["linux-firmware".into()],
    }
}

fn has_file_matching(dir: &Path, needle: &str) -> bool {
    let Ok(entries) = fs::read_dir(dir) else {
        return false;
    };
    entries
        .flatten()
        .any(|e| e.file_name().to_string_lossy().to_lowercase().contains(needle))
}

/// Classifies USB device connection mode (`Kablolu USB` vs `Kablosuz 2.4GHz Alıcı` vs `Bluetooth Bağdaştırıcı`).
pub fn classify_usb_connection(vid: &str, pid: &str, product: &str, drivers: &[String]) -> (&'static str, &'static str) {
    let lower = product.to_lowercase();
    if drivers.iter().any(|d| d == "btusb") || lower.contains("bluetooth") {
        return ("Bluetooth Bağdaştırıcı", "bluetooth");
    }
    let vp = format!("{vid}:{pid}").to_lowercase();
    let is_wireless_dongle = lower.contains("2.4g")
        || lower.contains("receiver")
        || lower.contains("unifying")
        || lower.contains("bolt")
        || lower.contains("lightspeed")
        || lower.contains("hyperspeed")
        || lower.contains("dongle")
        || lower.ends_with(" link")
        || lower.contains("keychron link")
        || matches!(vp.as_str(), "046d:c52b" | "046d:c548" | "046d:c547" | "3434:d030");

    if is_wireless_dongle {
        ("Kablosuz 2.4GHz Alıcı", "wireless_receiver")
    } else if drivers.iter().any(|d| d == "snd-usb-audio") {
        ("Kablolu USB", "audio")
    } else if drivers.iter().any(|d| d == "usbhid") {
        ("Kablolu USB", "input")
    } else {
        ("Kablolu USB", "peripheral")
    }
}

fn format_usb_speed(speed_mbps: &str) -> String {
    match speed_mbps {
        "1.5" => "1.5 Mbps (USB 1.1 Düşük Hız)".into(),
        "12" => "12 Mbps (USB Tam Hız · HID 1000Hz)".into(),
        "480" => "480 Mbps (USB 2.0 Yüksek Hız)".into(),
        "5000" => "5 Gbps (USB 3.2 Gen 1 SuperSpeed)".into(),
        "10000" => "10 Gbps (USB 3.2 Gen 2 SuperSpeed+)".into(),
        "20000" => "20 Gbps (USB 3.2 Gen 2x2)".into(),
        other => format!("{other} Mbps"),
    }
}

fn scan_hid_batteries() -> Vec<(String, u8)> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir("/sys/class/power_supply") else {
        return out;
    };
    for e in entries.flatten() {
        let p = e.path();
        let scope = read_trimmed(&p.join("scope")).unwrap_or_default();
        let model = read_trimmed(&p.join("model_name")).unwrap_or_default();
        if (scope.eq_ignore_ascii_case("Device") || !model.is_empty())
            && let Some(cap) = read_trimmed(&p.join("capacity")).and_then(|c| c.parse::<u8>().ok()) {
                out.push((model.to_lowercase(), cap));
            }
    }
    out
}

/// Parses `bluetoothctl info <mac>` output safely (extracting Name, Connected state, Icon, Battery %, Modalias, and Audio/HID Profiles).
pub fn parse_bluetoothctl_info(mac: &str, stdout: &str) -> Option<HardwareDeviceEntry> {
    let mut name = String::new();
    let mut connected = false;
    let mut paired = false;
    let mut trusted = false;
    let mut battery: Option<u8> = None;
    let mut icon = String::new();
    let mut modalias = String::new();
    let mut profiles: Vec<String> = Vec::new();

    for raw in stdout.lines() {
        let l = raw.trim();
        if let Some(v) = l.strip_prefix("Alias:") {
            name = v.trim().to_string();
        } else if name.is_empty() && l.starts_with("Name:") {
            if let Some(v) = l.strip_prefix("Name:") {
                name = v.trim().to_string();
            }
        } else if let Some(v) = l.strip_prefix("Connected:") {
            connected = v.trim().eq_ignore_ascii_case("yes");
        } else if let Some(v) = l.strip_prefix("Paired:") {
            paired = v.trim().eq_ignore_ascii_case("yes");
        } else if let Some(v) = l.strip_prefix("Trusted:") {
            trusted = v.trim().eq_ignore_ascii_case("yes");
        } else if let Some(v) = l.strip_prefix("Icon:") {
            icon = v.trim().to_string();
        } else if let Some(v) = l.strip_prefix("Modalias:") {
            modalias = v.trim().to_string();
        } else if let Some(v) = l.strip_prefix("UUID:") {
            if let Some((prof_name, _)) = v.trim().split_once('(') {
                let p = prof_name.trim();
                if matches!(
                    p,
                    "Audio Sink"
                        | "Audio Source"
                        | "Handsfree"
                        | "Headset"
                        | "A/V Remote Control"
                        | "Human Interface Device"
                        | "Human Interface Device Service"
                        | "Battery Service"
                        | "Vendor specific"
                ) && !profiles.iter().any(|x| x == p)
                {
                    profiles.push(p.to_string());
                }
            }
        } else if let Some(v) = l.strip_prefix("Battery Percentage:")
            && let Some((_, p)) = v.split_once('(')
                && let Some((num, _)) = p.split_once(')') {
                    battery = num.trim().parse::<u8>().ok();
                }
    }
    if name.is_empty() {
        return None;
    }
    let category = if icon.contains("audio") || icon.contains("headset") || icon.contains("headphones") {
        "audio"
    } else if icon.contains("mouse") || icon.contains("keyboard") || icon.contains("gaming") || icon.contains("input") {
        "input"
    } else {
        "bluetooth"
    };

    let mut details = vec![
        ("MAC Adresi".into(), mac.to_string()),
        (
            "Durum".into(),
            format!(
                "{} · {} · {}",
                if connected { "Aktif Bağlı" } else { "Beklemede" },
                if paired { "Eşleşmiş" } else { "Eşleşmemiş" },
                if trusted { "Güvenilir" } else { "Standart" }
            ),
        ),
    ];
    if !icon.is_empty() {
        details.push(("Cihaz Sınıfı".into(), icon));
    }
    if let Some(b) = battery {
        details.push(("Pil Seviyesi".into(), format!("%{b}")));
    }
    if !profiles.is_empty() {
        details.push(("Desteklenen Profiller".into(), profiles.join(", ")));
    }
    if !modalias.is_empty() {
        details.push(("Donanım Kimliği (Modalias)".into(), modalias));
    }

    Some(HardwareDeviceEntry {
        id: format!("bt:{mac}"),
        name,
        connection_type: "Bluetooth".into(),
        category: category.into(),
        vendor_product_id: mac.to_string(),
        driver: Some("BlueZ / PipeWire-BlueZ5".into()),
        firmware_version: None,
        battery_percent: battery,
        connected,
        fwupd_supported: false,
        status: "ok".into(),
        note: if connected {
            "Aktif Bluetooth bağlantısı (firmware güncellemesi gerekirse USB kablo modu önerilir)".into()
        } else {
            "Eşleştirilmiş Bluetooth cihazı (şu an bağlı değil)".into()
        },
        details,
    })
}

type NvmeTelemetry = (String, Option<String>, Vec<(String, String)>);

fn inspect_pci_nvme_telemetry(pci_path: &Path) -> Option<NvmeTelemetry> {
    let nvme_dir = pci_path.join("nvme");
    let ctrl_entry = fs::read_dir(nvme_dir).ok()?.flatten().next()?;
    let ctrl_path = ctrl_entry.path();
    let ctrl_name = ctrl_entry.file_name().to_string_lossy().to_string();
    let model = read_trimmed(&ctrl_path.join("model")).unwrap_or_default();
    let fw_rev = read_trimmed(&ctrl_path.join("firmware_rev"));
    let transport = read_trimmed(&ctrl_path.join("transport")).unwrap_or_else(|| "pcie".into());
    let state = read_trimmed(&ctrl_path.join("state")).unwrap_or_default();
    let serial_masked = read_trimmed(&ctrl_path.join("serial")).map(|s| {
        if s.len() > 4 {
            format!("****{}", &s[s.len() - 4..])
        } else {
            "****".into()
        }
    });

    let mut details = Vec::new();
    details.push(("NVMe Denetleyici".into(), format!("/dev/{ctrl_name} ({transport}, {state})")));
    if !model.is_empty() {
        details.push(("SSD Modeli".into(), model.clone()));
    }
    if let Some(ref fw) = fw_rev {
        details.push(("NVMe Firmware Sürümü".into(), fw.clone()));
    }
    if let Some(sm) = serial_masked {
        details.push(("Seri No (Maskeli)".into(), sm));
    }
    if let Some(temp) = read_hwmon_temp_c(&ctrl_path) {
        details.push(("NVMe Sıcaklığı".into(), temp));
    }

    // Namespace size & I/O scheduler (`nvme0n1`)
    if let Ok(subs) = fs::read_dir(&ctrl_path) {
        for sub in subs.flatten() {
            let sname = sub.file_name().to_string_lossy().to_string();
            if sname.starts_with(&format!("{ctrl_name}n")) {
                if let Some(sectors) = read_trimmed(&sub.path().join("size")).and_then(|s| s.parse::<u64>().ok()) {
                    details.push(("Kapasite".into(), format_bytes_gib(sectors * 512)));
                }
                if let Some(sched) = read_trimmed(&sub.path().join("queue/scheduler")) {
                    details.push(("G/Ç Zamanlayıcı".into(), sched));
                }
                break;
            }
        }
    }

    Some((model, fw_rev, details))
}

fn scan_drm_monitors() -> Vec<HardwareDeviceEntry> {
    let mut monitors = Vec::new();
    let Ok(entries) = fs::read_dir("/sys/class/drm") else {
        return monitors;
    };
    let mut dirs: Vec<_> = entries.flatten().collect();
    dirs.sort_by_key(|e| e.file_name());

    for e in dirs {
        let fname = e.file_name().to_string_lossy().to_string();
        let Some((card, conn)) = fname.split_once('-') else {
            continue;
        };
        if conn.starts_with("Writeback") {
            continue;
        }
        let p = e.path();
        let status_txt = read_trimmed(&p.join("status")).unwrap_or_default();
        if status_txt != "connected" {
            continue;
        }
        let edid_bytes = fs::read(p.join("edid")).unwrap_or_default();
        let decoded = decode_edid_summary(&edid_bytes);
        let title = match &decoded {
            Some((model, _, _)) => format!("{model} ({conn})"),
            None => format!("Bağlı Ekran ({conn})"),
        };

        let modes_raw = fs::read_to_string(p.join("modes")).unwrap_or_default();
        let mut modes: Vec<String> = Vec::new();
        for m in modes_raw.lines().map(str::trim).filter(|s| !s.is_empty()) {
            if !modes.iter().any(|x| x == m) && modes.len() < 6 {
                modes.push(m.to_string());
            }
        }
        let dpms = read_trimmed(&p.join("dpms")).unwrap_or_else(|| "On".into());
        let enabled = read_trimmed(&p.join("enabled")).unwrap_or_else(|| "enabled".into());

        let mut details = vec![
            ("Konnektör & Kart".into(), format!("{conn} ({card})")),
            ("Sinyal & Güç (DPMS)".into(), format!("{enabled} · DPMS {dpms}")),
        ];
        if let Some((_, Some(phys), mfg_yr)) = &decoded {
            details.push(("Fiziksel Panel Boyutu".into(), phys.clone()));
            if let Some(yr) = mfg_yr {
                details.push(("EDID Üretim Yılı".into(), yr.clone()));
            }
        }
        if !modes.is_empty() {
            details.push(("DRM Çözünürlük Modları".into(), modes.join(", ")));
        }

        monitors.push(HardwareDeviceEntry {
            id: format!("drm:{fname}"),
            name: title,
            connection_type: "Ekran Bağlantısı (DRM)".into(),
            category: "display".into(),
            vendor_product_id: conn.to_string(),
            driver: Some(format!("DRM/KMS ({card})")),
            firmware_version: None,
            battery_percent: None,
            connected: true,
            fwupd_supported: false,
            status: "ok".into(),
            note: format!(
                "Konnektör aktif ({conn}) · EDID doğrulandı{}",
                modes.first().map(|m| format!(" · Doğal çözünürlük {m}")).unwrap_or_default()
            ),
            details,
        });
    }
    monitors
}

/// Runs a full read-only audit of Display DRM/EDID, PCIe, NVMe, Wired USB, 2.4GHz Wireless Receivers, Bluetooth devices, and Missing Drivers.
pub fn scan_hardware_and_drivers(settings: &RefitSettings) -> HardwareAuditReport {
    let mut report = HardwareAuditReport::default();
    if !settings.check_hardware_peripherals && !settings.check_missing_drivers {
        return report;
    }

    let lspci_names = parse_lspci_names();
    let fwupd_map = query_fwupd_device_map();
    let hid_bats = scan_hid_batteries();

    // 0. Connected Display / Monitor DRM Connectors + Pure-Rust EDID Telemetry
    if settings.check_hardware_peripherals {
        report.devices.extend(scan_drm_monitors());
    }

    // 1. PCIe / Motherboard / GPU / NVMe Hardware & Missing Kernel/Userspace Drivers
    if let Ok(entries) = fs::read_dir("/sys/bus/pci/devices") {
        let mut pci_dirs: Vec<_> = entries.flatten().collect();
        pci_dirs.sort_by_key(|e| e.file_name());

        for entry in pci_dirs {
            let p = entry.path();
            let slot = entry.file_name().to_string_lossy().to_string();
            let class_hex = read_trimmed(&p.join("class")).unwrap_or_default().to_lowercase();
            let vendor = read_trimmed(&p.join("vendor")).unwrap_or_default().to_lowercase();
            let device = read_trimmed(&p.join("device")).unwrap_or_default().to_lowercase();
            if class_hex.len() < 6 {
                continue;
            }

            let class_prefix = &class_hex[..4];
            let sub_class = &class_hex[..6];
            let category = match sub_class {
                "0x0300" | "0x0302" | "0x0380" => "gpu",
                "0x0200" | "0x0280" => "network",
                "0x0401" | "0x0403" => "audio",
                "0x0108" | "0x0106" | "0x0104" => "storage",
                "0x0c03" => "usb_controller",
                _ if class_prefix == "0x0d" => "bluetooth",
                _ => continue,
            };

            let mut human_name = lspci_names.get(&slot).cloned().unwrap_or_else(|| {
                format!(
                    "PCI Cihazı ({}:{})",
                    vendor.trim_start_matches("0x"),
                    device.trim_start_matches("0x")
                )
            });

            let driver = fs::read_link(p.join("driver"))
                .ok()
                .and_then(|l| l.file_name().map(|f| f.to_string_lossy().to_string()));

            let vp_clean = format!(
                "{}:{}",
                vendor.trim_start_matches("0x"),
                device.trim_start_matches("0x")
            );

            let mut details: Vec<(String, String)> = vec![
                ("PCI Yuvası".into(), slot.clone()),
                ("Donanım Kimliği (VID:PID)".into(), vp_clean.clone()),
            ];

            // PCIe Link Speed & Width Telemetry
            if let (Some(cs), Some(cw)) = (
                read_trimmed(&p.join("current_link_speed")),
                read_trimmed(&p.join("current_link_width")),
            ) {
                let ms = read_trimmed(&p.join("max_link_speed")).unwrap_or_else(|| cs.clone());
                let mw = read_trimmed(&p.join("max_link_width")).unwrap_or_else(|| cw.clone());
                details.push((
                    "PCIe Hat Genişliği ve Hızı".into(),
                    format!("Anlık: {cs} ×{cw} · Maksimum: {ms} ×{mw}"),
                ));
            }

            if let Some(ref drv) = driver {
                let mod_ver = read_trimmed(Path::new("/sys/module").join(drv).join("version").as_path())
                    .or_else(|| read_trimmed(Path::new("/sys/module").join(drv).join("srcversion").as_path()));
                details.push((
                    "Çekirdek Modülü".into(),
                    match mod_ver {
                        Some(v) => format!("{drv} (modül rev: {v})"),
                        None => drv.clone(),
                    },
                ));
            }

            // GPU-specific VRAM, Resizable BAR, Temperature & Power telemetry
            if category == "gpu" {
                if let Some(vram_tot) = read_trimmed(&p.join("mem_info_vram_total")).and_then(|s| s.parse::<u64>().ok()) {
                    let vram_used = read_trimmed(&p.join("mem_info_vram_used"))
                        .and_then(|s| s.parse::<u64>().ok())
                        .unwrap_or(0);
                    details.push((
                        "Video Belleği (VRAM)".into(),
                        format!("{} kullanılan / {} toplam", format_bytes_gib(vram_used), format_bytes_gib(vram_tot)),
                    ));
                    if let Some(vis_tot) = read_trimmed(&p.join("mem_info_vis_vram_total")).and_then(|s| s.parse::<u64>().ok()) {
                        let rebar = if vis_tot >= (vram_tot * 9) / 10 {
                            format!("Etkin ({} CPU görünür)", format_bytes_gib(vis_tot))
                        } else {
                            format!("Kısıtlı BAR ({} CPU görünür)", format_bytes_gib(vis_tot))
                        };
                        details.push(("Resizable BAR / SAM".into(), rebar));
                    }
                }
                if let Some(temp) = read_hwmon_temp_c(&p) {
                    details.push(("GPU Sıcaklığı".into(), temp));
                }
                if let Some(pwr) = read_hwmon_power_w(&p) {
                    details.push(("Anlık Güç Tüketimi".into(), pwr));
                }
            }

            // NVMe-specific SSD Model, Firmware Rev, Temp & Capacity
            let mut nvme_fw_override: Option<String> = None;
            if category == "storage" && sub_class == "0x0108"
                && let Some((nvme_model, nvme_fw, nvme_details)) = inspect_pci_nvme_telemetry(&p) {
                    if !nvme_model.is_empty() {
                        human_name = format!("{nvme_model} (NVMe PCIe)");
                    }
                    nvme_fw_override = nvme_fw;
                    details.extend(nvme_details);
                }

            if let Some(pwr_state) = read_trimmed(&p.join("power_state")) {
                details.push(("ACPI Güç Durumu".into(), pwr_state));
            }
            if let Some(irq) = read_trimmed(&p.join("irq")).filter(|i| i != "0") {
                details.push(("Kesme Hattı (IRQ)".into(), irq));
            }
            if let Some(modalias) = read_trimmed(&p.join("modalias")) {
                details.push(("Çekirdek Modalias".into(), modalias));
            }

            let mut status = "ok".to_string();
            let mut note = match driver.as_deref() {
                Some(drv) => format!("Çekirdek sürücüsü aktif: {drv}"),
                None => "Etkin çekirdek sürücüsü bağlı değil!".to_string(),
            };

            if settings.check_missing_drivers {
                if driver.is_none() {
                    status = "missing_driver".into();
                    report.driver_diagnostics.push(DriverDiagnostic {
                        device_id: slot.clone(),
                        device_name: human_name.clone(),
                        severity: "error".into(),
                        title: format!("Eksik Çekirdek Sürücüsü: {human_name}"),
                        explanation: format!("PCI cihazı ({vp_clean}) için bağlı bir çekirdek modülü bulunamadı."),
                        recommended_packages: suggest_pci_driver_packages(&vendor, class_prefix),
                    });
                } else if category == "gpu" {
                    let drv = driver.as_deref().unwrap_or("");
                    if matches!(drv, "simpledrm" | "efifb" | "vesafb") {
                        status = "fallback_driver".into();
                        note = format!("Yedek (fallback) sürücüde çalışıyor ({drv}) — tam donanım ivmesi kapalı!");
                        report.driver_diagnostics.push(DriverDiagnostic {
                            device_id: slot.clone(),
                            device_name: human_name.clone(),
                            severity: "warning".into(),
                            title: format!("GPU Yedek Sürücüde ({drv})"),
                            explanation: "Ekran kartı tam KMS/3D sürücüsü yerine temel çerçeve tamponunda çalışıyor; 165Hz ve Vulkan ivmesi kısıtlanabilir.".into(),
                            recommended_packages: suggest_pci_driver_packages(&vendor, class_prefix),
                        });
                    } else {
                        let icd_dir = Path::new("/usr/share/vulkan/icd.d");
                        let dri_dir = Path::new("/usr/lib/dri");
                        if vendor == "0x1002" {
                            if !has_file_matching(icd_dir, "radeon_icd") {
                                report.driver_diagnostics.push(DriverDiagnostic {
                                    device_id: slot.clone(),
                                    device_name: human_name.clone(),
                                    severity: "warning".into(),
                                    title: "AMD Vulkan Sürücüsü (RADV) Eksik".into(),
                                    explanation: "AMD GPU algılandı ancak /usr/share/vulkan/icd.d/radeon_icd*.json bulunamadı.".into(),
                                    recommended_packages: vec!["vulkan-radeon".into(), "lib32-vulkan-radeon".into()],
                                });
                            }
                            if !dri_dir.join("radeonsi_drv_video.so").exists()
                                && !dri_dir.join("libgallium_drv_video.so").exists()
                            {
                                report.driver_diagnostics.push(DriverDiagnostic {
                                    device_id: slot.clone(),
                                    device_name: human_name.clone(),
                                    severity: "info".into(),
                                    title: "AMD VA-API Video İvmesi Eksik".into(),
                                    explanation: "Tarayıcı ve medya oynatıcılarda donanımsal video çözme için radeonsi_drv_video.so önerilir.".into(),
                                    recommended_packages: vec!["libva-mesa-driver".into()],
                                });
                            }
                        } else if vendor == "0x10de" && !has_file_matching(icd_dir, "nvidia_icd") {
                            report.driver_diagnostics.push(DriverDiagnostic {
                                device_id: slot.clone(),
                                device_name: human_name.clone(),
                                severity: "warning".into(),
                                title: "NVIDIA Vulkan ICD Eksik".into(),
                                explanation: "NVIDIA GPU algılandı ancak Vulkan ICD tanımı bulunamadı.".into(),
                                recommended_packages: vec!["nvidia-utils".into(), "lib32-nvidia-utils".into()],
                            });
                        } else if vendor == "0x8086" && !has_file_matching(icd_dir, "intel_icd") {
                            report.driver_diagnostics.push(DriverDiagnostic {
                                device_id: slot.clone(),
                                device_name: human_name.clone(),
                                severity: "warning".into(),
                                title: "Intel Vulkan (ANV) Sürücüsü Eksik".into(),
                                explanation: "Intel GPU için Vulkan ICD bulunamadı.".into(),
                                recommended_packages: vec!["vulkan-intel".into(), "intel-media-driver".into()],
                            });
                        }
                    }
                }
            }

            if settings.check_hardware_peripherals {
                let fw_match = fwupd_map.iter().find(|(k, _)| {
                    k.len() >= 10
                        && !matches!(k.as_str(), "system firmware" | "uefi dbx" | "intel management engine")
                        && human_name.to_lowercase().contains(k.as_str())
                });
                if let Some((_, fwi)) = fw_match
                    && !fwi.guid.is_empty() {
                        details.push(("LVFS / fwupd GUID".into(), fwi.guid.clone()));
                    }
                report.devices.push(HardwareDeviceEntry {
                    id: format!("pci:{slot}"),
                    name: human_name,
                    connection_type: if sub_class == "0x0280" {
                        "PCIe Kablosuz (Wi-Fi)".into()
                    } else if sub_class == "0x0108" {
                        "NVMe / PCIe Depolama".into()
                    } else {
                        "PCIe / Anakart".into()
                    },
                    category: category.into(),
                    vendor_product_id: vp_clean,
                    driver,
                    firmware_version: nvme_fw_override.or_else(|| {
                        fw_match
                            .map(|(_, f)| f.version.clone())
                            .filter(|v| !v.is_empty())
                    }),
                    battery_percent: None,
                    connected: true,
                    fwupd_supported: fw_match.is_some_and(|(_, f)| f.updatable),
                    status,
                    note,
                    details,
                });
            }
        }
    }

    // 2. USB Wired Devices & 2.4GHz Wireless Receivers (`/sys/bus/usb/devices/*`)
    if let Ok(entries) = fs::read_dir("/sys/bus/usb/devices") {
        let mut usb_dirs: Vec<_> = entries.flatten().collect();
        usb_dirs.sort_by_key(|e| e.file_name());

        for entry in &usb_dirs {
            let p = entry.path();
            let fname = entry.file_name().to_string_lossy().to_string();
            if fname.contains(':') {
                continue;
            }
            let Some(vid) = read_trimmed(&p.join("idVendor")) else {
                continue;
            };
            let Some(pid) = read_trimmed(&p.join("idProduct")) else {
                continue;
            };
            if vid.eq_ignore_ascii_case("1d6b") {
                continue;
            }

            let bclass = read_trimmed(&p.join("bDeviceClass")).unwrap_or_default();
            if bclass == "09" {
                continue;
            }

            let mfg = read_trimmed(&p.join("manufacturer")).unwrap_or_default();
            let prod = read_trimmed(&p.join("product")).unwrap_or_default();
            let bcd = read_trimmed(&p.join("bcdDevice"));
            let usb_ver = read_trimmed(&p.join("version"));
            let speed = read_trimmed(&p.join("speed"));
            let max_power = read_trimmed(&p.join("bMaxPower"));
            let pwr_ctrl = read_trimmed(&p.join("power/control"));

            let disp_name = if !mfg.is_empty() && !prod.to_lowercase().starts_with(&mfg.to_lowercase()) {
                format!("{mfg} {prod}").trim().to_string()
            } else if !prod.is_empty() {
                prod.clone()
            } else {
                format!("USB Cihazı ({vid}:{pid})")
            };

            let mut iface_drivers: Vec<String> = Vec::new();
            let prefix = format!("{fname}:");
            for sub in &usb_dirs {
                let sname = sub.file_name().to_string_lossy().to_string();
                if sname.starts_with(&prefix)
                    && let Ok(link) = fs::read_link(sub.path().join("driver"))
                        && let Some(dname) = link.file_name().map(|f| f.to_string_lossy().to_string())
                            && !iface_drivers.contains(&dname) {
                                iface_drivers.push(dname);
                            }
            }

            let (conn_type, cat) = classify_usb_connection(&vid, &pid, &disp_name, &iface_drivers);
            let bat = hid_bats
                .iter()
                .find(|(m, _)| !m.is_empty() && disp_name.to_lowercase().contains(m))
                .map(|(_, b)| *b);

            let fw_match = fwupd_map
                .iter()
                .find(|(k, _)| {
                    let prod_l = prod.to_lowercase();
                    disp_name.to_lowercase().contains(k.as_str()) || (prod_l.len() >= 4 && k.contains(&prod_l))
                });

            let mut details = vec![
                ("USB Topoloji Yolu".into(), format!("/sys/bus/usb/devices/{fname}")),
                ("Donanım Kimliği (VID:PID)".into(), format!("{vid}:{pid}")),
            ];
            if let Some(sp) = speed {
                details.push(("USB Hat Hızı".into(), format_usb_speed(&sp)));
            }
            if let Some(uv) = usb_ver {
                details.push(("USB Protokol Sürümü".into(), format!("USB {uv}")));
            }
            if let Some(mp) = max_power {
                details.push(("Maksimum Hat Akımı".into(), mp));
            }
            if let Some(pc) = pwr_ctrl {
                details.push((
                    "Güç Yönetimi (Autosuspend)".into(),
                    if pc == "on" {
                        "on (Kesintisiz Tam Yoklama)".into()
                    } else {
                        format!("{pc} (Otomatik Uyku Tasarrufu)")
                    },
                ));
            }
            if let Some(ref rev) = bcd {
                details.push(("Donanım Revizyonu (bcdDevice)".into(), rev.clone()));
            }
            if !iface_drivers.is_empty() {
                details.push(("Bağlı Arayüz Modülleri".into(), iface_drivers.join(", ")));
            }

            let is_billboard_or_hid = iface_drivers.is_empty()
                && (cat == "usb_hub"
                    || disp_name.to_ascii_lowercase().contains("billboard")
                    || disp_name.to_ascii_lowercase().contains("keychron"));
            let mut status = "ok".to_string();
            let mut note = if iface_drivers.is_empty() && !is_billboard_or_hid {
                status = "missing_driver".into();
                "Hiçbir USB arayüz sürücüsü bağlanmadı!".to_string()
            } else if is_billboard_or_hid {
                "Kullanıcı alanı (libusb/HID) veya USB-C Billboard arayüzü".to_string()
            } else if let Some((_, fwi)) = fw_match {
                if !fwi.note.is_empty() {
                    fwi.note.clone()
                } else {
                    format!("Sürücü: {}", iface_drivers.join(", "))
                }
            } else {
                format!("Sürücü: {}", iface_drivers.join(", "))
            };

            if iface_drivers.is_empty() && !is_billboard_or_hid && settings.check_missing_drivers {
                report.driver_diagnostics.push(DriverDiagnostic {
                    device_id: format!("usb:{vid}:{pid}"),
                    device_name: disp_name.clone(),
                    severity: "warning".into(),
                    title: format!("Sürücüsüz USB Donanımı: {disp_name}"),
                    explanation: format!("USB cihazı ({vid}:{pid}) için çekirdek arayüz sürücüsü eşleşmedi (DKMS veya firmware paketi gerekebilir)."),
                    recommended_packages: vec!["linux-firmware".into()],
                });
            }

            if conn_type == "Kablosuz 2.4GHz Alıcı" && fw_match.is_none() {
                note = format!("{note} · Kablosuz alıcı aktif");
            }

            if settings.check_hardware_peripherals {
                report.devices.push(HardwareDeviceEntry {
                    id: format!("usb:{fname}:{vid}:{pid}"),
                    name: disp_name,
                    connection_type: conn_type.into(),
                    category: cat.into(),
                    vendor_product_id: format!("{vid}:{pid}"),
                    driver: (!iface_drivers.is_empty()).then(|| iface_drivers.join(", ")),
                    firmware_version: fw_match.map(|(_, f)| f.version.clone()).filter(|v| !v.is_empty()).or(bcd),
                    battery_percent: bat,
                    connected: true,
                    fwupd_supported: fw_match.is_some_and(|(_, f)| f.updatable),
                    status,
                    note,
                    details,
                });
            }
        }
    }

    // 3. Bluetooth Paired & Connected Peripherals (`bluetoothctl`)
    if settings.check_hardware_peripherals && Path::new("/sys/class/bluetooth").is_dir()
        && let Some(btctl) = find_in_path("bluetoothctl")
            && let Ok(devs_out) = run_cmd_timeout(&btctl, &["devices"], None, Duration::from_millis(1500)) {
                let macs: Vec<String> = String::from_utf8_lossy(&devs_out.stdout)
                    .lines()
                    .take(16)
                    .filter_map(|line| {
                        let mut parts = line.split_whitespace();
                        if parts.next() == Some("Device") {
                            parts.next().map(|m| m.to_string())
                        } else {
                            None
                        }
                    })
                    .collect();
                let entries: Vec<Option<HardwareDeviceEntry>> = std::thread::scope(|s| {
                    let handles: Vec<_> = macs
                        .iter()
                        .map(|mac| {
                            let bt = &btctl;
                            let fw = &fwupd_map;
                            s.spawn(move || {
                                let info_out = run_cmd_timeout(bt, &["info", mac], None, Duration::from_millis(1200)).ok()?;
                                let mut entry = parse_bluetoothctl_info(mac, &String::from_utf8_lossy(&info_out.stdout))?;
                                if let Some((_, fwi)) = fw.iter().find(|(k, _)| entry.name.to_lowercase().contains(k.as_str())) {
                                    entry.fwupd_supported = fwi.updatable;
                                    if !fwi.version.is_empty() {
                                        entry.firmware_version = Some(fwi.version.clone());
                                    }
                                    if !fwi.note.is_empty() {
                                        entry.note = fwi.note.clone();
                                    }
                                }
                                Some(entry)
                            })
                        })
                        .collect();
                    handles.into_iter().map(|h| h.join().ok().flatten()).collect()
                });
                for entry in entries.into_iter().flatten() {
                    report.devices.push(entry);
                }
            }

    // 4. CPU Microcode Check (`GenuineIntel` / `AuthenticAMD`, skip inside VMs/containers)
    if settings.check_missing_drivers
        && let Ok(cpuinfo) = fs::read_to_string("/proc/cpuinfo") {
            let in_vm = cpuinfo.contains("hypervisor");
            let has_ucode_sysfs = Path::new("/sys/devices/system/cpu/cpu0/microcode/version").exists();
            let boot_dir = Path::new("/boot");
            if !in_vm && boot_dir.is_dir() && !has_ucode_sysfs {
                if cpuinfo.contains("GenuineIntel") && !boot_dir.join("intel-ucode.img").exists() {
                    report.driver_diagnostics.push(DriverDiagnostic {
                        device_id: "cpu:microcode".into(),
                        device_name: "Intel İşlemci Mikro-Kodu".into(),
                        severity: "info".into(),
                        title: "Intel CPU Mikro-Kod Paketi Tespit Edilmedi".into(),
                        explanation: "Kararlılık ve güvenlik yamaları için intel-ucode paketinin kurulu olması önerilir.".into(),
                        recommended_packages: vec!["intel-ucode".into()],
                    });
                } else if cpuinfo.contains("AuthenticAMD") && !boot_dir.join("amd-ucode.img").exists() {
                    report.driver_diagnostics.push(DriverDiagnostic {
                        device_id: "cpu:microcode".into(),
                        device_name: "AMD İşlemci Mikro-Kodu".into(),
                        severity: "info".into(),
                        title: "AMD CPU Mikro-Kod Paketi Tespit Edilmedi".into(),
                        explanation: "AGESA/işlemci kararlılık yamaları için amd-ucode paketinin kurulu olması önerilir.".into(),
                        recommended_packages: vec!["amd-ucode".into()],
                    });
                }
            }
        }

    // Sort connected & problematic devices first, then GPU/Display/NVMe, then USB/BT
    let cat_rank = |cat: &str| match cat {
        "gpu" => 0,
        "display" => 1,
        "storage" => 2,
        "wireless_receiver" => 3,
        "audio" => 4,
        "input" => 5,
        "bluetooth" => 6,
        "network" => 7,
        _ => 8,
    };
    report.devices.sort_by(|a, b| {
        b.connected
            .cmp(&a.connected)
            .then_with(|| (a.status != "ok").cmp(&(b.status != "ok")).reverse())
            .then_with(|| cat_rank(&a.category).cmp(&cat_rank(&b.category)))
            .then_with(|| a.name.cmp(&b.name))
    });

    report
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classifies_wired_wireless_24g_and_bluetooth_usb_accurately() {
        assert_eq!(
            classify_usb_connection("3434", "d030", "Keychron Keychron Link", &["usbhid".into()]),
            ("Kablosuz 2.4GHz Alıcı", "wireless_receiver")
        );
        assert_eq!(
            classify_usb_connection("4c4a", "4558", "Jieli Technology KAI TITANIUM ULTRA_2.4G", &["snd-usb-audio".into()]),
            ("Kablosuz 2.4GHz Alıcı", "wireless_receiver")
        );
        assert_eq!(
            classify_usb_connection("2357", "0604", "TP-Link Bluetooth USB Adapter", &["btusb".into()]),
            ("Bluetooth Bağdaştırıcı", "bluetooth")
        );
        assert_eq!(
            classify_usb_connection("1532", "0099", "Razer Basilisk V3", &["usbhid".into()]),
            ("Kablolu USB", "input")
        );
    }

    #[test]
    fn parses_bluetoothctl_info_with_battery_and_audio_icon() {
        let sample = "\
Device AA:BB:CC:11:22:33 (public)
\tName: WH-1000XM5
\tAlias: Kulaklık
\tIcon: audio-headphones
\tPaired: yes
\tTrusted: yes
\tConnected: yes
\tUUID: Audio Sink                (0000110b-0000-1000-8000-00805f9b34fb)
\tUUID: Handsfree                 (0000111e-0000-1000-8000-00805f9b34fb)
\tBattery Percentage: 0x55 (85)
";
        let dev = parse_bluetoothctl_info("AA:BB:CC:11:22:33", sample).unwrap();
        assert_eq!(dev.name, "Kulaklık");
        assert_eq!(dev.connection_type, "Bluetooth");
        assert_eq!(dev.category, "audio");
        assert!(dev.connected);
        assert_eq!(dev.battery_percent, Some(85));
        assert!(dev.details.iter().any(|(k, v)| k == "Desteklenen Profiller" && v.contains("Audio Sink")));
    }

    #[test]
    fn pure_rust_edid_decoder_extracts_manufacturer_and_model() {
        let mut edid = [0u8; 128];
        edid[0..8].copy_from_slice(&[0x00, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x00]);
        // DEL = D(4), E(5), L(12) -> (4<<10)|(5<<5)|12 = 0x10AC
        edid[8..10].copy_from_slice(&0x10ACu16.to_be_bytes());
        edid[17] = 34; // 2024
        edid[21] = 60; // 60 cm
        edid[22] = 34; // 34 cm
        edid[54..58].copy_from_slice(&[0x00, 0x00, 0x00, 0xFC]);
        edid[59..68].copy_from_slice(b"AW2724DM\n");
        let (title, phys, yr) = decode_edid_summary(&edid).unwrap();
        assert_eq!(title, "DEL AW2724DM");
        assert!(phys.unwrap().contains("60×34 cm"));
        assert_eq!(yr.as_deref(), Some("2024"));
    }
}
