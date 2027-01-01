use super::{theme::*, FinanceApp, Screen};
use egui::{vec2, Align, Button, Color32, Layout, RichText, Stroke, Ui};

const NAV: [(Screen, &str, &str); 7] = [
    (Screen::Spending, "Spending", "\u{e06f}"),
    (Screen::BurnAndCashFlow, "Cash flow", "\u{e249}"),
    (Screen::Goals, "Goals", "\u{e183}"),
    (Screen::Transactions, "Transactions", "\u{e58e}"),
    (Screen::Review, "Review", "\u{e0fa}"),
    (Screen::Import, "Statements", "\u{e0d3}"),
    (Screen::Settings, "Settings", "\u{e244}"),
];

fn nav_item(app: &mut FinanceApp, ui: &mut Ui, index: usize) {
    let (screen, label, glyph) = NAV[index];
    let active = screen == app.active_screen;
    let mut button = Button::new((icon(glyph), RichText::new(label).size(14.5)))
        .gap(11.)
        .min_size(vec2(ui.available_width(), 41.))
        .frame_when_inactive(active)
        .stroke(Stroke::NONE)
        .corner_radius(8.);
    if active {
        button = button.fill(ui.visuals().selection.bg_fill);
    }
    let count = if screen == Screen::Review && app.cached_review_count > 0 {
        app.cached_review_count.to_string()
    } else {
        String::new()
    };
    ui.scope(|ui| {
        if active {
            ui.visuals_mut().override_text_color = Some(semantic_color(ACCENT_BLUE, app.dark_mode));
        }
        let button = button.right_text(count);
        let response = if active {
            ui.add(button)
        } else {
            quiet_button(ui, button)
        };
        if response.clicked() {
            app.pending_statement_delete = None;
            app.active_screen = screen;
        }
    });
}

pub(super) fn sidebar(app: &mut FinanceApp, ui: &mut Ui) {
    let width = (ui.content_rect().width() * 0.17).clamp(180., 248.);
    let muted = subtle_text_color(app.dark_mode);
    let frame = egui::Frame::new()
        .fill(ui.visuals().window_fill)
        .inner_margin(egui::Margin::symmetric(12, 20));
    egui::Panel::left("nav_sidebar")
        .resizable(false)
        .exact_size(width)
        .frame(frame)
        .show(ui, |ui| {
            ui.spacing_mut().item_spacing.y = 3.;
            ui.horizontal(|ui| {
                ui.add_space(10.);
                let (rect, _) = ui.allocate_exact_size(vec2(32., 32.), egui::Sense::hover());
                let c = rect.center();
                for x in [-9., -3., 3., 9.] {
                    ui.painter().line_segment(
                        [c + vec2(x, -9.), c + vec2(x, 9.)],
                        Stroke::new(2.8, ui.visuals().text_color()),
                    );
                }
                ui.painter().line_segment(
                    [c + vec2(-14., 7.), c + vec2(14., -7.)],
                    Stroke::new(3., ACCENT_BLUE),
                );
                ui.label(display("Tally", 23.));
            });
            for (label, group) in [("Overview", 0..3), ("Ledger", 3..6)] {
                ui.add_space(27.);
                ui.horizontal(|ui| {
                    ui.add_space(12.);
                    ui.label(RichText::new(label).size(12.).color(muted));
                });
                ui.add_space(5.);
                for i in group {
                    nav_item(app, ui, i);
                }
            }
            ui.with_layout(Layout::bottom_up(Align::LEFT), |ui| {
                nav_item(app, ui, 6);
            });
        });
}

pub(super) fn header(app: &mut FinanceApp, ui: &mut Ui) {
    ui.horizontal(|ui| {
        if let Some((_, label, _)) = NAV.iter().find(|x| x.0 == app.active_screen) {
            ui.label(display(*label, 27.));
        }
        ui.with_layout(Layout::right_to_left(Align::Center), |ui| {
            if app.active_screen != Screen::Import
                && ui
                    .add_enabled(
                        !app.is_background_busy(),
                        Button::new((
                            icon("\u{e19d}").size(16.).color(Color32::WHITE),
                            RichText::new("Import statement").color(Color32::WHITE),
                        ))
                        .fill(PRIMARY)
                        .min_size(vec2(150., 36.)),
                    )
                    .clicked()
            {
                if let Some(files) = rfd::FileDialog::new()
                    .add_filter("Statements", &["pdf", "csv"])
                    .pick_files()
                {
                    app.open_upload_dialog(files);
                }
            }
            if app.active_screen == Screen::Spending {
                super::spending_screen::month_picker(app, ui);
            }
        });
    });
    ui.add_space(9.);
}
