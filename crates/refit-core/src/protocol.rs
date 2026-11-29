// SPDX-License-Identifier: GPL-3.0-or-later
// Narrow, allowlisted JSON-line protocol between `refitd` (user) and `refit-helper` (root).

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SystemAction {
    PacmanSyu,
    Dnf5Upgrade,
    Dnf4Upgrade,
    AptDistUpgrade,
    ZypperDup,
    XbpsUpgrade,
    ApkUpgrade,
    RpmOstreeUpgrade,
    BootcUpgrade,
    FwupdUpdate,
}

impl SystemAction {
    /// Returns the fixed, unmodifiable binary and argv for this allowlisted action.
    /// Free-form shell or arbitrary flags are impossible by construction.
    pub fn fixed_argv(self) -> &'static [&'static str] {
        match self {
            Self::PacmanSyu => &["/usr/bin/pacman", "-Syu", "--noconfirm"],
            Self::Dnf5Upgrade => &["/usr/bin/dnf5", "upgrade", "-y"],
            Self::Dnf4Upgrade => &["/usr/bin/dnf", "upgrade", "-y"],
            Self::AptDistUpgrade => &["/usr/bin/apt-get", "dist-upgrade", "-y"],
            Self::ZypperDup => &["/usr/bin/zypper", "--non-interactive", "dup"],
            Self::XbpsUpgrade => &["/usr/bin/xbps-install", "-Suy"],
            Self::ApkUpgrade => &["/sbin/apk", "upgrade"],
            Self::RpmOstreeUpgrade => &["/usr/bin/rpm-ostree", "upgrade"],
            Self::BootcUpgrade => &["/usr/bin/bootc", "upgrade"],
            Self::FwupdUpdate => &["/usr/bin/fwupdmgr", "update", "-y"],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "cmd", rename_all = "snake_case")]
pub enum BrokerRequest {
    Ping,
    Preflight,
    Apply { action: SystemAction },
    Close,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum BrokerResponse {
    Pong { uid: u32, pid: u32 },
    PreflightOk { locks: Vec<String> },
    Chunk { stream: String, data: String },
    Done { exit_code: i32 },
    Error { message: String },
    Closed,
}
