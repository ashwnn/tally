use crate::analytics::anomalies::{detect_anomalies, AnomalyItem, AnomalyKind};
use crate::analytics::recurring::{detect_recurring, RecurringCharge};
use crate::analytics::spending::{
    compute_detailed_spending_analysis, compute_month_bridge_filtered, DetailedSpendingAnalysis,
    MonthBridge, SpendingFilter,
};
use crate::models::{format_cents, format_cents_signed, Account, CategoryKind};
use crate::ui::theme::{
    horizontal_bar_meter, kpi_card_grid, responsive_two_columns, section_card, section_heading,
    status_badge, KpiItem, ACCENT_BLUE, CATEGORY_PALETTE, INCOME_GREEN, MUTED_TEXT, PURPLE_ACCENT,
    SPEND_RED, WARN_AMBER,
};
use crate::ui::{FinanceApp, Screen};
use chrono::{Datelike, Duration, Local, NaiveDate};
use egui::{Color32, CornerRadius, Rect, RichText, Sense, Stroke, Ui, Vec2};
use egui_plot::{
    Bar, BarChart, Corner, Legend, Line, LineStyle, MarkerShape, Plot, PlotPoints, Points,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpendingWindowPreset {
    OneMonth,
    ThreeMonths,
    SixMonths,
    TwelveMonths,
    YearToDate,
    AllTime,
}

impl Default for SpendingWindowPreset {
    fn default() -> Self {
        SpendingWindowPreset::ThreeMonths
    }
}

impl SpendingWindowPreset {
    fn label(self) -> &'static str {
        match self {
            Self::OneMonth => "1M",
            Self::ThreeMonths => "3M",
            Self::SixMonths => "6M",
            Self::TwelveMonths => "12M",
            Self::YearToDate => "YTD",
            Self::AllTime => "All",
        }
    }

    fn narrative_label(self) -> &'static str {
        match self {
            Self::OneMonth => "the last 30 days",
            Self::ThreeMonths => "the last 3 months",
            Self::SixMonths => "the last 6 months",
            Self::TwelveMonths => "the last 12 months",
            Self::YearToDate => "this year to date",
            Self::AllTime => "all recorded history",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SpendingSubTab {
    Overview,
    Trends,
    Merchants,
    ChangesAndAlerts,
}

impl Default for SpendingSubTab {
    fn default() -> Self {
        SpendingSubTab::Overview
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrendChartMode {
    NeedsVsWants,
    TopCategories,
}

impl Default for TrendChartMode {
    fn default() -> Self {
        TrendChartMode::NeedsVsWants
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MerchantSortMode {
    TotalSpend,
    MostVisits,
    HighestAvgTicket,
    BiggestIncrease,
}

impl Default for MerchantSortMode {
    fn default() -> Self {
        MerchantSortMode::TotalSpend
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SpendingCacheKey {
    db_revision: u64,
    preset: SpendingWindowPreset,
    account_filter: Option<i64>,
    kind_filter: Option<CategoryKind>,
    exclude_one_offs: bool,
    anomaly_threshold_cents: i64,
    bridge_prev: String,
    bridge_curr: String,
}

struct SpendingCacheData {
    key: SpendingCacheKey,
    latest_date: NaiveDate,
    earliest_date: NaiveDate,
    accounts: Vec<Account>,
    months: Vec<String>,
    analysis: DetailedSpendingAnalysis,
    recurring: Vec<RecurringCharge>,
    anomalies: Vec<AnomalyItem>,
    bridge: Option<MonthBridge>,
}

#[derive(Default)]
pub struct SpendingState {
    pub preset: SpendingWindowPreset,
    pub active_tab: SpendingSubTab,
    pub account_filter: Option<i64>,
    pub kind_filter: Option<CategoryKind>,
    pub exclude_one_offs: bool,
    pub trend_mode: TrendChartMode,
    pub merchant_sort: MerchantSortMode,
    pub bridge_prev_month: String,
    pub bridge_curr_month: String,
    pub anomaly_threshold_dollars: f64,
    cache: Option<SpendingCacheData>,
}

fn subtle_color(ui: &Ui) -> Color32 {
    if ui.visuals().dark_mode {
        Color32::from_rgb(176, 189, 208)
    } else {
        Color32::from_rgb(78, 92, 114)
    }
}

fn accent_for_theme(color: Color32, dark: bool) -> Color32 {
    if dark {
        color
    } else if color == WARN_AMBER {
        Color32::from_rgb(168, 98, 0)
    } else if color == INCOME_GREEN {
        Color32::from_rgb(21, 128, 61)
    } else if color == ACCENT_BLUE {
        Color32::from_rgb(29, 78, 216)
    } else if color == PURPLE_ACCENT {
        Color32::from_rgb(109, 40, 217)
    } else if color == SPEND_RED {
        Color32::from_rgb(185, 28, 28)
    } else {
        color
    }
}

fn bar_track_color(ui: &Ui) -> Color32 {
    if ui.visuals().dark_mode {
        Color32::from_rgb(36, 43, 58)
    } else {
        Color32::from_rgb(226, 232, 240)
    }
}

fn format_axis_dollars(val: f64, signed: bool) -> String {
    if !val.is_finite() {
        return String::new();
    }
    let rounded = val.round() as i64;
    if rounded == 0 {
        return "$0".to_string();
    }
    let sign = if rounded < 0 {
        "-"
    } else if signed {
        "+"
    } else {
        ""
    };
    let abs = rounded.unsigned_abs();
    let s = abs.to_string();
    let bytes = s.as_bytes();
    let mut with_commas = String::with_capacity(s.len() + s.len() / 3);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i) % 3 == 0 {
            with_commas.push(',');
        }
        with_commas.push(b as char);
    }
    format!("{}${}", sign, with_commas)
}

fn compute_window_start(
    preset: SpendingWindowPreset,
    earliest_date: NaiveDate,
    latest_date: NaiveDate,
) -> NaiveDate {
    match preset {
        SpendingWindowPreset::OneMonth => latest_date - Duration::days(29),
        SpendingWindowPreset::ThreeMonths => latest_date - Duration::days(89),
        SpendingWindowPreset::SixMonths => latest_date - Duration::days(179),
        SpendingWindowPreset::TwelveMonths => latest_date - Duration::days(364),
        SpendingWindowPreset::YearToDate => {
            NaiveDate::from_ymd_opt(latest_date.year(), 1, 1).unwrap_or(earliest_date)
        }
        SpendingWindowPreset::AllTime => earliest_date,
    }
}

fn ensure_cache(app: &mut FinanceApp) -> Result<(), String> {
    if app.spending_state.anomaly_threshold_dollars <= 0.0 {
        app.spending_state.anomaly_threshold_dollars = 200.0;
    }
    let anomaly_threshold_cents =
        (app.spending_state.anomaly_threshold_dollars * 100.0).round() as i64;

    let desired_key = SpendingCacheKey {
        db_revision: app.db_revision,
        preset: app.spending_state.preset,
        account_filter: app.spending_state.account_filter,
        kind_filter: app.spending_state.kind_filter,
        exclude_one_offs: app.spending_state.exclude_one_offs,
        anomaly_threshold_cents,
        bridge_prev: app.spending_state.bridge_prev_month.clone(),
        bridge_curr: app.spending_state.bridge_curr_month.clone(),
    };

    if let Some(ref cached) = app.spending_state.cache {
        if cached.key == desired_key {
            return Ok(());
        }
    }

    let latest_date: NaiveDate = app
        .db
        .conn()
        .query_row("SELECT MAX(txn_date) FROM transactions", [], |r| {
            r.get::<_, Option<String>>(0)
        })
        .ok()
        .flatten()
        .and_then(|s| NaiveDate::parse_from_str(&s, "%Y-%m-%d").ok())
        .unwrap_or_else(|| Local::now().date_naive());

    let earliest_date: NaiveDate = app
        .db
        .conn()
        .query_row("SELECT MIN(txn_date) FROM transactions", [], |r| {
            r.get::<_, Option<String>>(0)
        })
        .ok()
        .flatten()
        .and_then(|s| NaiveDate::parse_from_str(&s, "%Y-%m-%d").ok())
        .unwrap_or_else(|| latest_date - Duration::days(89));

    let accounts = app.db.list_accounts().unwrap_or_default();
    let months: Vec<String> = {
        let stmt = app.db.conn().prepare(
            "SELECT DISTINCT substr(txn_date, 1, 7) AS m FROM transactions ORDER BY m DESC",
        );
        stmt.ok()
            .and_then(|mut s| {
                s.query_map([], |r| r.get::<_, String>(0))
                    .ok()
                    .map(|iter| iter.filter_map(|x| x.ok()).collect())
            })
            .unwrap_or_default()
    };

    if months.len() >= 2 && app.spending_state.bridge_curr_month.is_empty() {
        app.spending_state.bridge_curr_month = months[0].clone();
        app.spending_state.bridge_prev_month = months[1].clone();
    }

    let start_date = compute_window_start(app.spending_state.preset, earliest_date, latest_date);
    let filter = SpendingFilter {
        start_date,
        end_date: latest_date,
        account_id: app.spending_state.account_filter,
        kind_filter: app.spending_state.kind_filter,
        exclude_one_offs: app.spending_state.exclude_one_offs,
    };

    let analysis =
        compute_detailed_spending_analysis(&app.db, &filter).map_err(|e| e.to_string())?;
    let recurring = detect_recurring(&app.db).unwrap_or_default();
    let anomalies = detect_anomalies(&app.db, anomaly_threshold_cents).unwrap_or_default();
    let bridge = if months.len() >= 2
        && !app.spending_state.bridge_prev_month.is_empty()
        && !app.spending_state.bridge_curr_month.is_empty()
    {
        compute_month_bridge_filtered(
            &app.db,
            &app.spending_state.bridge_prev_month,
            &app.spending_state.bridge_curr_month,
            app.spending_state.account_filter,
            app.spending_state.exclude_one_offs,
        )
        .ok()
    } else {
        None
    };

    let final_key = SpendingCacheKey {
        bridge_prev: app.spending_state.bridge_prev_month.clone(),
        bridge_curr: app.spending_state.bridge_curr_month.clone(),
        ..desired_key
    };

    app.spending_state.cache = Some(SpendingCacheData {
        key: final_key,
        latest_date,
        earliest_date,
        accounts,
        months,
        analysis,
        recurring,
        anomalies,
        bridge,
    });
    Ok(())
}

pub fn show(app: &mut FinanceApp, ui: &mut Ui) {
    section_heading(
        ui,
        "Spending Analysis",
        "Plain-English spending clarity: see where your money goes, how your pace compares to last period, and which habits or spikes drove changes.",
    );

    if let Err(err) = ensure_cache(app) {
        ui.label(RichText::new(format!("Analytics error: {}", err)).color(SPEND_RED));
        return;
    }

    let accounts = app
        .spending_state
        .cache
        .as_ref()
        .map(|c| c.accounts.clone())
        .unwrap_or_default();

    // 1. Clean Filter Bar — stays single-row on wide windows, splits cleanly into 2 balanced rows when narrow
    let wide_filter_bar = ui.available_width() >= 860.0;
    let render_period_account = |ui: &mut Ui,
                                 preset: &mut SpendingWindowPreset,
                                 account_filter: &mut Option<i64>,
                                 accounts: &[Account]| {
        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 5.0;
            ui.label(RichText::new("Period:").strong());
            for p in [
                SpendingWindowPreset::OneMonth,
                SpendingWindowPreset::ThreeMonths,
                SpendingWindowPreset::SixMonths,
                SpendingWindowPreset::TwelveMonths,
                SpendingWindowPreset::YearToDate,
                SpendingWindowPreset::AllTime,
            ] {
                ui.selectable_value(preset, p, p.label());
            }
        });

        ui.horizontal(|ui| {
            ui.spacing_mut().item_spacing.x = 6.0;
            ui.label(RichText::new("Account:").strong());
            let acc_label = (*account_filter)
                .and_then(|id| accounts.iter().find(|a| a.id == id))
                .map(|a| a.nickname.clone())
                .unwrap_or_else(|| "All Accounts".into());
            egui::ComboBox::from_id_salt("spending_acc_filter")
                .width(142.0)
                .truncate()
                .selected_text(acc_label)
                .show_ui(ui, |ui| {
                    ui.selectable_value(account_filter, None, "All Accounts");
                    for a in accounts {
                        ui.selectable_value(account_filter, Some(a.id), &a.nickname);
                    }
                });
        });
    };

    let render_focus_oneoffs =
        |ui: &mut Ui, kind_filter: &mut Option<CategoryKind>, exclude_one_offs: &mut bool| {
            ui.horizontal(|ui| {
                ui.spacing_mut().item_spacing.x = 5.0;
                ui.label(RichText::new("Focus:").strong());
                ui.selectable_value(kind_filter, None, "All");
                ui.selectable_value(kind_filter, Some(CategoryKind::Essential), "Essentials");
                ui.selectable_value(
                    kind_filter,
                    Some(CategoryKind::Discretionary),
                    "Discretionary",
                );
            });
            ui.checkbox(exclude_one_offs, "Hide one-offs");
        };

    if wide_filter_bar {
        ui.horizontal_wrapped(|ui| {
            render_period_account(
                ui,
                &mut app.spending_state.preset,
                &mut app.spending_state.account_filter,
                &accounts,
            );
            render_focus_oneoffs(
                ui,
                &mut app.spending_state.kind_filter,
                &mut app.spending_state.exclude_one_offs,
            );
        });
    } else {
        ui.horizontal_wrapped(|ui| {
            render_period_account(
                ui,
                &mut app.spending_state.preset,
                &mut app.spending_state.account_filter,
                &accounts,
            );
        });
        ui.horizontal_wrapped(|ui| {
            render_focus_oneoffs(
                ui,
                &mut app.spending_state.kind_filter,
                &mut app.spending_state.exclude_one_offs,
            );
        });
    }

    ui.add_space(4.0);

    // 2. Focused Sub-Tab Bar
    let anomaly_count = app
        .spending_state
        .cache
        .as_ref()
        .map(|c| c.anomalies.len())
        .unwrap_or(0);
    ui.horizontal_wrapped(|ui| {
        for (tab, label) in [
            (SpendingSubTab::Overview, "Overview"),
            (SpendingSubTab::Trends, "Trends & Pacing"),
            (SpendingSubTab::Merchants, "Merchants & Habits"),
            (
                SpendingSubTab::ChangesAndAlerts,
                if anomaly_count > 0 {
                    "Changes & Alerts"
                } else {
                    "Changes & Recurring"
                },
            ),
        ] {
            let selected = app.spending_state.active_tab == tab;
            let text = if tab == SpendingSubTab::ChangesAndAlerts && anomaly_count > 0 {
                format!("{} ({})", label, anomaly_count)
            } else {
                label.to_string()
            };
            let btn = egui::Button::new(RichText::new(text).size(13.0).strong())
                .selected(selected)
                .min_size(Vec2::new(104.0, 26.0));
            if ui.add(btn).clicked() {
                app.spending_state.active_tab = tab;
            }
        }
    });

    ui.add_space(4.0);
    ui.separator();
    ui.add_space(6.0);

    if let Err(err) = ensure_cache(app) {
        ui.label(RichText::new(format!("Analytics error: {}", err)).color(SPEND_RED));
        return;
    }

    let Some(cache) = app.spending_state.cache.as_ref() else {
        return;
    };

    let analysis = &cache.analysis;
    let recurring = &cache.recurring;
    let anomalies = &cache.anomalies;
    let bridge = cache.bridge.as_ref();
    let months = &cache.months;
    let earliest_date = cache.earliest_date;
    let _latest_date = cache.latest_date;

    let mut drill_category: Option<i64> = None;
    let mut drill_merchant: Option<i64> = None;
    let mut clear_filters = false;
    let mut go_import = false;

    egui::ScrollArea::vertical()
        .id_salt("spending_main_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            // Empty state with actionable next step
            if analysis.txn_count == 0 {
                section_card(
                    ui,
                    "No Spending Data in This View",
                    Some("Adjust your period or filters above, or import a statement to begin."),
                    |ui| {
                        ui.horizontal_wrapped(|ui| {
                            if app.spending_state.account_filter.is_some()
                                || app.spending_state.kind_filter.is_some()
                                || app.spending_state.exclude_one_offs
                                || app.spending_state.preset != SpendingWindowPreset::AllTime
                            {
                                if ui.button("Show All-Time Spending").clicked() {
                                    clear_filters = true;
                                }
                            }
                            if ui.button("Go to Import Statements").clicked() {
                                go_import = true;
                            }
                        });
                    },
                );
                return;
            }

            // Scope full AT A GLANCE + 4 KPI strip to Overview; on secondary tabs show a
            // compact 1-line summary strip so switching tabs immediately shows charts above the fold!
            if app.spending_state.active_tab == SpendingSubTab::Overview {
                render_narrative_banner(ui, analysis, app.spending_state.preset, earliest_date);
                ui.add_space(10.0);
                render_kpi_strip(ui, analysis, recurring);
                ui.add_space(12.0);
            } else {
                render_compact_context_bar(ui, analysis, recurring);
                ui.add_space(8.0);
            }

            match app.spending_state.active_tab {
                SpendingSubTab::Overview => {
                    render_overview_tab(
                        ui,
                        analysis,
                        &mut drill_category,
                        &mut drill_merchant,
                    );
                }
                SpendingSubTab::Trends => {
                    render_trends_tab(
                        ui,
                        analysis,
                        earliest_date,
                        &mut app.spending_state.trend_mode,
                    );
                }
                SpendingSubTab::Merchants => {
                    render_merchants_tab(
                        ui,
                        analysis,
                        &mut app.spending_state.merchant_sort,
                        &mut drill_merchant,
                    );
                }
                SpendingSubTab::ChangesAndAlerts => {
                    render_changes_and_alerts_tab(
                        ui,
                        months,
                        bridge,
                        recurring,
                        anomalies,
                        &mut app.spending_state.bridge_prev_month,
                        &mut app.spending_state.bridge_curr_month,
                        &mut app.spending_state.anomaly_threshold_dollars,
                        &mut drill_category,
                    );
                }
            }

            ui.add_space(12.0);
        });

    if clear_filters {
        app.spending_state.preset = SpendingWindowPreset::AllTime;
        app.spending_state.account_filter = None;
        app.spending_state.kind_filter = None;
        app.spending_state.exclude_one_offs = false;
    } else if go_import {
        app.active_screen = Screen::Import;
    } else if let Some(cid) = drill_category {
        app.txns_state.category_filter = Some(cid);
        app.txns_state.merchant_filter = None;
        app.txns_state.account_filter = app.spending_state.account_filter;
        app.txns_state.exclude_transfers = true;
        app.active_screen = Screen::Transactions;
    } else if let Some(mid) = drill_merchant {
        app.txns_state.merchant_filter = Some(mid);
        app.txns_state.category_filter = None;
        app.txns_state.account_filter = app.spending_state.account_filter;
        app.txns_state.exclude_transfers = true;
        app.active_screen = Screen::Transactions;
    }
}

/// Builds a human-readable 2-sentence narrative so the user grasps their finances in 5 seconds.
pub fn build_spending_narrative(
    analysis: &DetailedSpendingAnalysis,
    preset: SpendingWindowPreset,
) -> (String, String, Color32) {
    let total = analysis.breakdown.total_spend_cents;
    let prev = analysis.breakdown.prev_total_spend_cents;
    let delta = total - prev;

    let (pace_phrase, accent) = if prev > 0 {
        let pct = (delta as f64 / prev as f64) * 100.0;
        if pct <= -3.0 {
            (
                format!(
                    "down {:.1}% ({}) compared to the prior period",
                    pct.abs(),
                    format_cents_signed(delta)
                ),
                INCOME_GREEN,
            )
        } else if pct >= 5.0 {
            (
                format!(
                    "up {:.1}% ({}) compared to the prior period",
                    pct,
                    format_cents_signed(delta)
                ),
                SPEND_RED,
            )
        } else {
            (
                format!("steady ({:+.1}%) compared to the prior period", pct),
                ACCENT_BLUE,
            )
        }
    } else {
        ("with no prior comparison period yet".to_string(), ACCENT_BLUE)
    };

    let headline = format!(
        "Over {}, you spent {} ({}/day) — {}.",
        preset.narrative_label(),
        format_cents(total),
        format_cents(analysis.daily_avg_cents),
        pace_phrase
    );

    let mut detail = format!(
        "Essentials accounted for {:.0}% ({}) and Discretionary {:.0}% ({}).",
        analysis.essential_pct,
        format_cents(analysis.essential_cents),
        analysis.discretionary_pct,
        format_cents(analysis.discretionary_cents),
    );

    if let Some(top_cat) = analysis.breakdown.categories.first() {
        detail.push_str(&format!(
            " Your #1 category was {} ({}, {:.0}% of spend)",
            short_cat_label(&top_cat.category_name),
            format_cents(top_cat.spend_cents),
            top_cat.share_pct
        ));

        let biggest_jump = analysis
            .breakdown
            .categories
            .iter()
            .filter(|c| c.delta_cents > 2500)
            .max_by_key(|c| c.delta_cents);
        if let Some(jump) = biggest_jump {
            detail.push_str(&format!(
                ", and {} saw the largest increase ({}).",
                short_cat_label(&jump.category_name),
                format_cents_signed(jump.delta_cents)
            ));
        } else {
            detail.push('.');
        }
    }

    (headline, detail, accent)
}

fn has_partial_prior_window(analysis: &DetailedSpendingAnalysis, earliest_date: NaiveDate) -> bool {
    let duration_days = (analysis.breakdown.end_date - analysis.breakdown.start_date).num_days() + 1;
    let prev_start = analysis.breakdown.start_date - Duration::days(duration_days);
    analysis.breakdown.prev_total_spend_cents > 0 && earliest_date > prev_start
}

fn render_compact_context_bar(
    ui: &mut Ui,
    analysis: &DetailedSpendingAnalysis,
    recurring: &[RecurringCharge],
) {
    let dark = ui.visuals().dark_mode;
    let sub_col = subtle_color(ui);
    let bg = if dark {
        Color32::from_rgb(25, 30, 41)
    } else {
        Color32::from_rgb(255, 255, 255)
    };
    let border = if dark {
        Color32::from_rgb(44, 52, 68)
    } else {
        Color32::from_rgb(214, 222, 233)
    };
    let avail_w = ui.available_width();
    let inner_w = (avail_w - 32.0 - 4.0).max(0.0);

    let recurring_annual: i64 = recurring.iter().map(|r| r.estimated_annual_cents).sum();
    let recurring_monthly = (recurring_annual as f64 / 12.0).round() as i64;

    egui::Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0_f32, border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(egui::Margin::symmetric(14, 8))
        .show(ui, |ui| {
            ui.set_min_width(inner_w);
            ui.horizontal_wrapped(|ui| {
                ui.label(
                    RichText::new(format!(
                        "{} to {}",
                        analysis.breakdown.start_date, analysis.breakdown.end_date
                    ))
                    .size(12.0)
                    .color(sub_col),
                );
                ui.label(RichText::new("•").color(sub_col));
                ui.label(
                    RichText::new(format!(
                        "Spend: {}",
                        format_cents(analysis.breakdown.total_spend_cents)
                    ))
                    .strong()
                    .color(accent_for_theme(ACCENT_BLUE, dark)),
                );
                ui.label(RichText::new("•").color(sub_col));
                ui.label(
                    RichText::new(format!("{}/day", format_cents(analysis.daily_avg_cents)))
                        .size(12.0),
                );
                ui.label(RichText::new("•").color(sub_col));
                ui.label(
                    RichText::new(format!(
                        "Needs {:.0}% / Wants {:.0}%",
                        analysis.essential_pct, analysis.discretionary_pct
                    ))
                    .size(12.0)
                    .color(sub_col),
                );
                ui.label(RichText::new("•").color(sub_col));
                ui.label(
                    RichText::new(format!("Recurring {}/mo", format_cents(recurring_monthly)))
                        .size(12.0)
                        .color(accent_for_theme(PURPLE_ACCENT, dark)),
                );
            });
        });
}

fn render_narrative_banner(
    ui: &mut Ui,
    analysis: &DetailedSpendingAnalysis,
    preset: SpendingWindowPreset,
    earliest_date: NaiveDate,
) {
    let (headline, detail, raw_accent) = build_spending_narrative(analysis, preset);
    let dark = ui.visuals().dark_mode;
    let accent = accent_for_theme(raw_accent, dark);
    let bg = if dark {
        Color32::from_rgba_unmultiplied(raw_accent.r(), raw_accent.g(), raw_accent.b(), 26)
    } else {
        Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 16)
    };
    let border = Color32::from_rgba_unmultiplied(accent.r(), accent.g(), accent.b(), 140);
    let sub_col = if dark {
        Color32::from_rgb(206, 215, 228)
    } else {
        Color32::from_rgb(66, 79, 100)
    };
    let avail_w = ui.available_width();
    let inner_w = (avail_w - 32.0 - 4.0).max(0.0);

    egui::Frame::new()
        .fill(bg)
        .stroke(Stroke::new(1.0_f32, border))
        .corner_radius(CornerRadius::same(8))
        .inner_margin(egui::Margin::symmetric(16, 12))
        .show(ui, |ui| {
            ui.set_min_width(inner_w);
            ui.horizontal_wrapped(|ui| {
                // High-contrast solid pill badge
                egui::Frame::new()
                    .fill(accent)
                    .corner_radius(4.0)
                    .inner_margin(egui::Margin::symmetric(7, 2))
                    .show(ui, |ui| {
                        ui.label(
                            RichText::new("AT A GLANCE")
                                .size(10.5)
                                .strong()
                                .color(Color32::WHITE),
                        );
                    });
                ui.label(
                    RichText::new(format!(
                        "{} to {} ({} purchases)",
                        analysis.breakdown.start_date,
                        analysis.breakdown.end_date,
                        analysis.txn_count
                    ))
                    .size(11.5)
                    .color(sub_col),
                );
                if has_partial_prior_window(analysis, earliest_date) {
                    ui.label(
                        RichText::new("(prior period has partial history)")
                            .size(11.0)
                            .italics()
                            .color(sub_col),
                    );
                }
            });
            ui.add_space(4.0);
            ui.label(RichText::new(headline).size(14.5).strong());
            ui.label(RichText::new(detail).size(12.5).color(sub_col));
        });
}

fn render_kpi_strip(
    ui: &mut Ui,
    analysis: &DetailedSpendingAnalysis,
    recurring: &[RecurringCharge],
) {
    let total = analysis.breakdown.total_spend_cents;
    let prev = analysis.breakdown.prev_total_spend_cents;
    let delta = total - prev;
    let delta_sub = if prev > 0 {
        let pct = (delta as f64 / prev as f64) * 100.0;
        let dir = if delta > 0 {
            "Up"
        } else if delta < 0 {
            "Down"
        } else {
            "Flat"
        };
        format!("{} {} ({:+.1}%) vs prev", dir, format_cents_signed(delta), pct)
    } else {
        "No prior window data".to_string()
    };

    let monthly_pace = (analysis.daily_avg_cents as f64 * 30.4375).round() as i64;
    let recurring_annual: i64 = recurring.iter().map(|r| r.estimated_annual_cents).sum();
    let recurring_monthly = (recurring_annual as f64 / 12.0).round() as i64;

    let items = vec![
        KpiItem {
            title: "Total Window Spend",
            value: format_cents(total),
            subtitle: Some(delta_sub),
            accent: if delta > 0 && prev > 0 { SPEND_RED } else { ACCENT_BLUE },
        },
        KpiItem {
            title: "Daily & Monthly Pace",
            value: format!("{}/day", format_cents(analysis.daily_avg_cents)),
            subtitle: Some(format!(
                "~{}/mo  •  median {}",
                format_cents(monthly_pace),
                format_cents(analysis.median_txn_cents)
            )),
            accent: WARN_AMBER,
        },
        KpiItem {
            title: "Needs vs. Wants",
            value: format!("{:.0}% / {:.0}%", analysis.essential_pct, analysis.discretionary_pct),
            subtitle: Some(format!(
                "Ess {}  •  Disc {}",
                format_cents(analysis.essential_cents),
                format_cents(analysis.discretionary_cents)
            )),
            accent: INCOME_GREEN,
        },
        KpiItem {
            title: "Fixed Recurring Pace",
            value: format!("{}/mo", format_cents(recurring_monthly)),
            subtitle: Some(format!(
                "{}/yr across {} bills",
                format_cents(recurring_annual),
                recurring.len()
            )),
            accent: PURPLE_ACCENT,
        },
    ];

    kpi_card_grid(ui, &items, 200.0);
}

fn render_overview_tab(
    ui: &mut Ui,
    analysis: &DetailedSpendingAnalysis,
    drill_category: &mut Option<i64>,
    drill_merchant: &mut Option<i64>,
) {
    let dark = ui.visuals().dark_mode;
    let sub_col = subtle_color(ui);

    // A. Needs vs. Wants Visual Split Bar
    section_card(
        ui,
        "Needs vs. Wants Balance",
        Some("Essential costs (housing, groceries, transit, bills) vs. Discretionary lifestyle spending."),
        |ui| {
            let ess_frac = (analysis.essential_pct / 100.0).clamp(0.0, 1.0) as f32;
            let bar_h = 18.0_f32;
            let avail_w = ui.available_width().max(60.0);
            let (rect, _) = ui.allocate_exact_size(Vec2::new(avail_w, bar_h), Sense::hover());
            if ui.is_rect_visible(rect) {
                let painter = ui.painter();
                let track = bar_track_color(ui);
                painter.rect_filled(rect, 6.0, track);
                let ess_w = rect.width() * ess_frac;
                if ess_w > 1.0 {
                    let ess_rect = Rect::from_min_size(rect.min, Vec2::new(ess_w, bar_h));
                    painter.rect_filled(ess_rect, 6.0, accent_for_theme(ACCENT_BLUE, dark));
                }
                let disc_w = rect.width() - ess_w;
                if disc_w > 1.0 {
                    let gap = if ess_w > 1.0 { 2.0 } else { 0.0 };
                    let disc_rect = Rect::from_min_size(
                        egui::pos2(rect.min.x + ess_w + gap, rect.min.y),
                        Vec2::new((disc_w - gap).max(0.0), bar_h),
                    );
                    painter.rect_filled(disc_rect, 6.0, accent_for_theme(PURPLE_ACCENT, dark));
                }
            }
            ui.add_space(4.0);
            ui.horizontal_wrapped(|ui| {
                status_badge(
                    ui,
                    &format!(
                        "Essential {:.1}% • {}",
                        analysis.essential_pct,
                        format_cents(analysis.essential_cents)
                    ),
                    ACCENT_BLUE,
                );
                status_badge(
                    ui,
                    &format!(
                        "Discretionary {:.1}% • {}",
                        analysis.discretionary_pct,
                        format_cents(analysis.discretionary_cents)
                    ),
                    PURPLE_ACCENT,
                );
            });
        },
    );

    ui.add_space(12.0);

    // B. Where Your Money Went — Color-Coded Bar Chart + Interactive Share Breakdown
    section_card(
        ui,
        "Where Your Money Went",
        Some("Top spending categories. Click any category name below to inspect its exact transactions."),
        |ui| {
            let top_cats: Vec<_> = analysis.breakdown.categories.iter().take(10).collect();
            let labels: Vec<String> = top_cats
                .iter()
                .map(|c| short_cat_label(&c.category_name).to_string())
                .collect();
            let max_label_chars = if ui.available_width() >= 1200.0 { 22 } else { 14 };

            Plot::new("overview_cat_bar_plot")
                .height(215.0)
                .allow_zoom(false)
                .allow_drag(false)
                .allow_scroll(false)
                .show_grid([false, true])
                .x_axis_formatter(move |mark, _| {
                    let idx = mark.value.round() as isize;
                    if (mark.value - idx as f64).abs() < 0.01
                        && idx >= 0
                        && (idx as usize) < labels.len()
                    {
                        truncate_axis_label(&labels[idx as usize], max_label_chars)
                    } else {
                        String::new()
                    }
                })
                .y_axis_formatter(|mark, _| format_axis_dollars(mark.value, false))
                .show(ui, |plot_ui| {
                    let max_val = top_cats
                        .first()
                        .map(|c| c.spend_cents as f64 / 100.0)
                        .unwrap_or(100.0);
                    plot_ui.set_plot_bounds(egui_plot::PlotBounds::from_min_max(
                        [-0.6, 0.0],
                        [(top_cats.len().max(1) as f64) - 0.4, (max_val * 1.12).max(10.0)],
                    ));
                    for (i, c) in top_cats.iter().enumerate() {
                        let col = CATEGORY_PALETTE[i % CATEGORY_PALETTE.len()];
                        let bar = Bar::new(i as f64, c.spend_cents as f64 / 100.0)
                            .width(0.62)
                            .fill(col)
                            .stroke(Stroke::new(1.0_f32, col))
                            .name(format!(
                                "{} ({:.1}%)",
                                short_cat_label(&c.category_name),
                                c.share_pct
                            ));
                        plot_ui.bar_chart(BarChart::new(vec![bar]).color(col));
                    }
                });

            ui.add_space(10.0);

            let max_cat_spend = analysis
                .breakdown
                .categories
                .first()
                .map(|c| c.spend_cents.max(1))
                .unwrap_or(1) as f32;
            let track = bar_track_color(ui);
            let col_gap = if ui.available_width() >= 1200.0 { 26.0 } else { 14.0 };
            let meter_w = if ui.available_width() >= 1200.0 { 140.0 } else { 82.0 };

            egui::ScrollArea::horizontal()
                .id_salt("overview_cat_table_hscroll")
                .show(ui, |ui| {
                    egui::Grid::new("overview_cat_breakdown_grid")
                        .striped(true)
                        .num_columns(6)
                        .spacing([col_gap, 6.0])
                        .show(ui, |ui| {
                            ui.strong("Category");
                            ui.strong("Type");
                            ui.strong("Share");
                            ui.strong("Spend");
                            ui.strong("vs Prior Period");
                            ui.strong("Txns");
                            ui.end_row();

                            for (i, c) in analysis.breakdown.categories.iter().enumerate() {
                                let col = CATEGORY_PALETTE[i % CATEGORY_PALETTE.len()];
                                ui.horizontal(|ui| {
                                    let (dot_rect, _) =
                                        ui.allocate_exact_size(Vec2::splat(9.0), Sense::hover());
                                    ui.painter().circle_filled(dot_rect.center(), 4.5, col);
                                    if ui.link(&c.category_name).clicked() {
                                        *drill_category = c.category_id;
                                    }
                                });

                                let kind_col = accent_for_theme(
                                    if c.kind == CategoryKind::Essential {
                                        ACCENT_BLUE
                                    } else {
                                        PURPLE_ACCENT
                                    },
                                    dark,
                                );
                                ui.label(RichText::new(c.kind.to_string()).size(11.5).color(kind_col));

                                ui.horizontal(|ui| {
                                    ui.allocate_ui(Vec2::new(meter_w, 12.0), |ui| {
                                        horizontal_bar_meter(
                                            ui,
                                            c.spend_cents as f32 / max_cat_spend,
                                            8.0,
                                            col,
                                            track,
                                        );
                                    });
                                    ui.label(
                                        RichText::new(format!("{:.1}%", c.share_pct))
                                            .size(11.5)
                                            .color(sub_col),
                                    );
                                });

                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    ui.label(RichText::new(format_cents(c.spend_cents)).strong());
                                });

                                let d_col = if c.delta_cents > 0 {
                                    accent_for_theme(SPEND_RED, dark)
                                } else if c.delta_cents < 0 {
                                    accent_for_theme(INCOME_GREEN, dark)
                                } else {
                                    sub_col
                                };
                                let pct_s = c
                                    .delta_pct
                                    .map(|p| format!(" ({:+.0}%)", p))
                                    .unwrap_or_default();
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    ui.label(
                                        RichText::new(format!(
                                            "{}{}",
                                            format_cents_signed(c.delta_cents),
                                            pct_s
                                        ))
                                        .color(d_col),
                                    );
                                });

                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    ui.label(RichText::new(c.txn_count.to_string()).color(sub_col));
                                });
                                ui.end_row();
                            }
                        });
                });
        },
    );

    ui.add_space(12.0);

    // C. Responsive Two-Column Details: Spending by Account | Notable Highlights
    responsive_two_columns(
        ui,
        820.0,
        |ui| {
            section_card(
                ui,
                "Spending by Card & Account",
                Some("See which cards or bank accounts carry your spending."),
                |ui| {
                    if analysis.account_breakdown.is_empty() {
                        ui.label(RichText::new("No account data.").color(sub_col));
                    } else {
                        let track = bar_track_color(ui);
                        for (i, acc) in analysis.account_breakdown.iter().enumerate() {
                            let col = CATEGORY_PALETTE[i % CATEGORY_PALETTE.len()];
                            let text_col = accent_for_theme(col, dark);
                            let delta = acc.spend_cents - acc.prev_spend_cents;
                            ui.horizontal_wrapped(|ui| {
                                ui.label(RichText::new(&acc.account_name).strong());
                                ui.label(
                                    RichText::new(format!(
                                        "{} ({:.1}%)",
                                        format_cents(acc.spend_cents),
                                        acc.share_pct
                                    ))
                                    .color(text_col)
                                    .strong(),
                                );
                                ui.label(
                                    RichText::new(format!("• {} txns", acc.txn_count))
                                        .size(11.5)
                                        .color(sub_col),
                                );
                                if acc.prev_spend_cents > 0 {
                                    let dc = accent_for_theme(
                                        if delta > 0 { SPEND_RED } else { INCOME_GREEN },
                                        dark,
                                    );
                                    ui.label(
                                        RichText::new(format!(
                                            "({} vs prev)",
                                            format_cents_signed(delta)
                                        ))
                                        .size(11.5)
                                        .color(dc),
                                    );
                                }
                            });
                            horizontal_bar_meter(
                                ui,
                                (acc.share_pct / 100.0) as f32,
                                8.0,
                                col,
                                track,
                            );
                            ui.add_space(6.0);
                        }
                    }
                },
            );
        },
        |ui| {
            section_card(
                ui,
                "Notable Highlights",
                Some("Your biggest single purchase and top merchants."),
                |ui| {
                    if let Some(ref big) = analysis.largest_txn {
                        ui.label(RichText::new("Largest Single Purchase").size(12.0).color(sub_col));
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new(&big.merchant_name).size(14.5).strong());
                            status_badge(ui, &format_cents(big.amount_cents), SPEND_RED);
                        });
                        ui.label(
                            RichText::new(format!(
                                "{}  •  {}  •  {}",
                                big.txn_date,
                                short_cat_label(&big.category_name),
                                big.account_label
                            ))
                            .size(11.5)
                            .color(sub_col),
                        );
                        ui.add_space(8.0);
                        ui.separator();
                        ui.add_space(6.0);
                    }

                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "Avg purchase: {}   •   Median: {}",
                                format_cents(analysis.avg_txn_cents),
                                format_cents(analysis.median_txn_cents)
                            ))
                            .size(12.0),
                        );
                    });
                    ui.add_space(8.0);

                    ui.label(RichText::new("Top 3 Merchants by Spend").size(12.0).color(sub_col));
                    for m in analysis.breakdown.merchants.iter().take(3) {
                        ui.horizontal_wrapped(|ui| {
                            if ui.link(&m.merchant_name).clicked() {
                                *drill_merchant = m.merchant_id;
                            }
                            ui.label(RichText::new(format_cents(m.spend_cents)).strong());
                            ui.label(
                                RichText::new(format!(
                                    "({} visits, avg {})",
                                    m.txn_count,
                                    format_cents(m.avg_ticket_cents)
                                ))
                                .size(11.5)
                                .color(sub_col),
                            );
                        });
                    }
                },
            );
        },
    );
}

fn render_trends_tab(
    ui: &mut Ui,
    analysis: &DetailedSpendingAnalysis,
    earliest_date: NaiveDate,
    trend_mode: &mut TrendChartMode,
) {
    let dark = ui.visuals().dark_mode;
    let sub_col = subtle_color(ui);

    // A. Cumulative Spend Pacing Curve (Legend at LeftTop so it never overlaps rising lines!)
    section_card(
        ui,
        "Spending Pace: This Period vs. Previous Period",
        Some("Cumulative spending from day 1 to the end of the window — see immediately if you are tracking ahead or behind."),
        |ui| {
            let curr_total = analysis.breakdown.total_spend_cents;
            let prev_total = analysis.breakdown.prev_total_spend_cents;
            let diff = curr_total - prev_total;
            if prev_total > 0 {
                let pct = (diff as f64 / prev_total as f64) * 100.0;
                let (mut msg, col) = if diff <= 0 {
                    (
                        format!(
                            "You finished {} ({:.1}%) below your prior period pace.",
                            format_cents(diff.abs()),
                            pct.abs()
                        ),
                        accent_for_theme(INCOME_GREEN, dark),
                    )
                } else {
                    (
                        format!(
                            "You finished {} (+{:.1}%) above your prior period pace.",
                            format_cents(diff),
                            pct
                        ),
                        accent_for_theme(SPEND_RED, dark),
                    )
                };
                if has_partial_prior_window(analysis, earliest_date) {
                    msg.push_str(" (Note: earlier history only covers part of the prior window.)");
                }
                ui.label(RichText::new(msg).strong().color(col));
                ui.add_space(4.0);
            }

            let curr_pts: PlotPoints = analysis
                .cumulative_current
                .iter()
                .map(|p| [p.day_index as f64, p.cumulative_cents as f64 / 100.0])
                .collect();
            let prev_pts: PlotPoints = analysis
                .cumulative_previous
                .iter()
                .map(|p| [p.day_index as f64, p.cumulative_cents as f64 / 100.0])
                .collect();
            let max_y = (curr_total.max(prev_total) as f64 / 100.0 * 1.12).max(10.0);

            Plot::new("spending_pacing_curve")
                .height(225.0)
                .legend(Legend::default().position(Corner::LeftTop))
                .allow_scroll(false)
                .include_y(0.0)
                .include_y(max_y)
                .x_axis_formatter(|mark, _| format!("Day {:.0}", mark.value))
                .y_axis_formatter(|mark, _| format_axis_dollars(mark.value, false))
                .show(ui, |plot_ui| {
                    if !analysis.cumulative_previous.is_empty() && prev_total > 0 {
                        plot_ui.line(
                            Line::new(prev_pts)
                                .name("Previous Period")
                                .color(MUTED_TEXT)
                                .width(2.0_f32)
                                .style(LineStyle::Dashed { length: 6.0 }),
                        );
                    }
                    plot_ui.line(
                        Line::new(curr_pts)
                            .name("Current Period")
                            .color(ACCENT_BLUE)
                            .width(2.6_f32),
                    );
                });
        },
    );

    ui.add_space(12.0);

    // B. Monthly Spending Over Time (Legend at LeftTop + top headroom!)
    section_card(
        ui,
        "Monthly Spending Over Time",
        Some("Track whether total spending, essentials, or specific categories are trending up or down."),
        |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label("View:");
                ui.selectable_value(trend_mode, TrendChartMode::NeedsVsWants, "Needs vs. Wants");
                ui.selectable_value(trend_mode, TrendChartMode::TopCategories, "Top Categories");
            });
            ui.add_space(4.0);

            if analysis.monthly_trend.is_empty() {
                ui.label(RichText::new("Not enough monthly history yet.").color(sub_col));
            } else {
                let month_labels: Vec<String> =
                    analysis.monthly_trend.iter().map(|m| m.month.clone()).collect();
                let peak_monthly = analysis
                    .monthly_trend
                    .iter()
                    .map(|m| m.total_cents)
                    .max()
                    .unwrap_or(10_000) as f64
                    / 100.0;

                Plot::new("spending_monthly_trend_plot")
                    .height(235.0)
                    .legend(Legend::default().position(Corner::LeftTop))
                    .allow_scroll(false)
                    .include_y(0.0)
                    .include_y((peak_monthly * 1.18).max(10.0))
                    .x_axis_formatter(move |mark, _| {
                        let idx = mark.value.round() as isize;
                        if (mark.value - idx as f64).abs() < 0.01
                            && idx >= 0
                            && (idx as usize) < month_labels.len()
                        {
                            month_labels[idx as usize].clone()
                        } else {
                            String::new()
                        }
                    })
                    .y_axis_formatter(|mark, _| format_axis_dollars(mark.value, false))
                    .show(ui, |plot_ui| match *trend_mode {
                        TrendChartMode::NeedsVsWants => {
                            let total_pts: PlotPoints = analysis
                                .monthly_trend
                                .iter()
                                .enumerate()
                                .map(|(i, m)| [i as f64, m.total_cents as f64 / 100.0])
                                .collect();
                            let ess_pts: PlotPoints = analysis
                                .monthly_trend
                                .iter()
                                .enumerate()
                                .map(|(i, m)| [i as f64, m.essential_cents as f64 / 100.0])
                                .collect();
                            let disc_pts: PlotPoints = analysis
                                .monthly_trend
                                .iter()
                                .enumerate()
                                .map(|(i, m)| [i as f64, m.discretionary_cents as f64 / 100.0])
                                .collect();

                            plot_ui.line(
                                Line::new(total_pts)
                                    .name("Total Spend")
                                    .color(SPEND_RED)
                                    .width(2.5_f32),
                            );
                            plot_ui.line(
                                Line::new(ess_pts)
                                    .name("Essential")
                                    .color(ACCENT_BLUE)
                                    .width(2.0_f32),
                            );
                            plot_ui.line(
                                Line::new(disc_pts)
                                    .name("Discretionary")
                                    .color(PURPLE_ACCENT)
                                    .width(2.0_f32),
                            );
                        }
                        TrendChartMode::TopCategories => {
                            for (cat_idx, cat_name) in
                                analysis.top_trend_categories.iter().enumerate()
                            {
                                let pts: PlotPoints = analysis
                                    .monthly_trend
                                    .iter()
                                    .enumerate()
                                    .map(|(m_idx, m)| {
                                        let cents = m
                                            .category_cents
                                            .iter()
                                            .find(|(n, _)| n == cat_name)
                                            .map(|(_, c)| *c)
                                            .unwrap_or(0);
                                        [m_idx as f64, cents as f64 / 100.0]
                                    })
                                    .collect();
                                let col = CATEGORY_PALETTE[cat_idx % CATEGORY_PALETTE.len()];
                                plot_ui.line(
                                    Line::new(pts)
                                        .name(short_cat_label(cat_name))
                                        .color(col)
                                        .width(2.2_f32),
                                );
                            }
                        }
                    });
            }
        },
    );

    ui.add_space(12.0);

    // C. Day-of-Week Spending Habits
    section_card(
        ui,
        "Day-of-Week Spending Habits",
        Some("Discover whether weekend outings or weekday routines drive your spending."),
        |ui| {
            let peak_day = analysis
                .weekday_spending
                .iter()
                .max_by_key(|d| d.total_cents);
            let quiet_day = analysis
                .weekday_spending
                .iter()
                .filter(|d| d.txn_count > 0)
                .min_by_key(|d| d.total_cents);

            if let Some(peak) = peak_day {
                if peak.total_cents > 0 {
                    let mut takeaway = format!(
                        "Highest spending day: {} ({} total across {} purchases, avg {}/txn).",
                        peak.label,
                        format_cents(peak.total_cents),
                        peak.txn_count,
                        format_cents(peak.avg_per_txn_cents)
                    );
                    if let Some(quiet) = quiet_day {
                        if quiet.weekday_index != peak.weekday_index {
                            takeaway.push_str(&format!(
                                " Quietest active day: {} ({}).",
                                quiet.label,
                                format_cents(quiet.total_cents)
                            ));
                        }
                    }
                    ui.label(RichText::new(takeaway).size(12.5).color(sub_col));
                    ui.add_space(4.0);
                }
            }

            let peak_idx = peak_day.map(|d| d.weekday_index).unwrap_or(99);
            let max_day_dollars = peak_day
                .map(|d| d.total_cents as f64 / 100.0)
                .unwrap_or(100.0);
            let day_labels: Vec<String> = analysis
                .weekday_spending
                .iter()
                .map(|d| d.label.clone())
                .collect();

            Plot::new("spending_weekday_plot")
                .height(190.0)
                .allow_zoom(false)
                .allow_drag(false)
                .allow_scroll(false)
                .show_grid([false, true])
                .include_y(0.0)
                .include_y((max_day_dollars * 1.15).max(10.0))
                .x_axis_formatter(move |mark, _| {
                    let idx = mark.value.round() as isize;
                    if (mark.value - idx as f64).abs() < 0.01
                        && idx >= 0
                        && (idx as usize) < day_labels.len()
                    {
                        day_labels[idx as usize].clone()
                    } else {
                        String::new()
                    }
                })
                .y_axis_formatter(|mark, _| format_axis_dollars(mark.value, false))
                .show(ui, |plot_ui| {
                    for d in &analysis.weekday_spending {
                        let col = if d.weekday_index == peak_idx && d.total_cents > 0 {
                            WARN_AMBER
                        } else {
                            ACCENT_BLUE
                        };
                        let bar = Bar::new(d.weekday_index as f64, d.total_cents as f64 / 100.0)
                            .width(0.58)
                            .fill(col)
                            .stroke(Stroke::new(1.0_f32, col))
                            .name(format!(
                                "{} • {} txns (avg {})",
                                d.label,
                                d.txn_count,
                                format_cents(d.avg_per_txn_cents)
                            ));
                        plot_ui.bar_chart(BarChart::new(vec![bar]).color(col));
                    }
                });
        },
    );
}

fn render_merchants_tab(
    ui: &mut Ui,
    analysis: &DetailedSpendingAnalysis,
    sort_mode: &mut MerchantSortMode,
    drill_merchant: &mut Option<i64>,
) {
    let dark = ui.visuals().dark_mode;
    let sub_col = subtle_color(ui);

    // A. Interactive Frequency vs Average Ticket Scatter Plot (with 15% headroom so top dots never clip!)
    section_card(
        ui,
        "Frequency vs. Average Purchase Size",
        Some("Spot habits at a glance: bottom-right = frequent small leaks • top-left = rare big hits • larger dots = higher total spend. Hover any dot for details."),
        |ui| {
            let top_for_plot: Vec<_> = analysis.breakdown.merchants.iter().take(35).collect();
            if top_for_plot.is_empty() {
                ui.label(RichText::new("No merchant transactions in this window.").color(sub_col));
            } else {
                let max_x = top_for_plot
                    .iter()
                    .map(|m| m.txn_count)
                    .max()
                    .unwrap_or(5) as f64;
                let max_y = top_for_plot
                    .iter()
                    .map(|m| m.avg_ticket_cents)
                    .max()
                    .unwrap_or(10_000) as f64
                    / 100.0;

                Plot::new("merchant_scatter_plot")
                    .height(235.0)
                    .allow_scroll(false)
                    .include_x(0.0)
                    .include_x((max_x + 1.0).max(4.0))
                    .include_y(0.0)
                    .include_y((max_y * 1.18).max(20.0))
                    .x_axis_label("Visits in Window")
                    .y_axis_label("Avg Purchase ($)")
                    .y_axis_formatter(|mark, _| format_axis_dollars(mark.value, false))
                    .show(ui, |plot_ui| {
                        for (i, m) in top_for_plot.iter().enumerate() {
                            let col = CATEGORY_PALETTE[i % CATEGORY_PALETTE.len()];
                            let radius = (4.0
                                + ((m.spend_cents as f64 / 100.0).ln_1p() * 0.95) as f32)
                                .clamp(4.0, 9.5);
                            let label = format!(
                                "{} — {} total ({} visits, avg {})",
                                m.merchant_name,
                                format_cents(m.spend_cents),
                                m.txn_count,
                                format_cents(m.avg_ticket_cents)
                            );
                            plot_ui.points(
                                Points::new(vec![[
                                    m.txn_count as f64,
                                    m.avg_ticket_cents as f64 / 100.0,
                                ]])
                                .name(label)
                                .color(col)
                                .radius(radius)
                                .shape(MarkerShape::Circle),
                            );
                        }
                    });
            }
        },
    );

    ui.add_space(12.0);

    // B. Sortable Top Merchants Table
    section_card(
        ui,
        "Top Merchants Breakdown",
        Some("Click any merchant to inspect every purchase in the Transactions ledger."),
        |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label("Sort by:");
                ui.selectable_value(sort_mode, MerchantSortMode::TotalSpend, "Total Spend");
                ui.selectable_value(sort_mode, MerchantSortMode::MostVisits, "Most Visits");
                ui.selectable_value(
                    sort_mode,
                    MerchantSortMode::HighestAvgTicket,
                    "Highest Avg Ticket",
                );
                ui.selectable_value(
                    sort_mode,
                    MerchantSortMode::BiggestIncrease,
                    "Biggest Increase",
                );
            });
            ui.add_space(6.0);

            let mut sorted = analysis.breakdown.merchants.clone();
            match *sort_mode {
                MerchantSortMode::TotalSpend => {
                    sorted.sort_by(|a, b| b.spend_cents.cmp(&a.spend_cents));
                }
                MerchantSortMode::MostVisits => {
                    sorted.sort_by(|a, b| {
                        b.txn_count
                            .cmp(&a.txn_count)
                            .then_with(|| b.spend_cents.cmp(&a.spend_cents))
                    });
                }
                MerchantSortMode::HighestAvgTicket => {
                    sorted.sort_by(|a, b| {
                        b.avg_ticket_cents
                            .cmp(&a.avg_ticket_cents)
                            .then_with(|| b.spend_cents.cmp(&a.spend_cents))
                    });
                }
                MerchantSortMode::BiggestIncrease => {
                    sorted.sort_by(|a, b| {
                        let da = a.spend_cents - a.prev_window_spend_cents;
                        let db = b.spend_cents - b.prev_window_spend_cents;
                        db.cmp(&da).then_with(|| b.spend_cents.cmp(&a.spend_cents))
                    });
                }
            }

            let max_spend = sorted
                .iter()
                .map(|m| m.spend_cents)
                .max()
                .unwrap_or(1)
                .max(1) as f32;
            let track = bar_track_color(ui);
            let col_gap = if ui.available_width() >= 1200.0 { 24.0 } else { 14.0 };
            let meter_w = if ui.available_width() >= 1200.0 { 130.0 } else { 76.0 };

            egui::ScrollArea::horizontal()
                .id_salt("merchants_table_hscroll")
                .show(ui, |ui| {
                    egui::Grid::new("spending_merchant_table_v2")
                        .striped(true)
                        .num_columns(7)
                        .spacing([col_gap, 6.0])
                        .show(ui, |ui| {
                            ui.strong("Merchant");
                            ui.strong("Total Spend");
                            ui.strong("Relative");
                            ui.strong("vs Prior");
                            ui.strong("Visits");
                            ui.strong("Avg Ticket");
                            ui.strong("Visits / Mo");
                            ui.end_row();

                            for (i, m) in sorted.iter().take(25).enumerate() {
                                if ui.link(&m.merchant_name).clicked() {
                                    *drill_merchant = m.merchant_id;
                                }
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    ui.label(RichText::new(format_cents(m.spend_cents)).strong());
                                });
                                let col = CATEGORY_PALETTE[i % CATEGORY_PALETTE.len()];
                                ui.allocate_ui(Vec2::new(meter_w, 12.0), |ui| {
                                    horizontal_bar_meter(
                                        ui,
                                        m.spend_cents as f32 / max_spend,
                                        7.0,
                                        col,
                                        track,
                                    );
                                });
                                let delta = m.spend_cents - m.prev_window_spend_cents;
                                let dc = if delta > 0 {
                                    accent_for_theme(SPEND_RED, dark)
                                } else if delta < 0 {
                                    accent_for_theme(INCOME_GREEN, dark)
                                } else {
                                    sub_col
                                };
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    ui.label(RichText::new(format_cents_signed(delta)).color(dc));
                                });
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    ui.label(m.txn_count.to_string());
                                });
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    ui.label(format_cents(m.avg_ticket_cents));
                                });
                                ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                    ui.label(
                                        RichText::new(format!("{:.1}×", m.frequency_per_month))
                                            .color(sub_col),
                                    );
                                });
                                ui.end_row();
                            }
                        });
                });
        },
    );
}

#[allow(clippy::too_many_arguments)]
fn render_changes_and_alerts_tab(
    ui: &mut Ui,
    months: &[String],
    bridge: Option<&MonthBridge>,
    recurring: &[RecurringCharge],
    anomalies: &[AnomalyItem],
    bridge_prev_month: &mut String,
    bridge_curr_month: &mut String,
    anomaly_threshold_dollars: &mut f64,
    drill_category: &mut Option<i64>,
) {
    let dark = ui.visuals().dark_mode;
    let sub_col = subtle_color(ui);

    // A. Month-over-Month Bridge ("Why did this month cost more?")
    section_card(
        ui,
        "Month-over-Month Bridge — \"Why did this month cost more?\"",
        Some("Compare any two months to pinpoint the exact categories that went up or down."),
        |ui| {
            if months.len() < 2 {
                ui.label(
                    RichText::new("Import at least 2 months of statements to compare month-over-month changes.")
                        .color(sub_col),
                );
            } else {
                ui.horizontal_wrapped(|ui| {
                    ui.label("Compare:");
                    egui::ComboBox::from_id_salt("bridge_prev_v2")
                        .selected_text(bridge_prev_month.as_str())
                        .show_ui(ui, |ui| {
                            for m in months {
                                ui.selectable_value(bridge_prev_month, m.clone(), m);
                            }
                        });
                    ui.label("to");
                    egui::ComboBox::from_id_salt("bridge_curr_v2")
                        .selected_text(bridge_curr_month.as_str())
                        .show_ui(ui, |ui| {
                            for m in months {
                                ui.selectable_value(bridge_curr_month, m.clone(), m);
                            }
                        });
                });

                if let Some(b) = bridge {
                    ui.add_space(4.0);
                    let col = accent_for_theme(
                        if b.total_delta_cents > 0 { SPEND_RED } else { INCOME_GREEN },
                        dark,
                    );
                    ui.label(
                        RichText::new(format!(
                            "{}: {}   to   {}: {}   (Net Change: {})",
                            b.prev_month,
                            format_cents(b.prev_total_cents),
                            b.curr_month,
                            format_cents(b.curr_total_cents),
                            format_cents_signed(b.total_delta_cents)
                        ))
                        .size(13.5)
                        .strong()
                        .color(col),
                    );
                    ui.add_space(6.0);

                    let max_bars = if ui.available_width() >= 1200.0 { 10 } else { 8 };
                    let top_bridge: Vec<_> = b.items.iter().take(max_bars).collect();
                    let mut pos_bars = Vec::new();
                    let mut neg_bars = Vec::new();
                    let b_labels: Vec<String> = top_bridge
                        .iter()
                        .map(|i| short_cat_label(&i.category_name).to_string())
                        .collect();
                    let mut max_pos = 10.0_f64;
                    let mut min_neg = 0.0_f64;
                    for (i, item) in top_bridge.iter().enumerate() {
                        let v = item.delta_cents as f64 / 100.0;
                        if v >= 0.0 {
                            max_pos = max_pos.max(v);
                            pos_bars.push(
                                Bar::new(i as f64, v).width(0.58).name(format!(
                                    "{} ({})",
                                    short_cat_label(&item.category_name),
                                    format_cents_signed(item.delta_cents)
                                )),
                            );
                        } else {
                            min_neg = min_neg.min(v);
                            neg_bars.push(
                                Bar::new(i as f64, v).width(0.58).name(format!(
                                    "{} ({})",
                                    short_cat_label(&item.category_name),
                                    format_cents_signed(item.delta_cents)
                                )),
                            );
                        }
                    }

                    let max_lbl_chars = if ui.available_width() >= 1200.0 { 16 } else { 11 };

                    Plot::new("mom_bridge_plot_v2")
                        .height(195.0)
                        .legend(Legend::default().position(Corner::RightTop))
                        .allow_zoom(false)
                        .allow_drag(false)
                        .allow_scroll(false)
                        .show_grid([false, true])
                        .include_y(min_neg * 1.22)
                        .include_y(max_pos * 1.18)
                        .x_axis_formatter(move |mark, _| {
                            let idx = mark.value.round() as isize;
                            if (mark.value - idx as f64).abs() < 0.01
                                && idx >= 0
                                && (idx as usize) < b_labels.len()
                            {
                                truncate_axis_label(&b_labels[idx as usize], max_lbl_chars)
                            } else {
                                String::new()
                            }
                        })
                        .y_axis_formatter(|mark, _| format_axis_dollars(mark.value, true))
                        .show(ui, |plot_ui| {
                            plot_ui.bar_chart(BarChart::new(pos_bars).color(SPEND_RED).name("Increase"));
                            plot_ui.bar_chart(BarChart::new(neg_bars).color(INCOME_GREEN).name("Decrease"));
                        });

                    ui.add_space(8.0);
                    let col_gap = if ui.available_width() >= 1200.0 { 28.0 } else { 16.0 };
                    egui::ScrollArea::horizontal()
                        .id_salt("mom_bridge_table_hscroll")
                        .show(ui, |ui| {
                            egui::Grid::new("mom_bridge_detail_grid")
                                .striped(true)
                                .num_columns(4)
                                .spacing([col_gap, 5.0])
                                .show(ui, |ui| {
                                    ui.strong("Category");
                                    ui.strong(&b.prev_month);
                                    ui.strong(&b.curr_month);
                                    ui.strong("Change");
                                    ui.end_row();
                                    for item in b.items.iter().take(12) {
                                        if ui.link(&item.category_name).clicked() {
                                            *drill_category = item.category_id;
                                        }
                                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                            ui.label(
                                                RichText::new(format_cents(item.prev_cents)).color(sub_col),
                                            );
                                        });
                                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                            ui.label(format_cents(item.curr_cents));
                                        });
                                        let dc = accent_for_theme(
                                            if item.delta_cents > 0 { SPEND_RED } else { INCOME_GREEN },
                                            dark,
                                        );
                                        ui.with_layout(egui::Layout::right_to_left(egui::Align::Center), |ui| {
                                            ui.label(
                                                RichText::new(format_cents_signed(item.delta_cents))
                                                    .strong()
                                                    .color(dc),
                                            );
                                        });
                                        ui.end_row();
                                    }
                                });
                        });
                }
            }
        },
    );

    ui.add_space(12.0);

    // B. Responsive Two-Column: Recurring Subscriptions & Bills | Anomalies & Duplicate Checks
    responsive_two_columns(
        ui,
        860.0,
        |ui| {
            section_card(
                ui,
                "Recurring Subscriptions & Bills",
                Some("Automatically detected repeating charges and their annualized impact."),
                |ui| {
                    if recurring.is_empty() {
                        ui.label(
                            RichText::new("No recurring charges detected yet. Import 2+ months to spot subscriptions.")
                                .color(sub_col),
                        );
                    } else {
                        egui::ScrollArea::horizontal()
                            .id_salt("recurring_table_hscroll")
                            .show(ui, |ui| {
                                egui::Grid::new("recurring_grid_v2")
                                    .striped(true)
                                    .num_columns(4)
                                    .spacing([12.0, 5.0])
                                    .show(ui, |ui| {
                                        ui.strong("Merchant");
                                        ui.strong("Cadence");
                                        ui.strong("Avg Charge");
                                        ui.strong("Est. Annual");
                                        ui.end_row();
                                        for r in recurring.iter().take(18) {
                                            ui.label(&r.merchant_name);
                                            ui.label(RichText::new(&r.cadence_label).color(sub_col));
                                            ui.label(format_cents(r.avg_amount_cents));
                                            ui.label(
                                                RichText::new(format_cents(r.estimated_annual_cents))
                                                    .strong()
                                                    .color(accent_for_theme(PURPLE_ACCENT, dark)),
                                            );
                                            ui.end_row();
                                        }
                                    });
                            });
                    }
                },
            );
        },
        |ui| {
            section_card(
                ui,
                "Anomalies & Duplicate Checks",
                Some("Unusual spikes, large first-time merchants, and potential duplicate charges."),
                |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.label("Large new merchant threshold ($):");
                        ui.add(
                            egui::DragValue::new(anomaly_threshold_dollars)
                                .speed(25.0)
                                .range(25.0..=10_000.0),
                        );
                    });
                    ui.add_space(6.0);

                    if anomalies.is_empty() {
                        ui.label(
                            RichText::new("No unusual spending spikes or duplicate charges detected.")
                                .color(accent_for_theme(INCOME_GREEN, dark)),
                        );
                    } else {
                        for a in anomalies.iter().take(15) {
                            let (badge, col) = match a.kind {
                                AnomalyKind::MerchantSpike => ("SPIKE", WARN_AMBER),
                                AnomalyKind::LargeNewMerchant => ("NEW LARGE", ACCENT_BLUE),
                                AnomalyKind::PossibleDuplicate => ("POSSIBLE DUPE", SPEND_RED),
                            };
                            ui.horizontal_wrapped(|ui| {
                                status_badge(ui, badge, col);
                                ui.label(
                                    RichText::new(format!("{} • {}", a.txn_date, a.merchant_name))
                                        .strong(),
                                );
                                ui.label(
                                    RichText::new(format_cents(a.amount_cents))
                                        .strong()
                                        .color(accent_for_theme(col, dark)),
                                );
                            });
                            ui.label(RichText::new(&a.explanation).size(11.5).color(sub_col));
                            ui.add_space(5.0);
                        }
                    }
                },
            );
        },
    );
}

fn short_cat_label(full: &str) -> &str {
    full.split('>').last().unwrap_or(full).trim()
}

fn truncate_axis_label(s: &str, max_chars: usize) -> String {
    let count = s.chars().count();
    if count <= max_chars {
        s.to_string()
    } else {
        let mut out: String = s.chars().take(max_chars.saturating_sub(1)).collect();
        out.push('…');
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::analytics::spending::SpendingBreakdown;

    #[test]
    fn spending_narrative_summarizes_drop_and_top_driver() {
        let analysis = DetailedSpendingAnalysis {
            breakdown: SpendingBreakdown {
                start_date: NaiveDate::from_ymd_opt(2025, 4, 1).unwrap(),
                end_date: NaiveDate::from_ymd_opt(2025, 6, 30).unwrap(),
                total_spend_cents: 450_000,
                prev_total_spend_cents: 500_000,
                categories: vec![crate::analytics::spending::CategoryRanking {
                    category_id: Some(1),
                    category_name: "Food > Restaurants".into(),
                    kind: CategoryKind::Discretionary,
                    spend_cents: 120_000,
                    prev_window_spend_cents: 90_000,
                    delta_cents: 30_000,
                    delta_pct: Some(33.3),
                    txn_count: 20,
                    share_pct: 26.7,
                }],
                merchants: vec![],
            },
            essential_cents: 270_000,
            discretionary_cents: 180_000,
            essential_pct: 60.0,
            discretionary_pct: 40.0,
            txn_count: 65,
            daily_avg_cents: 4_945,
            avg_txn_cents: 6_923,
            median_txn_cents: 3_200,
            largest_txn: None,
            top_trend_categories: vec![],
            monthly_trend: vec![],
            weekday_spending: vec![],
            account_breakdown: vec![],
            cumulative_current: vec![],
            cumulative_previous: vec![],
        };

        let (headline, detail, color) =
            build_spending_narrative(&analysis, SpendingWindowPreset::ThreeMonths);
        assert!(headline.contains("down 10.0%"));
        assert!(headline.contains("$4,500.00"));
        assert_eq!(color, INCOME_GREEN);
        assert!(detail.contains("Essentials accounted for 60%"));
        assert!(detail.contains("Restaurants"));
    }

    #[test]
    fn axis_dollars_formats_commas_and_signs_cleanly() {
        assert_eq!(format_axis_dollars(0.0, true), "$0");
        assert_eq!(format_axis_dollars(2000.0, true), "+$2,000");
        assert_eq!(format_axis_dollars(-645.0, true), "-$645");
        assert_eq!(format_axis_dollars(15212.0, false), "$15,212");
    }
}
