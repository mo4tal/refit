// SPDX-License-Identifier: GPL-3.0-or-later
// Canonical data model shared across GNOME Shell extension (D-Bus), GUI, TUI, and storage.

use crate::catalog::ProviderStatus;
use crate::cleanup::CleanupReport;
use crate::diagnostics::DiagnosticFinding;
use crate::discovery::{DiscoveredApp, UpstreamAdvisory};
use crate::hardware::HardwareAuditReport;
use crate::harmony::HarmonyReport;
use crate::themes::ActiveThemeStatus;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Urgency {
    CriticalHardware,
    CriticalKernel,
    SecurityHigh,
    Standard,
}

impl Urgency {
    pub fn rank(self) -> u8 {
        match self {
            Self::CriticalHardware => 0,
            Self::CriticalKernel => 1,
            Self::SecurityHigh => 2,
            Self::Standard => 3,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum VersionBump {
    Major,
    Minor,
    Patch,
    Rebuild,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionDiff {
    pub bump: VersionBump,
    #[serde(rename = "commonPrefix")]
    pub common_prefix: String,
    #[serde(rename = "oldDiff")]
    pub old_diff: String,
    #[serde(rename = "newDiff")]
    pub new_diff: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateItem {
    pub id: String,
    pub provider: String,
    pub category: String,
    #[serde(rename = "subGroup", skip_serializing_if = "Option::is_none")]
    pub sub_group: Option<String>,
    #[serde(rename = "rawName")]
    pub raw_name: String,
    #[serde(rename = "displayName")]
    pub display_name: String,
    #[serde(rename = "nameSource")]
    pub name_source: String,
    pub summary: String,
    #[serde(rename = "iconName")]
    pub icon_name: String,
    #[serde(rename = "currentVersion")]
    pub current_version: String,
    #[serde(rename = "newVersion")]
    pub new_version: String,
    #[serde(rename = "versionBump")]
    pub version_bump: VersionBump,
    #[serde(rename = "versionDiff")]
    pub version_diff: VersionDiff,
    #[serde(rename = "downloadBytes")]
    pub download_bytes: u64,
    #[serde(rename = "installedDeltaBytes")]
    pub installed_delta_bytes: i64,
    pub urgency: Urgency,
    #[serde(rename = "requiresReboot")]
    pub requires_reboot: bool,
    pub selectable: bool,
    pub held: bool,
    #[serde(default)]
    pub advisories: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PreflightReport {
    pub ok: bool,
    pub root_free_bytes: u64,
    #[serde(default)]
    pub root_total_bytes: u64,
    pub boot_free_bytes: Option<u64>,
    #[serde(default)]
    pub boot_total_bytes: Option<u64>,
    pub low_battery_warning: bool,
    pub active_locks: Vec<String>,
    pub snapshot_tool: Option<String>,
    pub reboot_required: bool,
    pub pending_config_files: Vec<String>,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UpdateSnapshot {
    pub generated_at_epoch: u64,
    pub scan_duration_ms: u64,
    pub detected_providers: Vec<String>,
    pub items: Vec<UpdateItem>,
    pub errors: Vec<String>,
    pub reboot_required: bool,
    pub preflight: PreflightReport,
    #[serde(default)]
    pub provider_catalog: Vec<ProviderStatus>,
    #[serde(default)]
    pub active_themes: Vec<ActiveThemeStatus>,
    #[serde(default)]
    pub hardware_audit: HardwareAuditReport,
    #[serde(default)]
    pub harmony_report: HarmonyReport,
    #[serde(default)]
    pub discovered_apps: Vec<DiscoveredApp>,
    #[serde(default)]
    pub upstream_advisories: Vec<UpstreamAdvisory>,
    #[serde(default)]
    pub cleanup_report: CleanupReport,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RunManifest {
    pub run_id: String,
    pub mode: String,
    pub started_at_epoch: u64,
    pub finished_at_epoch: u64,
    pub status: String,
    pub updated_count: usize,
    #[serde(default)]
    pub failed_count: usize,
    #[serde(default)]
    pub skipped_count: usize,
    #[serde(default)]
    pub failed_providers: Vec<String>,
    pub reboot_required: bool,
    pub providers: Vec<String>,
    pub log_bytes: u64,
    pub truncated: bool,
    #[serde(default)]
    pub checkpoint_id: Option<String>,
    #[serde(default)]
    pub diagnostics: Vec<DiagnosticFinding>,
    #[serde(default)]
    pub self_healed_count: usize,
    #[serde(default)]
    pub boot_health_warning: Option<String>,
    #[serde(default)]
    pub pending_config_files: Vec<String>,
}
