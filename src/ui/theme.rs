use egui::{Color32, CornerRadius, Rect, RichText, Sense, Stroke, Ui, Vec2};

// Slightly desaturated for comfortable dark-mode readability.
pub const INCOME_GREEN: Color32 = Color32::from_rgb(70, 190, 122);
pub const SPEND_RED: Color32 = Color32::from_rgb(224, 99, 99);
pub const ACCENT_BLUE: Color32 = Color32::from_rgb(107, 165, 255);
pub(super) const PRIMARY: Color32 = Color32::from_rgb(40, 98, 217);
pub const WARN_AMBER: Color32 = Color32::from_rgb(242, 184, 75);
pub const PURPLE_ACCENT: Color32 = Color32::from_rgb(166, 128, 255);
pub const MUTED_TEXT: Color32 = Color32::from_rgb(148, 163, 184);

/// 10-color qualitative palette for category bars, charts, and legends.
pub const CATEGORY_PALETTE: &[Color32] = &[
    Color32::from_rgb(79, 156, 249),  // Sky Blue
    Color32::from_rgb(46, 204, 113),  // Emerald
    Color32::from_rgb(242, 184, 75),  // Warm Amber
    Color32::from_rgb(166, 128, 255), // Soft Purple
    Color32::from_rgb(235, 87, 87),   // Coral Red
    Color32::from_rgb(45, 212, 191),  // Teal
    Color32::from_rgb(249, 115, 22),  // Tangerine
    Color32::from_rgb(236, 72, 153),  // Rose Pink
    Color32::from_rgb(132, 204, 22),  // Lime Green
    Color32::from_rgb(56, 189, 248),  // Cyan
];

/// Data model for a single KPI tile rendered by [`kpi_card_grid`].
#[derive(Debug, Clone)]
pub struct KpiItem<'a> {
    pub title: &'a str,
    pub value: String,
    pub subtitle: Option<String>,
    /// Optional semantic color for the value.
    pub accent: Option<Color32>,
}

fn card_fill(dark_mode: bool) -> Color32 {
    if dark_mode {
        Color32::from_rgb(25, 27, 33)
    } else {
        Color32::from_rgb(255, 255, 255)
    }
}

fn card_border(dark_mode: bool) -> Color32 {
    if dark_mode {
        Color32::from_rgb(43, 46, 54)
    } else {
        Color32::from_rgb(218, 225, 236)
    }
}

pub fn subtle_text_color(dark_mode: bool) -> Color32 {
    if dark_mode {
        MUTED_TEXT
    } else {
        Color32::from_rgb(82, 96, 118)
    }
}

/// Adapts semantic accent constants for high legibility (>= 4.5:1 contrast) on both dark and
/// light surfaces. In dark mode returns `color` unchanged; in light mode darkens bright accents.
pub fn semantic_color(color: Color32, dark_mode: bool) -> Color32 {
    if dark_mode {
        return color;
    }
    if color == WARN_AMBER {
        Color32::from_rgb(172, 102, 0)
    } else if color == INCOME_GREEN {
        Color32::from_rgb(21, 128, 61)
    } else if color == ACCENT_BLUE {
        Color32::from_rgb(29, 78, 216)
    } else if color == PURPLE_ACCENT {
        Color32::from_rgb(109, 40, 217)
    } else if color == SPEND_RED {
        Color32::from_rgb(185, 28, 28)
    } else if color == MUTED_TEXT {
        Color32::from_rgb(82, 96, 118)
    } else {
        color
    }
}

pub(super) fn display(text: impl Into<String>, size: f32) -> RichText {
    RichText::new(text)
        .family(egui::FontFamily::Name("Manrope".into()))
        .size(size)
}

pub(super) fn icon(text: &str) -> RichText {
    RichText::new(text)
        .family(egui::FontFamily::Name("Lucide".into()))
        .size(18.)
}

pub(super) fn hover_fill(ui: &Ui, response: &egui::Response) -> Color32 {
    let level = ui.ctx().animate_bool_with_time(
        response.id.with("hover"),
        response.hovered() || response.has_focus(),
        ui.ctx().global_style().animation_time.min(0.11),
    );
    if response.is_pointer_button_down_on() {
        ui.visuals().widgets.active.weak_bg_fill
    } else {
        ui.visuals()
            .widgets
            .hovered
            .weak_bg_fill
            .gamma_multiply(level)
    }
}

pub(super) fn quiet_button(ui: &mut Ui, button: egui::Button<'_>) -> egui::Response {
    let background = ui.painter().add(egui::Shape::Noop);
    let response = ui.add(button.fill(Color32::TRANSPARENT).stroke(Stroke::NONE));
    ui.painter().set(
        background,
        egui::Shape::rect_filled(response.rect, 8., hover_fill(ui, &response)),
    );
    response
}

pub(super) fn tab(ui: &mut Ui, label: &str, selected: bool) -> bool {
    let color = if selected {
        ui.visuals().text_color()
    } else {
        subtle_text_color(ui.visuals().dark_mode)
    };
    let response = quiet_button(
        ui,
        egui::Button::new(RichText::new(label).color(color).size(14.))
            .frame_when_inactive(false)
            .min_size(Vec2::new(0., 36.)),
    );
    if selected {
        ui.painter().line_segment(
            [response.rect.left_bottom(), response.rect.right_bottom()],
            Stroke::new(2., semantic_color(ACCENT_BLUE, ui.visuals().dark_mode)),
        );
    }
    response.clicked()
}

fn fonts(ctx: &egui::Context) {
    use egui::{FontData, FontDefinitions, FontFamily};
    let mut fonts = FontDefinitions::default();
    for (name, bytes) in [
        (
            "DM Sans",
            include_bytes!("../../assets/fonts/dm-sans.ttf").as_slice(),
        ),
        (
            "Manrope",
            include_bytes!("../../assets/fonts/manrope.ttf").as_slice(),
        ),
        (
            "Lucide",
            include_bytes!("../../assets/fonts/lucide.ttf").as_slice(),
        ),
    ] {
        fonts
            .font_data
            .insert(name.into(), FontData::from_static(bytes).into());
        let family = if name == "DM Sans" {
            FontFamily::Proportional
        } else {
            FontFamily::Name(name.into())
        };
        let mut stack = fonts.families[&FontFamily::Proportional].clone();
        stack.insert(0, name.into());
        fonts.families.insert(family, stack);
    }
    ctx.set_fonts(fonts);
}

pub fn apply_theme(ctx: &egui::Context, dark_mode: bool) {
    fonts(ctx);
    let mut visuals = if dark_mode {
        egui::Visuals::dark()
    } else {
        egui::Visuals::light()
    };

    visuals.interact_cursor = Some(egui::CursorIcon::PointingHand);
    if dark_mode {
        visuals.panel_fill = Color32::from_rgb(18, 20, 25);
        visuals.window_fill = Color32::from_rgb(25, 27, 33);
        visuals.extreme_bg_color = Color32::from_rgb(13, 16, 22);
        visuals.faint_bg_color = Color32::from_rgb(26, 31, 42);
        visuals.override_text_color = Some(Color32::from_rgb(232, 238, 247));
        visuals.selection.bg_fill = Color32::from_rgb(37, 52, 77);
        visuals.selection.stroke = Stroke::new(1.0_f32, ACCENT_BLUE);
        visuals.widgets.noninteractive.bg_stroke =
            Stroke::new(1.0_f32, Color32::from_rgb(43, 46, 54));
        visuals.widgets.inactive.bg_fill = Color32::from_rgb(30, 36, 48);
        visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(66, 77, 100));
        visuals.widgets.hovered.bg_fill = Color32::from_rgb(41, 50, 66);
        visuals.widgets.active.bg_fill = Color32::from_rgb(52, 65, 88);
    } else {
        visuals.panel_fill = Color32::from_rgb(246, 248, 252);
        visuals.window_fill = Color32::from_rgb(255, 255, 255);
        visuals.extreme_bg_color = Color32::from_rgb(246, 248, 252);
        visuals.faint_bg_color = Color32::from_rgb(239, 244, 250);
        visuals.override_text_color = Some(Color32::from_rgb(20, 26, 36));
        visuals.selection.bg_fill = Color32::from_rgb(214, 232, 255);
        visuals.selection.stroke = Stroke::new(1.0_f32, Color32::from_rgb(37, 99, 235));
        visuals.widgets.noninteractive.bg_stroke =
            Stroke::new(1.0_f32, Color32::from_rgb(210, 219, 232));
        visuals.widgets.inactive.bg_fill = Color32::from_rgb(235, 240, 247);
        visuals.widgets.inactive.bg_stroke = Stroke::new(1.0_f32, Color32::from_rgb(170, 182, 200));
        visuals.widgets.hovered.bg_fill = Color32::from_rgb(223, 231, 242);
        visuals.widgets.active.bg_fill = Color32::from_rgb(205, 217, 235);
    }

    visuals.widgets.inactive.weak_bg_fill = visuals.widgets.inactive.bg_fill;
    visuals.widgets.hovered.weak_bg_fill = visuals.widgets.hovered.bg_fill;
    visuals.widgets.active.weak_bg_fill = visuals.widgets.active.bg_fill;
    visuals.widgets.inactive.bg_stroke = visuals.widgets.noninteractive.bg_stroke;
    visuals.window_corner_radius = CornerRadius::same(12);
    visuals.widgets.inactive.corner_radius = CornerRadius::same(6);
    visuals.widgets.hovered.corner_radius = CornerRadius::same(6);
    visuals.widgets.active.corner_radius = CornerRadius::same(6);

    ctx.global_style_mut(|style| {
        style.visuals = visuals;
        for key in [egui::TextStyle::Body, egui::TextStyle::Button] {
            style
                .text_styles
                .insert(key, egui::FontId::proportional(14.));
        }
        style.spacing.item_spacing = egui::vec2(9.0, 8.0);
        style.spacing.button_padding = egui::vec2(10.0, 6.0);
        style.spacing.window_margin = egui::Margin::same(16);
        style.spacing.interact_size.y = 26.0;
    });
}

/// Shared chart styling: sparse, low-contrast gridlines (x grid off, coarse y grid).
/// Apply as `style_plot(Plot::new("id"))` before other `Plot` builder calls.
pub fn style_plot(plot: egui_plot::Plot) -> egui_plot::Plot {
    plot.show_grid(egui::Vec2b::new(false, true))
        .grid_spacing(egui::Rangef::new(90.0, 220.0))
}

pub fn kpi_card(ui: &mut Ui, title: &str, value: &str, subtitle: Option<&str>, accent: Color32) {
    let dark = ui.visuals().dark_mode;
    let bg = card_fill(dark);
    let border = card_border(dark);
    let sub_col = subtle_text_color(dark);
    let accent_col = semantic_color(accent, dark);

    egui::Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0_f32, border))
        .corner_radius(8.0)
        .inner_margin(egui::Margin::symmetric(14, 10))
        .show(ui, |ui| {
            ui.set_min_size(Vec2::new(165.0, 68.0));
            ui.label(RichText::new(title).size(12.0).color(sub_col));
            ui.add_space(2.0);
            ui.label(RichText::new(value).size(21.0).strong().color(accent_col));
            if let Some(sub) = subtitle {
                ui.add_space(2.0);
                ui.label(RichText::new(sub).size(12.0).color(sub_col));
            }
        });
}

/// Computes `(columns, card_width)` for a uniform responsive KPI card grid.
fn compute_kpi_grid_metrics(
    avail_width: f32,
    item_count: usize,
    min_card_width: f32,
    gap: f32,
) -> (usize, f32) {
    let avail = avail_width.max(1.0);
    let min_w = min_card_width.max(80.0);
    let max_cols = item_count.max(1) as f32;
    let mut cols = ((avail + gap) / (min_w + gap)).floor().clamp(1.0, max_cols) as usize;
    // Avoid a 3+1 orphan row when laying out 4 KPI cards at medium/compact widths.
    if item_count == 4 && cols == 3 {
        cols = 2;
    }
    let total_gaps = gap * (cols.saturating_sub(1) as f32);
    let card_w = ((avail - total_gaps) / cols as f32).max(80.0);
    (cols, card_w)
}

/// Lays out KPI items in uniform-width, uniform-height rows that adapt cleanly to window width.
pub fn kpi_card_grid(ui: &mut Ui, items: &[KpiItem<'_>], min_card_width: f32) {
    if items.is_empty() {
        return;
    }

    let gap = 10.0_f32;
    let margin_x: i8 = 14;
    let margin_y: i8 = 10;
    let stroke_w = 1.0_f32;
    let (cols, card_w) =
        compute_kpi_grid_metrics(ui.available_width(), items.len(), min_card_width, gap);

    let has_any_subtitle = items.iter().any(|item| item.subtitle.is_some());
    // Frame total horizontal chrome in egui is `2 * inner_margin + 2 * stroke.width`.
    let inner_w = (card_w - f32::from(margin_x) * 2.0 - stroke_w * 2.0)
        .floor()
        .max(40.0);
    let inner_h = if has_any_subtitle { 66.0_f32 } else { 50.0_f32 };

    let dark = ui.visuals().dark_mode;
    let bg = card_fill(dark);
    let border = card_border(dark);
    let sub_col = subtle_text_color(dark);

    for (row_idx, chunk) in items.chunks(cols).enumerate() {
        if row_idx > 0 {
            ui.add_space(gap);
        }
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            for item in chunk {
                let accent_col = item
                    .accent
                    .map(|c| semantic_color(c, dark))
                    .unwrap_or_else(|| ui.visuals().text_color());
                egui::Frame::new()
                    .fill(bg)
                    .stroke(Stroke::new(stroke_w, border))
                    .corner_radius(8.0)
                    .inner_margin(egui::Margin::symmetric(margin_x, margin_y))
                    .show(ui, |ui| {
                        ui.set_min_size(Vec2::new(inner_w, inner_h));
                        ui.set_max_width(inner_w);
                        ui.with_layout(egui::Layout::top_down(egui::Align::LEFT), |ui| {
                            ui.spacing_mut().item_spacing.y = 3.0;
                            ui.add(
                                egui::Label::new(
                                    RichText::new(item.title).size(12.0).color(sub_col),
                                )
                                .truncate(),
                            );
                            ui.add(
                                egui::Label::new(
                                    RichText::new(&item.value)
                                        .size(21.0)
                                        .strong()
                                        .color(accent_col),
                                )
                                .truncate(),
                            );
                            if let Some(ref sub) = item.subtitle {
                                ui.add(
                                    egui::Label::new(RichText::new(sub).size(12.0).color(sub_col))
                                        .truncate(),
                                )
                                .on_hover_text(sub);
                            }
                        });
                    });
            }
        });
    }
}

/// Renders two equal-width side-by-side columns when `available_width >= min_side_by_side_width`,
/// or stacks them vertically with 12px spacing when narrower.
pub fn responsive_two_columns(
    ui: &mut Ui,
    min_side_by_side_width: f32,
    left: impl FnOnce(&mut Ui),
    right: impl FnOnce(&mut Ui),
) {
    let avail = ui.available_width();
    if avail >= min_side_by_side_width {
        let gap = 14.0_f32;
        let col_w = ((avail - gap) * 0.5).floor().max(120.0);
        ui.horizontal_top(|ui| {
            ui.spacing_mut().item_spacing.x = gap;
            ui.allocate_ui_with_layout(
                Vec2::new(col_w, 0.0),
                egui::Layout::top_down(egui::Align::LEFT),
                |ui| {
                    ui.set_min_width(col_w);
                    ui.set_max_width(col_w);
                    left(ui);
                },
            );
            ui.allocate_ui_with_layout(
                Vec2::new(col_w, 0.0),
                egui::Layout::top_down(egui::Align::LEFT),
                |ui| {
                    ui.set_min_width(col_w);
                    ui.set_max_width(col_w);
                    right(ui);
                },
            );
        });
    } else {
        ui.vertical(|ui| {
            left(ui);
            ui.add_space(12.0);
            right(ui);
        });
    }
}

/// Rounded card container spanning the full available width with consistent padding, title,
/// and optional muted subtitle.
pub fn section_card(
    ui: &mut Ui,
    title: &str,
    subtitle: Option<&str>,
    add_contents: impl FnOnce(&mut Ui),
) {
    let dark = ui.visuals().dark_mode;
    let bg = card_fill(dark);
    let border = card_border(dark);
    let sub_col = subtle_text_color(dark);
    // If an earlier sibling overflowed its bounds, egui unions that overflow into
    // this ui's max_rect and available_width() becomes inflated (e.g. ~3000px on a
    // 1920px screen). Bound the card against the clip rect instead (right bound is
    // the CentralPanel 20px margin) so card width and contents stay correct.
    let card_right = ui
        .max_rect()
        .right()
        .min(ui.clip_rect().right() - 20.0)
        .max(ui.cursor().min.x);
    let outer =
        egui::Rect::from_min_max(ui.cursor().min, egui::Pos2::new(card_right, f32::INFINITY));
    let avail_w = (card_right - ui.cursor().min.x).max(0.0);
    let margin_x: i8 = 16;
    let margin_y: i8 = 12;
    let stroke_w = 1.0_f32;
    // Subtract both inner_margin and border stroke width on each side to prevent width creep.
    let inner_w = (avail_w - f32::from(margin_x) * 2.0 - stroke_w * 2.0)
        .floor()
        .max(0.0);

    ui.scope_builder(egui::UiBuilder::new().max_rect(outer), |ui| {
        egui::Frame::new()
            .fill(bg)
            .stroke(Stroke::new(stroke_w, border))
            .corner_radius(8.0)
            .inner_margin(egui::Margin::symmetric(margin_x, margin_y))
            .show(ui, |ui| {
                ui.set_width(inner_w);
                ui.label(display(title, 17.));
                if let Some(sub) = subtitle {
                    ui.label(RichText::new(sub).size(12.0).color(sub_col));
                }
                ui.add_space(8.0);
                add_contents(ui);
            });
    });
}

/// Draws a smooth rounded horizontal proportion/progress bar using the painter.
pub fn horizontal_bar_meter(ui: &mut Ui, fraction: f32, height: f32, fill: Color32, bg: Color32) {
    let clamped = if fraction.is_finite() {
        fraction.clamp(0.0, 1.0)
    } else {
        0.0
    };
    let bar_h = height.max(4.0);
    let desired_w = ui.available_width().max(24.0);
    let (rect, _response) = ui.allocate_exact_size(Vec2::new(desired_w, bar_h), Sense::hover());

    if ui.is_rect_visible(rect) {
        let radius = (bar_h * 0.5).min(6.0);
        let painter = ui.painter();
        painter.rect_filled(rect, radius, bg);
        if clamped > 0.0 {
            let fill_w = (rect.width() * clamped).clamp(2.0_f32.min(rect.width()), rect.width());
            let fill_rect = Rect::from_min_size(rect.min, Vec2::new(fill_w, rect.height()));
            painter.rect_filled(fill_rect, radius, fill);
        }
    }
}

pub fn status_badge(ui: &mut Ui, text: &str, color: Color32) {
    let dark = ui.visuals().dark_mode;
    let color = semantic_color(color, dark);
    let alpha = if dark { 36 } else { 26 };
    let fill = Color32::from_rgba_unmultiplied(color.r(), color.g(), color.b(), alpha);
    egui::Frame::new()
        .fill(fill)
        .stroke(Stroke::new(1.0_f32, color))
        .corner_radius(4.0)
        .inner_margin(egui::Margin::symmetric(6, 2))
        .show(ui, |ui| {
            ui.label(RichText::new(text).size(12.0).strong().color(color));
        });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn category_palette_has_ten_distinct_colors() {
        assert_eq!(CATEGORY_PALETTE.len(), 10);
        for (i, color) in CATEGORY_PALETTE.iter().enumerate() {
            for other in CATEGORY_PALETTE.iter().skip(i + 1) {
                assert_ne!(color, other);
            }
        }
    }

    #[test]
    fn kpi_grid_metrics_adapt_cleanly_across_widths() {
        // Wide screen fits all 4 cards on one row
        let (cols, w) = compute_kpi_grid_metrics(1000.0, 4, 180.0, 10.0);
        assert_eq!(cols, 4);
        assert!((w * 4.0 + 30.0 - 1000.0).abs() < 0.01);

        // Compact desktop width (~960px viewport -> ~720px content) uses balanced 2x2 instead of 3+1 orphan
        let (cols, w) = compute_kpi_grid_metrics(720.0, 4, 180.0, 10.0);
        assert_eq!(cols, 2);
        assert!((w * 2.0 + 10.0 - 720.0).abs() < 0.01);

        // 3 items at 720px still lay out as 3 columns on a single row
        let (cols, _) = compute_kpi_grid_metrics(720.0, 3, 180.0, 10.0);
        assert_eq!(cols, 3);

        // Medium width fits 2 columns
        let (cols, w) = compute_kpi_grid_metrics(420.0, 4, 180.0, 10.0);
        assert_eq!(cols, 2);
        assert!((w * 2.0 + 10.0 - 420.0).abs() < 0.01);

        // Very narrow clamps to 1 column
        let (cols, w) = compute_kpi_grid_metrics(150.0, 4, 180.0, 10.0);
        assert_eq!(cols, 1);
        assert!((w - 150.0).abs() < 0.01);
    }

    #[test]
    fn semantic_and_subtle_colors_adapt_for_light_mode_contrast() {
        assert_eq!(subtle_text_color(true), MUTED_TEXT);
        assert_eq!(subtle_text_color(false), Color32::from_rgb(82, 96, 118));

        // Dark mode preserves accent constants verbatim
        assert_eq!(semantic_color(WARN_AMBER, true), WARN_AMBER);
        assert_eq!(semantic_color(INCOME_GREEN, true), INCOME_GREEN);
        assert_eq!(semantic_color(ACCENT_BLUE, true), ACCENT_BLUE);
        assert_eq!(semantic_color(PURPLE_ACCENT, true), PURPLE_ACCENT);
        assert_eq!(semantic_color(SPEND_RED, true), SPEND_RED);
        assert_eq!(semantic_color(MUTED_TEXT, true), MUTED_TEXT);

        // Light mode maps bright accents to darkened high-contrast variants
        assert_eq!(
            semantic_color(WARN_AMBER, false),
            Color32::from_rgb(172, 102, 0)
        );
        assert_eq!(
            semantic_color(INCOME_GREEN, false),
            Color32::from_rgb(21, 128, 61)
        );
        assert_eq!(
            semantic_color(ACCENT_BLUE, false),
            Color32::from_rgb(29, 78, 216)
        );
        assert_eq!(
            semantic_color(PURPLE_ACCENT, false),
            Color32::from_rgb(109, 40, 217)
        );
        assert_eq!(
            semantic_color(SPEND_RED, false),
            Color32::from_rgb(185, 28, 28)
        );
        assert_eq!(
            semantic_color(MUTED_TEXT, false),
            Color32::from_rgb(82, 96, 118)
        );

        // Arbitrary custom colors pass through untouched
        let custom = Color32::from_rgb(12, 34, 56);
        assert_eq!(semantic_color(custom, true), custom);
        assert_eq!(semantic_color(custom, false), custom);
    }

    #[test]
    fn theme_and_layout_primitives_render_headlessly() {
        let ctx = egui::Context::default();
        for dark in [true, false] {
            apply_theme(&ctx, dark);
            let style = ctx.global_style();
            assert_eq!(style.spacing.item_spacing, egui::vec2(9.0, 8.0));
            assert_eq!(style.spacing.button_padding, egui::vec2(10.0, 6.0));
            assert_eq!(style.spacing.window_margin, egui::Margin::same(16));
            assert_eq!(style.spacing.interact_size.y, 26.0);
            assert!(style.visuals.widgets.inactive.bg_stroke.width >= 1.0);
            if !dark {
                assert_eq!(
                    style.visuals.extreme_bg_color,
                    Color32::from_rgb(246, 248, 252)
                );
            }

            for width in [600.0_f32, 960.0_f32, 1440.0_f32] {
                let raw = egui::RawInput {
                    screen_rect: Some(Rect::from_min_size(
                        egui::Pos2::ZERO,
                        Vec2::new(width, 720.0),
                    )),
                    ..Default::default()
                };
                let mut output = ctx.run_ui(raw, |ui| {
                    egui::CentralPanel::default().show(ui, |ui| {
                        let items = vec![
                            KpiItem {
                                title: "Total Spend",
                                value: "$1,234.56".into(),
                                subtitle: Some("+5% vs prev".into()),
                                accent: Some(SPEND_RED),
                            },
                            KpiItem {
                                title: "Saved",
                                value: "$2,500.00".into(),
                                subtitle: None,
                                accent: Some(INCOME_GREEN),
                            },
                        ];
                        kpi_card_grid(ui, &items, 180.0);
                        section_card(ui, "Breakdown", Some("Monthly overview"), |ui| {
                            horizontal_bar_meter(
                                ui,
                                0.65,
                                10.0,
                                CATEGORY_PALETTE[0],
                                Color32::from_rgb(40, 46, 58),
                            );
                        });
                        responsive_two_columns(
                            ui,
                            780.0,
                            |ui| {
                                ui.label("Left column");
                            },
                            |ui| {
                                ui.label("Right column");
                            },
                        );
                    });
                });
                output.textures_delta.clear();
            }
        }
    }
}
