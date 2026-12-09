// SPDX-License-Identifier: GPL-3.0-or-later
use crate::helpers::Category;
use refit_core::assets::CustomAssetSpec;
use refit_core::checkpoint::UpdateCheckpoint;
use refit_core::model::{RunManifest, UpdateItem, UpdateSnapshot};
use refit_core::settings::RefitSettings;
use std::collections::HashSet;

#[allow(clippy::large_enum_variant)]
pub enum StreamMsg {
    Chunk(String),
    Done {
        status: String,
        updated_count: usize,
        failed_count: usize,
        self_healed: usize,
        diag_summary: Option<String>,
        post_snapshot: Option<UpdateSnapshot>,
    },
    Error(String),
}

pub struct UiState {
    pub settings: RefitSettings,
    pub snapshot: UpdateSnapshot,
    pub category: Category,
    pub query: String,
    pub selected_id: Option<String>,
    pub detail_hidden_by_user: bool,
    pub unchecked_ids: HashSet<String>,
    pub assets: Vec<CustomAssetSpec>,
    pub scanning: bool,
    pub scan_gen: u64,
    pub applying: bool,
    pub last_op_was_cleanup: bool,
    pub last_run_banner: Option<String>,
    pub cached_reboot_reason: String,
    pub cached_checkpoints: Vec<UpdateCheckpoint>,
    pub cached_runs: Vec<RunManifest>,
}

#[derive(Clone)]
pub enum CleanupDialogMode {
    PreUpdate(Vec<UpdateItem>),
    PostUpdate,
    Manual,
}
