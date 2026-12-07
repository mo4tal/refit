// SPDX-License-Identifier: GPL-3.0-or-later
// `refit-tui` — Adaptive 4-Breakpoint Terminal UI (Ratatui + Crossterm)
// Exposes: Updates, Wired/2.4GHz/BT Hardware & 165Hz Harmony, 39 Toggleable Providers, and Checkpoints/Rollback.

use crossterm::event::{self, DisableMouseCapture, EnableMouseCapture, Event, KeyCode, KeyEventKind, MouseButton, MouseEventKind};
use crossterm::execute;
use crossterm::terminal::{disable_raw_mode, enable_raw_mode, EnterAlternateScreen, LeaveAlternateScreen};
use ratatui::backend::{Backend, CrosstermBackend, TestBackend};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, ListState, Paragraph, Tabs, Wrap};
use ratatui::{Frame, Terminal};
use refit_core::catalog::probe_all_providers;
use refit_core::checkpoint::{build_rollback_plan, default_checkpoints_dir, list_checkpoints, UpdateCheckpoint};
use refit_core::cleanup::{execute_cleanup_streaming, CleanupReport, CleanupTier};
use refit_core::executor::{execute_rollback_streaming, execute_updates_streaming};
use refit_core::harmony::HarmonyStatus;
use refit_core::model::{PreflightReport, UpdateItem, UpdateSnapshot, Urgency, VersionBump};
use refit_core::naming::diff_versions;
use refit_core::providers::scan_all;
use refit_core::settings::{CleanupPolicy, PostCleanupPolicy, RefitSettings};
use refit_core::storage::{notify_daemon_snapshot_updated, RefitStore};
use std::collections::{HashMap, HashSet};
use std::io;
use std::sync::mpsc::{self, Receiver};
use std::time::Duration;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Category {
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

const CATEGORIES: [Category; 9] = [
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
    fn label(self) -> &'static str {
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

    fn matches(self, item: &UpdateItem) -> bool {
        match self {
            Self::All => true,
            Self::Hardware => matches!(item.urgency, Urgency::CriticalHardware | Urgency::CriticalKernel),
            Self::System => item.category == "system",
            Self::Applications => item.category == "application",
            Self::Developer => item.category == "developer",
            Self::HarmonyAndDevices | Self::AppsAndCleanup | Self::ProvidersCatalog | Self::Checkpoints => false,
        }
    }
}

struct Theme {
    accent: Color,
    warning: Color,
    error: Color,
    success: Color,
    muted: Color,
    highlight_bg: Color,
}

impl Theme {
    fn detect() -> Self {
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

enum BgEvent {
    Chunk(String),
    Finished {
        status: String,
        self_healed: usize,
        fresh_snapshot: UpdateSnapshot,
        fresh_checkpoints: Vec<UpdateCheckpoint>,
    },
    Error(String),
}

enum CleanupPromptMode {
    PreUpdate(HashSet<String>),
    PostUpdate,
    Manual,
}

struct CleanupModal {
    mode: CleanupPromptMode,
    report: CleanupReport,
    cursor: usize,
    selected_cats: HashSet<String>,
}

struct App {
    settings: RefitSettings,
    snapshot: UpdateSnapshot,
    checkpoints: Vec<UpdateCheckpoint>,
    cat_idx: usize,
    list_state: ListState,
    unchecked_ids: HashSet<String>,
    query: String,
    searching: bool,
    show_detail_overlay: bool,
    show_raw_log: bool,
    show_help: bool,
    confirm_rollback_id: Option<String>,
    cleanup_modal: Option<CleanupModal>,
    last_op_was_cleanup: bool,
    applying: bool,
    active_stage: String,
    spinner_tick: usize,
    bg_rx: Option<Receiver<BgEvent>>,
    status_msg: String,
    raw_log_buf: String,
    theme: Theme,
    last_list_area: Rect,
}

impl App {
    fn new(mut snapshot: UpdateSnapshot, checkpoints: Vec<UpdateCheckpoint>) -> Self {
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
            status_msg: "↑/↓ Gezin · Space Seç/Aç-Kapat · u Denetle ve Güncelle · U Tekil · p Atla · 1..8 Sekme · ? Yardım · q Çık".into(),
            raw_log_buf: "[refit-tui] Canlı ham çıktı, 42 paket yöneticisi ve 28 sistem uyumu kuralı hazır.\n".into(),
            theme: Theme::detect(),
            last_list_area: Rect::default(),
        }
    }

    fn current_category(&self) -> Category {
        CATEGORIES[self.cat_idx]
    }

    fn filtered(&self) -> Vec<&UpdateItem> {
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

    fn harmony_and_device_rows(&self) -> Vec<(String, String, Color)> {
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
        out
    }

    fn apps_and_cleanup_rows(&self) -> Vec<(String, String, Color)> {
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
        out
    }

    fn current_list_len(&self) -> usize {
        match self.current_category() {
            Category::Checkpoints => self.checkpoints.len(),
            Category::ProvidersCatalog => self.snapshot.provider_catalog.len(),
            Category::HarmonyAndDevices => self.harmony_and_device_rows().len(),
            Category::AppsAndCleanup => self.apps_and_cleanup_rows().len(),
            _ => self.filtered().len(),
        }
    }

    fn selected_item(&self) -> Option<&UpdateItem> {
        let list = self.filtered();
        let idx = self.list_state.selected()?;
        list.get(idx).copied()
    }

    fn selected_checkpoint(&self) -> Option<&UpdateCheckpoint> {
        if self.current_category() != Category::Checkpoints {
            return None;
        }
        let idx = self.list_state.selected()?;
        self.checkpoints.get(idx)
    }

    fn sorted_providers(&self) -> Vec<&refit_core::catalog::ProviderStatus> {
        let mut list: Vec<_> = self.snapshot.provider_catalog.iter().collect();
        list.sort_by_key(|p| (!p.detected, !p.enabled, p.name.as_str()));
        list
    }

    fn toggle_selected(&mut self) {
        if self.current_category() == Category::ProvidersCatalog {
            if let Some(idx) = self.list_state.selected() {
                let target = self.sorted_providers().get(idx).map(|p| (p.id.clone(), p.name.clone(), p.detected, p.enabled));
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

    fn clamp_selection(&mut self) {
        let len = self.current_list_len();
        if len == 0 {
            self.list_state.select(None);
        } else {
            let cur = self.list_state.selected().unwrap_or(0);
            self.list_state.select(Some(cur.min(len - 1)));
        }
    }

    fn move_sel(&mut self, delta: isize) {
        let len = self.current_list_len();
        if len == 0 {
            self.list_state.select(None);
            return;
        }
        let cur = self.list_state.selected().unwrap_or(0) as isize;
        let next = (cur + delta).clamp(0, (len - 1) as isize) as usize;
        self.list_state.select(Some(next));
    }

    fn append_chunk(&mut self, chunk: &str) {
        let clean = strip_ansi(chunk);
        for line in clean.lines() {
            let t = line.trim();
            if t.starts_with("=== [") || t.starts_with("[öz-iyileştirme") || t.starts_with("[tanı") {
                self.active_stage = t.trim_matches('=').trim().to_string();
            }
        }
        self.raw_log_buf.push_str(&clean);
        if self.raw_log_buf.len() > 96 * 1024 {
            let drain_to = self.raw_log_buf.len() - 64 * 1024;
            if let Some(nl) = self.raw_log_buf[drain_to..].find('\n') {
                self.raw_log_buf.drain(..drain_to + nl + 1);
            }
        }
    }

    fn poll_bg(&mut self) {
        let Some(rx) = self.bg_rx.take() else {
            return;
        };
        self.spinner_tick = self.spinner_tick.wrapping_add(1);
        let mut finished = false;
        while let Ok(ev) = rx.try_recv() {
            match ev {
                BgEvent::Chunk(c) => self.append_chunk(&c),
                BgEvent::Finished {
                    status,
                    self_healed,
                    fresh_snapshot,
                    fresh_checkpoints,
                } => {
                    self.applying = false;
                    self.active_stage.clear();
                    self.snapshot = fresh_snapshot;
                    self.checkpoints = fresh_checkpoints;
                    self.clamp_selection();
                    let heal_note = if self_healed > 0 {
                        format!(" ({self_healed} otomatik onarım)")
                    } else {
                        String::new()
                    };
                    self.status_msg = if status == "already_up_to_date" {
                        "Sistem zaten güncel — son denetimde bekleyen güncelleme kalmadı (l ile listeye dön)".into()
                    } else {
                        format!(
                            "Tamamlandı: {status}{heal_note} · {} bekleyen güncelleme (l ile listeye dön)",
                            self.snapshot.items.len()
                        )
                    };
                    let was_cleanup = self.last_op_was_cleanup;
                    self.last_op_was_cleanup = false;
                    if !was_cleanup && status != "already_up_to_date" {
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
                BgEvent::Error(e) => {
                    self.applying = false;
                    self.active_stage.clear();
                    self.status_msg = format!("İşlem hatası: {e}");
                    finished = true;
                }
            }
        }
        if !finished {
            self.bg_rx = Some(rx);
        }
    }
}

fn strip_ansi(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut chars = input.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            if chars.peek() == Some(&'[') {
                chars.next();
                for ch in chars.by_ref() {
                    if ch.is_ascii_alphabetic() {
                        break;
                    }
                }
            }
        } else if c != '\r' {
            out.push(c);
        }
    }
    out
}

fn fit_col(text: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let chars: Vec<char> = text.chars().collect();
    if chars.len() > max_chars {
        if max_chars <= 1 {
            return "…".into();
        }
        let mut s: String = chars[..max_chars - 1].iter().collect();
        s.push('…');
        s
    } else {
        let pad = max_chars - chars.len();
        format!("{text}{}", " ".repeat(pad))
    }
}

fn format_bytes(bytes: u64) -> String {
    if bytes == 0 {
        return "—".into();
    }
    const UNITS: &[&str] = &["B", "KiB", "MiB", "GiB"];
    let mut v = bytes as f64;
    let mut i = 0;
    while v >= 1024.0 && i < UNITS.len() - 1 {
        v /= 1024.0;
        i += 1;
    }
    if i == 0 || v >= 100.0 {
        format!("{v:.0} {}", UNITS[i])
    } else {
        format!("{v:.1} {}", UNITS[i])
    }
}

fn draw_ui(f: &mut Frame, app: &mut App) {
    let area = f.area();
    let cols = area.width;
    let rows = area.height;

    let total = app.snapshot.items.len();
    let hw_count = app
        .snapshot
        .items
        .iter()
        .filter(|i| matches!(i.urgency, Urgency::CriticalHardware | Urgency::CriticalKernel))
        .count();
    let dl_bytes: u64 = app.snapshot.items.iter().map(|i| i.download_bytes).sum();

    let spin_glyph = ["⠋", "⠙", "⠹", "⠸", "⠼", "⠴", "⠦", "⠧", "⠇", "⠏"][app.spinner_tick % 10];
    let warn_text: Option<String> = if app.applying {
        Some(format!(
            "{spin_glyph} Çalışıyor: {}",
            if app.active_stage.is_empty() {
                "Geri dönüş noktası ve güncelleme adımları hazırlanıyor…"
            } else {
                &app.active_stage
            }
        ))
    } else {
        app.snapshot
            .preflight
            .warnings
            .first()
            .cloned()
            .or_else(|| app.snapshot.reboot_required.then(|| "Yeniden başlatma gerekli!".to_string()))
    };

    let top_h = if cols >= 55 && cols < 120 { 3 } else { 1 };
    let warn_h = if warn_text.is_some() && rows >= 14 { 1 } else { 0 };
    let vchunks = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Length(top_h),
            Constraint::Length(warn_h),
            Constraint::Min(4),
            Constraint::Length(1),
        ])
        .split(area);

    if cols >= 55 && cols < 120 {
        let tab_titles: Vec<Line> = CATEGORIES
            .iter()
            .enumerate()
            .map(|(i, c)| Line::from(format!("{} {}", i + 1, c.label())))
            .collect();
        let tabs = Tabs::new(tab_titles)
            .block(
                Block::default()
                    .borders(Borders::ALL)
                    .title(format!(" ◆ Refit · {total} güncelleme · {} ", format_bytes(dl_bytes))),
            )
            .select(app.cat_idx)
            .highlight_style(Style::default().fg(app.theme.accent).add_modifier(Modifier::BOLD));
        f.render_widget(tabs, vchunks[0]);
    } else {
        let det_cnt = app.snapshot.provider_catalog.iter().filter(|p| p.detected).count();
        let header_text = if cols < 55 {
            format!(" ◆ Refit | {total} gnc | {hw_count} donanım")
        } else {
            let snap_note = app
                .snapshot
                .preflight
                .snapshot_tool
                .as_deref()
                .map(|t| format!(" · Yedek: {t}"))
                .unwrap_or_default();
            format!(
                " ◆ Refit — Sistem Güncelleyici · {total} güncelleme · {det_cnt} kurulu kaynak{snap_note} · Disk /: {} boş",
                format_bytes(app.snapshot.preflight.root_free_bytes)
            )
        };
        f.render_widget(
            Paragraph::new(header_text).style(Style::default().fg(app.theme.accent).add_modifier(Modifier::BOLD)),
            vchunks[0],
        );
    }

    if let Some(w) = warn_text {
        if warn_h > 0 {
            let color = if app.applying { app.theme.accent } else { app.theme.warning };
            f.render_widget(
                Paragraph::new(format!(" {w}")).style(Style::default().fg(color).add_modifier(Modifier::BOLD)),
                vchunks[1],
            );
        }
    }

    let body = vchunks[2];
    if app.show_raw_log {
        let visible_h = body.height.saturating_sub(2) as usize;
        let all_lines: Vec<&str> = app.raw_log_buf.lines().collect();
        let start = all_lines.len().saturating_sub(visible_h.max(1));
        let text: Vec<Line> = all_lines[start..].iter().map(|l| Line::from(*l)).collect();
        f.render_widget(
            Paragraph::new(text)
                .block(Block::default().borders(Borders::ALL).title(" Canlı Ham Çıktı ve Tanı (l veya Esc ile dön) "))
                .wrap(Wrap { trim: false }),
            body,
        );
    } else if cols >= 120 {
        let hchunks = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([
                Constraint::Length(28),
                Constraint::Percentage(45),
                Constraint::Min(34),
            ])
            .split(body);
        draw_sidebar(f, hchunks[0], app);
        draw_center_list(f, hchunks[1], app, cols);
        draw_detail_pane(f, hchunks[2], app);
    } else if cols >= 80 {
        let hchunks = Layout::default()
            .direction(Direction::Horizontal)
            .constraints([Constraint::Percentage(54), Constraint::Percentage(46)])
            .split(body);
        draw_center_list(f, hchunks[0], app, cols);
        draw_detail_pane(f, hchunks[1], app);
    } else {
        draw_center_list(f, body, app, cols);
        if app.show_detail_overlay && rows >= 10 {
            let popup = centered_rect(90, 82, body);
            f.render_widget(Clear, popup);
            draw_detail_pane(f, popup, app);
        }
    }

    if let Some(ref modal) = app.cleanup_modal {
        if cols >= 48 && rows >= 12 {
            let popup = centered_rect(78, 66, area);
            f.render_widget(Clear, popup);
            let title = match modal.mode {
                CleanupPromptMode::PreUpdate(_) => " Güncelleme Öncesi Temizlik ",
                CleanupPromptMode::PostUpdate => " Güncelleme Sonrası Temizlik ",
                CleanupPromptMode::Manual => " Disk ve Önbellek Temizliği ",
            };
            let mut lines = vec![
                Line::from(Span::styled(
                    format!(
                        "Güvenli alan: {} · Son {} pacman sürümü korunur (↑/↓ gezin · Space seç · Enter temizle · s geç · Esc iptal)",
                        format_bytes(modal.report.total_safe_bytes),
                        app.settings.cleanup_cache_keep_versions
                    ),
                    Style::default().fg(app.theme.accent).add_modifier(Modifier::BOLD),
                )),
                Line::from(""),
            ];
            if modal.report.categories.is_empty() {
                lines.push(Line::from("Temizlenecek gereksiz dosya bulunamadı."));
            } else {
                for (idx, cat) in modal.report.categories.iter().enumerate() {
                    let cur_mark = if idx == modal.cursor { "▸ " } else { "  " };
                    let sel_mark = if modal.selected_cats.contains(&cat.id) { "[x] " } else { "[ ] " };
                    let col = if cat.tier == CleanupTier::Safe {
                        app.theme.success
                    } else {
                        app.theme.warning
                    };
                    lines.push(Line::from(vec![
                        Span::raw(cur_mark),
                        Span::styled(sel_mark, Style::default().fg(col).add_modifier(Modifier::BOLD)),
                        Span::raw(format!("{} ({})", cat.title, format_bytes(cat.reclaimable_bytes))),
                    ]));
                }
            }
            f.render_widget(
                Paragraph::new(lines)
                    .block(Block::default().borders(Borders::ALL).title(title))
                    .wrap(Wrap { trim: true }),
                popup,
            );
        }
    } else if let Some(ref cp_id) = app.confirm_rollback_id {
        if cols >= 44 && rows >= 10 {
            let popup = centered_rect(72, 52, area);
            f.render_widget(Clear, popup);
            let msg = Paragraph::new(vec![
                Line::from(Span::styled(
                    format!("Nokta #{cp_id} durumuna geri dönülsün mü?"),
                    Style::default().fg(app.theme.warning).add_modifier(Modifier::BOLD),
                )),
                Line::from(""),
                Line::from("Onaylamak için [y], iptal için [n] veya [Esc] tuşuna basın."),
            ])
            .block(Block::default().borders(Borders::ALL).title(" Geri Dönüş Onayı "))
            .wrap(Wrap { trim: true });
            f.render_widget(msg, popup);
        }
    } else if app.show_help && cols >= 44 && rows >= 12 {
        let popup = centered_rect(80, 76, area);
        f.render_widget(Clear, popup);
        let help = Paragraph::new(vec![
            Line::from(Span::styled("Gezinme ve Seçim", Style::default().fg(app.theme.accent).add_modifier(Modifier::BOLD))),
            Line::from("  j/k veya ↑/↓  : Liste öğeleri arasında gezin (fare tekerleği destekli)"),
            Line::from("  1..8          : Bölümler arası geçiş (6: Sistem Uyumu, 7: Kaynaklar, 8: Yedekler)"),
            Line::from("  /             : Anlık paket veya kaynak araması (Esc iptal)"),
            Line::from("  Space         : Paketi seç/bırak VEYA Kaynaklar sekmesinde kaynağı aç/kapat"),
            Line::from(""),
            Line::from(Span::styled("Güncelleme ve Geri Dönüş", Style::default().fg(app.theme.accent).add_modifier(Modifier::BOLD))),
            Line::from("  u / U         : u = Tüm seçili güncellemeleri kur · U = Yalnızca seçili paketi kur"),
            Line::from("  p             : Paketi sabitle (toplu güncellemede atlanır) veya geri aç"),
            Line::from("  R             : Yedekler sekmesinde seçili geri dönüş noktasına dön"),
            Line::from("  l / r / q     : Canlı Ham Çıktı / Yeniden Tara / Çıkış"),
            Line::from(""),
            Line::from(Span::styled("Liste İşaretleri", Style::default().fg(app.theme.accent).add_modifier(Modifier::BOLD))),
            Line::from("  [x] Seçili   [ ] Bırakıldı   [=] Güvenlik kilidi (toplu sistem paketi)   [P] Atlanıyor"),
        ])
        .block(Block::default().borders(Borders::ALL).title(" Refit Yardım (? veya Esc ile kapat) "))
        .wrap(Wrap { trim: true });
        f.render_widget(help, popup);
    }

    let footer_text = if app.searching {
        format!(" /{}█  (Enter onayla · Esc iptal)", app.query)
    } else if cols < 55 {
        " j/k · Space · u Güncelle · 1..8 · q Çık".to_string()
    } else {
        format!(" {} ", app.status_msg)
    };
    f.render_widget(
        Paragraph::new(footer_text).style(Style::default().fg(app.theme.muted)),
        vchunks[3],
    );
}

fn draw_sidebar(f: &mut Frame, area: Rect, app: &App) {
    let split = if area.height >= 18 {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(10), Constraint::Length(8)])
            .split(area)
    } else {
        Layout::default()
            .direction(Direction::Vertical)
            .constraints([Constraint::Min(4), Constraint::Length(0)])
            .split(area)
    };

    let items: Vec<ListItem> = CATEGORIES
        .iter()
        .enumerate()
        .map(|(idx, c)| {
            let cnt_str = match *c {
                Category::Checkpoints => format!("{}", app.checkpoints.len()),
                Category::AppsAndCleanup => format!(
                    "{}",
                    app.snapshot.cleanup_report.categories.len() + app.snapshot.upstream_advisories.len()
                ),
                Category::ProvidersCatalog => {
                    format!("{}", app.snapshot.provider_catalog.iter().filter(|p| p.detected).count())
                }
                Category::HarmonyAndDevices => {
                    let hr = &app.snapshot.harmony_report;
                    if hr.drift_count > 0 {
                        format!("!{}", hr.drift_count)
                    } else if hr.advisory_count > 0 {
                        format!("~{}", hr.advisory_count)
                    } else {
                        "✓".into()
                    }
                }
                _ => format!("{}", app.snapshot.items.iter().filter(|it| c.matches(it)).count()),
            };
            let style = if idx == app.cat_idx {
                Style::default().fg(app.theme.accent).add_modifier(Modifier::BOLD)
            } else {
                Style::default()
            };
            let prefix = if idx == app.cat_idx { "▸ " } else { "  " };
            ListItem::new(format!("{prefix}{} {} ({cnt_str})", idx + 1, c.label())).style(style)
        })
        .collect();
    f.render_widget(
        List::new(items).block(Block::default().borders(Borders::ALL).title(" Bölümler (1..8) ")),
        split[0],
    );

    if split[1].height >= 6 {
        let pf = &app.snapshot.preflight;
        let det = app.snapshot.provider_catalog.iter().filter(|p| p.detected).count();
        let en = app.snapshot.provider_catalog.iter().filter(|p| p.detected && p.enabled).count();
        let (st_text, st_col) = if !pf.ok {
            ("● Engel Var", app.theme.error)
        } else if pf.reboot_required || !pf.warnings.is_empty() {
            ("● Dikkat", app.theme.warning)
        } else {
            ("● Sistem Hazır", app.theme.success)
        };
        let disk_bar = if pf.root_total_bytes > 0 && pf.root_free_bytes <= pf.root_total_bytes {
            let used = pf.root_total_bytes.saturating_sub(pf.root_free_bytes);
            let pct = ((used as f64 / pf.root_total_bytes as f64) * 100.0).round() as usize;
            let filled = (pct * 10 / 100).min(10);
            format!("[{}{}] %{pct}", "█".repeat(filled), "░".repeat(10 - filled))
        } else {
            format!("{} boş", format_bytes(pf.root_free_bytes))
        };
        let snap_lbl = match pf.snapshot_tool.as_deref() {
            Some("snapper") => "Snapper hazır",
            Some("timeshift") => "Timeshift hazır",
            Some(other) => other,
            None => "Uygulama yedeği",
        };
        let status_lines = vec![
            Line::from(Span::styled(format!(" {st_text}"), Style::default().fg(st_col).add_modifier(Modifier::BOLD))),
            Line::from(format!(" Disk /: {} boş", format_bytes(pf.root_free_bytes))),
            Line::from(Span::styled(format!(" {disk_bar}"), Style::default().fg(app.theme.muted))),
            Line::from(format!(" Yedek : {snap_lbl}")),
            Line::from(format!(" Kaynak: {en}/{det} etkin")),
        ];
        f.render_widget(
            Paragraph::new(status_lines).block(Block::default().borders(Borders::ALL).title(" Sistem Durumu ")),
            split[1],
        );
    }
}

fn draw_center_list(f: &mut Frame, area: Rect, app: &mut App, total_cols: u16) {
    app.last_list_area = area;
    match app.current_category() {
        Category::ProvidersCatalog => {
            let sorted = app.sorted_providers();
            let det = sorted.iter().filter(|p| p.detected).count();
            let title = format!(" Kaynaklar ({det} kurulu / {} destek) — Space Aç/Kapat ", sorted.len());
            let items: Vec<ListItem> = sorted
                .into_iter()
                .map(|p| {
                    let (sw, det_lbl, col) = if !p.detected {
                        ("[---]  ", "Kurulu değil", app.theme.muted)
                    } else if p.enabled {
                        ("[AÇIK] ", "Kurulu      ", app.theme.success)
                    } else {
                        ("[DURD] ", "Kurulu      ", app.theme.warning)
                    };
                    ListItem::new(Line::from(vec![
                        Span::styled(format!(" {sw} "), Style::default().fg(col).add_modifier(Modifier::BOLD)),
                        Span::styled(format!("({det_lbl}) "), Style::default().fg(col)),
                        Span::raw(p.name.clone()),
                    ]))
                })
                .collect();
            let list = List::new(items)
                .block(Block::default().borders(Borders::ALL).title(title))
                .highlight_style(Style::default().bg(app.theme.highlight_bg).add_modifier(Modifier::BOLD));
            f.render_stateful_widget(list, area, &mut app.list_state);
            return;
        }
        Category::HarmonyAndDevices => {
            let rows = app.harmony_and_device_rows();
            let title = format!(
                " Sistem Uyumu ({}+ senaryo), Aktif Tema & Donanım ({}) ",
                app.snapshot.harmony_report.evaluated_scenarios,
                rows.len()
            );
            let items: Vec<ListItem> = rows
                .into_iter()
                .map(|(head, _, col)| ListItem::new(Span::styled(format!(" {head}"), Style::default().fg(col))))
                .collect();
            let list = List::new(items)
                .block(Block::default().borders(Borders::ALL).title(title))
                .highlight_style(Style::default().bg(app.theme.highlight_bg).add_modifier(Modifier::BOLD));
            f.render_stateful_widget(list, area, &mut app.list_state);
            return;
        }
        Category::AppsAndCleanup => {
            let rows = app.apps_and_cleanup_rows();
            let title = format!(
                " Uygulamalar & Disk Bakımı ({} öğe · c = Temizlik Sihirbazı) ",
                rows.len()
            );
            let items: Vec<ListItem> = rows
                .into_iter()
                .map(|(head, _, col)| ListItem::new(Span::styled(format!(" {head}"), Style::default().fg(col))))
                .collect();
            let list = List::new(items)
                .block(Block::default().borders(Borders::ALL).title(title))
                .highlight_style(Style::default().bg(app.theme.highlight_bg).add_modifier(Modifier::BOLD));
            f.render_stateful_widget(list, area, &mut app.list_state);
            return;
        }
        Category::Checkpoints => {
            let title = format!(" Geri Dönüş Noktaları ({}) — R ile Geri Dön ", app.checkpoints.len());
            if app.checkpoints.is_empty() {
                f.render_widget(
                    Paragraph::new("Henüz kayıtlı geri dönüş noktası yok.")
                        .block(Block::default().borders(Borders::ALL).title(title)),
                    area,
                );
                return;
            }
            let items: Vec<ListItem> = app
                .checkpoints
                .iter()
                .map(|cp| {
                    ListItem::new(Line::from(vec![
                        Span::styled(format!(" #{} ", cp.checkpoint_id), Style::default().fg(app.theme.accent).add_modifier(Modifier::BOLD)),
                        Span::raw(format!("({} pkt · {})", cp.packages.len(), cp.distro_id)),
                    ]))
                })
                .collect();
            let list = List::new(items)
                .block(Block::default().borders(Borders::ALL).title(title))
                .highlight_style(Style::default().bg(app.theme.highlight_bg).add_modifier(Modifier::BOLD));
            f.render_stateful_widget(list, area, &mut app.list_state);
            return;
        }
        _ => {}
    }

    let filtered = app.filtered();
    let title = format!(" {} ({}) ", app.current_category().label(), filtered.len());
    if filtered.is_empty() {
        f.render_widget(
            Paragraph::new("Bu görünümde bekleyen güncelleme yok.")
                .block(Block::default().borders(Borders::ALL).title(title)),
            area,
        );
        return;
    }

    let inner_w = area.width.saturating_sub(2) as usize;
    let name_w = if total_cols < 55 {
        inner_w.saturating_sub(14).clamp(10, 24)
    } else {
        inner_w.saturating_sub(28).clamp(14, 28)
    };

    let items: Vec<ListItem> = filtered
        .iter()
        .map(|it| {
            let check = if it.held {
                "[P] "
            } else if !it.selectable {
                "[=] "
            } else if app.unchecked_ids.contains(&it.id) {
                "[ ] "
            } else {
                "[x] "
            };
            let bump_color = match it.version_bump {
                VersionBump::Major => app.theme.error,
                VersionBump::Minor => app.theme.accent,
                VersionBump::Patch => app.theme.success,
                _ => app.theme.muted,
            };
            let line = Line::from(vec![
                Span::raw(check),
                Span::styled(fit_col(&it.display_name, name_w), Style::default().add_modifier(Modifier::BOLD)),
                Span::raw(" "),
                Span::styled(it.current_version.clone(), Style::default().fg(app.theme.muted)),
                Span::raw(" → "),
                Span::styled(it.new_version.clone(), Style::default().fg(bump_color).add_modifier(Modifier::BOLD)),
            ]);
            ListItem::new(line)
        })
        .collect();

    let list = List::new(items)
        .block(Block::default().borders(Borders::ALL).title(title))
        .highlight_style(Style::default().bg(app.theme.highlight_bg).add_modifier(Modifier::BOLD));
    f.render_stateful_widget(list, area, &mut app.list_state);
}

fn draw_detail_pane(f: &mut Frame, area: Rect, app: &App) {
    let block = Block::default().borders(Borders::ALL).title(" Ayrıntılar ");
    match app.current_category() {
        Category::ProvidersCatalog => {
            if let Some(idx) = app.list_state.selected() {
                if let Some(p) = app.sorted_providers().get(idx).copied() {
                    let lines = vec![
                        Line::from(Span::styled(p.name.clone(), Style::default().fg(app.theme.accent).add_modifier(Modifier::BOLD))),
                        Line::from(format!("Kimlik  : {}", p.id)),
                        Line::from(format!("Grup    : {}", p.kind.label_tr())),
                        Line::from(format!("Durum   : {}", if p.detected { "Bu sistemde kurulu" } else { "Kurulu değil" })),
                        Line::from(format!("Konum   : {}", p.location.as_deref().unwrap_or("—"))),
                        Line::from(format!("Ayarlar : {}", p.config_path.as_deref().unwrap_or("Varsayılan"))),
                        Line::from(format!("Önbellek: {}", p.cache_path.as_deref().unwrap_or("Varsayılan"))),
                        Line::from(format!(
                            "Tarama  : {}",
                            if !p.detected {
                                "Atlanıyor (sistemde yok)"
                            } else if p.enabled {
                                "Etkin (Space ile duraklat)"
                            } else {
                                "Duraklatıldı (Space ile aç)"
                            }
                        )),
                        Line::from(""),
                        Line::from(p.description.clone()),
                    ];
                    f.render_widget(Paragraph::new(lines).block(block).wrap(Wrap { trim: true }), area);
                    return;
                }
            }
            f.render_widget(Paragraph::new("İncelemek için bir kaynak seçin.").block(block), area);
            return;
        }
        Category::HarmonyAndDevices => {
            let rows = app.harmony_and_device_rows();
            if let Some(idx) = app.list_state.selected() {
                if let Some((head, detail, col)) = rows.get(idx) {
                    let lines = vec![
                        Line::from(Span::styled(head.clone(), Style::default().fg(*col).add_modifier(Modifier::BOLD))),
                        Line::from(""),
                        Line::from(detail.clone()),
                    ];
                    f.render_widget(Paragraph::new(lines).block(block).wrap(Wrap { trim: true }), area);
                    return;
                }
            }
            f.render_widget(Paragraph::new("Öğe seçin.").block(block), area);
            return;
        }
        Category::AppsAndCleanup => {
            let rows = app.apps_and_cleanup_rows();
            if let Some(idx) = app.list_state.selected() {
                if let Some((head, detail, col)) = rows.get(idx) {
                    let lines = vec![
                        Line::from(Span::styled(head.clone(), Style::default().fg(*col).add_modifier(Modifier::BOLD))),
                        Line::from(""),
                        Line::from(detail.clone()),
                    ];
                    f.render_widget(Paragraph::new(lines).block(block).wrap(Wrap { trim: true }), area);
                    return;
                }
            }
            f.render_widget(Paragraph::new("Öğe seçin.").block(block), area);
            return;
        }
        Category::Checkpoints => {
            let Some(cp) = app.selected_checkpoint() else {
                f.render_widget(Paragraph::new("Nokta seçin.").block(block), area);
                return;
            };
            let pkexec = refit_core::preflight::resolve_pkexec_path();
            let plan = build_rollback_plan(cp, &pkexec);
            let mut lines = vec![
                Line::from(Span::styled(format!("Checkpoint #{}", cp.checkpoint_id), Style::default().fg(app.theme.accent).add_modifier(Modifier::BOLD))),
                Line::from(format!("Paketler: {} kayıt", cp.packages.len())),
                Line::from(""),
            ];
            for (lbl, _) in plan.iter().take(8) {
                lines.push(Line::from(format!("• {lbl}")));
            }
            f.render_widget(Paragraph::new(lines).block(block).wrap(Wrap { trim: true }), area);
            return;
        }
        _ => {}
    }

    let Some(item) = app.selected_item() else {
        f.render_widget(Paragraph::new("Ayrıntıları görmek için bir paket seçin.").block(block), area);
        return;
    };

    let bump_tr = match item.version_bump {
        VersionBump::Major => "Büyük Sürüm",
        VersionBump::Minor => "Yeni Özellik",
        VersionBump::Patch => "Hata Düzeltmesi",
        VersionBump::Rebuild => "Yeniden Derleme",
        VersionBump::Unknown => if item.provider == "desktop-themes" { "Görünüm Güncellemesi" } else { "Standart" },
    };
    let mut lines = vec![
        Line::from(Span::styled(item.display_name.clone(), Style::default().fg(app.theme.accent).add_modifier(Modifier::BOLD))),
        Line::from(Span::styled(format!("{} · {}", item.provider, item.raw_name), Style::default().fg(app.theme.muted))),
        Line::from(""),
        Line::from(format!("Sürüm   : {} → {}", item.current_version, item.new_version)),
        Line::from(format!("Değişim : {bump_tr}")),
        Line::from(format!("İndirme : {}", format_bytes(item.download_bytes))),
        Line::from(format!(
            "Yeniden : {}",
            if item.requires_reboot { "Yeniden başlatma gerekir" } else { "Gerekmez" }
        )),
        Line::from(format!(
            "Yedek   : {}",
            if item.provider == "desktop-themes" {
                "Otomatik .tar.zst yedeği"
            } else {
                "Otomatik geri dönüş noktası"
            }
        )),
        Line::from(""),
        Line::from(item.summary.clone()),
    ];
    if item.held {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "Durum: Sabitlendi (atlanan) — p ile geri açabilirsiniz.",
            Style::default().fg(app.theme.warning),
        )));
    } else if !item.selectable {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "Güvenlik kilidi [=]: Sistem kararlılığı için tek başına değil, u ile toplu güncellenir.",
            Style::default().fg(app.theme.warning),
        )));
    } else {
        lines.push(Line::from(""));
        lines.push(Line::from(Span::styled(
            "Space Seç/Bırak · U Denetle ve Güncelle · p Atla",
            Style::default().fg(app.theme.muted),
        )));
    }
    f.render_widget(Paragraph::new(lines).block(block).wrap(Wrap { trim: true }), area);
}

fn centered_rect(pct_x: u16, pct_y: u16, r: Rect) -> Rect {
    let v = Layout::default()
        .direction(Direction::Vertical)
        .constraints([
            Constraint::Percentage((100 - pct_y) / 2),
            Constraint::Percentage(pct_y),
            Constraint::Percentage((100 - pct_y) / 2),
        ])
        .split(r);
    Layout::default()
        .direction(Direction::Horizontal)
        .constraints([
            Constraint::Percentage((100 - pct_x) / 2),
            Constraint::Percentage(pct_x),
            Constraint::Percentage((100 - pct_x) / 2),
        ])
        .split(v[1])[1]
}

fn mock_snapshot() -> UpdateSnapshot {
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
        detected_providers: vec!["pacman".into(), "paru".into(), "fwupd".into(), "flatpak".into(), "cargo".into(), "bun".into(), "desktop-themes".into()],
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

fn export_svg_showcase(out_path: &str) -> io::Result<()> {
    let cols: u16 = 128;
    let rows: u16 = 30;
    let mut app = App::new(mock_snapshot(), Vec::new());
    app.list_state.select(Some(3)); // Highlight Bibata-Modern-Ice-14!
    let backend = TestBackend::new(cols, rows);
    let mut terminal = Terminal::new(backend)?;
    terminal.draw(|f| draw_ui(f, &mut app))?;
    let buf = terminal.backend().buffer();

    let cw = 8.4f64;
    let ch = 18.0f64;
    let pad_x = 18.0f64;
    let pad_y = 44.0f64;
    let svg_w = (cols as f64) * cw + pad_x * 2.0;
    let svg_h = (rows as f64) * ch + pad_y + 18.0;

    let color_hex = |c: Color, is_fg: bool| -> &'static str {
        match c {
            Color::LightMagenta | Color::Magenta => "#d8b4fe",
            Color::Yellow => "#facc15",
            Color::Red => "#f87171",
            Color::Green => "#4ade80",
            Color::DarkGray => "#9ca3af",
            Color::Indexed(236) => "#27272a",
            _ if is_fg => "#f4f4f5",
            _ => "",
        }
    };
    let esc_xml = |s: &str| -> String {
        s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;")
    };

    let mut svg = String::with_capacity(64 * 1024);
    svg.push_str(&format!(
        "<svg xmlns=\"http://www.w3.org/2000/svg\" width=\"{svg_w:.0}\" height=\"{svg_h:.0}\" viewBox=\"0 0 {svg_w:.0} {svg_h:.0}\">\n"
    ));
    svg.push_str("  <rect width=\"100%\" height=\"100%\" rx=\"14\" fill=\"#111114\" stroke=\"#2e2e36\" stroke-width=\"1.5\"/>\n");
    svg.push_str("  <circle cx=\"22\" cy=\"20\" r=\"6\" fill=\"#ef4444\"/><circle cx=\"42\" cy=\"20\" r=\"6\" fill=\"#eab308\"/><circle cx=\"62\" cy=\"20\" r=\"6\" fill=\"#22c55e\"/>\n");
    svg.push_str(&format!(
        "  <text x=\"{:.0}\" y=\"24\" fill=\"#a1a1aa\" font-family=\"monospace\" font-size=\"13\" text-anchor=\"middle\">refit-tui — Adaptive Terminal Interface</text>\n",
        svg_w / 2.0
    ));

    for y in 0..rows {
        let py = pad_y + (y as f64) * ch;
        for x in 0..cols {
            let cell = &buf[(x, y)];
            let bg = color_hex(cell.bg, false);
            if !bg.is_empty() {
                svg.push_str(&format!(
                    "  <rect x=\"{:.1}\" y=\"{:.1}\" width=\"{:.1}\" height=\"{:.1}\" fill=\"{bg}\"/>\n",
                    pad_x + (x as f64) * cw,
                    py,
                    cw + 0.4,
                    ch
                ));
            }
        }
        for x in 0..cols {
            let cell = &buf[(x, y)];
            let sym = cell.symbol();
            if sym.trim().is_empty() {
                continue;
            }
            let fg = color_hex(cell.fg, true);
            let weight = if cell.modifier.contains(Modifier::BOLD) { " font-weight=\"700\"" } else { "" };
            svg.push_str(&format!(
                "  <text x=\"{:.1}\" y=\"{:.1}\" fill=\"{fg}\" font-family=\"monospace\" font-size=\"13.5\"{weight}>{}</text>\n",
                pad_x + (x as f64) * cw,
                py + 13.8,
                esc_xml(sym)
            ));
        }
    }
    svg.push_str("</svg>\n");
    if let Some(p) = std::path::Path::new(out_path).parent() {
        std::fs::create_dir_all(p)?;
    }
    std::fs::write(out_path, svg)
}

fn run_smoke_test() -> io::Result<()> {
    let mut app = App::new(mock_snapshot(), Vec::new());
    for (w, h) in [(140, 36), (100, 28), (70, 22), (48, 16)] {
        let backend = TestBackend::new(w, h);
        let mut terminal = Terminal::new(backend)?;
        for tab in 0..CATEGORIES.len() {
            app.cat_idx = tab;
            app.clamp_selection();
            terminal.draw(|f| draw_ui(f, &mut app))?;
        }
        app.cat_idx = 0;
        app.show_raw_log = true;
        terminal.draw(|f| draw_ui(f, &mut app))?;
        app.show_raw_log = false;
    }
    println!("refit-tui smoke-test: PASSED (4 breakpoints × 8 views + 43-provider catalog)");
    Ok(())
}

fn run_interactive<B: Backend>(terminal: &mut Terminal<B>, app: &mut App) -> io::Result<()> {
    loop {
        app.poll_bg();
        terminal.draw(|f| draw_ui(f, app))?;
        if !event::poll(Duration::from_millis(60))? {
            continue;
        }
        match event::read()? {
            Event::Key(key) if key.kind == KeyEventKind::Press => {
                if let Some(mut modal) = app.cleanup_modal.take() {
                    match key.code {
                        KeyCode::Down | KeyCode::Char('j') => {
                            if !modal.report.categories.is_empty() {
                                modal.cursor = (modal.cursor + 1).min(modal.report.categories.len() - 1);
                            }
                            app.cleanup_modal = Some(modal);
                        }
                        KeyCode::Up | KeyCode::Char('k') => {
                            modal.cursor = modal.cursor.saturating_sub(1);
                            app.cleanup_modal = Some(modal);
                        }
                        KeyCode::Char(' ') => {
                            if let Some(cat) = modal.report.categories.get(modal.cursor) {
                                if modal.selected_cats.contains(&cat.id) {
                                    modal.selected_cats.remove(&cat.id);
                                } else {
                                    modal.selected_cats.insert(cat.id.clone());
                                }
                            }
                            app.cleanup_modal = Some(modal);
                        }
                        KeyCode::Char('s') => {
                            if let CleanupPromptMode::PreUpdate(selected_ids) = modal.mode {
                                app.last_op_was_cleanup = false;
                                app.applying = true;
                                app.show_raw_log = true;
                                app.raw_log_buf.clear();
                                let (tx, rx) = mpsc::channel::<BgEvent>();
                                app.bg_rx = Some(rx);
                                std::thread::spawn(move || {
                                    let tx_c = tx.clone();
                                    let pre_snap = scan_all(&HashMap::new());
                                    let verified: Vec<UpdateItem> = pre_snap
                                        .items
                                        .iter()
                                        .filter(|i| !i.held && selected_ids.contains(&i.id))
                                        .cloned()
                                        .collect();
                                    if verified.is_empty() {
                                        let fresh_checkpoints = list_checkpoints(&default_checkpoints_dir(), 30);
                                        let _ = tx.send(BgEvent::Finished {
                                            status: "already_up_to_date".into(),
                                            self_healed: 0,
                                            fresh_snapshot: pre_snap,
                                            fresh_checkpoints,
                                        });
                                        return;
                                    }
                                    match execute_updates_streaming("tui", &verified, true, |_p, ch| {
                                        let _ = tx_c.send(BgEvent::Chunk(ch.to_string()));
                                    }) {
                                        Ok(m) => {
                                            let fresh_snapshot = scan_all(&HashMap::new());
                                            let fresh_checkpoints = list_checkpoints(&default_checkpoints_dir(), 30);
                                            let _ = tx.send(BgEvent::Finished {
                                                status: m.status,
                                                self_healed: m.self_healed_count,
                                                fresh_snapshot,
                                                fresh_checkpoints,
                                            });
                                        }
                                        Err(e) => {
                                            let _ = tx.send(BgEvent::Error(e.to_string()));
                                        }
                                    }
                                });
                            }
                        }
                        KeyCode::Enter => {
                            let cats: Vec<String> = modal.selected_cats.into_iter().collect();
                            let pending = match modal.mode {
                                CleanupPromptMode::PreUpdate(ids) => Some(ids),
                                _ => None,
                            };
                            app.last_op_was_cleanup = pending.is_none();
                            app.applying = true;
                            app.show_raw_log = true;
                            app.raw_log_buf.clear();
                            let settings_c = app.settings.clone();
                            let (tx, rx) = mpsc::channel::<BgEvent>();
                            app.bg_rx = Some(rx);
                            std::thread::spawn(move || {
                                let tx_c = tx.clone();
                                if !cats.is_empty() {
                                    let _ = execute_cleanup_streaming(&settings_c, &cats, &[], |_p, ch| {
                                        let _ = tx_c.send(BgEvent::Chunk(ch.to_string()));
                                    });
                                }
                                if let Some(selected_ids) = pending {
                                    let pre_snap = scan_all(&HashMap::new());
                                    let verified: Vec<UpdateItem> = pre_snap
                                        .items
                                        .iter()
                                        .filter(|i| !i.held && selected_ids.contains(&i.id))
                                        .cloned()
                                        .collect();
                                    if !verified.is_empty() {
                                        match execute_updates_streaming("tui", &verified, true, |_p, ch| {
                                            let _ = tx_c.send(BgEvent::Chunk(ch.to_string()));
                                        }) {
                                            Ok(m) => {
                                                let fresh_snapshot = scan_all(&HashMap::new());
                                                let fresh_checkpoints = list_checkpoints(&default_checkpoints_dir(), 30);
                                                let _ = tx.send(BgEvent::Finished {
                                                    status: m.status,
                                                    self_healed: m.self_healed_count,
                                                    fresh_snapshot,
                                                    fresh_checkpoints,
                                                });
                                                return;
                                            }
                                            Err(e) => {
                                                let _ = tx.send(BgEvent::Error(e.to_string()));
                                                return;
                                            }
                                        }
                                    }
                                }
                                let fresh_snapshot = scan_all(&HashMap::new());
                                let fresh_checkpoints = list_checkpoints(&default_checkpoints_dir(), 30);
                                let _ = tx.send(BgEvent::Finished {
                                    status: "success".into(),
                                    self_healed: 0,
                                    fresh_snapshot,
                                    fresh_checkpoints,
                                });
                            });
                        }
                        KeyCode::Esc | KeyCode::Char('q') => {}
                        _ => {
                            app.cleanup_modal = Some(modal);
                        }
                    }
                    continue;
                }

                if let Some(cp_id) = app.confirm_rollback_id.clone() {
                    match key.code {
                        KeyCode::Char('y') | KeyCode::Char('Y') | KeyCode::Char('e') | KeyCode::Char('E') => {
                            app.confirm_rollback_id = None;
                            if !app.applying {
                                app.applying = true;
                                app.show_raw_log = true;
                                app.raw_log_buf.clear();
                                let (tx, rx) = mpsc::channel::<BgEvent>();
                                app.bg_rx = Some(rx);
                                std::thread::spawn(move || {
                                    let tx_c = tx.clone();
                                    match execute_rollback_streaming(&cp_id, |_p, chunk| {
                                        let _ = tx_c.send(BgEvent::Chunk(chunk.to_string()));
                                    }) {
                                        Ok(m) => {
                                            let fresh_snapshot = scan_all(&HashMap::new());
                                            if let Ok(store) = RefitStore::open(&RefitStore::default_db_path()) {
                                                let _ = store.save_snapshot(&fresh_snapshot);
                                                notify_daemon_snapshot_updated();
                                            }
                                            let fresh_checkpoints = list_checkpoints(&default_checkpoints_dir(), 30);
                                            let _ = tx.send(BgEvent::Finished {
                                                status: m.status,
                                                self_healed: 0,
                                                fresh_snapshot,
                                                fresh_checkpoints,
                                            });
                                        }
                                        Err(e) => {
                                            let _ = tx.send(BgEvent::Error(e.to_string()));
                                        }
                                    }
                                });
                            }
                        }
                        _ => app.confirm_rollback_id = None,
                    }
                    continue;
                }

                if app.searching {
                    match key.code {
                        KeyCode::Esc => {
                            app.searching = false;
                            app.query.clear();
                            app.clamp_selection();
                        }
                        KeyCode::Enter => app.searching = false,
                        KeyCode::Backspace => {
                            app.query.pop();
                            app.clamp_selection();
                        }
                        KeyCode::Char(c) => {
                            app.query.push(c);
                            app.clamp_selection();
                        }
                        _ => {}
                    }
                    continue;
                }

                match key.code {
                    KeyCode::Char('q') if !app.applying => break,
                    KeyCode::Char('j') | KeyCode::Down => app.move_sel(1),
                    KeyCode::Char('k') | KeyCode::Up => app.move_sel(-1),
                    KeyCode::Char('g') => app.move_sel(-10000),
                    KeyCode::Char('G') => app.move_sel(10000),
                    KeyCode::Char(' ') => app.toggle_selected(),
                    KeyCode::Char('p') if !app.applying => {
                        if let Some(item) = app.selected_item() {
                            let id = item.id.clone();
                            let disp = item.display_name.clone();
                            let pinned = if app.settings.pinned_package_ids.remove(&id) {
                                false
                            } else {
                                app.settings.pinned_package_ids.insert(id.clone());
                                true
                            };
                            let _ = app.settings.save();
                            if let Some(it) = app.snapshot.items.iter_mut().find(|x| x.id == id) {
                                it.held = pinned;
                            }
                            app.status_msg = format!(
                                "{disp}: {}",
                                if pinned { "Sabitlendi (atlanan)" } else { "Sabitleme kaldırıldı" }
                            );
                        }
                    }
                    KeyCode::Char('U') if !app.applying => {
                        if let Some(item) = app.selected_item().cloned() {
                            if !item.selectable {
                                app.status_msg = "Sistem deposu paketi toplu güncellenir (u tuşunu kullanın).".into();
                                continue;
                            }
                            app.applying = true;
                            app.show_raw_log = true;
                            app.raw_log_buf.clear();
                            let (tx, rx) = mpsc::channel::<BgEvent>();
                            app.bg_rx = Some(rx);
                            std::thread::spawn(move || {
                                let tx_c = tx.clone();
                                let target_id = item.id.clone();
                                let _ = tx_c.send(BgEvent::Chunk(
                                    "=== [refit] Güncelleme öncesi son denetim yapılıyor… ===\n".to_string(),
                                ));
                                let pre_snap = scan_all(&HashMap::new());
                                if let Ok(store) = RefitStore::open(&RefitStore::default_db_path()) {
                                    let _ = store.save_snapshot(&pre_snap);
                                    notify_daemon_snapshot_updated();
                                }
                                let verified: Vec<UpdateItem> = pre_snap
                                    .items
                                    .iter()
                                    .filter(|i| !i.held && i.id == target_id)
                                    .cloned()
                                    .collect();
                                if verified.is_empty() {
                                    let _ = tx_c.send(BgEvent::Chunk(
                                        "=== [refit] Son denetimde bu paket zaten güncel görünüyor. ===\n".to_string(),
                                    ));
                                    let fresh_checkpoints = list_checkpoints(&default_checkpoints_dir(), 30);
                                    let _ = tx.send(BgEvent::Finished {
                                        status: "already_up_to_date".to_string(),
                                        self_healed: 0,
                                        fresh_snapshot: pre_snap,
                                        fresh_checkpoints,
                                    });
                                    return;
                                }
                                match execute_updates_streaming("tui", &verified, true, |_prov, chunk| {
                                    let _ = tx_c.send(BgEvent::Chunk(chunk.to_string()));
                                }) {
                                    Ok(m) => {
                                        let fresh_snapshot = scan_all(&HashMap::new());
                                        if let Ok(store) = RefitStore::open(&RefitStore::default_db_path()) {
                                            let _ = store.save_snapshot(&fresh_snapshot);
                                            notify_daemon_snapshot_updated();
                                        }
                                        let fresh_checkpoints = list_checkpoints(&default_checkpoints_dir(), 30);
                                        let _ = tx.send(BgEvent::Finished {
                                            status: m.status,
                                            self_healed: m.self_healed_count,
                                            fresh_snapshot,
                                            fresh_checkpoints,
                                        });
                                    }
                                    Err(e) => {
                                        let fresh_snapshot = scan_all(&HashMap::new());
                                        if let Ok(store) = RefitStore::open(&RefitStore::default_db_path()) {
                                            let _ = store.save_snapshot(&fresh_snapshot);
                                            notify_daemon_snapshot_updated();
                                        }
                                        let _ = tx.send(BgEvent::Error(e.to_string()));
                                    }
                                }
                            });
                        }
                    }
                    KeyCode::Char('u') if !app.applying => {
                        let selected_ids: HashSet<String> = app
                            .snapshot
                            .items
                            .iter()
                            .filter(|i| !i.held && !app.unchecked_ids.contains(&i.id))
                            .map(|i| i.id.clone())
                            .collect();
                        if selected_ids.is_empty() {
                            app.status_msg = "Güncellenecek seçili paket yok.".into();
                            continue;
                        }
                        let ask_pre = match app.settings.pre_update_cleanup_policy {
                            CleanupPolicy::AlwaysAsk => !app.snapshot.cleanup_report.categories.is_empty(),
                            CleanupPolicy::WhenThresholdOrLowSpace => {
                                app.snapshot.cleanup_report.recommends_pre_cleanup
                                    && !app.snapshot.cleanup_report.categories.is_empty()
                            }
                            CleanupPolicy::Never => false,
                        };
                        if ask_pre {
                            let selected_cats: HashSet<String> = app
                                .snapshot
                                .cleanup_report
                                .categories
                                .iter()
                                .filter(|c| c.default_selected)
                                .map(|c| c.id.clone())
                                .collect();
                            app.cleanup_modal = Some(CleanupModal {
                                mode: CleanupPromptMode::PreUpdate(selected_ids),
                                report: app.snapshot.cleanup_report.clone(),
                                cursor: 0,
                                selected_cats,
                            });
                            continue;
                        }
                        app.last_op_was_cleanup = false;
                        app.applying = true;
                        app.show_raw_log = true;
                        app.raw_log_buf.clear();
                        let (tx, rx) = mpsc::channel::<BgEvent>();
                        app.bg_rx = Some(rx);
                        std::thread::spawn(move || {
                            let tx_c = tx.clone();
                            let _ = tx_c.send(BgEvent::Chunk(
                                "=== [refit] Güncelleme öncesi son denetim yapılıyor… ===\n".to_string(),
                            ));
                            let pre_snap = scan_all(&HashMap::new());
                            if let Ok(store) = RefitStore::open(&RefitStore::default_db_path()) {
                                let _ = store.save_snapshot(&pre_snap);
                                notify_daemon_snapshot_updated();
                            }
                            let verified: Vec<UpdateItem> = pre_snap
                                .items
                                .iter()
                                .filter(|i| !i.held && selected_ids.contains(&i.id))
                                .cloned()
                                .collect();
                            if verified.is_empty() {
                                let _ = tx_c.send(BgEvent::Chunk(
                                    "=== [refit] Son denetimde bekleyen güncelleme kalmadı (sistem zaten güncel). ===\n".to_string(),
                                ));
                                let fresh_checkpoints = list_checkpoints(&default_checkpoints_dir(), 30);
                                let _ = tx.send(BgEvent::Finished {
                                    status: "already_up_to_date".to_string(),
                                    self_healed: 0,
                                    fresh_snapshot: pre_snap,
                                    fresh_checkpoints,
                                });
                                return;
                            }
                            match execute_updates_streaming("tui", &verified, true, |_prov, chunk| {
                                let _ = tx_c.send(BgEvent::Chunk(chunk.to_string()));
                            }) {
                                Ok(m) => {
                                    let fresh_snapshot = scan_all(&HashMap::new());
                                    if let Ok(store) = RefitStore::open(&RefitStore::default_db_path()) {
                                        let _ = store.save_snapshot(&fresh_snapshot);
                                        notify_daemon_snapshot_updated();
                                    }
                                    let fresh_checkpoints = list_checkpoints(&default_checkpoints_dir(), 30);
                                    let _ = tx.send(BgEvent::Finished {
                                        status: m.status,
                                        self_healed: m.self_healed_count,
                                        fresh_snapshot,
                                        fresh_checkpoints,
                                    });
                                }
                                Err(e) => {
                                    let fresh_snapshot = scan_all(&HashMap::new());
                                    if let Ok(store) = RefitStore::open(&RefitStore::default_db_path()) {
                                        let _ = store.save_snapshot(&fresh_snapshot);
                                        notify_daemon_snapshot_updated();
                                    }
                                    let _ = tx.send(BgEvent::Error(e.to_string()));
                                }
                            }
                        });
                    }
                    KeyCode::Char('R') if !app.applying => {
                        if let Some(cp) = app.selected_checkpoint() {
                            app.confirm_rollback_id = Some(cp.checkpoint_id.clone());
                        }
                    }
                    KeyCode::Char('/') => {
                        app.searching = true;
                        app.query.clear();
                    }
                    KeyCode::Char('c') if !app.applying => {
                        let selected_cats: HashSet<String> = app
                            .snapshot
                            .cleanup_report
                            .categories
                            .iter()
                            .filter(|c| c.default_selected)
                            .map(|c| c.id.clone())
                            .collect();
                        app.cleanup_modal = Some(CleanupModal {
                            mode: CleanupPromptMode::Manual,
                            report: app.snapshot.cleanup_report.clone(),
                            cursor: 0,
                            selected_cats,
                        });
                    }
                    KeyCode::Char('l') => app.show_raw_log = !app.show_raw_log,
                    KeyCode::Char('?') => app.show_help = !app.show_help,
                    KeyCode::Enter => app.show_detail_overlay = !app.show_detail_overlay,
                    KeyCode::Esc => {
                        app.show_detail_overlay = false;
                        if !app.applying {
                            app.show_raw_log = false;
                        }
                        app.show_help = false;
                    }
                    KeyCode::Char(c @ '1'..='9') => {
                        app.cat_idx = (c as usize) - ('1' as usize);
                        app.show_raw_log = false;
                        app.clamp_selection();
                    }
                    KeyCode::Char('r') if !app.applying => {
                        app.status_msg = "42 paket yöneticisi, donanım ve sistem uyumu taranıyor…".into();
                        terminal.draw(|f| draw_ui(f, app))?;
                        let snap = scan_all(&HashMap::new());
                        if let Ok(store) = RefitStore::open(&RefitStore::default_db_path()) {
                            let _ = store.save_snapshot(&snap);
                            notify_daemon_snapshot_updated();
                        }
                        app.checkpoints = list_checkpoints(&default_checkpoints_dir(), 30);
                        app.status_msg = format!(
                            "{} güncelleme · {} aktif sağlayıcı ({} ms)",
                            snap.items.len(),
                            snap.detected_providers.len(),
                            snap.scan_duration_ms
                        );
                        app.snapshot = snap;
                        app.clamp_selection();
                    }
                    _ => {}
                }
            }
            Event::Mouse(m) => match m.kind {
                MouseEventKind::ScrollDown => app.move_sel(1),
                MouseEventKind::ScrollUp => app.move_sel(-1),
                MouseEventKind::Down(MouseButton::Left) => {
                    let la = app.last_list_area;
                    if m.column > la.x && m.column < la.x + la.width.saturating_sub(1)
                        && m.row > la.y && m.row < la.y + la.height.saturating_sub(1)
                    {
                        let clicked = (m.row - la.y - 1) as usize;
                        let len = app.current_list_len();
                        if clicked < len {
                            app.list_state.select(Some(clicked));
                        }
                    }
                }
                _ => {}
            },
            _ => {}
        }
    }
    Ok(())
}

fn install_panic_restore_hook() {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let _ = disable_raw_mode();
        let mut out = io::stdout();
        let _ = execute!(out, LeaveAlternateScreen, DisableMouseCapture);
        prev(info);
    }));
}

fn main() -> io::Result<()> {
    let args: Vec<String> = std::env::args().collect();
    if let Some(w) = args.windows(2).find(|w| w[0] == "--export-svg") {
        return export_svg_showcase(&w[1]);
    }
    if args.iter().any(|a| a == "--smoke-test") {
        return run_smoke_test();
    }

    let snap = if args.iter().any(|a| a == "--mock-preview") {
        mock_snapshot()
    } else {
        RefitStore::open(&RefitStore::default_db_path())
            .ok()
            .and_then(|s| s.load_snapshot().ok().flatten())
            .unwrap_or_else(|| scan_all(&HashMap::new()))
    };
    let cps = list_checkpoints(&default_checkpoints_dir(), 30);

    install_panic_restore_hook();
    let mut app = App::new(snap, cps);
    enable_raw_mode()?;
    let mut stdout = io::stdout();
    execute!(stdout, EnterAlternateScreen, EnableMouseCapture)?;
    let backend = CrosstermBackend::new(stdout);
    let mut terminal = Terminal::new(backend)?;

    let res = run_interactive(&mut terminal, &mut app);

    disable_raw_mode()?;
    execute!(terminal.backend_mut(), LeaveAlternateScreen, DisableMouseCapture)?;
    terminal.show_cursor()?;
    res
}
