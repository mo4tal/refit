// SPDX-License-Identifier: GPL-3.0-or-later

use ratatui::layout::Rect;
use ratatui::style::Color;
use ratatui::widgets::ListState;
use refit_core::catalog::probe_all_providers;
use refit_core::checkpoint::UpdateCheckpoint;
use refit_core::cleanup::{CleanupReport, CleanupTier};
use refit_core::harmony::HarmonyStatus;
use refit_core::model::{UpdateItem, UpdateSnapshot, Urgency};
use refit_core::settings::{PostCleanupPolicy, RefitSettings};
use refit_core::storage::{notify_daemon_snapshot_updated, RefitStore};
use refit_core::util::{format_bytes, strip_ansi};
use std::collections::HashSet;
use std::sync::mpsc::Receiver;

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Category {
    All,
    Hardware,
    System,
    Applications,
    Developer,
    HarmonyAndDevices,
    AppsAndCleanup,
    ProvidersCatalog,
    Checkpoints,
}

pub const CATEGORIES: [Category; 9] = [
    Category::All,
    Category::Hardware,
    Category::System,
    Category::Applications,
    Category::Developer,
    Category::HarmonyAndDevices,
    Category::AppsAndCleanup,
    Category::ProvidersCatalog,
    Category::Checkpoints,
];

impl Category {
    pub fn label(self) -> &'static str {
        match self {
            Self::All => "Tümü",
            Self::Hardware => "Donanım",
            Self::System => "Sistem",
            Self::Applications => "Uygulama",
            Self::Developer => "Geliştirici",
            Self::HarmonyAndDevices => "Sistem Uyumu",
            Self::AppsAndCleanup => "Uygulama & Bakım",
            Self::ProvidersCatalog => "Kaynaklar",
            Self::Checkpoints => "Yedekler",
        }
    }

    pub fn matches(self, item: &UpdateItem) -> bool {
        match self {
            Self::All => true,
            Self::Hardware => matches!(item.urgency, Urgency::CriticalHardware | Urgency::CriticalKernel),
            Self::System => {
                item.category == "system"
                    && !matches!(item.urgency, Urgency::CriticalHardware | Urgency::CriticalKernel)
            }
            Self::Applications => item.category == "application",
            Self::Developer => item.category == "developer",
            Self::HarmonyAndDevices | Self::AppsAndCleanup | Self::ProvidersCatalog | Self::Checkpoints => false,
        }
    }
}

pub struct Theme {
    pub accent: Color,
    pub warning: Color,
    pub error: Color,
    pub success: Color,
    pub muted: Color,
    pub highlight_bg: Color,
}

impl Theme {
    pub fn detect() -> Self {
        if std::env::var_os("NO_COLOR").is_some() {
            Self {
                accent: Color::Reset,
                warning: Color::Reset,
                error: Color::Reset,
                success: Color::Reset,
                muted: Color::Reset,
                highlight_bg: Color::Reset,
            }
        } else {
            Self {
                accent: Color::LightMagenta,
                warning: Color::Yellow,
                error: Color::Red,
                success: Color::Green,
                muted: Color::DarkGray,
                highlight_bg: Color::Indexed(236),
            }
        }
    }
}

pub enum BgEvent {
    Chunk(String),
    Finished {
        status: String,
        updated_count: usize,
        failed_count: usize,
        self_healed: usize,
        diag_summary: Option<String>,
        fresh_snapshot: UpdateSnapshot,
        fresh_checkpoints: Vec<UpdateCheckpoint>,
    },
    Refreshed {
        fresh_snapshot: UpdateSnapshot,
        fresh_checkpoints: Vec<UpdateCheckpoint>,
    },
    Error(String),
}

pub enum CleanupPromptMode {
    PreUpdate(HashSet<String>),
    PostUpdate,
    Manual,
}

pub struct CleanupModal {
    pub mode: CleanupPromptMode,
    pub report: CleanupReport,
    pub cursor: usize,
    pub selected_cats: HashSet<String>,
}

impl CleanupModal {
    pub fn selected_orphans_for_run(&self) -> Vec<String> {
        if self.selected_cats.contains("pacman_orphans") {
            self.report
                .categories
                .iter()
                .find(|c| c.id == "pacman_orphans")
                .map(|c| c.details.clone())
                .unwrap_or_default()
        } else {
            Vec::new()
        }
    }
}

pub struct App {
    pub settings: RefitSettings,
    pub snapshot: UpdateSnapshot,
    pub checkpoints: Vec<UpdateCheckpoint>,
    pub cat_idx: usize,
    pub list_state: ListState,
    pub unchecked_ids: HashSet<String>,
    pub query: String,
    pub searching: bool,
    pub show_detail_overlay: bool,
    pub show_raw_log: bool,
    pub show_help: bool,
    pub confirm_rollback_id: Option<String>,
    pub cleanup_modal: Option<CleanupModal>,
    pub last_op_was_cleanup: bool,
    pub applying: bool,
    pub active_stage: String,
    pub spinner_tick: usize,
    pub bg_rx: Option<Receiver<BgEvent>>,
    pub status_msg: String,
    pub raw_log_buf: String,
    pub theme: Theme,
    pub last_list_area: Rect,
    pub cached_rollback: Option<(String, Vec<String>)>,
}

impl App {
    pub fn new(mut snapshot: UpdateSnapshot, checkpoints: Vec<UpdateCheckpoint>) -> Self {
        let settings = RefitSettings::load();
        if snapshot.provider_catalog.is_empty() {
            snapshot.provider_catalog = probe_all_providers(&settings);
        }
        let mut list_state = ListState::default();
        if !snapshot.items.is_empty() {
            list_state.select(Some(0));
        }
        Self {
            settings,
            snapshot,
            checkpoints,
            cat_idx: 0,
            list_state,
            unchecked_ids: HashSet::new(),
            query: String::new(),
            searching: false,
            show_detail_overlay: false,
            show_raw_log: false,
            show_help: false,
            confirm_rollback_id: None,
            cleanup_modal: None,
            last_op_was_cleanup: false,
            applying: false,
            active_stage: String::new(),
            spinner_tick: 0,
            bg_rx: None,
            status_msg: "↑/↓ Gezin · Space Seç/Aç-Kapat · u Denetle ve Güncelle · U Tekil · p Atla · 1..9 Sekme · ? Yardım · q Çık".into(),
            raw_log_buf: "[refit-tui] Canlı ham çıktı ve sistem uyumu denetimi hazır.\n".into(),
            theme: Theme::detect(),
            last_list_area: Rect::default(),
            cached_rollback: None,
        }
    }

    pub fn current_category(&self) -> Category {
        CATEGORIES[self.cat_idx]
    }

    pub fn filtered(&self) -> Vec<&UpdateItem> {
        let cat = self.current_category();
        if matches!(
            cat,
            Category::HarmonyAndDevices | Category::AppsAndCleanup | Category::ProvidersCatalog | Category::Checkpoints
        ) {
            return Vec::new();
        }
        let q = self.query.to_lowercase();
        self.snapshot
            .items
            .iter()
            .filter(|i| cat.matches(i))
            .filter(|i| {
                q.is_empty()
                    || i.display_name.to_lowercase().contains(&q)
                    || i.raw_name.to_lowercase().contains(&q)
                    || i.provider.to_lowercase().contains(&q)
            })
            .collect()
    }

    pub fn harmony_and_device_rows(&self) -> Vec<(String, String, Color)> {
        let mut out = Vec::new();
        for chk in &self.snapshot.harmony_report.checks {
            let col = match chk.status {
                HarmonyStatus::VerifiedOk => self.theme.success,
                HarmonyStatus::DriftDetected => self.theme.error,
                HarmonyStatus::Advisory => self.theme.warning,
            };
            let mut body = chk.detail.clone();
            if !chk.current_vs_expected.is_empty() {
                body.push_str(&format!("\n\nÖlçülen ↔ Beklenen:\n  {}", chk.current_vs_expected));
            }
            if !chk.inspected_paths.is_empty() {
                body.push_str(&format!("\n\nDenetlenen Konumlar:\n  {}", chk.inspected_paths.join("\n  ")));
            }
            out.push((format!("[Uyum] {}", chk.title), body, col));
        }
        for th in &self.snapshot.active_themes {
            let col = if th.update_available { self.theme.accent } else { self.theme.success };
            let mut body = format!(
                "Durum  : {}\nKaynak : {} ({})\nKonum  : {}",
                if th.is_active { "Aktif Seçili" } else { "Kurulu Paket" },
                th.owner_detail,
                th.current_version,
                th.resolved_path.as_deref().unwrap_or("—")
            );
            if let Some(ref lat) = th.latest_version {
                body.push_str(&format!("\nSon    : {lat}"));
            }
            if !th.cursor_sizes.is_empty() {
                let sz = th.cursor_sizes.iter().map(|s| format!("{s}px")).collect::<Vec<_>>().join(", ");
                body.push_str(&format!("\nBoyut  : {sz}"));
            }
            if !th.inherits.is_empty() {
                body.push_str(&format!("\nMiras  : {}", th.inherits.join(" → ")));
            }
            out.push((format!("[{}] {}", th.role_label, th.active_name), body, col));
        }
        for d in &self.snapshot.hardware_audit.driver_diagnostics {
            out.push((format!("[Sürücü] {}", d.title), d.explanation.clone(), self.theme.error));
        }
        for dev in &self.snapshot.hardware_audit.devices {
            let mut body = format!("Kimlik : {}\nDurum  : {}", dev.vendor_product_id, dev.note);
            for (k, v) in &dev.details {
                body.push_str(&format!("\n{k}: {v}"));
            }
            out.push((
                format!("[{}] {}", dev.connection_type, dev.name),
                body,
                if dev.connected { self.theme.success } else { self.theme.muted },
            ));
        }
        let q = self.query.to_lowercase();
        if !q.is_empty() {
            out.retain(|(h, b, _)| h.to_lowercase().contains(&q) || b.to_lowercase().contains(&q));
        }
        out
    }

    pub fn apps_and_cleanup_rows(&self) -> Vec<(String, String, Color)> {
        let mut out = Vec::new();
        for cat in &self.snapshot.cleanup_report.categories {
            let col = if cat.tier == CleanupTier::Safe {
                self.theme.success
            } else {
                self.theme.warning
            };
            let body = format!(
                "{}\nKazanılacak: {}\n{}\nAyrıntılar: {}",
                cat.description,
                format_bytes(cat.reclaimable_bytes),
                cat.safety_note,
                cat.details.iter().take(12).cloned().collect::<Vec<_>>().join(", ")
            );
            out.push((format!("[Temizlik] {} ({})", cat.title, format_bytes(cat.reclaimable_bytes)), body, col));
        }
        for adv in &self.snapshot.upstream_advisories {
            let col = if adv.is_prerelease { self.theme.warning } else { self.theme.accent };
            let body = format!("{}\nKaynak: {}", adv.note, adv.source_url);
            out.push((
                format!("[Upstream] {} ({} → {})", adv.app_name, adv.installed_version, adv.upstream_version),
                body,
                col,
            ));
        }
        for app in &self.snapshot.discovered_apps {
            let col = if !app.config_issues.is_empty() {
                self.theme.error
            } else {
                self.theme.muted
            };
            let mut body = format!(
                "Kimlik : {}\nKaynak : {}\nSürüm  : {}\nYol    : {}\nKanal  : {}",
                app.id,
                app.provider_label,
                app.installed_version.as_deref().unwrap_or("—"),
                app.exec_path.as_deref().unwrap_or("—"),
                app.update_channel
            );
            if !app.config_issues.is_empty() {
                body.push_str(&format!("\n\nUyarı:\n  {}", app.config_issues.join("\n  ")));
            }
            out.push((format!("[{}] {}", app.ownership.label_tr(), app.name), body, col));
        }
        let q = self.query.to_lowercase();
        if !q.is_empty() {
            out.retain(|(h, b, _)| h.to_lowercase().contains(&q) || b.to_lowercase().contains(&q));
        }
        out
    }

    pub fn filtered_checkpoints(&self) -> Vec<&UpdateCheckpoint> {
        let q = self.query.to_lowercase();
        self.checkpoints
            .iter()
            .filter(|cp| {
                q.is_empty()
                    || cp.checkpoint_id.to_lowercase().contains(&q)
                    || cp.distro_id.to_lowercase().contains(&q)
                    || cp.mode.to_lowercase().contains(&q)
            })
            .collect()
    }

    pub fn current_list_len(&self) -> usize {
        match self.current_category() {
            Category::Checkpoints => self.filtered_checkpoints().len(),
            Category::ProvidersCatalog => self.sorted_providers().len(),
            Category::HarmonyAndDevices => self.harmony_and_device_rows().len(),
            Category::AppsAndCleanup => self.apps_and_cleanup_rows().len(),
            _ => self.filtered().len(),
        }
    }

    pub fn selected_item(&self) -> Option<&UpdateItem> {
        let list = self.filtered();
        let idx = self.list_state.selected()?;
        list.get(idx).copied()
    }

    pub fn selected_checkpoint(&self) -> Option<&UpdateCheckpoint> {
        if self.current_category() != Category::Checkpoints {
            return None;
        }
        let idx = self.list_state.selected()?;
        self.filtered_checkpoints().get(idx).copied()
    }

    pub fn sorted_providers(&self) -> Vec<&refit_core::catalog::ProviderStatus> {
        let q = self.query.to_lowercase();
        let mut list: Vec<_> = self
            .snapshot
            .provider_catalog
            .iter()
            .filter(|p| {
                q.is_empty()
                    || p.name.to_lowercase().contains(&q)
                    || p.id.to_lowercase().contains(&q)
                    || p.description.to_lowercase().contains(&q)
            })
            .collect();
        list.sort_by_key(|p| (!p.detected, !p.enabled, p.name.as_str()));
        list
    }

    pub fn toggle_pin_selected(&mut self) {
        let Some(item) = self.selected_item() else {
            return;
        };
        let id = item.id.clone();
        let disp = item.display_name.clone();
        let pinned = if self.settings.pinned_package_ids.remove(&id) {
            false
        } else {
            self.settings.pinned_package_ids.insert(id.clone());
            true
        };
        let _ = self.settings.save();
        if let Some(it) = self.snapshot.items.iter_mut().find(|x| x.id == id) {
            it.held = pinned;
        }
        if let Ok(store) = RefitStore::open(&RefitStore::default_db_path()) {
            let _ = store.save_snapshot(&self.snapshot);
            notify_daemon_snapshot_updated();
        }
        self.status_msg = format!(
            "{disp}: {}",
            if pinned { "Sabitlendi (atlanan)" } else { "Sabitleme kaldırıldı" }
        );
    }

    pub fn toggle_selected(&mut self) {
        if self.current_category() == Category::ProvidersCatalog {
            if let Some(idx) = self.list_state.selected() {
                let target = self
                    .sorted_providers()
                    .get(idx)
                    .map(|p| (p.id.clone(), p.name.clone(), p.detected, p.enabled));
                if let Some((pid, pname, detected, enabled)) = target {
                    if !detected {
                        self.status_msg = format!("{pname} bu sistemde kurulu değil — kurulunca otomatik algılanır.");
                        return;
                    }
                    let next = !enabled;
                    self.settings.set_provider_enabled(&pid, next);
                    let _ = self.settings.save();
                    self.snapshot.provider_catalog = probe_all_providers(&self.settings);
                    self.status_msg = format!(
                        "{pname}: {} (yeniden taramak için r tuşuna basın)",
                        if next { "Etkinleştirildi" } else { "Duraklatıldı" }
                    );
                }
            }
            return;
        }

        if let Some(item) = self.selected_item() {
            if !item.selectable {
                self.status_msg = "Güvenlik kilidi: Sistem paketleri yarım güncellemeden kaçınmak için toplu (u) güncellenir.".into();
                return;
            }
            let id = item.id.clone();
            if self.unchecked_ids.contains(&id) {
                self.unchecked_ids.remove(&id);
            } else {
                self.unchecked_ids.insert(id);
            }
        }
    }

    pub fn clamp_selection(&mut self) {
        let len = self.current_list_len();
        if len == 0 {
            self.list_state.select(None);
        } else {
            let cur = self.list_state.selected().unwrap_or(0);
            self.list_state.select(Some(cur.min(len - 1)));
        }
    }

    pub fn move_sel(&mut self, delta: isize) {
        let len = self.current_list_len();
        if len == 0 {
            self.list_state.select(None);
            return;
        }
        let cur = self.list_state.selected().unwrap_or(0) as isize;
        let next = (cur + delta).clamp(0, (len - 1) as isize) as usize;
        self.list_state.select(Some(next));
    }

    pub fn append_chunk(&mut self, chunk: &str) {
        let clean = strip_ansi(chunk);
        for line in clean.lines() {
            let t = line.trim();
            if t.starts_with("=== [") || t.starts_with("[öz-iyileştirme") || t.starts_with("[tanı") {
                self.active_stage = t.trim_matches('=').trim().to_string();
            }
        }
        self.raw_log_buf.push_str(&clean);
        if self.raw_log_buf.len() > 96 * 1024 {
            let mut drain_to = self.raw_log_buf.len() - 64 * 1024;
            while drain_to < self.raw_log_buf.len() && !self.raw_log_buf.is_char_boundary(drain_to) {
                drain_to += 1;
            }
            if let Some(nl) = self.raw_log_buf[drain_to..].find('\n') {
                self.raw_log_buf.drain(..drain_to + nl + 1);
            } else {
                self.raw_log_buf.drain(..drain_to);
            }
        }
    }

    pub fn poll_bg(&mut self) {
        let Some(rx) = self.bg_rx.take() else {
            return;
        };
        self.spinner_tick = self.spinner_tick.wrapping_add(1);
        let mut finished = false;
        loop {
            match rx.try_recv() {
                Ok(ev) => match ev {
                    BgEvent::Chunk(c) => self.append_chunk(&c),
                    BgEvent::Finished {
                        status,
                        updated_count,
                        failed_count,
                        self_healed,
                        diag_summary,
                        fresh_snapshot,
                        fresh_checkpoints,
                    } => {
                        self.applying = false;
                        self.active_stage.clear();
                        self.snapshot = fresh_snapshot;
                        self.checkpoints = fresh_checkpoints;
                        self.cached_rollback = None;
                        self.clamp_selection();
                        let heal_note = if self_healed > 0 {
                            format!(" ({self_healed} otomatik onarım)")
                        } else {
                            String::new()
                        };
                        self.status_msg = match status.as_str() {
                            "already_up_to_date" => {
                                "Sistem zaten güncel — son denetimde bekleyen güncelleme kalmadı (l ile listeye dön)".into()
                            }
                            "success" => format!(
                                "Başarıyla tamamlandı: {updated_count} güncellendi{heal_note} · {} bekleyen (l ile listeye dön)",
                                self.snapshot.items.len()
                            ),
                            "partial" => {
                                let diag = diag_summary.as_deref().unwrap_or("bazı adımlar uyarı/hata verdi");
                                format!(
                                    "Kısmi tamamlandı: {updated_count} güncellendi, {failed_count} başarısız{heal_note} ({diag}) · l ile çıktıya bak"
                                )
                            }
                            "blocked_lock" => {
                                "Engellendi: Başka bir paket yöneticisi çalışıyor (l ile çıktıya bak)".into()
                            }
                            "cancelled" => "İşlem kullanıcı tarafından iptal edildi (l ile listeye dön)".into(),
                            _ => {
                                let diag = diag_summary.as_deref().unwrap_or("tanı için ham çıktıyı inceleyin");
                                format!("Başarısız: {diag} · {} bekleyen (l ile çıktıya bak)", self.snapshot.items.len())
                            }
                        };
                        let was_cleanup = self.last_op_was_cleanup;
                        self.last_op_was_cleanup = false;
                        let allow_post_cleanup = !was_cleanup
                            && (status == "success" || (status == "partial" && updated_count > 0));
                        if allow_post_cleanup {
                            let ask_post = matches!(
                                self.settings.post_update_cleanup_policy,
                                PostCleanupPolicy::AskWhenAvailable | PostCleanupPolicy::AlwaysAsk
                            ) && (!self.snapshot.cleanup_report.categories.is_empty()
                                || self.settings.post_update_cleanup_policy == PostCleanupPolicy::AlwaysAsk);
                            if ask_post {
                                let selected_cats: HashSet<String> = self
                                    .snapshot
                                    .cleanup_report
                                    .categories
                                    .iter()
                                    .filter(|c| c.default_selected)
                                    .map(|c| c.id.clone())
                                    .collect();
                                self.cleanup_modal = Some(CleanupModal {
                                    mode: CleanupPromptMode::PostUpdate,
                                    report: self.snapshot.cleanup_report.clone(),
                                    cursor: 0,
                                    selected_cats,
                                });
                            }
                        }
                        finished = true;
                    }
                    BgEvent::Refreshed {
                        fresh_snapshot,
                        fresh_checkpoints,
                    } => {
                        self.applying = false;
                        self.active_stage.clear();
                        self.status_msg = format!(
                            "{} güncelleme · {} aktif sağlayıcı ({} ms)",
                            fresh_snapshot.items.len(),
                            fresh_snapshot.detected_providers.len(),
                            fresh_snapshot.scan_duration_ms
                        );
                        self.snapshot = fresh_snapshot;
                        self.checkpoints = fresh_checkpoints;
                        self.cached_rollback = None;
                        self.clamp_selection();
                        finished = true;
                    }
                    BgEvent::Error(e) => {
                        self.applying = false;
                        self.active_stage.clear();
                        self.status_msg = format!("İşlem hatası: {e}");
                        finished = true;
                    }
                },
                Err(std::sync::mpsc::TryRecvError::Empty) => break,
                Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                    self.applying = false;
                    self.active_stage.clear();
                    self.status_msg = "Arka plan işlemi beklenmedik şekilde sonlandı".into();
                    finished = true;
                    break;
                }
            }
        }
        if !finished {
            self.bg_rx = Some(rx);
        }
    }
}
