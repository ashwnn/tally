use crate::db::TransactionFilter;
use crate::models::{format_cents, parse_amount_cents, RuleMatchType};
use crate::ui::theme::{
    section_heading, status_badge, ACCENT_BLUE, INCOME_GREEN, MUTED_TEXT, SPEND_RED, WARN_AMBER,
};
use crate::ui::FinanceApp;
use egui::{Color32, RichText, Ui};
use egui_extras::{Column, TableBuilder};

fn subtle_text_color(dark: bool) -> Color32 {
    if dark {
        MUTED_TEXT
    } else {
        Color32::from_rgb(82, 96, 118)
    }
}

fn theme_accent(color: Color32, dark: bool) -> Color32 {
    if dark {
        return color;
    }
    if color == WARN_AMBER {
        Color32::from_rgb(154, 86, 0)
    } else if color == INCOME_GREEN {
        Color32::from_rgb(15, 118, 58)
    } else if color == SPEND_RED {
        Color32::from_rgb(196, 43, 43)
    } else if color == ACCENT_BLUE {
        Color32::from_rgb(24, 94, 192)
    } else if color == MUTED_TEXT {
        Color32::from_rgb(82, 96, 118)
    } else {
        color
    }
}

const TXN_ROW_LIMIT: usize = 500;

#[derive(Default)]
pub struct TransactionsState {
    pub search: String,
    pub account_filter: Option<i64>,
    pub category_filter: Option<i64>,
    pub merchant_filter: Option<i64>,
    pub start_date: Option<chrono::NaiveDate>,
    pub end_date: Option<chrono::NaiveDate>,
    pub exclude_transfers: bool,
    pub only_one_offs: bool,
    // Split modal state
    pub split_txn_id: Option<i64>,
    pub split_txn_total: i64,
    pub split_rows: Vec<(i64, String, String)>, // (category_id, amount_str, notes)
    // Create Rule modal state
    pub rule_modal_open: bool,
    pub rule_pattern: String,
    pub rule_match_type: RuleMatchType,
    pub rule_category_id: Option<i64>,
    pub rule_priority: i32,
}

pub fn show(app: &mut FinanceApp, ui: &mut Ui) {
    section_heading(
        ui,
        "Transactions Ledger",
        "Every normalized transaction traces back to its statement line. Inline category edits automatically teach the local AI.",
    );

    let dark = ui.visuals().dark_mode;
    let subtle_col = subtle_text_color(dark);
    let accounts = app.db.list_accounts().unwrap_or_default();
    let categories = app.db.list_categories().unwrap_or_default();
    let cat_map = app.db.category_display_map().unwrap_or_default();

    // Filter toolbar — wraps cleanly from 960x640 up to 1920x1080
    ui.horizontal_wrapped(|ui| {
        ui.label("Search:");
        ui.add(
            egui::TextEdit::singleline(&mut app.txns_state.search)
                .hint_text("merchant, description, notes…")
                .desired_width(180.0),
        );

        let acc_label = app
            .txns_state
            .account_filter
            .and_then(|id| accounts.iter().find(|a| a.id == id))
            .map(|a| a.nickname.clone())
            .unwrap_or_else(|| "All Accounts".into());
        egui::ComboBox::from_id_salt("txn_acc_filter")
            .width(145.0)
            .selected_text(acc_label)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut app.txns_state.account_filter, None, "All Accounts");
                for a in &accounts {
                    ui.selectable_value(
                        &mut app.txns_state.account_filter,
                        Some(a.id),
                        &a.nickname,
                    );
                }
            });

        let cat_label = app
            .txns_state
            .category_filter
            .and_then(|id| cat_map.get(&id).cloned())
            .unwrap_or_else(|| "All Categories".into());
        egui::ComboBox::from_id_salt("txn_cat_filter")
            .width(160.0)
            .selected_text(cat_label)
            .show_ui(ui, |ui| {
                ui.selectable_value(&mut app.txns_state.category_filter, None, "All Categories");
                for c in &categories {
                    if let Some(lbl) = cat_map.get(&c.id) {
                        ui.selectable_value(&mut app.txns_state.category_filter, Some(c.id), lbl);
                    }
                }
            });

        ui.checkbox(&mut app.txns_state.exclude_transfers, "Hide Transfers");
        ui.checkbox(&mut app.txns_state.only_one_offs, "One-offs only");

        if let Some(mid) = app.txns_state.merchant_filter {
            let name = app
                .db
                .get_merchant(mid)
                .ok()
                .flatten()
                .map(|m| m.canonical_name)
                .unwrap_or_else(|| format!("merchant #{}", mid));
            status_badge(
                ui,
                &format!("Merchant: {}", name),
                theme_accent(ACCENT_BLUE, dark),
            );
        }
        if app.txns_state.start_date.is_some() || app.txns_state.end_date.is_some() {
            let fmt = |d: Option<chrono::NaiveDate>| {
                d.map(|d| d.format("%Y-%m-%d").to_string())
                    .unwrap_or_else(|| "…".into())
            };
            status_badge(
                ui,
                &format!(
                    "Dates: {} to {}",
                    fmt(app.txns_state.start_date),
                    fmt(app.txns_state.end_date)
                ),
                theme_accent(ACCENT_BLUE, dark),
            );
        }

        if (app.txns_state.merchant_filter.is_some()
            || app.txns_state.start_date.is_some()
            || app.txns_state.end_date.is_some()
            || app.txns_state.category_filter.is_some()
            || app.txns_state.account_filter.is_some()
            || !app.txns_state.search.is_empty()
            || app.txns_state.exclude_transfers
            || app.txns_state.only_one_offs)
            && ui.button("Clear Filters").clicked()
        {
            app.txns_state.search.clear();
            app.txns_state.account_filter = None;
            app.txns_state.category_filter = None;
            app.txns_state.merchant_filter = None;
            app.txns_state.start_date = None;
            app.txns_state.end_date = None;
            app.txns_state.exclude_transfers = false;
            app.txns_state.only_one_offs = false;
        }

        if ui.button("Undo Last Edit").clicked() {
            match app.db.undo_last_category_edit() {
                Ok(Some(msg)) => {
                    app.set_toast(msg, false);
                    app.mark_dirty();
                }
                Ok(None) => app.set_toast("Nothing to undo", false),
                Err(e) => app.set_toast(format!("Undo failed: {}", e), true),
            }
        }
    });

    ui.add_space(6.0);

    let filter = TransactionFilter {
        search: if app.txns_state.search.trim().is_empty() {
            None
        } else {
            Some(app.txns_state.search.clone())
        },
        account_id: app.txns_state.account_filter,
        category_id: app.txns_state.category_filter,
        merchant_id: app.txns_state.merchant_filter,
        start_date: app.txns_state.start_date,
        end_date: app.txns_state.end_date,
        exclude_transfers: app.txns_state.exclude_transfers,
        only_one_offs: app.txns_state.only_one_offs,
        limit: Some(TXN_ROW_LIMIT),
        ..Default::default()
    };

    let rows = app.db.query_transactions(&filter).unwrap_or_default();
    let total_net: i64 = rows.iter().map(|r| r.txn.amount_cents).sum();
    ui.add(
        egui::Label::new(
            RichText::new(if rows.len() >= TXN_ROW_LIMIT {
                format!(
                    "Showing the latest {} transactions (narrow the filters to see older rows)  •  Net sum of shown: {}",
                    rows.len(),
                    format_cents(total_net)
                )
            } else {
                format!(
                    "Showing {} transactions  •  Net sum: {}",
                    rows.len(),
                    format_cents(total_net)
                )
            })
            .size(12.0)
            .color(subtle_col),
        )
        .wrap(),
    );
    ui.add_space(4.0);

    // Deferred mutations from inside table cells
    let mut category_change: Option<(i64, Option<i64>)> = None;
    let mut toggle_one_off: Option<(i64, bool)> = None;
    let mut toggle_transfer: Option<(i64, bool)> = None;
    let mut open_split: Option<(i64, i64)> = None;
    let mut open_rule: Option<(String, Option<i64>)> = None;

    let avail_h = (ui.available_height() - 10.0).max(200.0);
    let avail_w = ui.available_width();
    let compact = avail_w < 890.0;

    let mut render_table = |ui: &mut Ui| {
        TableBuilder::new(ui)
            .striped(true)
            .cell_layout(egui::Layout::left_to_right(egui::Align::Center))
            .column(Column::exact(if compact { 76.0 } else { 82.0 })) // Date
            .column(Column::exact(if compact { 84.0 } else { 122.0 })) // Account
            .column(Column::remainder().clip(true)) // Merchant / Description
            .column(Column::exact(if compact { 130.0 } else { 160.0 })) // Category
            .column(Column::exact(if compact { 74.0 } else { 84.0 })) // Amount
            .column(Column::exact(78.0)) // Source / Conf
            .column(Column::exact(176.0)) // Actions
            .max_scroll_height(avail_h)
            .header(24.0, |mut header| {
                header.col(|ui| {
                    ui.strong("Date");
                });
                header.col(|ui| {
                    ui.strong("Account");
                });
                header.col(|ui| {
                    ui.strong("Merchant");
                });
                header.col(|ui| {
                    ui.strong("Category");
                });
                header.col(|ui| {
                    ui.strong("Amount");
                });
                header.col(|ui| {
                    ui.strong("Confidence");
                });
                header.col(|ui| {
                    ui.strong("Actions");
                });
            })
            .body(|body| {
                body.rows(26.0, rows.len(), |mut row| {
                    let item = &rows[row.index()];
                    let t = &item.txn;
                    let source_tooltip = format!(
                        "Raw: {}\nFile: {} (page {}, line {})\nRef: {}\nLocation: {}, {}",
                        t.raw_description,
                        item.statement_filename.as_deref().unwrap_or("—"),
                        t.source_page
                            .map(|p| p.to_string())
                            .unwrap_or_else(|| "—".into()),
                        t.source_line
                            .map(|l| l.to_string())
                            .unwrap_or_else(|| "—".into()),
                        t.reference.as_deref().unwrap_or("—"),
                        t.merchant_city.as_deref().unwrap_or("—"),
                        t.merchant_province.as_deref().unwrap_or("—"),
                    );

                    row.col(|ui| {
                        ui.label(t.txn_date.format("%Y-%m-%d").to_string())
                            .on_hover_text(&source_tooltip);
                    });
                    row.col(|ui| {
                        ui.add(egui::Label::new(&item.account_label).truncate())
                            .on_hover_text(&source_tooltip);
                    });
                    row.col(|ui| {
                        let display = item
                            .merchant_name
                            .as_deref()
                            .filter(|s| !s.is_empty())
                            .unwrap_or(&t.clean_description);
                        if item.split_count > 0 {
                            status_badge(
                                ui,
                                &format!("{} splits", item.split_count),
                                theme_accent(ACCENT_BLUE, dark),
                            );
                        }
                        if t.transfer_group_id.is_some() {
                            status_badge(ui, "XFER", subtle_col);
                        }
                        if t.is_one_off {
                            status_badge(ui, "1-OFF", theme_accent(WARN_AMBER, dark));
                        }
                        ui.add(egui::Label::new(display).truncate())
                            .on_hover_text(&source_tooltip);
                    });
                    row.col(|ui| {
                        let mut selected = t.category_id;
                        let curr_lbl = selected
                            .and_then(|cid| cat_map.get(&cid).cloned())
                            .unwrap_or_else(|| "Uncategorized".into());
                        let combo_w = (ui.available_width() - 4.0).clamp(120.0, 150.0);
                        egui::ComboBox::from_id_salt(format!("txn_cat_{}", t.id))
                            .width(combo_w)
                            .truncate()
                            .selected_text(curr_lbl)
                            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                            .show_ui(ui, |ui| {
                                let filter = super::category_search(ui).to_lowercase();
                                if "uncategorized".contains(&filter)
                                    && ui
                                        .selectable_value(&mut selected, None, "Uncategorized")
                                        .clicked()
                                {
                                    ui.close();
                                }
                                for c in &categories {
                                    if let Some(lbl) = cat_map.get(&c.id) {
                                        if lbl.to_lowercase().contains(&filter)
                                            && ui
                                                .selectable_value(&mut selected, Some(c.id), lbl)
                                                .clicked()
                                        {
                                            ui.close();
                                        }
                                    }
                                }
                            });
                        if selected != t.category_id {
                            category_change = Some((t.id, selected));
                        }
                    });
                    row.col(|ui| {
                        let color = if t.amount_cents < 0 {
                            theme_accent(SPEND_RED, dark)
                        } else {
                            theme_accent(INCOME_GREEN, dark)
                        };
                        ui.add(
                            egui::Label::new(
                                RichText::new(format_cents(t.amount_cents))
                                    .strong()
                                    .color(color),
                            )
                            .truncate(),
                        );
                    });
                    row.col(|ui| {
                        let badge_color = if t.needs_review {
                            theme_accent(WARN_AMBER, dark)
                        } else if t.confidence >= 0.85 {
                            theme_accent(INCOME_GREEN, dark)
                        } else {
                            subtle_col
                        };
                        ui.add(
                            egui::Label::new(
                                RichText::new(format!(
                                    "{} {:.0}%",
                                    t.category_source,
                                    t.confidence * 100.0
                                ))
                                .size(11.0)
                                .color(badge_color),
                            )
                            .truncate(),
                        );
                    });
                    row.col(|ui| {
                        ui.spacing_mut().item_spacing.x = 4.0;
                        ui.spacing_mut().button_padding = egui::vec2(4.0, 2.0);
                        if ui.small_button("Split").clicked() {
                            open_split = Some((t.id, t.amount_cents));
                        }
                        let oo_lbl = if t.is_one_off { "Un-1off" } else { "1-off" };
                        if ui.small_button(oo_lbl).clicked() {
                            toggle_one_off = Some((t.id, !t.is_one_off));
                        }
                        let xfer_lbl = if t.transfer_group_id.is_some() {
                            "Un-Xfer"
                        } else {
                            "Xfer"
                        };
                        if ui.small_button(xfer_lbl).clicked() {
                            toggle_transfer = Some((t.id, t.transfer_group_id.is_none()));
                        }
                        if ui.small_button("Rule").clicked() {
                            let pat = item
                                .merchant_name
                                .clone()
                                .unwrap_or_else(|| t.clean_description.clone());
                            open_rule = Some((pat, t.category_id));
                        }
                    });
                });
            });
    };

    const MIN_TABLE_WIDTH: f32 = 740.0;
    if avail_w < MIN_TABLE_WIDTH {
        egui::ScrollArea::horizontal()
            .id_salt("txns_table_hscroll")
            .scroll_bar_visibility(egui::scroll_area::ScrollBarVisibility::AlwaysVisible)
            .auto_shrink([false, false])
            .show(ui, |ui| {
                ui.allocate_ui_with_layout(
                    egui::vec2(MIN_TABLE_WIDTH, ui.available_height()),
                    egui::Layout::top_down(egui::Align::Min),
                    &mut render_table,
                );
            });
    } else {
        render_table(ui);
    }

    if let Some((txn_id, new_cat)) = category_change {
        match app
            .db
            .record_user_classification(txn_id, new_cat, "transactions_ledger")
        {
            Ok(()) => {
                if new_cat.is_some() {
                    app.set_toast(
                        format!("Saved category & taught local AI (transaction #{})", txn_id),
                        false,
                    );
                } else {
                    app.set_toast(
                        format!("Cleared category on transaction #{}", txn_id),
                        false,
                    );
                }
                app.mark_dirty();
            }
            Err(e) => app.set_toast(format!("Failed to update category: {}", e), true),
        }
    }
    if let Some((txn_id, val)) = toggle_one_off {
        match app.db.set_transaction_one_off(txn_id, val) {
            Ok(()) => app.mark_dirty(),
            Err(e) => app.set_toast(format!("Failed to update one-off flag: {}", e), true),
        }
    }
    if let Some((txn_id, mark)) = toggle_transfer {
        let group = if mark {
            Some(format!("manual-{}", uuid::Uuid::new_v4()))
        } else {
            None
        };
        match app
            .db
            .set_transaction_transfer_group(txn_id, group.as_deref())
        {
            Ok(()) => app.mark_dirty(),
            Err(e) => app.set_toast(format!("Failed to update transfer link: {}", e), true),
        }
    }
    if let Some((txn_id, total_cents)) = open_split {
        let existing = app.db.get_transaction_splits(txn_id).unwrap_or_default();
        app.txns_state.split_txn_id = Some(txn_id);
        app.txns_state.split_txn_total = total_cents;
        if existing.is_empty() {
            let default_cat = categories.first().map(|c| c.id).unwrap_or(1);
            let half = total_cents / 2;
            let rest = total_cents - half;
            app.txns_state.split_rows = vec![
                (
                    default_cat,
                    format!("{:.2}", half as f64 / 100.0),
                    String::new(),
                ),
                (
                    default_cat,
                    format!("{:.2}", rest as f64 / 100.0),
                    String::new(),
                ),
            ];
        } else {
            app.txns_state.split_rows = existing
                .into_iter()
                .map(|s| {
                    (
                        s.category_id,
                        format!("{:.2}", s.amount_cents as f64 / 100.0),
                        s.notes.unwrap_or_default(),
                    )
                })
                .collect();
        }
    }
    if let Some((pat, cat)) = open_rule {
        app.txns_state.rule_modal_open = true;
        app.txns_state.rule_pattern = pat;
        app.txns_state.rule_match_type = RuleMatchType::Contains;
        app.txns_state.rule_category_id = cat.or_else(|| categories.first().map(|c| c.id));
        app.txns_state.rule_priority = 110;
    }

    let modal_max_w = (ui.ctx().content_rect().width() - 48.0).clamp(300.0, 560.0);

    // Split Transaction Modal
    if let Some(txn_id) = app.txns_state.split_txn_id {
        let mut open = true;
        egui::Window::new(format!("Split Transaction #{}", txn_id))
            .open(&mut open)
            .collapsible(false)
            .default_width(modal_max_w.min(480.0))
            .max_width(modal_max_w)
            .show(ui.ctx(), |ui| {
                ui.label(format!(
                    "Total amount to allocate: {}",
                    format_cents(app.txns_state.split_txn_total)
                ));
                ui.add_space(6.0);
                let mut remove_idx: Option<usize> = None;
                let mut running_sum = 0i64;

                for (i, (cat_id, amt_str, note)) in app.txns_state.split_rows.iter_mut().enumerate()
                {
                    ui.horizontal_wrapped(|ui| {
                        let lbl = cat_map
                            .get(cat_id)
                            .cloned()
                            .unwrap_or_else(|| "Category".into());
                        egui::ComboBox::from_id_salt(format!("split_cat_{}", i))
                            .width(155.0)
                            .selected_text(lbl)
                            .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                            .show_ui(ui, |ui| {
                                let filter = super::category_search(ui).to_lowercase();
                                for c in &categories {
                                    if let Some(clbl) = cat_map.get(&c.id) {
                                        if clbl.to_lowercase().contains(&filter)
                                            && ui.selectable_value(cat_id, c.id, clbl).clicked()
                                        {
                                            ui.close();
                                        }
                                    }
                                }
                            });
                        ui.add(egui::TextEdit::singleline(amt_str).desired_width(80.0));
                        ui.add(
                            egui::TextEdit::singleline(note)
                                .hint_text("note")
                                .desired_width(120.0),
                        );
                        if ui.small_button("×").clicked() {
                            remove_idx = Some(i);
                        }
                    });
                    if let Some(c) = parse_amount_cents(amt_str) {
                        running_sum += c;
                    }
                }
                if let Some(i) = remove_idx {
                    app.txns_state.split_rows.remove(i);
                }

                let remaining = app.txns_state.split_txn_total - running_sum;
                let rem_color = if remaining == 0 {
                    theme_accent(INCOME_GREEN, dark)
                } else {
                    theme_accent(WARN_AMBER, dark)
                };
                ui.label(
                    RichText::new(format!("Remaining: {}", format_cents(remaining)))
                        .color(rem_color),
                );

                ui.horizontal_wrapped(|ui| {
                    if ui.button("+ Add Split").clicked() {
                        let cid = categories.first().map(|c| c.id).unwrap_or(1);
                        app.txns_state.split_rows.push((
                            cid,
                            format!("{:.2}", remaining as f64 / 100.0),
                            String::new(),
                        ));
                    }
                    if ui.button("Clear Splits").clicked() {
                        match app.db.set_transaction_splits(txn_id, &[]) {
                            Ok(()) => {
                                app.txns_state.split_txn_id = None;
                                app.set_toast("Cleared transaction splits", false);
                                app.mark_dirty();
                            }
                            Err(e) => app.set_toast(format!("Split error: {}", e), true),
                        }
                    }
                    let parsed = parse_split_rows(&app.txns_state.split_rows);
                    let save_btn = ui.add_enabled(
                        remaining == 0 && parsed.is_some(),
                        egui::Button::new("Save Splits"),
                    );
                    if parsed.is_none() {
                        save_btn
                            .clone()
                            .on_disabled_hover_text("Every split needs a valid amount.");
                    }
                    if let (true, Some(parsed)) = (save_btn.clicked(), parsed) {
                        match app.db.set_transaction_splits(txn_id, &parsed) {
                            Ok(()) => {
                                app.txns_state.split_txn_id = None;
                                app.set_toast("Saved transaction splits", false);
                                app.mark_dirty();
                            }
                            Err(e) => app.set_toast(format!("Split error: {}", e), true),
                        }
                    }
                });
            });
        if !open {
            app.txns_state.split_txn_id = None;
        }
    }

    // Create Rule Modal
    if app.txns_state.rule_modal_open {
        let mut open = true;
        egui::Window::new("Create Categorization Rule")
            .open(&mut open)
            .collapsible(false)
            .default_width(modal_max_w.min(440.0))
            .max_width(modal_max_w)
            .show(ui.ctx(), |ui| {
                ui.horizontal_wrapped(|ui| {
                    ui.label("Pattern:");
                    ui.add(
                        egui::TextEdit::singleline(&mut app.txns_state.rule_pattern)
                            .desired_width((ui.available_width() - 70.0).clamp(140.0, 280.0)),
                    );
                });
                ui.horizontal_wrapped(|ui| {
                    ui.label("Match type:");
                    egui::ComboBox::from_id_salt("rule_mt_modal")
                        .width(150.0)
                        .selected_text(app.txns_state.rule_match_type.to_string())
                        .show_ui(ui, |ui| {
                            ui.selectable_value(
                                &mut app.txns_state.rule_match_type,
                                RuleMatchType::Contains,
                                "Contains",
                            );
                            ui.selectable_value(
                                &mut app.txns_state.rule_match_type,
                                RuleMatchType::Merchant,
                                "Merchant",
                            );
                            ui.selectable_value(
                                &mut app.txns_state.rule_match_type,
                                RuleMatchType::Regex,
                                "Regex",
                            );
                        });
                });
                ui.horizontal_wrapped(|ui| {
                    ui.label("Category:");
                    let clbl = app
                        .txns_state
                        .rule_category_id
                        .and_then(|id| cat_map.get(&id).cloned())
                        .unwrap_or_else(|| "Select category".into());
                    egui::ComboBox::from_id_salt("rule_cat_modal")
                        .width(210.0)
                        .selected_text(clbl)
                        .show_ui(ui, |ui| {
                            for c in &categories {
                                if let Some(lbl) = cat_map.get(&c.id) {
                                    ui.selectable_value(
                                        &mut app.txns_state.rule_category_id,
                                        Some(c.id),
                                        lbl,
                                    );
                                }
                            }
                        });
                });
                ui.horizontal_wrapped(|ui| {
                    ui.label("Priority:");
                    ui.add(egui::DragValue::new(&mut app.txns_state.rule_priority).range(1..=500));
                    if ui.button("Save Rule").clicked() {
                        let pattern = app.txns_state.rule_pattern.trim().to_string();
                        if let Err(msg) = validate_rule_input(
                            &pattern,
                            app.txns_state.rule_match_type,
                            app.txns_state.rule_category_id,
                        ) {
                            app.set_toast(msg, true);
                        } else if let Some(cid) = app.txns_state.rule_category_id {
                            match app.db.upsert_user_rule(
                                &pattern,
                                app.txns_state.rule_match_type,
                                None,
                                None,
                                None,
                                cid,
                                app.txns_state.rule_priority,
                                "user_ui",
                            ) {
                                Ok(_) => {
                                    app.set_toast("Saved categorization rule", false);
                                    app.txns_state.rule_modal_open = false;
                                    app.mark_dirty();
                                }
                                Err(e) => app.set_toast(format!("Rule error: {}", e), true),
                            }
                        }
                    }
                });
            });
        if !open {
            app.txns_state.rule_modal_open = false;
        }
    }
}

/// Parses every split row; `None` if any amount is blank or invalid so no row is silently dropped.
fn parse_split_rows(rows: &[(i64, String, String)]) -> Option<Vec<(i64, i64, Option<String>)>> {
    rows.iter()
        .map(|(cid, a, n)| {
            parse_amount_cents(a).map(|c| {
                let note = n.trim();
                (*cid, c, (!note.is_empty()).then(|| note.to_string()))
            })
        })
        .collect()
}

pub(crate) fn validate_rule_input(
    pattern: &str,
    match_type: RuleMatchType,
    category_id: Option<i64>,
) -> Result<(), String> {
    if pattern.trim().is_empty() {
        return Err("Enter a rule pattern.".into());
    }
    if category_id.is_none() {
        return Err("Select a category for the rule.".into());
    }
    if match_type == RuleMatchType::Regex {
        if let Err(e) = regex::Regex::new(pattern.trim()) {
            return Err(format!("Invalid regex: {}", e));
        }
    }
    Ok(())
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
    fn parse_split_rows_rejects_any_invalid_amount() {
        let ok = vec![
            (1, "-12.50".to_string(), " lunch ".to_string()),
            (2, "-7.50".to_string(), String::new()),
        ];
        assert_eq!(
            parse_split_rows(&ok),
            Some(vec![(1, -1250, Some("lunch".into())), (2, -750, None)])
        );
        let bad = vec![
            (1, "-20.00".to_string(), String::new()),
            (2, "abc".to_string(), String::new()),
        ];
        assert_eq!(parse_split_rows(&bad), None);
        let blank = vec![(1, "".to_string(), String::new())];
        assert_eq!(parse_split_rows(&blank), None);
    }

    #[test]
    fn validate_rule_input_checks_pattern_category_and_regex() {
        assert!(validate_rule_input("  ", RuleMatchType::Contains, Some(1)).is_err());
        assert!(validate_rule_input("COSTCO", RuleMatchType::Contains, None).is_err());
        assert!(validate_rule_input("(unclosed", RuleMatchType::Regex, Some(1)).is_err());
        assert!(validate_rule_input(r"^COSTCO\s+#\d+", RuleMatchType::Regex, Some(1)).is_ok());
        assert!(validate_rule_input("COSTCO", RuleMatchType::Merchant, Some(1)).is_ok());
    }

    fn make_test_app() -> FinanceApp {
        let tmp = tempfile::tempdir().unwrap();
        let cfg = AppConfig::from_data_dir(tmp.keep());
        let db = Database::open_in_memory().unwrap();
        let acc = db
            .upsert_account("RBC", AccountType::Chequing, "1234", None, "CAD")
            .unwrap();
        let cat = db
            .find_category_by_path("Food > Restaurants")
            .unwrap()
            .unwrap();
        let merch = db
            .upsert_merchant("Very Long Artisan Coffee Roastery & Bakery Downtown", None)
            .unwrap();
        db.insert_transaction_dedup(&NewTransaction {
            account_id: acc.id,
            statement_id: None,
            txn_date: NaiveDate::from_ymd_opt(2025, 8, 12).unwrap(),
            post_date: None,
            amount_cents: -1875,
            raw_description: "VERY LONG ARTISAN COFFEE ROASTERY VANCOUVER BC".into(),
            clean_description: "Very Long Artisan Coffee Roastery".into(),
            merchant_id: Some(merch.id),
            category_id: Some(cat.id),
            category_source: CategorySource::Llm,
            confidence: 0.78,
            transfer_group_id: Some("xfer-1".into()),
            fingerprint: "fp-txn-ui-test-1".into(),
            reference: None,
            fx_amount: None,
            fx_currency: None,
            source_page: Some(1),
            source_line: Some(4),
            merchant_city: Some("Vancouver".into()),
            merchant_province: Some("BC".into()),
            merchant_country: Some("CA".into()),
        })
        .unwrap();

        let mut app = FinanceApp::new(
            db,
            cfg,
            MasterKey::from_bytes([7u8; 32]),
            KeySource::Ephemeral,
        );
        app.active_screen = Screen::Transactions;
        app
    }

    #[test]
    fn transactions_screen_renders_cleanly_across_resolutions() {
        let mut app = make_test_app();
        app.txns_state.rule_modal_open = true;
        app.txns_state.rule_pattern = "ARTISAN COFFEE".into();
        let ctx = egui::Context::default();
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

    #[test]
    fn transaction_columns_stay_visible_when_window_resizes() {
        let mut app = make_test_app();
        let ctx = egui::Context::default();
        for (w, h) in [
            (1920.0, 1080.0),
            (960.0, 640.0),
            (1280.0, 820.0),
            (1920.0, 1080.0),
        ] {
            let mut output = ctx.run_ui(
                egui::RawInput {
                    screen_rect: Some(egui::Rect::from_min_size(
                        egui::Pos2::ZERO,
                        egui::vec2(w, h),
                    )),
                    ..Default::default()
                },
                |ui| app.render_ui(ui),
            );
            output.textures_delta.clear();
            for label in [
                "Merchant",
                "Category",
                "Amount",
                "Confidence",
                "Actions",
                "Rule",
            ] {
                assert!(
                    output.shapes.iter().any(|shape| {
                        matches!(&shape.shape, egui::Shape::Text(text)
                            if text.galley.text() == label
                                && text.pos.x + text.galley.size().x <= w
                                && text.pos.x + text.galley.size().x <= shape.clip_rect.right() + 1.0)
                    }),
                    "{label} is clipped or off-screen after resizing to {w}×{h}"
                );
            }
        }
    }

    #[test]
    fn inline_category_edit_records_learning_example() {
        let app = make_test_app();
        let txns = app
            .db
            .query_transactions(&TransactionFilter::default())
            .unwrap();
        let txn_id = txns[0].txn.id;
        let coffee_cat = app
            .db
            .find_category_by_path("Food > Coffee & Cafes")
            .unwrap()
            .or_else(|| app.db.find_category_by_path("Food > Groceries").unwrap())
            .unwrap();

        app.db
            .record_user_classification(txn_id, Some(coffee_cat.id), "transactions_ledger")
            .unwrap();
        assert_eq!(app.db.count_learning_examples().unwrap(), 1);
        let examples = app.db.list_learning_examples(5).unwrap();
        assert_eq!(examples[0].source, "transactions_ledger");
        assert_eq!(examples[0].corrected_category_id, coffee_cat.id);
    }
}
