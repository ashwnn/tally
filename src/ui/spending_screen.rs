use crate::analytics::anomalies::{detect_anomalies, AnomalyItem, AnomalyKind};
use crate::analytics::cashflow::{compute_cash_flow, MonthlyCashFlow};
use crate::analytics::insights::{
    compute_budget_status, compute_insights, compute_month_pace, suggest_budgets, BudgetState,
    BudgetStatus, BudgetSuggestion, Insight, InsightDrill, InsightKind, MonthPace,
};
use crate::analytics::recurring::{detect_recurring, RecurringCharge, RecurringClass};
use crate::analytics::spending::{
    compute_month_bridge_filtered, detailed_with_comparison, DetailedSpendingAnalysis, MonthBridge,
    SpendingFilter,
};
use crate::models::{format_cents, format_cents_signed, parse_amount_cents, Account, CategoryKind};
use crate::ui::theme::{
    horizontal_bar_meter, kpi_card_grid, responsive_two_columns, section_card, status_badge,
    style_plot, KpiItem, ACCENT_BLUE, CATEGORY_PALETTE, INCOME_GREEN, MUTED_TEXT, PURPLE_ACCENT,
    SPEND_RED, WARN_AMBER,
};
use crate::ui::{FinanceApp, Screen};
use chrono::{Datelike, Duration, Local, NaiveDate};
use egui::{Color32, CornerRadius, Rect, RichText, Sense, Stroke, Ui, Vec2};
use egui_plot::{Bar, BarChart, Corner, Legend, Line, LineStyle, Plot, PlotPoints};

type DrillTarget = Option<(Option<i64>, Option<(NaiveDate, NaiveDate)>)>;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SpendingWindowPreset {
    #[default]
    OneMonth,
    TwoMonths,
    ThreeMonths,
    SixMonths,
    TwelveMonths,
    YearToDate,
    AllTime,
}

impl SpendingWindowPreset {
    fn label(self) -> &'static str {
        match self {
            Self::OneMonth => "1M",
            Self::TwoMonths => "2M",
            Self::ThreeMonths => "3M",
            Self::SixMonths => "6M",
            Self::TwelveMonths => "12M",
            Self::YearToDate => "YTD",
            Self::AllTime => "All",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum SpendingSubTab {
    #[default]
    Overview,
    Trends,
    Habits,
    Subscriptions,
    Budgets,
    ChangesAndAlerts,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TrendChartMode {
    #[default]
    NeedsVsWants,
    TopCategories,
    Weekday,
    Pace,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MerchantSortMode {
    #[default]
    TotalSpend,
    MostVisits,
    HighestAvgTicket,
    BiggestIncrease,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct SpendingCacheKey {
    month: Option<String>,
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
    previous_start: NaiveDate,
    latest_date: NaiveDate,
    earliest_date: NaiveDate,
    accounts: Vec<Account>,
    months: Vec<String>,
    analysis: DetailedSpendingAnalysis,
    recurring: Vec<RecurringCharge>,
    anomalies: Vec<AnomalyItem>,
    bridge: Option<MonthBridge>,
    pace: Option<MonthPace>,
    insights: Vec<Insight>,
    month_cashflow: Option<MonthlyCashFlow>,
    budget_statuses: Vec<BudgetStatus>,
    budget_suggestions: Vec<BudgetSuggestion>,
    /// Essential/discretionary categories without a budget: (id, display path).
    budgetable_categories: Vec<(i64, String)>,
}

#[derive(Default)]
pub struct SpendingState {
    pub month: Option<String>,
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
    pub new_budget_category: Option<i64>,
    pub new_budget_amount: String,
    /// Armed "Remove" on the Budgets card (second click confirms).
    pub pending_budget_remove: Option<i64>,
    cache: Option<SpendingCacheData>,
}

/// Budget mutations collected while rendering the Budgets card; applied
/// afterwards via `app.db`/`mark_dirty`/`set_toast` (the cache borrows
/// `app.spending_state`, so `&mut FinanceApp` can't reach into the renderer).
#[derive(Default)]
struct BudgetActions {
    upserts: Vec<(i64, i64)>,
    confirm_remove: Option<i64>,
    arm_remove: Option<i64>,
    toasts: Vec<(String, bool)>,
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
        if i > 0 && (bytes.len() - i).is_multiple_of(3) {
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
    let months_back = match preset {
        SpendingWindowPreset::OneMonth => 0,
        SpendingWindowPreset::TwoMonths => 1,
        SpendingWindowPreset::ThreeMonths => 2,
        SpendingWindowPreset::SixMonths => 5,
        SpendingWindowPreset::TwelveMonths => 11,
        SpendingWindowPreset::YearToDate => latest_date.month0(),
        SpendingWindowPreset::AllTime => return earliest_date,
    };
    latest_date
        .with_day(1)
        .and_then(|d| d.checked_sub_months(chrono::Months::new(months_back)))
        .unwrap_or(earliest_date)
}

pub(super) fn month_picker(app: &mut FinanceApp, ui: &mut Ui) {
    if ensure_cache(app).is_err() {
        return;
    }
    let state = &mut app.spending_state;
    let Some(cache) = &state.cache else { return };
    if cache.months.is_empty() {
        return;
    }
    ui.spacing_mut().interact_size.y = 36.;
    egui::ComboBox::from_id_salt("period_end")
        .width(152.)
        .selected_text(cache.latest_date.format("%B %Y").to_string())
        .show_ui(ui, |ui| {
            for (i, month) in cache.months.iter().enumerate() {
                if let Ok(date) = NaiveDate::parse_from_str(&format!("{month}-01"), "%Y-%m-%d") {
                    if ui
                        .selectable_value(
                            &mut state.month,
                            (i != 0).then(|| month.clone()),
                            date.format("%B %Y").to_string(),
                        )
                        .clicked()
                    {
                        state.bridge_curr_month = month.clone();
                        state.bridge_prev_month =
                            cache.months.get(i + 1).cloned().unwrap_or_default();
                    }
                }
            }
        });
}

fn previous_period(start: NaiveDate, end: NaiveDate) -> Option<(NaiveDate, NaiveDate)> {
    if start.day() != 1 {
        return None;
    }
    let n = (end.year() - start.year()) * 12 + end.month() as i32 - start.month() as i32 + 1;
    let months = chrono::Months::new(n.try_into().ok()?);
    let prior = start.checked_sub_months(months)?;
    let through = if end.succ_opt()?.day() == 1 {
        start.pred_opt()?
    } else {
        end.checked_sub_months(months)?
    };
    Some((prior, through))
}

fn ensure_cache(app: &mut FinanceApp) -> Result<(), String> {
    if app.spending_state.anomaly_threshold_dollars <= 0.0 {
        app.spending_state.anomaly_threshold_dollars = 200.0;
    }
    let anomaly_threshold_cents =
        (app.spending_state.anomaly_threshold_dollars * 100.0).round() as i64;

    let desired_key = SpendingCacheKey {
        month: app.spending_state.month.clone(),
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
        .query_row(
            "SELECT MIN(txn_date) FROM transactions WHERE (?1 IS NULL OR account_id=?1)",
            [app.spending_state.account_filter],
            |r| r.get::<_, Option<String>>(0),
        )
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

    let selected = app
        .spending_state
        .month
        .as_ref()
        .filter(|m| months.contains(m) && Some(*m) != months.first());
    let latest_date = selected
        .and_then(|m| bridge_drill_range(m, m))
        .map_or(latest_date, |(_, end)| end);
    app.spending_state.month = selected.cloned();
    let bridge_stale = !months.contains(&app.spending_state.bridge_curr_month)
        || !months.contains(&app.spending_state.bridge_prev_month);
    if months.len() >= 2 && bridge_stale {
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

    let comparison = previous_period(start_date, latest_date);
    let previous_start = comparison.map_or_else(
        || start_date - Duration::days((latest_date - start_date).num_days() + 1),
        |pair| pair.0,
    );
    let analysis =
        detailed_with_comparison(&app.db, &filter, comparison).map_err(|e| e.to_string())?;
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

    let pace = compute_month_pace(
        &app.db,
        latest_date,
        app.spending_state.account_filter,
        app.spending_state.exclude_one_offs,
    )
    .ok();
    let insights = compute_insights(
        &app.db,
        latest_date,
        app.spending_state.account_filter,
        app.spending_state.exclude_one_offs,
        anomaly_threshold_cents,
    )
    .unwrap_or_default();
    let pace_month = pace
        .as_ref()
        .map(|p| p.month.clone())
        .unwrap_or_else(|| latest_date.format("%Y-%m").to_string());
    let month_cashflow = compute_cash_flow(&app.db, 0)
        .ok()
        .and_then(|cf| cf.monthly.into_iter().find(|m| m.month == pace_month));

    let budget_statuses = compute_budget_status(
        &app.db,
        latest_date,
        app.spending_state.account_filter,
        app.spending_state.exclude_one_offs,
    )
    .unwrap_or_default();
    // Suggestions are only needed for the card's empty state.
    let budget_suggestions = if budget_statuses.is_empty() {
        suggest_budgets(&app.db, latest_date, 5).unwrap_or_default()
    } else {
        Vec::new()
    };
    let budgeted_ids: std::collections::HashSet<i64> =
        budget_statuses.iter().map(|b| b.category_id).collect();
    let mut budgetable_categories: Vec<(i64, String)> = {
        let labels = app.db.category_display_map().unwrap_or_default();
        app.db
            .list_categories()
            .unwrap_or_default()
            .into_iter()
            .filter(|c| {
                !budgeted_ids.contains(&c.id)
                    && matches!(
                        c.kind,
                        CategoryKind::Essential | CategoryKind::Discretionary
                    )
            })
            .map(|c| {
                (
                    c.id,
                    labels.get(&c.id).cloned().unwrap_or_else(|| c.name.clone()),
                )
            })
            .collect()
    };
    budgetable_categories.sort_by(|a, b| a.1.cmp(&b.1));

    let final_key = SpendingCacheKey {
        bridge_prev: app.spending_state.bridge_prev_month.clone(),
        bridge_curr: app.spending_state.bridge_curr_month.clone(),
        ..desired_key
    };

    app.spending_state.cache = Some(SpendingCacheData {
        key: final_key,
        previous_start,
        latest_date,
        earliest_date,
        accounts,
        months,
        analysis,
        recurring,
        anomalies,
        bridge,
        pace,
        insights,
        month_cashflow,
        budget_statuses,
        budget_suggestions,
        budgetable_categories,
    });
    Ok(())
}

pub fn show(app: &mut FinanceApp, ui: &mut Ui) {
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

    let state = &mut app.spending_state;
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().item_spacing.x = 5.;
        for (tab, label) in [
            (SpendingSubTab::Overview, "Overview"),
            (SpendingSubTab::Trends, "Trends"),
            (SpendingSubTab::Subscriptions, "Recurring"),
            (SpendingSubTab::Budgets, "Budgets"),
            (SpendingSubTab::Habits, "Habits"),
            (SpendingSubTab::ChangesAndAlerts, "Changes & alerts"),
        ] {
            if super::theme::tab(ui, label, state.active_tab == tab) {
                state.active_tab = tab;
            }
        }
    });
    ui.separator();
    ui.horizontal_wrapped(|ui| {
        ui.spacing_mut().button_padding = egui::vec2(9., 4.);
        ui.spacing_mut().item_spacing.x = 3.;
        for p in [
            SpendingWindowPreset::OneMonth,
            SpendingWindowPreset::TwoMonths,
            SpendingWindowPreset::ThreeMonths,
            SpendingWindowPreset::SixMonths,
            SpendingWindowPreset::TwelveMonths,
            SpendingWindowPreset::YearToDate,
            SpendingWindowPreset::AllTime,
        ] {
            ui.selectable_value(&mut state.preset, p, p.label())
                .on_hover_text(match p {
                    SpendingWindowPreset::YearToDate => "January through the selected month".into(),
                    SpendingWindowPreset::AllTime => {
                        "All history through the selected month".into()
                    }
                    SpendingWindowPreset::OneMonth => "Selected month".into(),
                    _ => format!(
                        "{} months ending in the selected month",
                        p.label().trim_end_matches('M')
                    ),
                });
        }
        ui.add_space(14.);
        let label = accounts
            .iter()
            .find(|a| Some(a.id) == state.account_filter)
            .map_or_else(
                || "All accounts".into(),
                |a| super::accounts::name(a, &accounts),
            );
        egui::ComboBox::from_id_salt("spending_acc_filter")
            .width(144.)
            .truncate()
            .selected_text(label)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut state.account_filter, None, "All accounts");
                for a in &accounts {
                    ui.selectable_value(
                        &mut state.account_filter,
                        Some(a.id),
                        super::accounts::name(a, &accounts),
                    );
                }
            });
        let filters = match state.kind_filter {
            Some(CategoryKind::Essential) => "Essentials",
            Some(CategoryKind::Discretionary) => "Discretionary",
            _ => "Filters",
        };
        ui.menu_button(
            if state.exclude_one_offs {
                format!("{filters} · No one-offs")
            } else {
                filters.into()
            },
            |ui| {
                ui.selectable_value(&mut state.kind_filter, None, "All spending");
                ui.selectable_value(
                    &mut state.kind_filter,
                    Some(CategoryKind::Essential),
                    "Essentials",
                );
                ui.selectable_value(
                    &mut state.kind_filter,
                    Some(CategoryKind::Discretionary),
                    "Discretionary",
                );
                ui.checkbox(&mut state.exclude_one_offs, "Hide one-offs");
            },
        );
    });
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
    let pace = cache.pace.as_ref();
    let insights = &cache.insights;
    let month_cashflow = cache.month_cashflow.as_ref();
    let budget_statuses = &cache.budget_statuses;
    let budget_suggestions = &cache.budget_suggestions;
    let budgetable_categories = &cache.budgetable_categories;
    let earliest_date = cache.earliest_date;
    let latest_date = cache.latest_date;

    let mut drill_category: DrillTarget = None;
    let mut drill_merchant: DrillTarget = None;
    let mut drill_transaction: Option<i64> = None;
    let mut uncategorized = false;
    let mut go_review = false;
    let mut go_cash_flow = false;
    let mut budget_category = None;
    let mut go_subscriptions_tab = false;
    let mut clear_filters = false;
    let mut go_import = false;
    let mut budget_actions = BudgetActions::default();

    egui::ScrollArea::vertical()
        .id_salt((
            "spending_main_scroll",
            app.spending_state.active_tab as usize,
        ))
        .auto_shrink([false, false])
        .show(ui, |ui| {
            // Empty state with actionable next step
            if analysis.txn_count == 0 && app.spending_state.active_tab != SpendingSubTab::Budgets {
                section_card(
                    ui,
                    "No Spending Data in This View",
                    Some("Adjust your period or filters above, or import a statement to begin."),
                    |ui| {
                        ui.horizontal_wrapped(|ui| {
                            if (app.spending_state.account_filter.is_some()
                                || app.spending_state.kind_filter.is_some()
                                || app.spending_state.exclude_one_offs
                                || app.spending_state.preset != SpendingWindowPreset::AllTime)
                                && ui.button("Show All-Time Spending").clicked()
                            {
                                clear_filters = true;
                            }
                            if ui.button("Go to Import Statements").clicked() {
                                go_import = true;
                            }
                        });
                    },
                );
                return;
            }

            // Secondary tabs keep a compact 1-line summary strip so switching tabs
            // immediately shows charts above the fold.
            if app.spending_state.active_tab != SpendingSubTab::Overview {
                render_compact_context_bar(ui, analysis, recurring);
                ui.add_space(8.0);
            }

            match app.spending_state.active_tab {
                SpendingSubTab::Budgets => {
                    render_budgets_card(
                        ui,
                        budget_statuses,
                        budget_suggestions,
                        budgetable_categories,
                        latest_date,
                        &mut app.spending_state.new_budget_category,
                        &mut app.spending_state.new_budget_amount,
                        &mut app.spending_state.pending_budget_remove,
                        &mut drill_category,
                        &mut budget_actions,
                    );
                }
                SpendingSubTab::Overview => {
                    super::overview::summary(ui, analysis, earliest_date, cache.previous_start);
                    ui.horizontal_wrapped(|ui| {
                        if app.cached_review_count > 0 {
                            ui.label("Some entries still need a category or purchase reason.");
                            go_review = ui
                                .link(format!("Review {} entries", app.cached_review_count))
                                .clicked();
                        } else if let Some(c) = analysis.breakdown.categories.iter().find(|c| {
                            c.kind == CategoryKind::Discretionary
                                && c.spend_cents > 0
                                && c.category_id.is_some_and(|id| {
                                    cache
                                        .budgetable_categories
                                        .iter()
                                        .any(|(cid, _)| *cid == id)
                                })
                        }) {
                            ui.label(format!(
                                "You spent {} on {}.",
                                format_cents(c.spend_cents),
                                short_cat_label(&c.category_name)
                            ));
                            if ui.link("Set a monthly limit").clicked() {
                                budget_category = c.category_id;
                            }
                        } else {
                            ui.label("How much did you keep after spending?");
                            go_cash_flow = ui.link("Check cash flow").clicked();
                        }
                    });
                    ui.add_space(6.);
                    let mut category = None;
                    let mut all = false;
                    super::overview::lists(
                        ui,
                        analysis,
                        &mut category,
                        &mut drill_transaction,
                        &mut all,
                    );
                    if let Some(id) = category {
                        uncategorized = id.is_none();
                        drill_category = Some((id, None));
                    }
                    if all {
                        drill_category = Some((None, None));
                    }
                    ui.add_space(16.);

                    render_overview_tab(
                        ui,
                        analysis,
                        pace,
                        insights,
                        month_cashflow,
                        earliest_date,
                        &mut drill_category,
                        &mut drill_merchant,
                        &mut drill_transaction,
                        &mut go_review,
                        &mut go_subscriptions_tab,
                    );
                }
                SpendingSubTab::Trends => {
                    render_trends_tab(
                        ui,
                        analysis,
                        earliest_date,
                        latest_date,
                        &mut app.spending_state.trend_mode,
                    );
                }
                SpendingSubTab::Habits => {
                    render_habits_tab(
                        ui,
                        analysis,
                        recurring,
                        &mut app.spending_state.merchant_sort,
                        &mut drill_merchant,
                    );
                }
                SpendingSubTab::Subscriptions => {
                    render_subscriptions_tab(ui, recurring, latest_date);
                }
                SpendingSubTab::ChangesAndAlerts => {
                    render_changes_and_alerts_tab(
                        ui,
                        months,
                        bridge,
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

    // Apply Budgets card mutations collected during rendering.
    for (msg, is_error) in budget_actions.toasts {
        app.set_toast(msg, is_error);
    }
    if let Some(category_id) = budget_actions.arm_remove {
        app.spending_state.pending_budget_remove = Some(category_id);
        app.set_toast("Click \"Confirm Remove\" to delete this budget.", false);
    }
    if let Some(category_id) = budget_actions.confirm_remove {
        app.spending_state.pending_budget_remove = None;
        match app.db.delete_budget(category_id) {
            Ok(()) => app.set_toast("Budget removed", false),
            Err(e) => app.set_toast(format!("Could not remove budget: {}", e), true),
        }
        app.mark_dirty();
    }
    for (category_id, monthly_cents) in budget_actions.upserts {
        match app.db.upsert_budget(category_id, monthly_cents) {
            Ok(_) => {
                app.set_toast("Budget saved", false);
                app.spending_state.new_budget_category = None;
                app.spending_state.new_budget_amount.clear();
                app.spending_state.pending_budget_remove = None;
            }
            Err(e) => app.set_toast(format!("Could not save budget: {}", e), true),
        }
        app.mark_dirty();
    }

    if clear_filters {
        app.spending_state.month = None;
        app.spending_state.preset = SpendingWindowPreset::AllTime;
        app.spending_state.account_filter = None;
        app.spending_state.kind_filter = None;
        app.spending_state.exclude_one_offs = false;
        return;
    }
    if go_import {
        app.active_screen = Screen::Import;
        return;
    }
    if go_review {
        app.purchase_review.open_pending();
        app.active_screen = Screen::Review;
        return;
    }
    if go_cash_flow {
        app.active_screen = Screen::BurnAndCashFlow;
        return;
    }
    if let Some(id) = budget_category {
        app.spending_state.new_budget_category = Some(id);
        app.spending_state.new_budget_amount.clear();
        app.spending_state.active_tab = SpendingSubTab::Budgets;
        return;
    }
    if go_subscriptions_tab {
        app.spending_state.active_tab = SpendingSubTab::Subscriptions;
        return;
    }
    if let Some(txn_id) = drill_transaction {
        app.txns_state.detail = Some(txn_id);
        return;
    }
    if drill_category.is_some() || drill_merchant.is_some() {
        let (cat_id, cat_range) = drill_category.unwrap_or((None, None));
        let (merch_id, merch_range) = drill_merchant.unwrap_or((None, None));
        let range = cat_range.or(merch_range).or_else(|| {
            if app.spending_state.active_tab == SpendingSubTab::ChangesAndAlerts {
                bridge_drill_range(
                    &app.spending_state.bridge_prev_month,
                    &app.spending_state.bridge_curr_month,
                )
            } else {
                Some((
                    compute_window_start(app.spending_state.preset, earliest_date, latest_date),
                    latest_date,
                ))
            }
        });
        let t = &mut app.txns_state;
        t.search.clear();
        t.only_one_offs = false;
        t.category_filter = cat_id;
        t.merchant_filter = if cat_id.is_some() { None } else { merch_id };
        t.account_filter = app.spending_state.account_filter;
        t.exclude_transfers = true;
        t.spending_scope = Some(super::transactions_screen::SpendingScope {
            kind: app.spending_state.kind_filter,
            exclude_one_offs: app.spending_state.exclude_one_offs,
            uncategorized,
        });
        t.start_date = range.map(|r| r.0);
        t.end_date = range.map(|r| r.1);
        app.active_screen = Screen::Transactions;
    }
}

/// Date span covering both bridge months (`YYYY-MM`), in chronological order.
fn bridge_drill_range(prev: &str, curr: &str) -> Option<(NaiveDate, NaiveDate)> {
    let first_of = |m: &str| NaiveDate::parse_from_str(&format!("{}-01", m), "%Y-%m-%d").ok();
    let (a, b) = (first_of(prev)?, first_of(curr)?);
    let (start, last) = if a <= b { (a, b) } else { (b, a) };
    let end = last
        .checked_add_months(chrono::Months::new(1))?
        .pred_opt()?;
    Some((start, end))
}

fn has_partial_prior_window(analysis: &DetailedSpendingAnalysis, earliest_date: NaiveDate) -> bool {
    let b = &analysis.breakdown;
    let prev_start = previous_period(b.start_date, b.end_date).map_or_else(
        || b.start_date - Duration::days((b.end_date - b.start_date).num_days() + 1),
        |v| v.0,
    );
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

    // Only true subscriptions/bills count — regular-cadence spending
    // (groceries, takeout) is not a committed monthly cost.
    let recurring_annual: i64 = recurring
        .iter()
        .filter(|r| r.classification != RecurringClass::RegularSpending)
        .map(|r| r.estimated_annual_cents)
        .sum();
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

/// Width of a single-line text in points, using the fonts cache (memoized, cheap per frame).
fn measure_text_width(ui: &Ui, text: &str, font: egui::FontId) -> f32 {
    ui.painter()
        .layout_no_wrap(text.to_string(), font, Color32::WHITE)
        .size()
        .x
}

#[allow(clippy::too_many_arguments)]
fn render_budgets_card(
    ui: &mut Ui,
    budgets: &[BudgetStatus],
    suggestions: &[BudgetSuggestion],
    budgetable_categories: &[(i64, String)],
    latest_date: NaiveDate,
    new_budget_category: &mut Option<i64>,
    new_budget_amount: &mut String,
    pending_budget_remove: &mut Option<i64>,
    drill_category: &mut DrillTarget,
    actions: &mut BudgetActions,
) {
    let dark = ui.visuals().dark_mode;
    let sub_col = subtle_color(ui);
    let month_start = latest_date.with_day(1).unwrap_or(latest_date);

    section_card(
        ui,
        "Budgets",
        Some(
            "Choose a category and a monthly limit. Budgets track spending in the selected month, even when viewing multiple months.",
        ),
        |ui| {
            if budgets.is_empty() {
                ui.label(
                    RichText::new("Set monthly budgets to see whether you're on track.")
                        .color(sub_col),
                );
                if !suggestions.is_empty() {
                    ui.add_space(6.0);
                    ui.label(
                        RichText::new("Suggested from your typical months:")
                            .size(11.5)
                            .color(sub_col),
                    );
                    for s in suggestions {
                        ui.horizontal(|ui| {
                            ui.label(&s.category_name);
                            if ui
                                .small_button(format!("Use {}", format_cents(s.suggested_cents)))
                                .clicked()
                            {
                                actions.upserts.push((s.category_id, s.suggested_cents));
                            }
                        });
                    }
                    if suggestions.len() > 1 && ui.small_button("Use all suggestions").clicked() {
                        for s in suggestions {
                            actions.upserts.push((s.category_id, s.suggested_cents));
                        }
                    }
                }
                ui.add_space(8.0);
            } else {
                let track = bar_track_color(ui);
                for st in budgets {
                    let (fill_col, status_text) = match st.state {
                        BudgetState::Over => (
                            accent_for_theme(SPEND_RED, dark),
                            format!("{} over", format_cents(st.spent_cents - st.budget_cents)),
                        ),
                        BudgetState::AtRisk => (
                            accent_for_theme(WARN_AMBER, dark),
                            format!(
                                "on pace to go over by {}",
                                format_cents(st.projected_cents - st.budget_cents)
                            ),
                        ),
                        BudgetState::OnTrack => (
                            accent_for_theme(INCOME_GREEN, dark),
                            format!("{} left", format_cents(st.budget_cents - st.spent_cents)),
                        ),
                    };
                    ui.horizontal(|ui| {
                        // Reserve room for the Edit / Remove buttons.
                        let reserve = 154.0;
                        let row_w = (ui.available_width() - reserve).max(80.0);
                        let (rect, resp) =
                            ui.allocate_exact_size(Vec2::new(row_w, 22.0), Sense::click());
                        ui.scope_builder(egui::UiBuilder::new().max_rect(rect), |ui| {
                            ui.horizontal(|ui| {
                                // Budget the row width up-front: measure the fixed text
                                // columns and give the flexible bar only what remains.
                                // Deriving the bar width from space remaining *after* the
                                // category label overflows the row allocation and inflates
                                // every ancestor width through egui's rect unioning.
                                let gap = ui.spacing().item_spacing.x;
                                let inner = (row_w - gap * 3.0).max(0.0);
                                let small_font = egui::FontId::proportional(11.5);
                                let body_font = egui::TextStyle::Body.resolve(ui.style());
                                let amount_text = format!(
                                    "{} of {}",
                                    format_cents(st.spent_cents),
                                    format_cents(st.budget_cents)
                                );
                                let amount_w =
                                    measure_text_width(ui, &amount_text, small_font.clone())
                                        .min(inner * 0.5);
                                let after_amount = (inner - amount_w).max(0.0);
                                let status_w = measure_text_width(ui, &status_text, small_font)
                                    .min(after_amount * 0.5);
                                let rest = (after_amount - status_w).max(0.0);
                                let cat_natural =
                                    measure_text_width(ui, &st.category_name, body_font);
                                let cat_w = cat_natural.min(rest * 0.6).max(0.0);
                                let bar_w = (rest - cat_w).max(1.0);
                                ui.add_sized(
                                    Vec2::new(cat_w, 18.0),
                                    egui::Label::new(RichText::new(&st.category_name).strong())
                                        .truncate(),
                                );
                                let frac = (st.spent_cents as f32 / st.budget_cents.max(1) as f32)
                                    .clamp(0.0, 1.0);
                                let (bar_rect, _) =
                                    ui.allocate_exact_size(Vec2::new(bar_w, 10.0), Sense::hover());
                                let painter = ui.painter();
                                painter.rect_filled(bar_rect, 5.0, track);
                                let fill_w = bar_rect.width() * frac;
                                if fill_w > 1.0 {
                                    painter.rect_filled(
                                        Rect::from_min_size(bar_rect.min, Vec2::new(fill_w, 10.0)),
                                        5.0,
                                        fill_col,
                                    );
                                }
                                // Thin marker at the projected month-end total.
                                let proj_frac = (st.projected_cents as f32
                                    / st.budget_cents.max(1) as f32)
                                    .clamp(0.0, 1.0);
                                let tick_x = bar_rect.min.x + bar_rect.width() * proj_frac;
                                painter.line_segment(
                                    [
                                        egui::pos2(tick_x, bar_rect.min.y - 2.0),
                                        egui::pos2(tick_x, bar_rect.max.y + 2.0),
                                    ],
                                    Stroke::new(1.5_f32, fill_col),
                                );
                                ui.add_sized(
                                    Vec2::new(amount_w, 18.0),
                                    egui::Label::new(RichText::new(amount_text).size(11.5))
                                        .truncate(),
                                );
                                ui.add_sized(
                                    Vec2::new(status_w, 18.0),
                                    egui::Label::new(
                                        RichText::new(status_text).size(11.5).color(fill_col),
                                    )
                                    .truncate(),
                                );
                            });
                        });
                        if resp.clicked() {
                            *drill_category =
                                Some((Some(st.category_id), Some((month_start, latest_date))));
                        }
                        if ui.small_button("Edit").clicked() {
                            *new_budget_category = Some(st.category_id);
                            *new_budget_amount = format!("{:.2}", st.budget_cents as f64 / 100.0);
                        }
                        let armed = *pending_budget_remove == Some(st.category_id);
                        if ui
                            .small_button(if armed { "Confirm" } else { "Remove" })
                            .clicked()
                        {
                            if armed {
                                actions.confirm_remove = Some(st.category_id);
                            } else {
                                actions.arm_remove = Some(st.category_id);
                            }
                        }
                    });
                    ui.add_space(4.0);
                }
            }

            // "Add budget" inline form.
            if !budgetable_categories.is_empty() || new_budget_category.is_some() {
                ui.add_space(6.0);
                ui.horizontal_wrapped(|ui| {
                    ui.label(RichText::new("Add budget:").size(12.0).color(sub_col));
                    let selected_label = new_budget_category
                        .and_then(|id| {
                            budgetable_categories
                                .iter()
                                .find(|(cid, _)| *cid == id)
                                .map(|(_, n)| n.clone())
                        })
                        .or_else(|| {
                            budgets
                                .iter()
                                .find(|b| Some(b.category_id) == *new_budget_category)
                                .map(|b| b.category_name.clone())
                        })
                        .unwrap_or_else(|| "Choose category".to_string());
                    egui::ComboBox::from_id_salt("new_budget_cat")
                        .selected_text(selected_label)
                        .width(220.0)
                        .show_ui(ui, |ui| {
                            for (cid, name) in budgetable_categories {
                                ui.selectable_value(new_budget_category, Some(*cid), name);
                            }
                        });
                    ui.add(
                        egui::TextEdit::singleline(new_budget_amount)
                            .desired_width(90.0)
                            .hint_text("$ / month"),
                    );
                    if ui.button("Save").clicked() {
                        match (*new_budget_category, parse_amount_cents(new_budget_amount)) {
                            (None, _) => actions
                                .toasts
                                .push(("Choose a category for the budget.".into(), true)),
                            (Some(_), None) => actions
                                .toasts
                                .push(("Enter a valid budget amount, e.g. 400.00".into(), true)),
                            (Some(_), Some(c)) if c <= 0 => actions
                                .toasts
                                .push(("Enter a budget amount greater than zero.".into(), true)),
                            (Some(cid), Some(cents)) => {
                                actions.upserts.push((cid, cents));
                            }
                        }
                    }
                });
            }
        },
    );
}

fn annualize_window_spend(cents: i64, days: i64) -> i64 {
    let days = i128::from(days.max(1));
    let yearly_cents = (i128::from(cents) * 365 + days / 2) / days;
    yearly_cents.min(i128::from(i64::MAX)) as i64
}

fn render_annualized_impact(ui: &mut Ui, analysis: &DetailedSpendingAnalysis) {
    let breakdown = &analysis.breakdown;
    let days = (breakdown.end_date - breakdown.start_date).num_days() + 1;
    let annual_cost = |cents| format!("{} / yr", format_cents(annualize_window_spend(cents, days)));
    let mut items = vec![KpiItem {
        title: "Spending at this pace",
        value: format!(
            "{} / yr",
            format_cents(analysis.daily_avg_cents.saturating_mul(365))
        ),
        subtitle: Some(format!("{} / day", format_cents(analysis.daily_avg_cents))),
        accent: Some(SPEND_RED),
    }];
    if let Some(category) = breakdown.categories.iter().find(|c| {
        c.kind == CategoryKind::Discretionary && c.category_id.is_some() && c.spend_cents > 0
    }) {
        items.push(KpiItem {
            title: "Top discretionary category",
            value: annual_cost(category.spend_cents),
            subtitle: Some(category.category_name.clone()),
            accent: Some(WARN_AMBER),
        });
    }
    if let Some(merchant) = breakdown.merchants.first().filter(|m| m.spend_cents > 0) {
        items.push(KpiItem {
            title: "Top merchant",
            value: annual_cost(merchant.spend_cents),
            subtitle: Some(merchant.merchant_name.clone()),
            accent: Some(PURPLE_ACCENT),
        });
    }
    section_card(
        ui,
        "Annualized Impact",
        Some("If spending in the selected period continued for a full year."),
        |ui| kpi_card_grid(ui, &items, 185.0),
    );
}

#[allow(clippy::too_many_arguments)]
fn render_overview_tab(
    ui: &mut Ui,
    analysis: &DetailedSpendingAnalysis,
    pace: Option<&MonthPace>,
    insights: &[Insight],
    month_cashflow: Option<&MonthlyCashFlow>,
    earliest_date: NaiveDate,
    drill_category: &mut DrillTarget,
    drill_merchant: &mut DrillTarget,
    drill_transaction: &mut Option<i64>,
    go_review: &mut bool,
    go_subscriptions_tab: &mut bool,
) {
    let dark = ui.visuals().dark_mode;
    let sub_col = subtle_color(ui);
    let partial_prior = has_partial_prior_window(analysis, earliest_date);

    ui.collapsing("Monthly pace and cash flow",|ui|{
    // A. "This month" hero — pace vs typical, income context, needs/wants split.
    let month_title = pace
        .and_then(|p| NaiveDate::parse_from_str(&format!("{}-01", p.month), "%Y-%m-%d").ok())
        .map(|d| d.format("%B %Y").to_string())
        .unwrap_or_else(|| "This Month".to_string());
    section_card(
        ui,
        &format!("This month — {}", month_title),
        Some("How your spending pace compares with your typical month."),
        |ui| {
            if let Some(p) = pace {
                ui.label(
                    RichText::new(format_cents(p.spent_to_date_cents))
                        .size(30.0)
                        .strong(),
                );
                ui.label(
                    RichText::new(format!(
                        "spent so far through day {} of {}{}",
                        p.day_of_month,
                        p.days_in_month,
                        if p.is_partial { " (partial month)" } else { "" }
                    ))
                    .size(12.0)
                    .color(sub_col),
                );
                ui.add_space(8.0);

                if let (Some(typ_td), Some(typ_m)) =
                    (p.typical_to_date_cents, p.typical_month_cents)
                {
                    // Progress bar: spent so far vs typical month, tick at typical to-date.
                    let bar_h = 14.0_f32;
                    let avail_w = ui.available_width().max(60.0);
                    let scale = p
                        .projected_month_end_cents
                        .unwrap_or(0)
                        .max(typ_m)
                        .max(p.spent_to_date_cents)
                        .max(1) as f32;
                    let (rect, _) =
                        ui.allocate_exact_size(Vec2::new(avail_w, bar_h), Sense::hover());
                    let painter = ui.painter();
                    painter.rect_filled(rect, 7.0, bar_track_color(ui));
                    let spent_w =
                        rect.width() * (p.spent_to_date_cents as f32 / scale).clamp(0.0, 1.0);
                    if spent_w > 1.0 {
                        painter.rect_filled(
                            Rect::from_min_size(rect.min, Vec2::new(spent_w, bar_h)),
                            7.0,
                            accent_for_theme(ACCENT_BLUE, dark),
                        );
                    }
                    let tick_x =
                        rect.min.x + rect.width() * (typ_td as f32 / scale).clamp(0.0, 1.0);
                    let end_x = rect.min.x + rect.width() * (typ_m as f32 / scale).clamp(0.0, 1.0);
                    painter.line_segment(
                        [
                            egui::pos2(tick_x, rect.min.y - 4.0),
                            egui::pos2(tick_x, rect.max.y + 4.0),
                        ],
                        Stroke::new(2.0_f32, accent_for_theme(WARN_AMBER, dark)),
                    );
                    // When the two markers nearly coincide, the amber one is
                    // enough on its own — drawing both reads as one blob.
                    if (end_x - tick_x).abs() > rect.width() * 0.015 {
                        painter.line_segment(
                            [
                                egui::pos2(end_x, rect.min.y - 4.0),
                                egui::pos2(end_x, rect.max.y + 4.0),
                            ],
                            Stroke::new(1.5_f32, sub_col),
                        );
                    }
                    ui.add_space(2.0);
                    ui.label(
                        RichText::new(
                            "filled = spent so far  •  amber tick = usual spend by today  •  grey tick = typical full month",
                        )
                        .size(10.5)
                        .color(sub_col),
                    );
                    ui.add_space(6.0);

                    let delta = p.spent_to_date_cents - typ_td;
                    let on_pace = (delta.abs() as f64) <= (typ_td.max(1) as f64) * 0.05;
                    let (msg, col) = if on_pace {
                        (
                            "Right on your usual pace.".to_string(),
                            accent_for_theme(ACCENT_BLUE, dark),
                        )
                    } else if delta > 0 {
                        (
                            format!(
                                "You've spent {} more than usual by day {}.",
                                format_cents(delta),
                                p.day_of_month
                            ),
                            accent_for_theme(SPEND_RED, dark),
                        )
                    } else {
                        (
                            format!(
                                "You've spent {} less than usual by day {}.",
                                format_cents(-delta),
                                p.day_of_month
                            ),
                            accent_for_theme(INCOME_GREEN, dark),
                        )
                    };
                    ui.label(RichText::new(msg).strong().color(col));
                    if let Some(proj) = p.projected_month_end_cents {
                        ui.label(
                            RichText::new(format!(
                                "Projected month-end ~{} vs typical {}.",
                                format_cents(proj),
                                format_cents(typ_m)
                            ))
                            .size(12.0)
                            .color(sub_col),
                        );
                    }
                } else {
                    ui.label(
                        RichText::new(
                            "Not enough history yet to compare — import 2+ full months of statements.",
                        )
                        .size(12.0)
                        .color(sub_col),
                    );
                }

                if let Some(cf) = month_cashflow {
                    ui.add_space(4.0);
                    let saved_col = if cf.saved_cents >= 0 {
                        accent_for_theme(INCOME_GREEN, dark)
                    } else {
                        accent_for_theme(SPEND_RED, dark)
                    };
                    ui.horizontal_wrapped(|ui| {
                        ui.label(
                            RichText::new(format!(
                                "Income received: {}{}",
                                format_cents(cf.income_cents),
                                if p.is_partial { " (partial month)" } else { "" }
                            ))
                            .size(12.0),
                        );
                        ui.label(RichText::new("•").color(sub_col));
                        ui.label(
                            RichText::new(format!(
                                "Saved so far: {}",
                                format_cents(cf.saved_cents)
                            ))
                            .size(12.0)
                            .color(saved_col),
                        );
                    });
                }

                // Compact needs/wants split — the only place it appears on Overview.
                ui.add_space(8.0);
                let ess_frac = (analysis.essential_pct / 100.0).clamp(0.0, 1.0) as f32;
                let bar_h = 8.0_f32;
                let avail_w = ui.available_width().max(60.0);
                let (rect, _) = ui.allocate_exact_size(Vec2::new(avail_w, bar_h), Sense::hover());
                let painter = ui.painter();
                painter.rect_filled(rect, 4.0, bar_track_color(ui));
                let ess_w = rect.width() * ess_frac;
                if ess_w > 1.0 {
                    painter.rect_filled(
                        Rect::from_min_size(rect.min, Vec2::new(ess_w, bar_h)),
                        4.0,
                        accent_for_theme(ACCENT_BLUE, dark),
                    );
                }
                let disc_w = rect.width() - ess_w;
                if disc_w > 1.0 {
                    let gap = if ess_w > 1.0 { 1.0 } else { 0.0 };
                    painter.rect_filled(
                        Rect::from_min_size(
                            egui::pos2(rect.min.x + ess_w + gap, rect.min.y),
                            Vec2::new((disc_w - gap).max(0.0), bar_h),
                        ),
                        4.0,
                        accent_for_theme(PURPLE_ACCENT, dark),
                    );
                }
                ui.label(
                    RichText::new(format!(
                        "Needs {:.0}% ({})  •  Wants {:.0}% ({})",
                        analysis.essential_pct,
                        format_cents(analysis.essential_cents),
                        analysis.discretionary_pct,
                        format_cents(analysis.discretionary_cents)
                    ))
                    .size(11.0)
                    .color(sub_col),
                );
            } else {
                ui.label(RichText::new("No transactions this month yet.").color(sub_col));
            }
        },
    );

    ui.add_space(12.0);

    });
    render_annualized_impact(ui, analysis);
    ui.add_space(12.0);

    // B. "Worth a look" — insight rows that drill into the data behind them.
    section_card(
        ui,
        "Worth a look",
        Some("Unusual patterns in your latest month. Click a row to inspect it."),
        |ui| {
            if insights.is_empty() {
                ui.label(
                    RichText::new("Nothing unusual this month — spending looks normal.")
                        .color(accent_for_theme(INCOME_GREEN, dark)),
                );
            } else {
                for ins in insights {
                    let (badge, col) = match ins.kind {
                        InsightKind::PossibleDuplicate => ("POSSIBLE DUPE", SPEND_RED),
                        InsightKind::CategoryAboveUsual => ("ABOVE USUAL", WARN_AMBER),
                        InsightKind::MerchantMoreOften => ("HABIT SHIFT", WARN_AMBER),
                        InsightKind::LargeOneOff => ("ONE-OFF", ACCENT_BLUE),
                        InsightKind::NewSubscription => ("NEW SUB", PURPLE_ACCENT),
                        InsightKind::PriceIncrease => ("PRICE UP", SPEND_RED),
                        InsightKind::UnreviewedTransactions => ("REVIEW", ACCENT_BLUE),
                        InsightKind::BudgetOver => ("OVER BUDGET", SPEND_RED),
                        InsightKind::BudgetAtRisk => ("AT RISK", WARN_AMBER),
                    };
                    let resp = ui
                        .scope(|ui| {
                            ui.horizontal_wrapped(|ui| {
                                status_badge(ui, badge, col);
                                ui.label(RichText::new(&ins.title).strong());
                                ui.label(
                                    RichText::new(format_cents(ins.impact_cents))
                                        .strong()
                                        .color(accent_for_theme(col, dark)),
                                );
                            });
                            ui.label(RichText::new(&ins.detail).size(11.5).color(sub_col));
                        })
                        .response
                        .interact(Sense::click())
                        .on_hover_cursor(egui::CursorIcon::PointingHand);
                    if resp.clicked() {
                        match &ins.drill {
                            InsightDrill::Transaction(id) => *drill_transaction = Some(*id),
                            InsightDrill::Category {
                                category_id,
                                start,
                                end,
                            } => *drill_category = Some((*category_id, Some((*start, *end)))),
                            InsightDrill::Merchant {
                                merchant_id,
                                start,
                                end,
                            } => *drill_merchant = Some((Some(*merchant_id), Some((*start, *end)))),
                            InsightDrill::ReviewQueue => *go_review = true,
                            InsightDrill::Subscriptions => *go_subscriptions_tab = true,
                        }
                    }
                    ui.add_space(6.0);
                }
            }
        },
    );

    ui.add_space(12.0);

    ui.collapsing("All categories and period changes",|ui|{
    // D. Where Your Money Went — interactive share breakdown
    section_card(
        ui,
        "Where Your Money Went",
        Some("Top spending categories. Click any category name below to inspect its exact transactions."),
        |ui| {
            let max_cat_spend = analysis
                .breakdown
                .categories
                .first()
                .map(|c| c.spend_cents.max(1))
                .unwrap_or(1) as f32;
            let track = bar_track_color(ui);
            let meter_w = if ui.available_width() >= 1200.0 { 140.0 } else { 82.0 };

                    // The table's content-sized column minimums can exceed narrow card
                    // widths; scroll horizontally like the app's other wide tables.
                    egui::ScrollArea::horizontal()
                        .id_salt(ui.scope_id().with("category_table_hscroll"))
                        .auto_shrink([false, true])
                        .show(ui, |ui| {
                    egui_extras::TableBuilder::new(ui)
                        .striped(true)
                        .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                        .column(egui_extras::Column::remainder().at_least(120.0))
                        .column(egui_extras::Column::initial(74.0).at_least(66.0))
                        .column(egui_extras::Column::initial(meter_w + 64.0).at_least(90.0))
                        .column(egui_extras::Column::initial(96.0).at_least(70.0))
                        .column(egui_extras::Column::initial(110.0).at_least(80.0))
                        .column(egui_extras::Column::initial(50.0).at_least(44.0))
                        .header(20.0, |mut header| {
                            for h in ["Category", "Type", "Share", "Spend", "vs Prior Period", "Txns"] {
                                header.col(|ui| {
                                    ui.strong(h);
                                });
                            }
                        })
                        .body(|mut body| {
                            for (i, c) in analysis.breakdown.categories.iter().enumerate() {
                                let col = CATEGORY_PALETTE[i % CATEGORY_PALETTE.len()];
                                body.row(18.0, |mut row| {
                                    row.col(|ui| {
                                        ui.horizontal(|ui| {
                                            let (dot_rect, _) = ui.allocate_exact_size(
                                                Vec2::splat(9.0),
                                                Sense::hover(),
                                            );
                                            ui.painter().circle_filled(dot_rect.center(), 4.5, col);
                                            if ui.link(&c.category_name).clicked() {
                                                *drill_category = Some((c.category_id, None));
                                            }
                                        });
                                    });

                                    row.col(|ui| {
                                        let kind_col = accent_for_theme(
                                            if c.kind == CategoryKind::Essential {
                                                ACCENT_BLUE
                                            } else {
                                                PURPLE_ACCENT
                                            },
                                            dark,
                                        );
                                        ui.label(
                                            RichText::new(c.kind.to_string())
                                                .size(11.5)
                                                .color(kind_col),
                                        );
                                    });

                                    row.col(|ui| {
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
                                    });

                                    row.col(|ui| {
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                ui.label(
                                                    RichText::new(format_cents(c.spend_cents))
                                                        .strong(),
                                                );
                                            },
                                        );
                                    });

                                    row.col(|ui| {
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
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                if partial_prior {
                                                    ui.label(RichText::new("—").color(sub_col));
                                                } else {
                                                    ui.label(
                                                        RichText::new(format!(
                                                            "{}{}",
                                                            format_cents_signed(c.delta_cents),
                                                            pct_s
                                                        ))
                                                        .color(d_col),
                                                    );
                                                }
                                            },
                                        );
                                    });

                                    row.col(|ui| {
                                        ui.with_layout(
                                            egui::Layout::right_to_left(egui::Align::Center),
                                            |ui| {
                                                ui.label(
                                                    RichText::new(c.txn_count.to_string())
                                                        .color(sub_col),
                                                );
                                            },
                                        );
                                    });
                                });
                            }
                        });
                        });
        },
    );

    ui.add_space(12.0);

    });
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
                                ui.label(
                                    RichText::new(super::accounts::short_name(&acc.account_name))
                                        .strong(),
                                );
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
                        ui.label(
                            RichText::new("Largest Single Purchase")
                                .size(12.0)
                                .color(sub_col),
                        );
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new(&big.merchant_name).size(14.5).strong());
                            status_badge(ui, &format_cents(big.amount_cents), SPEND_RED);
                        });
                        ui.label(
                            RichText::new(format!(
                                "{}  •  {}  •  {}",
                                big.txn_date,
                                short_cat_label(&big.category_name),
                                super::accounts::short_name(&big.account_label)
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

                    ui.label(
                        RichText::new("Top 3 Merchants by Spend")
                            .size(12.0)
                            .color(sub_col),
                    );
                    for m in analysis.breakdown.merchants.iter().take(3) {
                        ui.horizontal_wrapped(|ui| {
                            if ui.link(&m.merchant_name).clicked() {
                                *drill_merchant = Some((m.merchant_id, None));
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
    latest_date: NaiveDate,
    trend_mode: &mut TrendChartMode,
) {
    let dark = ui.visuals().dark_mode;
    let sub_col = subtle_color(ui);

    let monthly = analysis.monthly_trend.len() >= 2;
    let mut selected = if !monthly
        && matches!(
            trend_mode,
            TrendChartMode::NeedsVsWants | TrendChartMode::TopCategories
        ) {
        TrendChartMode::Weekday
    } else {
        *trend_mode
    };
    ui.horizontal_wrapped(|ui| {
        for (mode, name) in [
            (TrendChartMode::Weekday, "Day of week"),
            (TrendChartMode::Pace, "Running total"),
            (TrendChartMode::NeedsVsWants, "Needs vs. wants"),
            (TrendChartMode::TopCategories, "Top categories"),
        ] {
            if !monthly
                && matches!(
                    mode,
                    TrendChartMode::NeedsVsWants | TrendChartMode::TopCategories
                )
            {
                continue;
            }
            if ui.selectable_value(&mut selected, mode, name).clicked() {
                *trend_mode = selected;
            }
        }
    });
    if !monthly {
        ui.label(
            RichText::new("Select 2M or longer to compare months with available history.")
                .color(sub_col),
        );
    }
    ui.add_space(8.);
    if selected == TrendChartMode::Pace {
        section_card(
            ui,
            "Running total",
            Some("Each step up is money spent. A flat stretch means no new spending."),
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
                        msg.push_str(
                            " (Note: earlier history only covers part of the prior window.)",
                        );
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

                style_plot(Plot::new("spending_pacing_curve"))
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
                                Line::new("", prev_pts)
                                    .name("Previous Period")
                                    .color(accent_for_theme(MUTED_TEXT, dark))
                                    .width(2.0)
                                    .style(LineStyle::dashed_dense()),
                            );
                        }
                        plot_ui.line(
                            Line::new("", curr_pts)
                                .name("Current Period")
                                .color(accent_for_theme(ACCENT_BLUE, dark))
                                .width(2.5)
                                .fill(0.0)
                                .fill_alpha(0.15),
                        );
                    });
            },
        );

        return;
    }
    if selected != TrendChartMode::Weekday {
        section_card(
            ui,
            "Monthly spending",
            Some(if selected == TrendChartMode::NeedsVsWants {
                "Compare essentials with optional spending. Partial months cover fewer days."
            } else {
                "Your three largest categories across the selected months. Partial months cover fewer days."
            }),
            |ui| {
                ui.add_space(4.0);

                if analysis.monthly_trend.is_empty() {
                    ui.label(RichText::new("Not enough monthly history yet.").color(sub_col));
                } else {
                    let month_labels: Vec<String> = analysis
                        .monthly_trend
                        .iter()
                        .enumerate()
                        .map(|(i, m)| {
                            // Mark a partial latest month so its drop/spike isn't misread.
                            let partial = i + 1 == analysis.monthly_trend.len()
                                && m.month == latest_date.format("%Y-%m").to_string()
                                && NaiveDate::from_ymd_opt(
                                    latest_date.year(),
                                    latest_date.month(),
                                    1,
                                )
                                .and_then(|f| f.checked_add_months(chrono::Months::new(1)))
                                .is_some_and(|n| latest_date < n - Duration::days(1));
                            if partial {
                                format!("{} (partial)", m.month)
                            } else {
                                m.month.clone()
                            }
                        })
                        .collect();
                    let peak_monthly = analysis
                        .monthly_trend
                        .iter()
                        .map(|m| m.total_cents)
                        .max()
                        .unwrap_or(10_000) as f64
                        / 100.0;

                    style_plot(Plot::new("spending_monthly_trend_plot"))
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
                        .show(ui, |plot_ui| match selected {
                            TrendChartMode::NeedsVsWants => {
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
                                    Line::new("", ess_pts)
                                        .name("Essential")
                                        .color(accent_for_theme(ACCENT_BLUE, dark))
                                        .width(2.5),
                                );
                                plot_ui.line(
                                    Line::new("", disc_pts)
                                        .name("Discretionary")
                                        .color(accent_for_theme(PURPLE_ACCENT, dark))
                                        .width(2.5),
                                );
                            }
                            TrendChartMode::TopCategories => {
                                for (cat_idx, cat_name) in
                                    analysis.top_trend_categories.iter().take(3).enumerate()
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
                                        Line::new("", pts)
                                            .name(short_cat_label(cat_name))
                                            .color(col)
                                            .width(2.5),
                                    );
                                }
                            }
                            TrendChartMode::Pace | TrendChartMode::Weekday => {}
                        });
                }
            },
        );

        return;
    }
    section_card(
        ui,
        "Which days cost the most?",
        Some("Bars add up all spending on each weekday in this period."),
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

            style_plot(Plot::new("spending_weekday_plot"))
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
                        let col = accent_for_theme(
                            if d.weekday_index == peak_idx && d.total_cents > 0 {
                                WARN_AMBER
                            } else {
                                ACCENT_BLUE
                            },
                            dark,
                        );
                        let bar = Bar::new(d.weekday_index as f64, d.total_cents as f64 / 100.0)
                            .width(0.58)
                            .fill(col.gamma_multiply(0.55))
                            .stroke(Stroke::new(1.0, col))
                            .name(format!(
                                "{} • {} txns (avg {})",
                                d.label,
                                d.txn_count,
                                format_cents(d.avg_per_txn_cents)
                            ));
                        plot_ui.bar_chart(BarChart::new("", vec![bar]).color(col));
                    }
                });
        },
    );
}

fn render_habits_tab(
    ui: &mut Ui,
    analysis: &DetailedSpendingAnalysis,
    recurring: &[RecurringCharge],
    sort_mode: &mut MerchantSortMode,
    drill_merchant: &mut DrillTarget,
) {
    let dark = ui.visuals().dark_mode;
    let sub_col = subtle_color(ui);
    // Subscriptions/bills live on their own tab — don't show them as habits.
    // Regular-cadence spending (groceries etc.) still belongs here.
    let recurring_ids: std::collections::HashSet<i64> = recurring
        .iter()
        .filter(|r| r.classification != RecurringClass::RegularSpending)
        .map(|r| r.merchant_id)
        .collect();

    // A. Habit cards — frequent merchants annualized so the real cost is visible.
    section_card(
        ui,
        "Recurring Habits",
        Some("Merchants you visit most often, priced per year at your current pace. Click a card for its transactions."),
        |ui| {
            let window_days =
                ((analysis.breakdown.end_date - analysis.breakdown.start_date).num_days() + 1)
                    .max(1) as f64;
            let mut habits: Vec<_> = analysis
                .breakdown
                .merchants
                .iter()
                .filter(|m| {
                    m.txn_count >= 3
                        && m.merchant_id.is_none_or(|id| !recurring_ids.contains(&id))
                })
                .collect();
            habits.sort_by_key(|m| {
                -((m.spend_cents as f64 / window_days * 365.0).round() as i64)
            });
            if habits.is_empty() {
                ui.label(
                    RichText::new("No merchant with 3+ visits in this window yet.")
                        .color(sub_col),
                );
            } else {
                let card_bg = if dark {
                    Color32::from_rgb(31, 37, 51)
                } else {
                    Color32::from_rgb(247, 249, 252)
                };
                let card_border = if dark {
                    Color32::from_rgb(51, 60, 79)
                } else {
                    Color32::from_rgb(220, 227, 238)
                };
                const CARD_W: f32 = 260.0;
                let slot = CARD_W + 12.0;
                let per_row = ((ui.available_width() + 12.0) / slot)
                    .floor()
                    .max(1.0) as usize;
                for chunk in habits.iter().take(12).collect::<Vec<_>>().chunks(per_row) {
                    ui.horizontal(|ui| {
                        ui.spacing_mut().item_spacing = Vec2::new(12.0, 0.0);
                        for m in chunk {
                            let annual =
                                (m.spend_cents as f64 / window_days * 365.0).round() as i64;
                            // ui.vertical gives the Frame a top-down layout to
                            // inherit (a Frame inside ui::horizontal would lay
                            // the labels out side by side).
                            let resp = ui
                                .vertical(|ui| {
                                    ui.set_width(CARD_W);
                                    egui::Frame::new()
                                        .fill(card_bg)
                                        .stroke(Stroke::new(1.0_f32, card_border))
                                        .corner_radius(CornerRadius::same(8))
                                        .inner_margin(egui::Margin::symmetric(12, 10))
                                        .show(ui, |ui| {
                                            ui.set_width(CARD_W - 24.0);
                                            ui.label(
                                                RichText::new(truncate_axis_label(
                                                    &m.merchant_name,
                                                    26,
                                                ))
                                                .strong(),
                                            );
                                            ui.label(
                                                RichText::new(format!(
                                                    "{} visits  •  avg {}",
                                                    m.txn_count,
                                                    format_cents(m.avg_ticket_cents)
                                                ))
                                                .size(11.5)
                                                .color(sub_col),
                                            );
                                            ui.label(
                                                RichText::new(format!(
                                                    "≈ {}/yr at this pace",
                                                    format_cents(annual)
                                                ))
                                                .size(12.0)
                                                .strong()
                                                .color(accent_for_theme(WARN_AMBER, dark)),
                                            );
                                        })
                                        .response
                                        .interact(Sense::click())
                                })
                                .inner
                                .on_hover_cursor(egui::CursorIcon::PointingHand);
                            if resp.clicked() {
                                *drill_merchant = Some((m.merchant_id, None));
                            }
                        }
                    });
                    ui.add_space(10.0);
                }
            }
        },
    );

    ui.add_space(12.0);

    // B. Sortable Top Merchants Table
    section_card(
        ui,
        "Top merchants",
        Some("30-day pace scales spending to the same length of time. Share is the portion of all spending in this view. Select a name to see purchases."),
        |ui| {
            ui.horizontal_wrapped(|ui| {
                ui.label("Sort by:");
                ui.selectable_value(sort_mode, MerchantSortMode::TotalSpend, "Total Spend");
                ui.selectable_value(sort_mode, MerchantSortMode::MostVisits, "Most Visits");
                ui.selectable_value(
                    sort_mode,
                    MerchantSortMode::HighestAvgTicket,
                    "Most per visit",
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
                    sorted.sort_by_key(|a| std::cmp::Reverse(a.spend_cents));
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
                        let da = merchant_pace(analysis,a).1;
                        let db = merchant_pace(analysis,b).1;
                        db.cmp(&da).then_with(|| b.spend_cents.cmp(&a.spend_cents))
                    });
                }
            }

            let total = analysis.breakdown.total_spend_cents.max(1) as f32;
            let track = bar_track_color(ui);
            let meter_w = if ui.available_width() >= 1200.0 {
                130.0
            } else {
                76.0
            };

            egui_extras::TableBuilder::new(ui)
                .striped(true)
                .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                .column(egui_extras::Column::remainder().at_least(110.0).clip(true))
                .column(egui_extras::Column::initial(96.0).at_least(70.0))
                .column(egui_extras::Column::initial(meter_w + 12.0).at_least(80.0))
                .column(egui_extras::Column::initial(96.0).at_least(70.0))
                .column(egui_extras::Column::initial(56.0).at_least(48.0))
                .column(egui_extras::Column::initial(74.0).at_least(66.0))
                .column(egui_extras::Column::initial(88.0).at_least(76.0))
                .header(20.0, |mut header| {
                    for h in [
                        "Merchant",
                        "Total",
                        "Share",
                        "Change",
                        "Visits",
                        "Per visit",
                        "30-day pace",
                    ] {
                        header.col(|ui| {
                            ui.strong(h);
                        });
                    }
                })
                .body(|mut body| {
                    for (i, m) in sorted.iter().take(25).enumerate() {
                        let col = CATEGORY_PALETTE[i % CATEGORY_PALETTE.len()];
                        let (pace,delta)=merchant_pace(analysis,m);
                        body.row(28.0, |mut row| {
                            row.col(|ui| {
                                if ui.link(&m.merchant_name).clicked() {
                                    *drill_merchant = Some((m.merchant_id, None));
                                }
                            });
                            row.col(|ui| {
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            RichText::new(format_cents(m.spend_cents)).strong(),
                                        );
                                    },
                                );
                            });
                            row.col(|ui| {
                                let share=m.spend_cents as f32 / total;
                                ui.label(format!("{:.1}%",share*100.));
                                ui.allocate_ui(Vec2::new((meter_w-48.).max(12.), 12.0), |ui| {
                                    horizontal_bar_meter(
                                        ui,
                                        share,
                                        7.0,
                                        col,
                                        track,
                                    );
                                });
                            });
                            row.col(|ui| {
                                let dc = if delta > 0 {
                                    accent_for_theme(SPEND_RED, dark)
                                } else if delta < 0 {
                                    accent_for_theme(INCOME_GREEN, dark)
                                } else {
                                    sub_col
                                };
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        if analysis.breakdown.prev_total_spend_cents>0{
                                            ui.label(RichText::new(format_cents_signed(delta)).color(dc)).on_hover_text("Change in 30-day pace from the prior period.");
                                        }else{ui.label("—");}
                                    },
                                );
                            });
                            row.col(|ui| {
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(m.txn_count.to_string());
                                    },
                                );
                            });
                            row.col(|ui| {
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(format_cents(m.avg_ticket_cents));
                                    },
                                );
                            });
                            row.col(|ui| {
                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        ui.label(
                                            RichText::new(format_cents(pace))
                                                .color(sub_col),
                                        );
                                    },
                                );
                            });
                        });
                    }
                });
        },
    );
}

fn merchant_pace(
    analysis: &DetailedSpendingAnalysis,
    m: &crate::analytics::spending::MerchantRanking,
) -> (i64, i64) {
    use crate::analytics::spending::per_days;
    let pace = per_days(m.spend_cents, analysis.cumulative_current.len(), 30).unwrap_or_default();
    let previous = per_days(
        m.prev_window_spend_cents,
        analysis.cumulative_previous.len(),
        30,
    )
    .unwrap_or_default();
    (pace, pace - previous)
}

fn render_subscriptions_tab(ui: &mut Ui, recurring: &[RecurringCharge], as_of: NaiveDate) {
    let sub_col = subtle_color(ui);

    let subs: Vec<&RecurringCharge> = recurring
        .iter()
        .filter(|r| r.classification == RecurringClass::FixedSubscription)
        .collect();
    let bills: Vec<&RecurringCharge> = recurring
        .iter()
        .filter(|r| r.classification == RecurringClass::VariableBill)
        .collect();

    let yearly: i64 = subs
        .iter()
        .chain(bills.iter())
        .map(|r| r.estimated_annual_cents)
        .sum();
    let monthly_equiv = (yearly as f64 / 12.0).round() as i64;
    let items = vec![
        KpiItem {
            title: "Subscriptions & Bills per Month",
            value: format_cents(monthly_equiv),
            subtitle: Some(format!(
                "across {} subscriptions and bills",
                subs.len() + bills.len()
            )),
            accent: Some(PURPLE_ACCENT),
        },
        KpiItem {
            title: "Subscriptions & Bills per Year",
            value: format_cents(yearly),
            subtitle: Some("annualized at detected cadence".into()),
            accent: Some(ACCENT_BLUE),
        },
    ];
    kpi_card_grid(ui, &items, 220.0);

    ui.add_space(12.0);

    section_card(
        ui,
        "Subscriptions",
        Some("Fixed-price recurring charges — streaming, software, memberships."),
        |ui| {
            if subs.is_empty() {
                ui.label(
                    RichText::new(
                        "No fixed-price subscriptions detected. Import 2+ months to spot them.",
                    )
                    .color(sub_col),
                );
            } else {
                subscriptions_table(ui, "subs_grid", &subs, sub_col, as_of);
            }
        },
    );

    ui.add_space(12.0);

    section_card(
        ui,
        "Bills",
        Some("Recurring household bills with variable amounts — utilities, phone, rent."),
        |ui| {
            if bills.is_empty() {
                ui.label(RichText::new("No variable bills detected.").color(sub_col));
            } else {
                subscriptions_table(ui, "bills_grid", &bills, sub_col, as_of);
            }
        },
    );
}

fn subscriptions_table(
    ui: &mut Ui,
    salt: &str,
    rows: &[&RecurringCharge],
    sub_col: Color32,
    as_of: NaiveDate,
) {
    // The 8-column grid is naturally wider than narrow viewport cards; scroll it
    // horizontally like the other wide tables in the app instead of overflowing.
    egui::ScrollArea::horizontal()
        .id_salt(ui.scope_id().with((salt, "hscroll")))
        .show(ui, |ui| {
            egui::Grid::new(ui.scope_id().with(salt))
                .striped(true)
                .num_columns(8)
                .spacing([16.0, 5.0])
                .show(ui, |ui| {
                    ui.strong("Merchant");
                    ui.strong("Cadence");
                    ui.strong("Avg");
                    ui.strong("Latest");
                    ui.strong("Monthly");
                    ui.strong("Yearly");
                    ui.strong("Last / Next");
                    ui.strong("");
                    ui.end_row();
                    for r in rows {
                        ui.label(&r.merchant_name);
                        ui.label(RichText::new(&r.cadence_label).color(sub_col));
                        ui.label(format_cents(r.avg_amount_cents));
                        ui.label(format_cents(r.latest_amount_cents));
                        ui.label(format_cents(
                            (r.estimated_annual_cents as f64 / 12.0).round() as i64,
                        ));
                        ui.label(RichText::new(format_cents(r.estimated_annual_cents)).strong());
                        ui.label(
                            RichText::new(format!("{} to {}", r.last_seen, r.next_expected))
                                .size(11.5)
                                .color(sub_col),
                        );
                        ui.horizontal(|ui| {
                            if (as_of - r.first_seen).num_days() <= 60 {
                                status_badge(ui, "NEW", ACCENT_BLUE);
                            }
                            if r.previous_amount_cents.is_some_and(|prev| {
                                r.latest_amount_cents - prev >= (prev / 50).max(100)
                            }) {
                                let prev = r.previous_amount_cents.unwrap();
                                status_badge(
                                    ui,
                                    &format!(
                                        "PRICE UP {} > {}",
                                        format_cents(prev),
                                        format_cents(r.latest_amount_cents)
                                    ),
                                    SPEND_RED,
                                );
                            }
                        });
                        ui.end_row();
                    }
                });
        });
}

#[allow(clippy::too_many_arguments)]
fn render_changes_and_alerts_tab(
    ui: &mut Ui,
    months: &[String],
    bridge: Option<&MonthBridge>,
    anomalies: &[AnomalyItem],
    bridge_prev_month: &mut String,
    bridge_curr_month: &mut String,
    anomaly_threshold_dollars: &mut f64,
    drill_category: &mut DrillTarget,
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
                        if b.total_delta_cents > 0 {
                            SPEND_RED
                        } else {
                            INCOME_GREEN
                        },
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

                    let max_bars = if ui.available_width() >= 1200.0 {
                        10
                    } else {
                        8
                    };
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
                            pos_bars.push(Bar::new(i as f64, v).width(0.58).name(format!(
                                "{} ({})",
                                short_cat_label(&item.category_name),
                                format_cents_signed(item.delta_cents)
                            )));
                        } else {
                            min_neg = min_neg.min(v);
                            neg_bars.push(Bar::new(i as f64, v).width(0.58).name(format!(
                                "{} ({})",
                                short_cat_label(&item.category_name),
                                format_cents_signed(item.delta_cents)
                            )));
                        }
                    }

                    let max_lbl_chars = if ui.available_width() >= 1200.0 {
                        16
                    } else {
                        11
                    };

                    style_plot(Plot::new("mom_bridge_plot_v2"))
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
                            plot_ui.bar_chart(
                                BarChart::new("", pos_bars)
                                    .color(SPEND_RED)
                                    .name("Increase"),
                            );
                            plot_ui.bar_chart(
                                BarChart::new("", neg_bars)
                                    .color(INCOME_GREEN)
                                    .name("Decrease"),
                            );
                        });

                    ui.add_space(8.0);
                    {
                        egui_extras::TableBuilder::new(ui)
                            .striped(true)
                            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
                            .column(egui_extras::Column::remainder().at_least(120.0))
                            .column(egui_extras::Column::initial(96.0).at_least(70.0))
                            .column(egui_extras::Column::initial(96.0).at_least(70.0))
                            .column(egui_extras::Column::initial(96.0).at_least(70.0))
                            .header(20.0, |mut header| {
                                header.col(|ui| {
                                    ui.strong("Category");
                                });
                                header.col(|ui| {
                                    ui.strong(&b.prev_month);
                                });
                                header.col(|ui| {
                                    ui.strong(&b.curr_month);
                                });
                                header.col(|ui| {
                                    ui.strong("Change");
                                });
                            })
                            .body(|mut body| {
                                for item in b.items.iter().take(12) {
                                    body.row(18.0, |mut row| {
                                        row.col(|ui| {
                                            if ui.link(&item.category_name).clicked() {
                                                *drill_category = Some((item.category_id, None));
                                            }
                                        });
                                        row.col(|ui| {
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    ui.label(
                                                        RichText::new(format_cents(
                                                            item.prev_cents,
                                                        ))
                                                        .color(sub_col),
                                                    );
                                                },
                                            );
                                        });
                                        row.col(|ui| {
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    ui.label(format_cents(item.curr_cents));
                                                },
                                            );
                                        });
                                        row.col(|ui| {
                                            let dc = accent_for_theme(
                                                if item.delta_cents > 0 {
                                                    SPEND_RED
                                                } else {
                                                    INCOME_GREEN
                                                },
                                                dark,
                                            );
                                            ui.with_layout(
                                                egui::Layout::right_to_left(egui::Align::Center),
                                                |ui| {
                                                    ui.label(
                                                        RichText::new(format_cents_signed(
                                                            item.delta_cents,
                                                        ))
                                                        .strong()
                                                        .color(dc),
                                                    );
                                                },
                                            );
                                        });
                                    });
                                }
                            });
                    }
                }
            }
        },
    );

    ui.add_space(12.0);

    // B. Anomalies & Duplicate Checks (recurring charges live on the Subscriptions tab)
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
                            RichText::new(format!("{} • {}", a.txn_date, a.merchant_name)).strong(),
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
}

fn short_cat_label(full: &str) -> &str {
    full.split('>').next_back().unwrap_or(full).trim()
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

    #[test]
    fn calendar_ranges_compare_equivalent_months() {
        let date = |y, m, d| NaiveDate::from_ymd_opt(y, m, d).unwrap();
        let today = date(2024, 3, 18);
        let start = |p| compute_window_start(p, date(2022, 1, 1), today);
        assert_eq!(start(SpendingWindowPreset::OneMonth), date(2024, 3, 1));
        let feb = start(SpendingWindowPreset::TwoMonths);
        assert_eq!(feb, date(2024, 2, 1));
        assert_eq!(start(SpendingWindowPreset::ThreeMonths), date(2024, 1, 1));
        assert_eq!(
            previous_period(feb, today),
            Some((date(2023, 12, 1), date(2024, 1, 18)))
        );
        assert_eq!(
            previous_period(feb, date(2024, 2, 29)),
            Some((date(2024, 1, 1), date(2024, 1, 31)))
        );
    }

    #[test]
    fn annualized_window_spend_scales_by_calendar_days() {
        assert_eq!(annualize_window_spend(30_000, 30), 365_000);
        assert_eq!(annualize_window_spend(1_000, 31), 11_774);
        assert_eq!(annualize_window_spend(0, 0), 0);
        assert_eq!(annualize_window_spend(i64::MAX, 1), i64::MAX);
    }
    #[test]
    fn bridge_drill_range_spans_both_months_in_order() {
        let d = |y, m, day| NaiveDate::from_ymd_opt(y, m, day).unwrap();
        assert_eq!(
            bridge_drill_range("2024-01", "2024-02"),
            Some((d(2024, 1, 1), d(2024, 2, 29)))
        );
        assert_eq!(
            bridge_drill_range("2025-12", "2025-11"),
            Some((d(2025, 11, 1), d(2025, 12, 31)))
        );
        assert_eq!(bridge_drill_range("", "2025-11"), None);
    }
    #[test]
    fn axis_dollars_formats_commas_and_signs_cleanly() {
        assert_eq!(format_axis_dollars(0.0, true), "$0");
        assert_eq!(format_axis_dollars(2000.0, true), "+$2,000");
        assert_eq!(format_axis_dollars(-645.0, true), "-$645");
        assert_eq!(format_axis_dollars(15212.0, false), "$15,212");
    }
}
