use super::theme::{
    display, semantic_color, subtle_text_color, ACCENT_BLUE, INCOME_GREEN, SPEND_RED,
};
use crate::analytics::spending::{CumulativeSpendPoint, DetailedSpendingAnalysis};
use crate::models::format_cents;
use chrono::{Duration, NaiveDate};
use egui::{
    pos2, vec2, Align2, Color32, FontFamily, FontId, Mesh, Pos2, Rect, RichText, Sense, Shape,
    Stroke, Ui,
};

fn smooth(points: &[Pos2]) -> Vec<Pos2> {
    if points.len() > 160 || points.len() < 2 {
        return points.to_vec();
    }
    let mut out = vec![points[0]];
    for pair in points.windows(2) {
        let (a, b) = (pair[0], pair[1]);
        for n in 1..=8 {
            let t = n as f32 / 8.;
            out.push(pos2(
                a.x + (b.x - a.x) * t,
                a.y + (b.y - a.y) * t * t * (3. - 2. * t),
            ));
        }
    }
    out
}

fn shade(ui: &Ui, points: &[Pos2], rect: Rect, color: Color32) {
    let mut mesh = Mesh::default();
    for (i, p) in points.iter().enumerate() {
        let alpha = 0.25 * (rect.bottom() - p.y) / rect.height();
        mesh.colored_vertex(*p, color.gamma_multiply(alpha));
        mesh.colored_vertex(pos2(p.x, rect.bottom()), Color32::TRANSPARENT);
        let j = 2 * i as u32;
        if j > 0 {
            mesh.add_triangle(j - 2, j - 1, j);
            mesh.add_triangle(j - 1, j, j + 1);
        }
    }
    ui.painter().add(mesh);
}

fn line_chart(
    ui: &mut Ui,
    analysis: &DetailedSpendingAnalysis,
    start: NaiveDate,
    prior: NaiveDate,
) {
    let current = &analysis.cumulative_current;
    let previous = &analysis.cumulative_previous;
    if current.is_empty() {
        return;
    }
    let dark = ui.visuals().dark_mode;
    let blue = semantic_color(ACCENT_BLUE, dark);
    let muted = subtle_text_color(dark);
    let height = (ui.content_rect().height() * 0.24).clamp(160., 290.);
    let (area, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), height + 48.), Sense::hover());
    let rect = Rect::from_min_max(area.min + vec2(56., 14.), area.max - vec2(23., 34.));
    let range = current
        .iter()
        .chain(previous)
        .map(|p| p.cumulative_cents as f64 / 100.);
    let lo = range.clone().fold(0., f64::min);
    let hi = range.fold(1., f64::max);
    let rough = (hi - lo) / 5.;
    let scale = 10f64.powf(rough.log10().floor());
    let step = [1., 2., 2.5, 5., 10.]
        .into_iter()
        .map(|v| v * scale)
        .find(|s| *s >= rough)
        .unwrap_or(rough);
    let base = (lo / step).floor() * step;
    let ticks = ((hi - base) / step).ceil().max(1.) as usize;
    let y = |value: f64| {
        rect.bottom() - rect.height() * ((value - base) / (step * ticks as f64)) as f32
    };
    let days =
        |series: &[CumulativeSpendPoint]| series.last().map_or(1, |p| p.day_index).max(2) - 1;
    let x = |i: usize, series: &[CumulativeSpendPoint]| {
        rect.left() + rect.width() * i as f32 / days(series) as f32
    };
    let painter = ui.painter();
    for i in 0..=ticks {
        let v = base + i as f64 * step;
        let label = if v.abs() >= 1e6 {
            format!("${:.1}m", v / 1e6)
        } else if v.abs() >= 1000. {
            format!("${}k", v / 1000.)
        } else {
            format!("${v}")
        };
        painter.text(
            pos2(rect.left() - 12., y(v)),
            Align2::RIGHT_CENTER,
            label,
            FontId::proportional(12.),
            muted,
        );
        painter.extend(Shape::dashed_line(
            &[pos2(rect.left(), y(v)), pos2(rect.right(), y(v))],
            Stroke::new(1., muted.gamma_multiply(0.18)),
            3.,
            3.,
        ));
    }
    let labels = current.len().min(7);
    for n in 0..labels {
        let i = n * days(current) / (labels - 1).max(1);
        let d = start + Duration::days(i as i64);
        let fmt = if current.len() > 365 {
            "%b %y"
        } else {
            "%b %-d"
        };
        painter.text(
            pos2(x(i, current), rect.bottom() + 12.),
            Align2::CENTER_TOP,
            d.format(fmt),
            FontId::proportional(12.),
            muted,
        );
    }
    let points = |values: &[CumulativeSpendPoint]| {
        values
            .iter()
            .map(|p| {
                pos2(
                    x(p.day_index - 1, values),
                    y(p.cumulative_cents as f64 / 100.),
                )
            })
            .collect::<Vec<_>>()
    };
    let raw = points(current);
    let line = smooth(&raw);
    shade(ui, &line, rect, blue);
    if analysis.breakdown.prev_total_spend_cents > 0 && previous.len() > 1 {
        painter.extend(Shape::dashed_line(
            &smooth(&points(previous)),
            Stroke::new(1.6, muted),
            5.,
            5.,
        ));
    }
    painter.add(Shape::line(line, Stroke::new(2.7, blue)));
    let mut index = raw.len() - 1;
    if let Some(p) = response.hover_pos().filter(|p| rect.contains(*p)) {
        let nearest = |series: &[CumulativeSpendPoint]| {
            let day =
                ((p.x - rect.left()) / rect.width() * days(series) as f32).round() as usize + 1;
            series
                .partition_point(|v| v.day_index <= day)
                .saturating_sub(1)
        };
        index = nearest(current);
        painter.vline(raw[index].x, rect.y_range(), Stroke::new(1., muted));
        response.on_hover_ui(|ui| {
            for (date, series) in [(start, current), (prior, previous)] {
                if let Some(point) = series.get(nearest(series)) {
                    let day = date + Duration::days(point.day_index as i64 - 1);
                    ui.label(format!(
                        "Through {}     {}",
                        day.format("%b %-d, %Y"),
                        format_cents(point.cumulative_cents)
                    ));
                }
            }
        });
    }
    painter.circle_filled(raw[index], 9., blue.gamma_multiply(0.2));
    painter.circle(
        raw[index],
        4.5,
        blue,
        Stroke::new(1.5, ui.visuals().panel_fill),
    );
}

pub(super) fn summary(
    ui: &mut Ui,
    analysis: &DetailedSpendingAnalysis,
    earliest: NaiveDate,
    prior: NaiveDate,
) {
    let b = &analysis.breakdown;
    let dark = ui.visuals().dark_mode;
    let muted = subtle_text_color(dark);
    let delta = b.total_spend_cents - b.prev_total_spend_cents;
    let period =
        |a: NaiveDate, z: NaiveDate| format!("{} – {}", a.format("%b %-d"), z.format("%b %-d, %Y"));
    ui.add_space(9.);
    ui.label(RichText::new("Total spent").color(muted));
    let total = format_cents(b.total_spend_cents);
    ui.horizontal(|ui| {
        ui.spacing_mut().item_spacing.x = 0.;
        if let Some((whole, cents)) = total.rsplit_once('.') {
            ui.label(display(whole, 46.));
            ui.label(display(format!(".{cents}"), 46.).color(muted));
        } else {
            ui.label(display(total, 46.));
        }
    });
    let previous_days = analysis.cumulative_previous.len();
    let average = format_cents(analysis.daily_avg_cents);
    let comparison =
        crate::analytics::spending::per_days(b.prev_total_spend_cents, previous_days, 1)
            .filter(|_| earliest <= prior && b.prev_total_spend_cents > 0);
    ui.horizontal_wrapped(|ui| {
        ui.label(display(format!("{average} / day"), 18.));
        if let Some(previous) = comparison {
            let change = analysis.daily_avg_cents - previous;
            let text = match change.cmp(&0) {
                std::cmp::Ordering::Equal => "unchanged".to_owned(),
                std::cmp::Ordering::Greater => format!("{} more per day", format_cents(change)),
                std::cmp::Ordering::Less => format!("{} less per day", format_cents(-change)),
            };
            ui.label(
                RichText::new(format!(
                    "Previously {} / day  ·  {text}",
                    format_cents(previous)
                ))
                .color(muted),
            );
        }
    })
    .response
    .on_hover_text(
        "Total spending divided by calendar days in each period, including days you spent nothing.",
    );
    ui.horizontal_wrapped(|ui| {
        if b.prev_total_spend_cents > 0 && earliest <= prior {
            let accent = semantic_color(if delta > 0 { SPEND_RED } else { INCOME_GREEN }, dark);
            ui.label(
                RichText::new(format!(
                    "{:+.1}%",
                    100. * delta as f64 / b.prev_total_spend_cents as f64
                ))
                .color(accent),
            );
            let text = if delta == 0 {
                "Same as the prior period".to_owned()
            } else {
                format!(
                    "{} {} than the prior period",
                    format_cents(delta.abs()),
                    if delta > 0 { "more" } else { "less" }
                )
            };
            ui.label(RichText::new(text).color(muted));
        } else {
            ui.label(RichText::new("Add earlier statements to compare spending.").color(muted));
        }
        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
            let mut legend = |text: String, dashed: bool| {
                ui.label(RichText::new(text).size(12.).color(muted));
                let (r, _) = ui.allocate_exact_size(vec2(20., 10.), Sense::hover());
                let segment = [r.left_center(), r.right_center()];
                if dashed {
                    ui.painter().extend(Shape::dashed_line(
                        &segment,
                        Stroke::new(1.5, muted),
                        4.,
                        3.,
                    ));
                } else {
                    ui.painter()
                        .line_segment(segment, Stroke::new(2., semantic_color(ACCENT_BLUE, dark)));
                }
            };
            if b.prev_total_spend_cents > 0 {
                let end = prior
                    + Duration::days(
                        analysis
                            .cumulative_previous
                            .last()
                            .map_or(1, |p| p.day_index) as i64
                            - 1,
                    );
                legend(period(prior, end), true);
            }
            legend(period(b.start_date, b.end_date), false);
        });
    });
    line_chart(ui, analysis, b.start_date, prior);
    ui.add_space(6.);
    ui.separator();
}

fn category_style(label: &str) -> (&'static str, Color32) {
    let s = label.to_lowercase();
    if s.contains("grocer") {
        ("\u{e4ee}", Color32::from_rgb(101, 198, 161))
    } else if s.contains("food") || s.contains("dining") {
        ("\u{e2f5}", Color32::from_rgb(241, 165, 121))
    } else if s.contains("shopping") {
        ("\u{e15e}", Color32::from_rgb(178, 154, 246))
    } else if s.contains("housing") || s.contains("rent") {
        ("\u{e0f8}", ACCENT_BLUE)
    } else if s.contains("transport") {
        ("\u{e501}", Color32::from_rgb(101, 200, 217))
    } else if s.contains("health") {
        ("\u{e371}", Color32::from_rgb(239, 166, 129))
    } else if s.contains("entertainment") {
        ("\u{e29a}", Color32::from_rgb(230, 144, 169))
    } else {
        ("\u{e182}", ACCENT_BLUE)
    }
}

pub(super) fn mark(ui: &Ui, center: Pos2, label: &str) -> Color32 {
    let (glyph, color) = category_style(label);
    let p = ui.painter();
    p.rect_filled(
        Rect::from_center_size(center, vec2(34., 34.)),
        10.,
        color.gamma_multiply(0.13),
    );
    let ink = if ui.visuals().dark_mode {
        color
    } else {
        color.lerp_to_gamma(Color32::BLACK, 0.4)
    };
    p.text(
        center,
        Align2::CENTER_CENTER,
        glyph,
        FontId::new(17., FontFamily::Name("Lucide".into())),
        ink,
    );
    color
}

pub(super) fn row(ui: &mut Ui, height: f32) -> egui::Response {
    let (rect, response) =
        ui.allocate_exact_size(vec2(ui.available_width(), height), Sense::click());
    ui.painter()
        .rect_filled(rect, 8., super::theme::hover_fill(ui, &response));
    response.on_hover_cursor(egui::CursorIcon::PointingHand)
}

pub(super) fn label(ui: &Ui, at: Pos2, width: f32, text: &str, size: f32, color: Color32) {
    let mut job =
        egui::text::LayoutJob::simple_singleline(text.into(), FontId::proportional(size), color);
    job.wrap = egui::text::TextWrapping::truncate_at_width(width.max(1.));
    let galley = ui.painter().layout_job(job);
    ui.painter()
        .galley(at - vec2(0., galley.size().y / 2.), galley, color);
}

pub(super) fn lists(
    ui: &mut Ui,
    analysis: &DetailedSpendingAnalysis,
    category: &mut Option<Option<i64>>,
    txn: &mut Option<i64>,
    all: &mut bool,
) {
    let muted = subtle_text_color(ui.visuals().dark_mode);
    let fg = ui.visuals().text_color();
    let gap = if ui.available_width() < 860. {
        28.
    } else {
        62.
    };
    ui.add_space(10.);
    ui.scope(|ui| {
        ui.spacing_mut().item_spacing.x = gap;
        ui.columns(2, |cols| {
            let ui = &mut cols[0];
            ui.horizontal(|ui| {
                ui.label(display("Spending by category", 18.));
            });
            let items = &analysis.breakdown.categories;
            let max = items.first().map_or(1, |c| c.spend_cents.max(1)) as f32;
            for c in items.iter().take(7) {
                let r = row(ui, 50.);
                let mid = r.rect.center();
                let left = r.rect.left_center();
                let right = r.rect.right_center();
                let color = mark(ui, left + vec2(17., 0.), &c.category_name);
                let width = r.rect.width();
                let text_w = (width * 0.30).clamp(96., 165.);
                let short = c
                    .category_name
                    .rsplit(" > ")
                    .next()
                    .unwrap_or(&c.category_name);
                label(ui, left + vec2(44., 0.), text_w, short, 14., fg);
                let bar = Rect::from_min_max(
                    pos2(left.x + text_w + 50., mid.y - 3.),
                    right - vec2(136., -3.),
                );
                if bar.width() > 12. {
                    ui.painter().rect_filled(
                        bar,
                        3.,
                        ui.visuals().widgets.noninteractive.bg_stroke.color,
                    );
                    ui.painter().rect_filled(
                        Rect::from_min_size(
                            bar.min,
                            vec2(bar.width() * c.spend_cents as f32 / max, 6.),
                        ),
                        3.,
                        color,
                    );
                }
                ui.painter().text(
                    right - vec2(48., 0.),
                    Align2::RIGHT_CENTER,
                    format_cents(c.spend_cents),
                    FontId::proportional(14.),
                    fg,
                );
                ui.painter().text(
                    right,
                    Align2::RIGHT_CENTER,
                    format!("{:.0}%", c.share_pct),
                    FontId::proportional(13.),
                    muted,
                );
                if r.on_hover_text(&c.category_name).clicked() {
                    *category = Some(c.category_id);
                }
            }
            let ui = &mut cols[1];
            ui.horizontal(|ui| {
                ui.label(display("Recent transactions", 18.));
                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                    *all = ui.link("View all").clicked();
                });
            });
            for t in &analysis.recent {
                let r = row(ui, 50.);
                let left = r.rect.left_center();
                let right = r.rect.right_center();
                mark(ui, left + vec2(17., 0.), &t.category_name);
                label(
                    ui,
                    left + vec2(44., -9.),
                    r.rect.width() - 197.,
                    &t.merchant_name,
                    14.,
                    fg,
                );
                label(
                    ui,
                    left + vec2(44., 10.),
                    r.rect.width() - 197.,
                    super::accounts::short_name(&t.account_label),
                    12.,
                    muted,
                );
                ui.painter().text(
                    right - vec2(99., 0.),
                    Align2::RIGHT_CENTER,
                    t.txn_date.format("%b %-d"),
                    FontId::proportional(13.),
                    muted,
                );
                ui.painter().text(
                    right,
                    Align2::RIGHT_CENTER,
                    format_cents(-t.amount_cents),
                    FontId::proportional(14.),
                    fg,
                );
                if r.on_hover_text(&t.merchant_name).clicked() {
                    *txn = Some(t.txn_id);
                }
            }
        });
    });
}
