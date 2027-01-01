use crate::analytics::burn::{compute_burn, BurnReport, BurnWindow};
use crate::analytics::cashflow::{compute_cash_flow, CashFlowSummary};
use crate::models::format_cents;
use crate::ui::theme::{
    kpi_card_grid, section_card, semantic_color, style_plot, KpiItem, ACCENT_BLUE, INCOME_GREEN,
    MUTED_TEXT, PURPLE_ACCENT, SPEND_RED, WARN_AMBER,
};
use crate::ui::FinanceApp;
use egui::{Color32, RichText, Stroke, Ui};
use egui_plot::{Bar, BarChart, Corner, HLine, Legend, Line, LineStyle, Plot, PlotPoints};
use std::collections::HashSet;

fn savings_rate_accent(rate: f64) -> Color32 {
    if rate < 10.0 {
        SPEND_RED
    } else if rate < 20.0 {
        WARN_AMBER
    } else {
        INCOME_GREEN
    }
}

fn format_axis_dollars(val: f64) -> String {
    if !val.is_finite() {
        return String::new();
    }
    if val.abs() < 0.5 {
        return "$0".into();
    }
    let sign = if val < 0.0 { "-" } else { "" };
    let abs = val.abs();
    if abs >= 1_000_000.0 {
        let m = abs / 1_000_000.0;
        if (m - m.round()).abs() < 0.05 {
            format!("{}${:.0}M", sign, m.round())
        } else {
            format!("{}${:.1}M", sign, m)
        }
    } else if abs >= 10_000.0 {
        let k = abs / 1_000.0;
        if (k - k.round()).abs() < 0.05 {
            format!("{}${:.0}k", sign, k.round())
        } else {
            format!("{}${:.1}k", sign, k)
        }
    } else {
        let rounded = abs.round() as u64;
        if rounded >= 1000 {
            format!("{}${},{:03}", sign, rounded / 1000, rounded % 1000)
        } else {
            format!("{}${}", sign, rounded)
        }
    }
}

fn subtle_text_color(dark: bool) -> Color32 {
    if dark {
        MUTED_TEXT
    } else {
        Color32::from_rgb(82, 96, 118)
    }
}

struct BurnCache {
    revision: u64,
    window: BurnWindow,
    burn: BurnReport,
    cash_flow: CashFlowSummary,
    latest_txn_date: Option<chrono::NaiveDate>,
}

/// A "YYYY-MM" month is partial when it is the latest month in the series and the
/// latest transaction date falls before that month's last day.
fn partial_month_label(
    month: &str,
    is_last: bool,
    latest_txn_date: Option<chrono::NaiveDate>,
) -> String {
    let partial = is_last
        && latest_txn_date.is_some_and(|d| {
            chrono::NaiveDate::parse_from_str(&format!("{}-01", month), "%Y-%m-%d")
                .ok()
                .and_then(|first| first.checked_add_months(chrono::Months::new(1)))
                .is_some_and(|next| d < next - chrono::Duration::days(1))
        });
    if partial {
        format!("{} (partial)", month)
    } else {
        month.to_string()
    }
}

pub struct BurnScreenState {
    pub window_months: usize,
    pub outlier_threshold_dollars: f64,
    pub excluded_categories: HashSet<i64>,
    cache: Option<BurnCache>,
}

impl Default for BurnScreenState {
    fn default() -> Self {
        Self {
            window_months: 12,
            outlier_threshold_dollars: 500.0,
            excluded_categories: HashSet::new(),
            cache: None,
        }
    }
}

pub fn show(app: &mut FinanceApp, ui: &mut Ui) {
    egui::ScrollArea::vertical()
        .id_salt("burn_screen_vscroll")
        .show(ui, |ui| {
            // Controls strip — wraps cleanly at 960px
            ui.horizontal_wrapped(|ui| {
                ui.label("Spending history:");
                for (m, lbl) in [
                    (3, "3M"),
                    (6, "6M"),
                    (12, "12M"),
                    (24, "2Y"),
                    (36, "3Y"),
                    (60, "5Y"),
                ] {
                    if ui
                        .selectable_label(app.burn_state.window_months == m, lbl)
                        .clicked()
                    {
                        app.burn_state.window_months = m;
                    }
                }
            });
            ui.collapsing("Adjust the spending estimate",|ui|{
                ui.horizontal_wrapped(|ui|{
                    ui.spacing_mut().slider_width = 110.0;
                    ui.add(
                        egui::Slider::new(&mut app.burn_state.window_months, 3..=60).text("mo"),
                    );
                ui.label("Outlier cap ($):");
                ui.add(
                    egui::DragValue::new(&mut app.burn_state.outlier_threshold_dollars)
                        .speed(25.0)
                        .range(50.0..=25_000.0),
                );
                });

            // Collapsible category exclusions
            egui::CollapsingHeader::new(format!(
                "Exclude categories from this estimate ({} excluded)",
                app.burn_state.excluded_categories.len()
            ))
            .show(ui, |ui| {
                let categories = app.db.list_categories().unwrap_or_default();
                let cat_map = app.db.category_display_map().unwrap_or_default();
                ui.horizontal_wrapped(|ui| {
                    for c in &categories {
                        if let Some(lbl) = cat_map.get(&c.id) {
                            let mut checked = app.burn_state.excluded_categories.contains(&c.id);
                            if ui.checkbox(&mut checked, lbl).changed() {
                                if checked {
                                    app.burn_state.excluded_categories.insert(c.id);
                                } else {
                                    app.burn_state.excluded_categories.remove(&c.id);
                                }
                            }
                        }
                    }
                });
            });

            });
            let mut window = BurnWindow {
                months: app.burn_state.window_months,
                excluded_category_ids: app
                    .burn_state
                    .excluded_categories
                    .iter()
                    .copied()
                    .collect(),
                outlier_threshold_cents: (app.burn_state.outlier_threshold_dollars * 100.0).round()
                    as i64,
            };

            window.excluded_category_ids.sort_unstable();
            if app.burn_state.cache.as_ref().is_none_or(|cache| {
                cache.revision != app.db_revision || cache.window != window
            }) {
                let burn = match compute_burn(&app.db, &window) {
                    Ok(b) => b,
                    Err(e) => {
                        ui.label(
                            RichText::new(format!("Burn analytics error: {}", e)).color(SPEND_RED),
                        );
                        return;
                    }
                };
                let cash_flow = match compute_cash_flow(&app.db, burn.essential_monthly_cents) {
                    Ok(cf) => cf,
                    Err(e) => {
                        ui.label(
                            RichText::new(format!("Cash flow analytics error: {}", e))
                                .color(SPEND_RED),
                        );
                        return;
                    }
                };

                let latest_txn_date = app
                    .db
                    .conn()
                    .query_row("SELECT MAX(txn_date) FROM transactions", [], |r| {
                        r.get::<_, Option<chrono::NaiveDate>>(0)
                    })
                    .ok()
                    .flatten();
                app.burn_state.cache = Some(BurnCache {
                    revision: app.db_revision,
                    window,
                    burn,
                    cash_flow,
                    latest_txn_date,
                });
            }
            let Some(cache) = app.burn_state.cache.as_ref() else {
                return;
            };
            let burn = &cache.burn;
            let cf = &cache.cash_flow;

            ui.add_space(10.0);
            if cache.latest_txn_date.is_none(){
                ui.label("Add your bank and card statements to compare income with expenses.");
                if ui.button("Add statements").clicked(){app.active_screen=super::Screen::Import;}
                return;
            }
            let saved=cf.trailing_12m_avg_monthly_savings_cents;
            ui.horizontal_wrapped(|ui|{
                if cf.trailing_12m_income_cents<=0{
                    ui.strong("No income found. Add the account where you get paid before judging savings.");
                    if ui.link("Add statements").clicked(){app.active_screen=super::Screen::Import;}
                }else{
                    let n=cf.monthly.len().min(12);
                    ui.strong(format!("{} {} per month on average · {} {} of data",
                        if saved<0{"You spent more than you earned by"}else{"You kept"},
                        format_cents(saved.abs()),n,if n==1{"month"}else{"months"}));
                    if saved<=0{
                        if ui.link("Set a spending limit").clicked(){
                            app.spending_state.active_tab=super::spending_screen::SpendingSubTab::Budgets;
                            app.active_screen=super::Screen::Spending;
                        }
                    }else if ui.link("Plan a savings goal").clicked(){app.active_screen=super::Screen::Goals;}
                }
            });
            ui.label(RichText::new("Savings are income minus spending. Matched transfers don’t count. The history controls above only change spending estimates.").color(subtle_text_color(ui.visuals().dark_mode)));
            ui.add_space(6.);

            let wants_monthly = (burn.gross_monthly_cents - burn.essential_monthly_cents).max(0);
            let wants_pct = if burn.gross_monthly_cents > 0 {
                wants_monthly as f64 / burn.gross_monthly_cents as f64 * 100.0
            } else {
                0.0
            };
            let savings_accent = cf.trailing_12m_savings_rate_pct.map(savings_rate_accent);
            let kpis = [
                KpiItem {
                    title: "Yearly spending pace",
                    value: format_cents(burn.gross_monthly_cents.saturating_mul(12)),
                    subtitle: Some(format!(
                        "{} / mo · {} / day",
                        format_cents(burn.gross_monthly_cents),
                        format_cents(burn.gross_monthly_cents / 30)
                    )),
                    accent: Some(if cf.trailing_12m_saved_cents < 0 { SPEND_RED } else { WARN_AMBER }),
                },
                KpiItem {
                    title: "Wants per month",
                    value: format_cents(wants_monthly),
                    subtitle: Some(format!("{wants_pct:.0}% of spend · {} / yr",
                        format_cents(wants_monthly.saturating_mul(12))
                    )),
                    accent: if wants_pct > 40.0 { Some(SPEND_RED) } else if wants_pct > 25.0 { Some(WARN_AMBER) } else { None },
                },
                KpiItem {
                    title: "Essentials per month",
                    value: format_cents(burn.essential_monthly_cents),
                    subtitle: Some("Needs only (housing, food, transit)".into()),
                    accent: None,
                },
                KpiItem {
                    title: "Savings rate",
                    value: cf
                        .trailing_12m_savings_rate_pct
                        .map(|r| format!("{:.1}%", r))
                        .unwrap_or_else(|| "—".into()),
                    subtitle: Some(format!(
                        "Saved: {}/mo",
                        format_cents(cf.trailing_12m_avg_monthly_savings_cents)
                    )),
                    accent: savings_accent,
                },
                KpiItem {
                    title: "Essentials covered",
                    value: cf
                        .runway_months
                        .map(|m| format!("{:.1} mo", m))
                        .unwrap_or_else(|| "—".into()),
                    subtitle: Some(format!(
                        "Liquid savings {} ÷ essential spending",
                        format_cents(cf.liquid_assets_cents)
                    )),
                    accent: cf.runway_months.and_then(|months| {
                        if months < 0.0 { Some(SPEND_RED) } else { savings_accent }
                    }),
                },
            ];
            kpi_card_grid(ui, &kpis, 185.0);

            ui.add_space(12.0);

            // Monthly Burn & 3-Month Rolling Trend Card
            let subtle_col = subtle_text_color(ui.visuals().dark_mode);
            section_card(
                ui,
                "Monthly Burn & 3-Month Rolling Trend",
                Some("Monthly spending, essentials, the typical month, and a 3-month rolling average."),
                |ui| {
                    if burn.monthly_series.is_empty() {
                        ui.label(
                            RichText::new("Import statements to view monthly burn trends.")
                                .color(subtle_col),
                        );
                    } else {
                        let months: Vec<String> = burn
                            .monthly_series
                            .iter()
                            .enumerate()
                            .map(|(i, p)| {
                                partial_month_label(
                                    &p.month,
                                    i + 1 == burn.monthly_series.len(),
                                    cache.latest_txn_date,
                                )
                            })
                            .collect();
                        let gross_pts: PlotPoints = burn
                            .monthly_series
                            .iter()
                            .enumerate()
                            .map(|(i, p)| [i as f64, p.gross_cents as f64 / 100.0])
                            .collect();
                        let essential_pts: PlotPoints = burn
                            .monthly_series
                            .iter()
                            .enumerate()
                            .map(|(i, p)| [i as f64, p.essential_cents as f64 / 100.0])
                            .collect();
                        let trimmed_pts: PlotPoints = burn
                            .monthly_series
                            .iter()
                            .enumerate()
                            .map(|(i, p)| [i as f64, p.trimmed_cents as f64 / 100.0])
                            .collect();
                        let rolling_pts: PlotPoints = burn
                            .monthly_series
                            .iter()
                            .enumerate()
                            .map(|(i, p)| [i as f64, p.rolling_3m_gross_cents as f64 / 100.0])
                            .collect();

                        let dark = ui.visuals().dark_mode;
                        style_plot(Plot::new("burn_trend_plot"))
                            .height(230.0)
                            .allow_scroll(false)
                            .legend(Legend::default().position(Corner::LeftTop))
                            .y_axis_formatter(|mark, _| format_axis_dollars(mark.value))
                            .x_axis_formatter(move |mark, _| {
                                let idx = mark.value.round() as isize;
                                if (mark.value - idx as f64).abs() < 0.01
                                    && idx >= 0
                                    && (idx as usize) < months.len()
                                {
                                    months[idx as usize].clone()
                                } else {
                                    String::new()
                                }
                            })
                            .show(ui, |plot_ui| {
                                plot_ui.line(
                                    Line::new("", gross_pts)
                                        .name("Monthly spending")
                                        .color(SPEND_RED)
                                        .width(2.5)
                                        .fill(0.0)
                                        .fill_alpha(0.14),
                                );
                                plot_ui.line(
                                    Line::new("", rolling_pts)
                                        .name("3M Rolling Avg")
                                        .color(PURPLE_ACCENT)
                                        .width(2.5)
                                        .fill(0.0)
                                        .fill_alpha(0.14),
                                );
                                plot_ui.line(
                                    Line::new("", trimmed_pts)
                                        .name("Typical month")
                                        .color(ACCENT_BLUE)
                                        .width(2.5),
                                );
                                plot_ui.line(
                                    Line::new("", essential_pts)
                                        .name("Essentials")
                                        .color(WARN_AMBER)
                                        .width(2.5),
                                );
                                plot_ui.hline(
                                    HLine::new("Window average", burn.gross_monthly_cents as f64 / 100.0)
                                        .color(semantic_color(MUTED_TEXT, dark))
                                        .width(1.5)
                                        .style(LineStyle::dashed_dense()),
                                );
                            });
                    }
                },
            );

            ui.add_space(12.0);

            // Monthly Income vs Spending vs Saved Card
            section_card(
                ui,
                "Monthly Cash Flow (Income vs Spending vs Saved)",
                Some("Monthly inflows, outflows, net savings, and trailing savings rate."),
                |ui| {
                    if cf.monthly.is_empty() {
                        ui.label(
                            RichText::new("No monthly cash flow data yet.").color(subtle_col),
                        );
                    } else {
                        let cf_months: Vec<String> = cf
                            .monthly
                            .iter()
                            .enumerate()
                            .map(|(i, m)| {
                                partial_month_label(
                                    &m.month,
                                    i + 1 == cf.monthly.len(),
                                    cache.latest_txn_date,
                                )
                            })
                            .collect();
                        let dark = ui.visuals().dark_mode;
                        let bar = |x, cents, color| {
                            let color = semantic_color(color, dark);
                            Bar::new(x, cents as f64 / 100.0)
                                .width(0.22)
                                .fill(color.gamma_multiply(0.55))
                                .stroke(Stroke::new(1.0, color))
                        };
                        let inc_bars: Vec<Bar> = cf
                            .monthly
                            .iter()
                            .enumerate()
                            .map(|(i, m)| {
                                bar(i as f64 - 0.22, m.income_cents, INCOME_GREEN)
                            })
                            .collect();
                        let spend_bars: Vec<Bar> = cf
                            .monthly
                            .iter()
                            .enumerate()
                            .map(|(i, m)| {
                                bar(i as f64, m.spending_cents, SPEND_RED)
                            })
                            .collect();
                        let saved_bars: Vec<Bar> = cf
                            .monthly
                            .iter()
                            .enumerate()
                            .map(|(i, m)| {
                                bar(i as f64 + 0.22, m.saved_cents, ACCENT_BLUE)
                            })
                            .collect();

                        style_plot(Plot::new("cashflow_bars_plot"))
                            .height(220.0)
                            .allow_scroll(false)
                            .legend(Legend::default().position(Corner::LeftTop))
                            .y_axis_formatter(|mark, _| format_axis_dollars(mark.value))
                            .x_axis_formatter(move |mark, _| {
                                let idx = mark.value.round() as isize;
                                if (mark.value - idx as f64).abs() < 0.01
                                    && idx >= 0
                                    && (idx as usize) < cf_months.len()
                                {
                                    cf_months[idx as usize].clone()
                                } else {
                                    String::new()
                                }
                            })
                            .show(ui, |plot_ui| {
                                plot_ui.bar_chart(
                                    BarChart::new("", inc_bars).color(INCOME_GREEN).name("Income"),
                                );
                                plot_ui.bar_chart(
                                    BarChart::new("", spend_bars).color(SPEND_RED).name("Spending"),
                                );
                                plot_ui.bar_chart(
                                    BarChart::new("", saved_bars).color(ACCENT_BLUE).name("Saved"),
                                );
                            });

                        ui.add_space(10.0);
                        egui::ScrollArea::horizontal()
                            .id_salt("cashflow_table_hscroll")
                            .show(ui, |ui| {
                                egui::Grid::new("cashflow_table")
                                    .striped(true)
                                    .num_columns(5)
                                    .spacing([18.0, 5.0])
                                    .show(ui, |ui| {
                                        ui.strong("Month");
                                        ui.strong("Income");
                                        ui.strong("Spending");
                                        ui.strong("Saved");
                                        ui.strong("Savings Rate");
                                        ui.end_row();
                                        let n_months = cf.monthly.len();
                                        for (i, m) in cf.monthly.iter().enumerate().rev().take(24) {
                                            ui.label(partial_month_label(
                                                &m.month,
                                                i + 1 == n_months,
                                                cache.latest_txn_date,
                                            ));
                                            ui.label(
                                                RichText::new(format_cents(m.income_cents))
                                                    .color(INCOME_GREEN),
                                            );
                                            ui.label(format_cents(m.spending_cents));
                                            let sc = if m.saved_cents >= 0 {
                                                ACCENT_BLUE
                                            } else {
                                                SPEND_RED
                                            };
                                            ui.label(
                                                RichText::new(format_cents(m.saved_cents))
                                                    .color(sc),
                                            );
                                            ui.label(
                                                m.savings_rate_pct
                                                    .map(|r| format!("{:.1}%", r))
                                                    .unwrap_or_else(|| "—".into()),
                                            );
                                            ui.end_row();
                                        }
                                    });
                            });
                    }
                },
            );
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::AppConfig;
    use crate::crypto::{KeySource, MasterKey};
    use crate::db::{Database, NewTransaction};
    use crate::models::{AccountType, CategorySource};
    use crate::ui::Screen;
    use chrono::NaiveDate;

    #[test]
    fn format_axis_dollars_formats_cleanly() {
        assert_eq!(format_axis_dollars(0.0), "$0");
        assert_eq!(format_axis_dollars(-0.0), "$0");
        assert_eq!(format_axis_dollars(500.0), "$500");
        assert_eq!(format_axis_dollars(2500.0), "$2,500");
        assert_eq!(format_axis_dollars(-2500.0), "-$2,500");
        assert_eq!(format_axis_dollars(10_000.0), "$10k");
        assert_eq!(format_axis_dollars(12_500.0), "$12.5k");
        assert_eq!(format_axis_dollars(1_200_000.0), "$1.2M");
    }

    #[test]
    fn savings_rate_accent_marks_urgency_thresholds() {
        assert_eq!(savings_rate_accent(-2.0), SPEND_RED);
        assert_eq!(savings_rate_accent(9.9), SPEND_RED);
        assert_eq!(savings_rate_accent(10.0), WARN_AMBER);
        assert_eq!(savings_rate_accent(19.9), WARN_AMBER);
        assert_eq!(savings_rate_accent(20.0), INCOME_GREEN);
    }

    #[test]
    fn burn_screen_renders_cleanly_across_resolutions() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = AppConfig::from_data_dir(tmp.keep());
        let db = Database::open_in_memory().unwrap();
        let acc = db
            .upsert_account("RBC", AccountType::Chequing, "9999", None, "CAD")
            .unwrap();
        let groc = db
            .find_category_by_path("Food > Groceries")
            .unwrap()
            .unwrap();
        let income = db
            .find_category_by_path("Income > Salary")
            .unwrap()
            .or_else(|| db.find_category_by_path("Income").unwrap())
            .unwrap();

        for month in 1..=6 {
            db.insert_transaction_dedup(&NewTransaction {
                account_id: acc.id,
                statement_id: None,
                txn_date: NaiveDate::from_ymd_opt(2025, month, 1).unwrap(),
                post_date: None,
                amount_cents: 500_000,
                raw_description: "PAYROLL DIRECT DEPOSIT".into(),
                clean_description: "Payroll".into(),
                merchant_id: None,
                category_id: Some(income.id),
                category_source: CategorySource::User,
                confidence: 1.0,
                transfer_group_id: None,
                fingerprint: format!("fp-burn-inc-{}", month),
                reference: None,
                fx_amount: None,
                fx_currency: None,
                source_page: None,
                source_line: None,
                merchant_city: None,
                merchant_province: None,
                merchant_country: None,
            })
            .unwrap();
            db.insert_transaction_dedup(&NewTransaction {
                account_id: acc.id,
                statement_id: None,
                txn_date: NaiveDate::from_ymd_opt(2025, month, 10).unwrap(),
                post_date: None,
                amount_cents: -120_000,
                raw_description: "GROCERY STORE".into(),
                clean_description: "Grocery Store".into(),
                merchant_id: None,
                category_id: Some(groc.id),
                category_source: CategorySource::User,
                confidence: 1.0,
                transfer_group_id: None,
                fingerprint: format!("fp-burn-exp-{}", month),
                reference: None,
                fx_amount: None,
                fx_currency: None,
                source_page: None,
                source_line: None,
                merchant_city: None,
                merchant_province: None,
                merchant_country: None,
            })
            .unwrap();
        }

        let mut app = FinanceApp::new(
            db,
            cfg,
            MasterKey::from_bytes([3u8; 32]),
            KeySource::Ephemeral,
        );
        app.active_screen = Screen::BurnAndCashFlow;

        let ctx = egui::Context::default();
        crate::ui::theme::apply_theme(&ctx, true);
        for (w, h) in [(960.0_f32, 640.0_f32), (1280.0, 800.0), (1920.0, 1080.0)] {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::Vec2::new(w, h),
                )),
                ..Default::default()
            };
            let mut output = ctx.run_ui(raw, |ui| {
                app.render_ui(ui);
            });
            output.textures_delta.clear();
        }

        let original_runway = app
            .burn_state
            .cache
            .as_ref()
            .unwrap()
            .cash_flow
            .runway_months;
        app.burn_state
            .cache
            .as_mut()
            .unwrap()
            .cash_flow
            .runway_months = Some(-1.0);
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| app.render_ui(ui));
        output.textures_delta.clear();
        assert_eq!(
            app.burn_state
                .cache
                .as_ref()
                .unwrap()
                .cash_flow
                .runway_months,
            Some(-1.0)
        );

        app.mark_dirty();
        let mut output = ctx.run_ui(egui::RawInput::default(), |ui| app.render_ui(ui));
        output.textures_delta.clear();
        assert_eq!(
            app.burn_state
                .cache
                .as_ref()
                .unwrap()
                .cash_flow
                .runway_months,
            original_runway
        );
    }
}
