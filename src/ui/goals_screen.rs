use crate::advisor::levers::{compute_levers, LeverImpact};
use crate::advisor::llm_advisor::{answer_freeform_question, generate_recommendations};
use crate::advisor::projection::project_goal;
use crate::analytics::burn::{compute_burn, BurnWindow};
use crate::analytics::cashflow::compute_cash_flow;
use crate::analytics::networth::{compute_net_worth, NetWorthSummary};
use crate::config::AppConfig;
use crate::db::Database;
use crate::models::{format_cents, parse_amount_cents, AssetKind, Goal, GoalAssumptions};
use crate::ui::theme::{
    display, horizontal_bar_meter, responsive_two_columns, section_card, status_badge, style_plot,
    ACCENT_BLUE, INCOME_GREEN, MUTED_TEXT, PURPLE_ACCENT, SPEND_RED, WARN_AMBER,
};
use crate::ui::FinanceApp;
use chrono::{Datelike, Local, NaiveDate};
use egui::{Color32, RichText, Ui};
use egui_plot::{Corner, HLine, Legend, Line, Plot, PlotPoints};
use std::sync::mpsc::{self, Receiver, TryRecvError};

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

fn build_projection_date_labels(
    nw_months: &[String],
    proj_points: &[crate::advisor::projection::ProjectionPoint],
) -> Vec<String> {
    let mut labels: Vec<String> = nw_months.to_vec();
    let skip_first = usize::from(!nw_months.is_empty());
    for p in proj_points.iter().skip(skip_first) {
        labels.push(p.date.format("%Y-%m").to_string());
    }
    labels
}

fn subtle_text_color(dark: bool) -> Color32 {
    if dark {
        MUTED_TEXT
    } else {
        Color32::from_rgb(82, 96, 118)
    }
}

struct GoalsLedgerCache {
    revision: u64,
    as_of: NaiveDate,
    net_worth: NetWorthSummary,
    trailing_savings: i64,
    essential_burn: i64,
}

struct GoalLeversCache {
    revision: u64,
    as_of: NaiveDate,
    goal: Goal,
    levers: Vec<LeverImpact>,
}

enum AdvisorMsg {
    Advice(Result<String, String>),
    Answer(Result<String, String>),
}

pub struct GoalsScreenState {
    ledger_cache: Option<GoalsLedgerCache>,
    levers_cache: Option<GoalLeversCache>,
    advisor_rx: Option<Receiver<AdvisorMsg>>,
    pub loaded: bool,
    pub goal_id: i64,
    pub goal_name: String,
    pub target_dollars: f64,
    pub target_year: i32,
    pub target_month: u32,
    pub expected_return_pct: f64,
    pub inflation_pct: f64,
    pub income_growth_pct: f64,
    pub use_real_return: bool,
    pub use_ollama_advisor: bool,
    // Manual asset form
    pub new_asset_name: String,
    pub new_asset_kind: AssetKind,
    pub new_asset_is_liability: bool,
    pub new_asset_balance: String,
    pub new_asset_contrib: String,
    pub new_asset_market: String,
    // Q&A
    pub qa_question: String,
    pub qa_answer: Option<String>,
    pub pending_asset_delete: Option<i64>,
}

impl Default for GoalsScreenState {
    fn default() -> Self {
        let now = Local::now().date_naive();
        Self {
            ledger_cache: None,
            levers_cache: None,
            advisor_rx: None,
            loaded: false,
            goal_id: 0,
            goal_name: "My first goal".into(),
            target_dollars: 10_000.0,
            target_year: now.year() + 5,
            pending_asset_delete: None,
            target_month: now.month(),
            expected_return_pct: 5.0,
            inflation_pct: 2.0,
            income_growth_pct: 2.0,
            use_real_return: false,
            use_ollama_advisor: true,
            new_asset_name: String::new(),
            new_asset_kind: AssetKind::Investment,
            new_asset_is_liability: false,
            new_asset_balance: String::new(),
            new_asset_contrib: String::new(),
            new_asset_market: String::new(),
            qa_question: String::new(),
            qa_answer: None,
        }
    }
}

/// Runs an advisor/LLM call on a worker thread with its own ledger connection so the
/// window stays responsive while the local model generates.
fn spawn_advisor_job<F>(app: &mut FinanceApp, ctx: &egui::Context, job: F)
where
    F: FnOnce(&Database, &AppConfig) -> AdvisorMsg + Send + 'static,
{
    let (tx, rx) = mpsc::channel();
    let config = app.config.clone();
    let key = app.master_key.clone();
    let bg_ctx = ctx.clone();
    let spawned = std::thread::Builder::new()
        .name("tally-bg-advisor".to_string())
        .spawn(move || {
            let msg = match Database::open(&config.db_path, Some(&key)) {
                Ok(db) => job(&db, &config),
                Err(e) => AdvisorMsg::Advice(Err(format!("failed to open database: {}", e))),
            };
            let _ = tx.send(msg);
            bg_ctx.request_repaint();
        });
    match spawned {
        Ok(_) => app.goals_state.advisor_rx = Some(rx),
        Err(e) => app.set_toast(format!("Failed to start advisor thread: {}", e), true),
    }
}

/// Collects a finished advisor job. Called every frame from any screen.
pub(crate) fn poll_advisor_jobs(app: &mut FinanceApp) {
    let Some(rx) = app.goals_state.advisor_rx.as_ref() else {
        return;
    };
    let msg = match rx.try_recv() {
        Ok(msg) => msg,
        Err(TryRecvError::Empty) => return,
        Err(TryRecvError::Disconnected) => {
            AdvisorMsg::Advice(Err("advisor task stopped unexpectedly".into()))
        }
    };
    app.goals_state.advisor_rx = None;
    match msg {
        AdvisorMsg::Advice(Ok(summary)) => {
            app.set_toast(summary, false);
            app.mark_dirty();
        }
        AdvisorMsg::Advice(Err(e)) => app.set_toast(format!("Advisor error: {}", e), true),
        AdvisorMsg::Answer(Ok(answer)) => app.goals_state.qa_answer = Some(answer),
        AdvisorMsg::Answer(Err(e)) => app.set_toast(format!("Q&A error: {}", e), true),
    }
}

impl GoalsScreenState {
    fn select(&mut self, g: &Goal) {
        self.goal_id = g.id;
        self.goal_name = g.name.clone();
        self.target_dollars = g.target_cents as f64 / 100.;
        self.target_year = g.target_date.year();
        self.target_month = g.target_date.month();
        self.expected_return_pct = g.assumptions.expected_annual_return * 100.;
        self.inflation_pct = g.assumptions.inflation_rate * 100.;
        self.income_growth_pct = g.assumptions.expected_income_growth * 100.;
        self.use_real_return = g.assumptions.use_real_return;
        self.qa_answer = None;
    }
}

fn progress(ui: &mut Ui, current: i64, target: i64) {
    let fraction = (current as f32 / target.max(1) as f32).clamp(0., 1.);
    let track = ui.visuals().widgets.noninteractive.bg_stroke.color;
    horizontal_bar_meter(ui, fraction, 8., ACCENT_BLUE, track);
    ui.label(format!(
        "{} of {}  ·  {} remaining",
        format_cents(current),
        format_cents(target),
        format_cents(target.saturating_sub(current).max(0))
    ));
}

fn emergency_fund(app: &mut FinanceApp, ui: &mut Ui, liquid: i64, essential: i64) {
    let mut months = app.config.emergency_fund_months.unwrap_or(3).clamp(1, 12);
    ui.horizontal_wrapped(|ui| {
        ui.label(display("Emergency fund", 18.));
        egui::ComboBox::from_id_salt("emergency_months")
            .selected_text(if months == 1 {
                "1 month".to_owned()
            } else {
                format!("{months} months")
            })
            .show_ui(ui, |ui| {
                for m in 1..=12 {
                    if ui
                        .selectable_value(&mut months, m, format!("{m} mo"))
                        .changed()
                    {
                        app.config.emergency_fund_months = Some(m);
                        if let Err(e) = app.config.save() {
                            app.set_toast(format!("Could not save fund target: {e}"), true);
                        }
                    }
                }
            });
    });
    if essential > 0 {
        progress(ui, liquid, essential.saturating_mul(i64::from(months)));
        ui.label(format!(
            "Liquid balances cover {:.1} months of essentials at {} per month.",
            liquid as f64 / essential as f64,
            format_cents(essential)
        ));
    } else {
        ui.label(
            "Categorize essential expenses to estimate how long your liquid balances will last.",
        );
    }
}

fn goal_summary(
    ui: &mut Ui,
    nw: &NetWorthSummary,
    name: &str,
    proj: &crate::advisor::projection::GoalProjection,
) {
    ui.add_space(10.);
    ui.label("Net worth  ·  what you own minus what you owe");
    ui.label(display(format_cents(nw.current_net_worth_cents), 36.));
    ui.label(format!(
        "{} assets  ·  {} debt",
        format_cents(nw.current_assets_cents),
        format_cents(nw.current_liabilities_cents)
    ));
    ui.separator();
    ui.label(display(
        format!("{name}  ·  {}", proj.target_date.format("%B %Y")),
        18.,
    ));
    progress(ui, nw.current_net_worth_cents, proj.target_cents);
    ui.label(format!(
        "Average saved per month (up to 12 months of history): {}",
        format_cents(proj.current_monthly_savings_cents)
    ));
    if nw.current_net_worth_cents >= proj.target_cents {
        ui.strong("Target reached");
    } else if proj.months_to_target == 0 {
        ui.strong("Choose a future date to see a monthly plan.");
    } else {
        let need = format_cents(proj.required_monthly_pmt_cents);
        let gap = if proj.monthly_gap_cents > 0 {
            format!("{} more per month", format_cents(proj.monthly_gap_cents))
        } else {
            "On track".to_owned()
        };
        ui.strong(format!("Save {need} per month at a steady pace  ·  {gap}"));
    }
    ui.separator();
}

pub fn show(app: &mut FinanceApp, ui: &mut Ui) {
    let goals = app.db.list_goals().unwrap_or_default();
    if !app.goals_state.loaded {
        if let Some(g) = goals.first() {
            app.goals_state.select(g);
        }
        app.goals_state.loaded = true;
    }

    let as_of = Local::now().date_naive();
    let mut edit_goal = false;
    ui.horizontal_wrapped(|ui| {
        let state = &mut app.goals_state;
        egui::ComboBox::from_id_salt("saved_goals")
            .width(265.)
            .truncate()
            .selected_text(if state.goal_id == 0 {
                "New net worth goal"
            } else {
                &state.goal_name
            })
            .show_ui(ui, |ui| {
                for g in &goals {
                    if ui
                        .selectable_label(
                            g.id == state.goal_id,
                            format!("{} · {}", g.name, format_cents(g.target_cents)),
                        )
                        .clicked()
                    {
                        state.select(g);
                    }
                }
            });
        if ui.button("New goal").clicked() {
            edit_goal = true;
            state.select(&Goal {
                id: 0,
                name: "New milestone".into(),
                target_cents: 1_000_000,
                target_date: as_of
                    .checked_add_months(chrono::Months::new(12))
                    .unwrap_or(as_of),
                monthly_contribution_cents: 0,
                assumptions: Default::default(),
            });
        }
        edit_goal |= ui
            .button(if state.goal_id == 0 {
                "Set target and date"
            } else {
                "Edit goal"
            })
            .clicked();
    });
    if app
        .goals_state
        .ledger_cache
        .as_ref()
        .is_none_or(|cache| cache.revision != app.db_revision || cache.as_of != as_of)
    {
        let net_worth = compute_net_worth(&app.db).unwrap_or(NetWorthSummary {
            current_net_worth_cents: 0,
            current_assets_cents: 0,
            current_liabilities_cents: 0,
            liquid_assets_cents: 0,
            series: Vec::new(),
        });
        let essential_burn = compute_burn(&app.db, &BurnWindow::default())
            .map(|burn| burn.essential_monthly_cents)
            .unwrap_or(0);
        let trailing_savings = compute_cash_flow(&app.db, essential_burn)
            .map(|cash_flow| cash_flow.trailing_12m_avg_monthly_savings_cents)
            .unwrap_or(0);
        app.goals_state.ledger_cache = Some(GoalsLedgerCache {
            revision: app.db_revision,
            as_of,
            net_worth,
            trailing_savings,
            essential_burn,
        });
    }
    let Some(ledger) = app.goals_state.ledger_cache.as_ref() else {
        return;
    };
    let nw = &ledger.net_worth;
    let trailing_savings = ledger.trailing_savings;
    let essential = ledger.essential_burn;

    let target_date = NaiveDate::from_ymd_opt(
        app.goals_state.target_year,
        app.goals_state.target_month.clamp(1, 12),
        1,
    )
    .unwrap_or(as_of);

    let active_goal = Goal {
        id: app.goals_state.goal_id,
        name: app.goals_state.goal_name.clone(),
        target_cents: (app.goals_state.target_dollars * 100.0).round() as i64,
        target_date,
        monthly_contribution_cents: trailing_savings,
        assumptions: GoalAssumptions {
            expected_annual_return: app.goals_state.expected_return_pct / 100.0,
            inflation_rate: app.goals_state.inflation_pct / 100.0,
            expected_income_growth: app.goals_state.income_growth_pct / 100.0,
            use_real_return: app.goals_state.use_real_return,
        },
    };

    let proj = project_goal(
        &active_goal,
        nw.current_net_worth_cents,
        trailing_savings,
        as_of,
    );
    if app.goals_state.levers_cache.as_ref().is_none_or(|cache| {
        cache.revision != app.db_revision || cache.as_of != as_of || cache.goal != active_goal
    }) {
        let levers = compute_levers(
            &app.db,
            &active_goal,
            nw.current_net_worth_cents,
            trailing_savings,
            as_of,
        )
        .unwrap_or_default();
        app.goals_state.levers_cache = Some(GoalLeversCache {
            revision: app.db_revision,
            as_of,
            goal: active_goal.clone(),
            levers,
        });
    }
    let nw = nw.clone();
    let levers = app
        .goals_state
        .levers_cache
        .as_ref()
        .map_or_else(Vec::new, |cache| cache.levers.clone());

    egui::ScrollArea::vertical()
        .id_salt("goals_screen_vscroll")
        .show(ui, |ui| {
            if active_goal.id==0{
                ui.label("Unsaved example. Choose a target net worth and date to see how much to save each month.");
            }
            goal_summary(ui, &nw, &active_goal.name, &proj);
            if proj.monthly_gap_cents>0 && ui.link("Find room in your spending habits").clicked(){
                app.spending_state.active_tab=super::spending_screen::SpendingSubTab::Habits;
                app.active_screen=super::Screen::Spending;
            }
            emergency_fund(app, ui, nw.liquid_assets_cents, essential);

            ui.add_space(12.0);

            let subtle_col = subtle_text_color(ui.visuals().dark_mode);

            // Net Worth History & Projection Chart Card
            section_card(
                ui,
                "Net Worth History & Goal Projection",
                Some("Historical net worth with base, optimistic (+2%), and conservative (-2%) return paths."),
                |ui| {
                    let hist_len = nw.series.len();
                    let nw_months: Vec<String> = nw.series.iter().map(|p| p.month.clone()).collect();
                    let date_labels = build_projection_date_labels(&nw_months, &proj.series);

                    let hist_pts: PlotPoints = nw
                        .series
                        .iter()
                        .enumerate()
                        .map(|(i, p)| [i as f64, p.net_worth_cents as f64 / 100.0])
                        .collect();
                    let offset = if hist_len > 0 { hist_len - 1 } else { 0 };
                    let base_pts: PlotPoints = proj
                        .series
                        .iter()
                        .map(|p| {
                            [
                                (offset + p.month_index as usize) as f64,
                                p.projected_cents as f64 / 100.0,
                            ]
                        })
                        .collect();
                    let low_pts: PlotPoints = proj
                        .series
                        .iter()
                        .map(|p| {
                            [
                                (offset + p.month_index as usize) as f64,
                                p.low_return_cents as f64 / 100.0,
                            ]
                        })
                        .collect();
                    let high_pts: PlotPoints = proj
                        .series
                        .iter()
                        .map(|p| {
                            [
                                (offset + p.month_index as usize) as f64,
                                p.high_return_cents as f64 / 100.0,
                            ]
                        })
                        .collect();

                    style_plot(Plot::new("nw_projection_plot"))
                        .height(240.0)
                        .allow_scroll(false)
                        .legend(Legend::default().position(Corner::LeftTop))
                        .x_axis_formatter(move |mark, _| {
                            let idx = mark.value.round() as isize;
                            if (mark.value - idx as f64).abs() < 0.01
                                && idx >= 0
                                && (idx as usize) < date_labels.len()
                            {
                                date_labels[idx as usize].clone()
                            } else {
                                String::new()
                            }
                        })
                        .y_axis_formatter(|mark, _| format_axis_dollars(mark.value))
                        .show(ui, |plot_ui| {
                            if hist_len > 0 {
                                plot_ui.line(
                                    Line::new("", hist_pts)
                                        .name("Historical Net Worth")
                                        .color(ACCENT_BLUE)
                                        .width(2.5_f32),
                                );
                            }
                            plot_ui.line(
                                Line::new("", base_pts)
                                    .name("Base Projection")
                                    .color(INCOME_GREEN)
                                    .width(2.2_f32),
                            );
                            plot_ui.line(
                                Line::new("", high_pts)
                                    .name("Optimistic (+2%)")
                                    .color(PURPLE_ACCENT)
                                    .style(egui_plot::LineStyle::Dashed { length: 6.0 }),
                            );
                            plot_ui.line(
                                Line::new("", low_pts)
                                    .name("Conservative (-2%)")
                                    .color(WARN_AMBER)
                                    .style(egui_plot::LineStyle::Dashed { length: 6.0 }),
                            );
                            plot_ui.hline(
                                HLine::new("", proj.target_cents as f64 / 100.0)
                                    .name("Goal Target")
                                    .color(SPEND_RED),
                            );
                        });
                },
            );

            ui.add_space(12.0);

            // Responsive two-column layout: Goal Assumptions | Manual Assets (stacks below 820px)
            let mut save_goal_clicked = false;
            if edit_goal {
                ui.scroll_to_cursor(Some(egui::Align::TOP));
            }
            let mut add_snapshot_clicked = false;
            let mut del_asset: Option<i64> = None;
            let assets = app.db.list_manual_assets().unwrap_or_default();

            let avail_w = ui.available_width();
            let side_by_side = avail_w >= 820.0;
            let width_bucket = (avail_w / 16.0).round() as i32;
            let card_h_id = egui::Id::unique("goals_side_by_side_card_h");
            let cached_h: Option<(i32, f32)> = ui.ctx().data(|d| d.get_temp(card_h_id));
            let target_inner_h = if side_by_side {
                cached_h
                    .filter(|(wb, _)| *wb == width_bucket)
                    .map(|(_, h)| h)
                    .unwrap_or(160.0)
            } else {
                0.0
            };
            let mut left_natural_h = 0.0_f32;
            let mut right_natural_h = 0.0_f32;

            responsive_two_columns(
                ui,
                820.0,
                |ui| {
                    section_card(
                        ui,
                        "Goal & Editable Assumptions",
                        Some("Adjust target date, return, and inflation to recalculate instantly."),
                        |ui| {
                            let start_y = ui.cursor().top();
                            ui.horizontal_wrapped(|ui| {
                                ui.label("Goal name:");
                                let name_w = (ui.available_width() - 80.0).clamp(130.0, 260.0);
                                ui.add(
                                    egui::TextEdit::singleline(&mut app.goals_state.goal_name)
                                        .desired_width(name_w),
                                );
                            });
                            ui.horizontal_wrapped(|ui| {
                                ui.label("Target ($):");
                                ui.add(
                                    egui::DragValue::new(&mut app.goals_state.target_dollars)
                                        .speed(1000.0)
                                        .range(1.0..=50_000_000.0),
                                );
                                ui.label("Year:");
                                ui.add(
                                    egui::DragValue::new(&mut app.goals_state.target_year)
                                        .range(as_of.year()..=as_of.year() + 60),
                                );
                                ui.label("Mo:");
                                ui.add(
                                    egui::DragValue::new(&mut app.goals_state.target_month)
                                        .range(1..=12),
                                );
                            });
                            ui.horizontal_wrapped(|ui| {
                                ui.label("Return (%):");
                                ui.add(
                                    egui::DragValue::new(&mut app.goals_state.expected_return_pct)
                                        .speed(0.1)
                                        .range(0.0..=15.0),
                                );
                                ui.label("Inflation (%):");
                                ui.add(
                                    egui::DragValue::new(&mut app.goals_state.inflation_pct)
                                        .speed(0.1)
                                        .range(0.0..=10.0),
                                );
                            });
                            ui.horizontal_wrapped(|ui| {
                                ui.label("Income growth (%):");
                                ui.add(
                                    egui::DragValue::new(&mut app.goals_state.income_growth_pct)
                                        .speed(0.1)
                                        .range(0.0..=15.0),
                                );
                                ui.checkbox(
                                    &mut app.goals_state.use_real_return,
                                    "Inflation-adjusted (real)",
                                );
                            });
                            ui.add_space(4.0);
                            if ui.add_enabled(!app.goals_state.goal_name.trim().is_empty(),egui::Button::new("Save goal")).clicked() {
                                save_goal_clicked = true;
                            }
                            left_natural_h = (ui.cursor().top() - start_y).max(0.0);
                            if side_by_side && target_inner_h > left_natural_h {
                                ui.add_space(target_inner_h - left_natural_h);
                            }
                        },
                    );
                },
                |ui| {
                    section_card(
                        ui,
                        "Manual Assets & Liabilities",
                        Some("Track TFSA, RRSP, real estate, vehicles, or loans alongside imported accounts."),
                        |ui| {
                            let start_y = ui.cursor().top();
                            ui.horizontal_wrapped(|ui| {
                                ui.add(
                                    egui::TextEdit::singleline(
                                        &mut app.goals_state.new_asset_name,
                                    )
                                    .hint_text("e.g. Wealthsimple TFSA")
                                    .desired_width(145.0),
                                );
                                egui::ComboBox::from_id_salt("manual_asset_kind")
                                    .width(150.0)
                                    .selected_text(app.goals_state.new_asset_kind.as_str())
                                    .show_ui(ui, |ui| {
                                        for k in AssetKind::all() {
                                            ui.selectable_value(
                                                &mut app.goals_state.new_asset_kind,
                                                *k,
                                                k.to_string(),
                                            );
                                        }
                                    });
                                ui.checkbox(
                                    &mut app.goals_state.new_asset_is_liability,
                                    "Liability",
                                );
                            });
                            ui.horizontal_wrapped(|ui| {
                                ui.add(
                                    egui::TextEdit::singleline(
                                        &mut app.goals_state.new_asset_balance,
                                    )
                                    .hint_text("Balance ($)")
                                    .desired_width(88.0),
                                );
                                ui.add(
                                    egui::TextEdit::singleline(
                                        &mut app.goals_state.new_asset_contrib,
                                    )
                                    .hint_text("Contrib ($ opt)")
                                    .desired_width(92.0),
                                );
                                ui.add(
                                    egui::TextEdit::singleline(
                                        &mut app.goals_state.new_asset_market,
                                    )
                                    .hint_text("Mkt Chg ($ opt)")
                                    .desired_width(94.0),
                                );
                                if ui.button("Add Snapshot").clicked() {
                                    add_snapshot_clicked = true;
                                }
                            });

                            if !assets.is_empty() {
                                ui.add_space(6.0);
                                for a in &assets {
                                    ui.horizontal_wrapped(|ui| {
                                        ui.label(&a.name);
                                        status_badge(
                                            ui,
                                            if a.is_liability {
                                                "DEBT"
                                            } else {
                                                a.kind.as_str()
                                            },
                                            if a.is_liability {
                                                SPEND_RED
                                            } else {
                                                INCOME_GREEN
                                            },
                                        );
                                        let confirming =
                                            app.goals_state.pending_asset_delete == Some(a.id);
                                        let lbl = if confirming { "Confirm Remove" } else { "Remove" };
                                        if ui.small_button(lbl).clicked() {
                                            del_asset = Some(a.id);
                                        }
                                    });
                                }
                            } else {
                                ui.add_space(6.0);
                                ui.add(
                                    egui::Label::new(
                                        RichText::new("No manual assets tracked yet. Add TFSA, RRSP, real estate, or debt above.")
                                            .size(11.5)
                                            .color(subtle_col),
                                    )
                                    .wrap(),
                                );
                            }
                            right_natural_h = (ui.cursor().top() - start_y).max(0.0);
                            if side_by_side && target_inner_h > right_natural_h {
                                ui.add_space(target_inner_h - right_natural_h);
                            }
                        },
                    );
                },
            );

            if side_by_side {
                let matched_h = left_natural_h.max(right_natural_h);
                ui.ctx()
                    .data_mut(|d| d.insert_temp(card_h_id, (width_bucket, matched_h)));
            }

            if save_goal_clicked {
                match app.db.upsert_goal(&active_goal) {
                    Ok(id) => {
                        app.goals_state.goal_id = id;
                        app.set_toast("Saved net worth goal", false);
                        app.mark_dirty();
                    }
                    Err(e) => app.set_toast(format!("Save goal error: {}", e), true),
                }
            }
            if add_snapshot_clicked {
                let name = app.goals_state.new_asset_name.trim().to_string();
                let balance = parse_amount_cents(&app.goals_state.new_asset_balance);
                let contrib_raw = app.goals_state.new_asset_contrib.trim().to_string();
                let market_raw = app.goals_state.new_asset_market.trim().to_string();
                let contrib = parse_amount_cents(&contrib_raw);
                let market = parse_amount_cents(&market_raw);
                if name.is_empty() {
                    app.set_toast("Enter a name for the asset or liability.", true);
                } else if balance.is_none() {
                    app.set_toast("Enter a valid balance, e.g. 12500.00", true);
                } else if (!contrib_raw.is_empty() && contrib.is_none())
                    || (!market_raw.is_empty() && market.is_none())
                {
                    app.set_toast("Contribution and market change must be valid amounts.", true);
                } else if let Some(bal) = balance {
                    let saved = app
                        .db
                        .upsert_manual_asset(
                            &name,
                            app.goals_state.new_asset_kind,
                            app.goals_state.new_asset_is_liability,
                            "CAD",
                            None,
                        )
                        .and_then(|mid| {
                            app.db.record_balance_snapshot(
                                None,
                                Some(mid),
                                as_of,
                                bal.abs(),
                                "manual",
                                contrib,
                                market,
                            )
                        });
                    match saved {
                        Ok(_) => {
                            app.goals_state.new_asset_name.clear();
                            app.goals_state.new_asset_balance.clear();
                            app.goals_state.new_asset_contrib.clear();
                            app.goals_state.new_asset_market.clear();
                            app.set_toast(format!("Recorded balance for {}", name), false);
                        }
                        Err(e) => app.set_toast(format!("Could not record balance: {}", e), true),
                    }
                    app.mark_dirty();
                }
            }
            if let Some(id) = del_asset {
                if app.goals_state.pending_asset_delete == Some(id) {
                    app.goals_state.pending_asset_delete = None;
                    match app.db.delete_manual_asset(id) {
                        Ok(()) => app.set_toast("Removed manual asset and its balance history", false),
                        Err(e) => app.set_toast(format!("Could not remove asset: {}", e), true),
                    }
                    app.mark_dirty();
                } else {
                    app.goals_state.pending_asset_delete = Some(id);
                    app.set_toast("Click \"Confirm Remove\" to delete this asset and its balance history.", false);
                }
            }

            ui.add_space(12.0);

            // Lever Impact Table Card
            section_card(
                ui,
                "Computed Levers (Deterministic Goal-Date Impact)",
                Some("Ranked savings and spending levers computed deterministically from your ledger."),
                |ui| {
                    if levers.is_empty() {
                        ui.label(
                            RichText::new("Import spending history to compute personalized levers.")
                                .color(subtle_col),
                        );
                    } else {
                        egui::ScrollArea::horizontal()
                            .id_salt("levers_table_hscroll")
                            .show(ui, |ui| {
                                egui::Grid::new("levers_table")
                                    .striped(true)
                                    .num_columns(5)
                                    .spacing([14.0, 5.0])
                                    .show(ui, |ui| {
                                        ui.strong("Lever");
                                        ui.strong("Monthly Impact");
                                        ui.strong("Annual Impact");
                                        ui.strong("Goal Date Shift");
                                        ui.strong("Ease");
                                        ui.end_row();
                                        for l in levers.iter().take(15) {
                                            ui.label(&l.title).on_hover_text(&l.detail);
                                            ui.label(
                                                RichText::new(format_cents(
                                                    l.monthly_savings_delta_cents,
                                                ))
                                                .color(INCOME_GREEN),
                                            );
                                            ui.label(format_cents(l.annual_impact_cents));
                                            let shift_txt = if l.months_saved > 0 {
                                                format!("{} mo earlier", l.months_saved)
                                            } else if l.months_saved < 0 {
                                                format!("{} mo later", -l.months_saved)
                                            } else {
                                                "0 mo".into()
                                            };
                                            let sc = if l.months_saved > 0 {
                                                INCOME_GREEN
                                            } else {
                                                subtle_col
                                            };
                                            ui.label(RichText::new(shift_txt).strong().color(sc));
                                            ui.label(format!("{:.0}%", l.ease_score * 100.0));
                                            ui.end_row();
                                        }
                                    });
                            });
                    }
                },
            );

            ui.add_space(12.0);

            // Model Recommendations & Saved Brief Card
            section_card(
                ui,
                "Grounded Advisor Recommendations",
                Some("Local LLM narrative strictly verified against deterministic financial metrics."),
                |ui| {
                    ui.horizontal_wrapped(|ui| {
                        ui.checkbox(&mut app.goals_state.use_ollama_advisor, "Use Local LLM");
                        let advisor_busy = app.goals_state.advisor_rx.is_some();
                        if ui
                            .add_enabled(!advisor_busy, egui::Button::new("Regenerate Advice"))
                            .clicked()
                        {
                            let goal_id = if app.goals_state.goal_id == 0 {
                                app.db.upsert_goal(&active_goal)
                            } else {
                                Ok(app.goals_state.goal_id)
                            };
                            match goal_id {
                                Ok(id) => {
                                    app.goals_state.goal_id = id;
                                    let goal = Goal {
                                        id,
                                        ..active_goal.clone()
                                    };
                                    let use_llm = app.goals_state.use_ollama_advisor;
                                    spawn_advisor_job(app, ui.ctx(), move |db, config| {
                                        AdvisorMsg::Advice(
                                            generate_recommendations(
                                                db, config, &goal, as_of, use_llm,
                                            )
                                            .map(|rec| {
                                                format!(
                                                    "Generated advice ({}, status: {})",
                                                    rec.model, rec.status
                                                )
                                            })
                                            .map_err(|e| e.to_string()),
                                        )
                                    });
                                }
                                Err(e) => app.set_toast(format!("Save goal error: {}", e), true),
                            }
                        }
                        if advisor_busy {
                            ui.spinner();
                            ui.label(RichText::new("Working locally…").color(subtle_col));
                        }
                    });

                    ui.add_space(6.0);

                    let recs = app.db.list_recommendations(None).unwrap_or_default();
                    if let Some(latest) = recs.first() {
                        ui.horizontal_wrapped(|ui| {
                            ui.label(
                                RichText::new(format!(
                                    "Model: {}  •  {}",
                                    latest.model,
                                    latest.created_at.format("%Y-%m-%d %H:%M UTC")
                                ))
                                .size(11.5)
                                .color(subtle_col),
                            );
                            let st_col = match latest.status.as_str() {
                                "verified" => INCOME_GREEN,
                                "deterministic" => ACCENT_BLUE,
                                _ => WARN_AMBER,
                            };
                            status_badge(ui, &latest.status.to_uppercase(), st_col);
                        });
                        ui.add_space(6.0);
                        ui.add(egui::Label::new(&latest.text).wrap());
                        ui.add_space(6.0);
                        egui::CollapsingHeader::new(
                            "Inspect Saved JSON Brief (Exact Inputs Model Saw)",
                        )
                        .show(ui, |ui| {
                            egui::ScrollArea::both()
                                .id_salt("advisor_brief_json_scroll")
                                .max_height(180.0)
                                .show(ui, |ui| {
                                    ui.monospace(&latest.inputs_json);
                                });
                        });
                    } else {
                        ui.add(
                            egui::Label::new(
                                RichText::new(
                                    "Click 'Regenerate Advice' to rank levers and generate verified recommendations.",
                                )
                                .color(subtle_col),
                            )
                            .wrap(),
                        );
                    }
                },
            );

            ui.add_space(12.0);

            // Free-form grounded Q&A Card
            section_card(
                ui,
                "Ask Your Ledger (Grounded Q&A)",
                Some("Ask natural-language questions answered strictly from your local database."),
                |ui| {
                    ui.horizontal_wrapped(|ui| {
                        let qa_w = (ui.available_width() - 90.0).clamp(180.0, 560.0);
                        ui.add(
                            egui::TextEdit::singleline(&mut app.goals_state.qa_question)
                                .hint_text(
                                    "e.g. Why was October expensive? What are my top subscriptions?",
                                )
                                .desired_width(qa_w),
                        );
                        let advisor_busy = app.goals_state.advisor_rx.is_some();
                        let can_ask =
                            !advisor_busy && !app.goals_state.qa_question.trim().is_empty();
                        if ui.add_enabled(can_ask, egui::Button::new("Ask")).clicked() {
                            let question = app.goals_state.qa_question.trim().to_string();
                            let use_llm = app.goals_state.use_ollama_advisor;
                            spawn_advisor_job(app, ui.ctx(), move |db, config| {
                                AdvisorMsg::Answer(
                                    answer_freeform_question(db, config, &question, use_llm)
                                        .map_err(|e| e.to_string()),
                                )
                            });
                        }
                        if advisor_busy {
                            ui.spinner();
                        }
                    });
                    if let Some(ref ans) = app.goals_state.qa_answer {
                        ui.add_space(8.0);
                        egui::Frame::group(ui.style())
                            .corner_radius(6.0)
                            .inner_margin(egui::Margin::symmetric(12, 8))
                            .show(ui, |ui| {
                                ui.add(egui::Label::new(ans).wrap());
                            });
                    }
                },
            );
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::advisor::projection::ProjectionPoint;
    use crate::config::AppConfig;
    use crate::crypto::{KeySource, MasterKey};
    use crate::db::Database;
    use crate::ui::Screen;

    #[test]
    fn format_axis_dollars_and_date_labels_work() {
        assert_eq!(format_axis_dollars(0.0), "$0");
        assert_eq!(format_axis_dollars(50_000.0), "$50k");
        assert_eq!(format_axis_dollars(100_000.0), "$100k");
        assert_eq!(format_axis_dollars(250_000.0), "$250k");
        assert_eq!(format_axis_dollars(1_200_000.0), "$1.2M");

        let proj_pts = vec![
            ProjectionPoint {
                month_index: 0,
                date: NaiveDate::from_ymd_opt(2025, 8, 1).unwrap(),
                projected_cents: 100_000,
                low_return_cents: 100_000,
                high_return_cents: 100_000,
            },
            ProjectionPoint {
                month_index: 1,
                date: NaiveDate::from_ymd_opt(2025, 9, 1).unwrap(),
                projected_cents: 110_000,
                low_return_cents: 108_000,
                high_return_cents: 112_000,
            },
        ];

        // With history: index 0..2 from history, index 2 = proj month 1
        let labels = build_projection_date_labels(&["2025-07".into(), "2025-08".into()], &proj_pts);
        assert_eq!(labels, vec!["2025-07", "2025-08", "2025-09"]);

        // Without history: index 0.. from proj directly
        let labels_empty_hist = build_projection_date_labels(&[], &proj_pts);
        assert_eq!(labels_empty_hist, vec!["2025-08", "2025-09"]);
    }

    #[test]
    fn goals_screen_renders_cleanly_across_resolutions() {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = AppConfig::from_data_dir(tmp.keep());
        let db = Database::open_in_memory().unwrap();
        let mid = db
            .upsert_manual_asset(
                "Wealthsimple TFSA",
                AssetKind::Investment,
                false,
                "CAD",
                None,
            )
            .unwrap();
        db.record_balance_snapshot(
            None,
            Some(mid),
            NaiveDate::from_ymd_opt(2025, 8, 1).unwrap(),
            4_500_000,
            "manual",
            Some(50_000),
            None,
        )
        .unwrap();

        let mut app = FinanceApp::new(
            db,
            cfg,
            MasterKey::from_bytes([5u8; 32]),
            KeySource::Ephemeral,
        );
        app.active_screen = Screen::Goals;
        app.goals_state.qa_answer = Some("Your top recurring expense is Groceries.".into());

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
    }
}
