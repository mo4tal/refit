// SPDX-License-Identifier: GPL-3.0-or-later

use crate::app::{App, CATEGORIES};
use crate::ui::draw_ui;
use ratatui::backend::TestBackend;
use ratatui::style::{Color, Modifier};
use ratatui::Terminal;
use refit_core::mock::mock_snapshot;
use std::io;

pub fn export_svg_showcase(out_path: &str) -> io::Result<()> {
    let cols: u16 = 128;
    let rows: u16 = 30;
    let mut app = App::new(mock_snapshot(), Vec::new());
    app.list_state.select(Some(3));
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

pub fn run_smoke_test() -> io::Result<()> {
    let mut app = App::new(mock_snapshot(), Vec::new());
    for (w, h) in [(140, 36), (100, 28), (70, 22), (48, 16), (32, 10)] {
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
    println!("refit-tui smoke-test: PASSED (5 breakpoints × 9 views + provider catalog)");
    Ok(())
}
