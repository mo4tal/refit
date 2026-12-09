// SPDX-License-Identifier: GPL-3.0-or-later

use crate::app::{App, Category, CleanupPromptMode, CATEGORIES};
use ratatui::layout::{Constraint, Direction, Layout, Rect};
use ratatui::style::{Modifier, Style};
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Borders, Clear, List, ListItem, Paragraph, Tabs, Wrap};
use ratatui::Frame;
use refit_core::checkpoint::build_rollback_plan;
use refit_core::cleanup::CleanupTier;
use refit_core::model::{Urgency, VersionBump};
use refit_core::util::format_bytes;

pub fn fit_col(text: &str, max_chars: usize) -> String {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() > max_chars {
        let truncated: String = chars.into_iter().take(max_chars.saturating_sub(1)).collect();
        format!("{truncated}…")
    } else {
        let mut s = text.to_string();
        for _ in chars.len()..max_chars {
            s.push(' ');
        }
        s
    }
}

pub fn draw_ui(f: &mut Frame, app: &mut App) {
    let area = f.area();
    let cols = area.width;
    let rows = area.height;

    if cols < 40 || rows < 12 {
        let msg = Paragraph::new(format!("Terminal çok küçük ({cols}×{rows})\nMinimum: 40×12"))
            .block(Block::default().borders(Borders::ALL).title(" Refit "));
        f.render_widget(msg, area);
        return;
    }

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

    let top_h = if (55..120).contains(&cols) { 3 } else { 1 };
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

    if (55..120).contains(&cols) {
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

    if let Some(w) = warn_text
        && warn_h > 0 {
            let color = if app.applying { app.theme.accent } else { app.theme.warning };
            f.render_widget(
                Paragraph::new(format!(" {w}")).style(Style::default().fg(color).add_modifier(Modifier::BOLD)),
                vchunks[1],
            );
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
            let hint = match modal.mode {
                CleanupPromptMode::PreUpdate(_) => "↑/↓ gezin · Space seç · Enter temizle · s geç · Esc iptal",
                _ => "↑/↓ gezin · Space seç · Enter temizle · Esc iptal",
            };
            let mut lines = vec![
                Line::from(Span::styled(
                    format!(
                        "Güvenli alan: {} · Son {} pacman sürümü korunur ({hint})",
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
            Line::from("  1..9          : Bölümler arası geçiş (6: Sistem Uyumu, 7: Uygulama & Bakım, 8: Kaynaklar, 9: Yedekler)"),
            Line::from("  /             : Tüm sekmelerde anlık arama (Esc iptal)"),
            Line::from("  Space         : Paketi seç/bırak VEYA Kaynaklar sekmesinde kaynağı aç/kapat"),
            Line::from(""),
            Line::from(Span::styled("Güncelleme ve Geri Dönüş", Style::default().fg(app.theme.accent).add_modifier(Modifier::BOLD))),
            Line::from("  u / U         : u = Tüm seçili güncellemeleri kur · U = Yalnızca seçili paketi kur"),
            Line::from("  p             : Paketi sabitle (toplu güncellemede atlanır) veya geri aç"),
            Line::from("  R             : Yedekler sekmesinde seçili geri dönüş noktasına dön"),
            Line::from("  l / r / c / q : Canlı Ham Çıktı / Yeniden Tara / Temizlik / Çıkış"),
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
        " j/k · Space · u Güncelle · 1..9 · q Çık".to_string()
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
        List::new(items).block(Block::default().borders(Borders::ALL).title(" Bölümler (1..9) ")),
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
    let q_suffix = if app.query.is_empty() {
        String::new()
    } else {
        format!(" · filtre: \"{}\"", app.query)
    };
    match app.current_category() {
        Category::ProvidersCatalog => {
            let sorted = app.sorted_providers();
            let det = sorted.iter().filter(|p| p.detected).count();
            let title = format!(" Kaynaklar ({det} kurulu / {} destek{q_suffix}) — Space Aç/Kapat ", sorted.len());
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
                " Sistem Uyumu ({}+ senaryo), Aktif Tema & Donanım ({}{q_suffix}) ",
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
                " Uygulamalar & Disk Bakımı ({} öğe{q_suffix} · c = Temizlik Sihirbazı) ",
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
            let cps = app.filtered_checkpoints();
            let title = format!(" Geri Dönüş Noktaları ({}{q_suffix}) — R ile Geri Dön ", cps.len());
            if cps.is_empty() {
                f.render_widget(
                    Paragraph::new("Kayıtlı geri dönüş noktası bulunamadı.")
                        .block(Block::default().borders(Borders::ALL).title(title)),
                    area,
                );
                return;
            }
            let items: Vec<ListItem> = cps
                .into_iter()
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
    let title = format!(" {} ({}{q_suffix}) ", app.current_category().label(), filtered.len());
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

fn draw_detail_pane(f: &mut Frame, area: Rect, app: &mut App) {
    let block = Block::default().borders(Borders::ALL).title(" Ayrıntılar ");
    match app.current_category() {
        Category::ProvidersCatalog => {
            if let Some(idx) = app.list_state.selected()
                && let Some(p) = app.sorted_providers().get(idx).copied() {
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
            f.render_widget(Paragraph::new("İncelemek için bir kaynak seçin.").block(block), area);
            return;
        }
        Category::HarmonyAndDevices => {
            let rows = app.harmony_and_device_rows();
            if let Some(idx) = app.list_state.selected()
                && let Some((head, detail, col)) = rows.get(idx) {
                    let lines = vec![
                        Line::from(Span::styled(head.clone(), Style::default().fg(*col).add_modifier(Modifier::BOLD))),
                        Line::from(""),
                        Line::from(detail.clone()),
                    ];
                    f.render_widget(Paragraph::new(lines).block(block).wrap(Wrap { trim: true }), area);
                    return;
                }
            f.render_widget(Paragraph::new("Öğe seçin.").block(block), area);
            return;
        }
        Category::AppsAndCleanup => {
            let rows = app.apps_and_cleanup_rows();
            if let Some(idx) = app.list_state.selected()
                && let Some((head, detail, col)) = rows.get(idx) {
                    let lines = vec![
                        Line::from(Span::styled(head.clone(), Style::default().fg(*col).add_modifier(Modifier::BOLD))),
                        Line::from(""),
                        Line::from(detail.clone()),
                    ];
                    f.render_widget(Paragraph::new(lines).block(block).wrap(Wrap { trim: true }), area);
                    return;
                }
            f.render_widget(Paragraph::new("Öğe seçin.").block(block), area);
            return;
        }
        Category::Checkpoints => {
            let Some(cp) = app.selected_checkpoint().cloned() else {
                f.render_widget(Paragraph::new("Nokta seçin.").block(block), area);
                return;
            };
            let labels = if app.cached_rollback.as_ref().is_some_and(|(id, _)| id == &cp.checkpoint_id) {
                app.cached_rollback.as_ref().unwrap().1.clone()
            } else {
                let pkexec = refit_core::preflight::resolve_pkexec_path();
                let list: Vec<String> = build_rollback_plan(&cp, &pkexec)
                    .into_iter()
                    .take(8)
                    .map(|(lbl, _)| lbl)
                    .collect();
                app.cached_rollback = Some((cp.checkpoint_id.clone(), list.clone()));
                list
            };
            let mut lines = vec![
                Line::from(Span::styled(format!("Checkpoint #{}", cp.checkpoint_id), Style::default().fg(app.theme.accent).add_modifier(Modifier::BOLD))),
                Line::from(format!("Paketler: {} kayıt", cp.packages.len())),
                Line::from(""),
            ];
            for lbl in &labels {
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
