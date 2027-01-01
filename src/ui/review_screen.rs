use crate::db::purchases::{Purchase, PurchaseReason};
use crate::db::TransactionFilter;
use crate::models::{format_cents, CategoryKind, CategorySource, RuleMatchType, TransactionView};
use crate::ui::theme::{
    section_card, semantic_color, status_badge, subtle_text_color, tab, ACCENT_BLUE, INCOME_GREEN,
    MUTED_TEXT, PURPLE_ACCENT, SPEND_RED, WARN_AMBER,
};
use crate::ui::FinanceApp;
use egui::{RichText, Ui};
use std::collections::{BTreeMap, HashMap};

/// Generic/placeholder bank descriptions that do not identify a real merchant.
const UNIDENTIFIED_PLACEHOLDERS: &[&str] = &[
    "unknown",
    "unidentified",
    "misc",
    "n/a",
    "pos purchase",
    "interac purchase",
    "interac pos purchase",
    "debit card purchase",
    "debit purchase",
    "contactless purchase",
    "withdrawal",
    "deposit",
    "cheque",
    "atm",
    "atm withdrawal",
    "purchase",
    "payment",
    "transfer",
    "card purchase",
    "visa debit",
];

/// Generic bank/POS prefixes that identify a payment rail/terminal rather than a real merchant.
const UNIDENTIFIED_PREFIXES: &[&str] = &[
    "pos purchase",
    "interac purchase",
    "interac pos",
    "debit card purchase",
    "debit purchase",
    "contactless purchase",
    "atm withdrawal",
    "card purchase",
    "visa debit",
    "unknown ",
    "unidentified ",
];

/// Sort order options for the Categorization Review Queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReviewSortOrder {
    /// Identified merchant groups first (`txn_count DESC`, `abs_total_cents DESC`, `merchant_label ASC`),
    /// followed by unidentified groups (`txn_count DESC`, `abs_total_cents DESC`, `merchant_label ASC`).
    #[default]
    MostRepeatedIdentifiedFirst,
    /// All groups sorted by `txn_count DESC`, then `abs_total_cents DESC`.
    MostRepeatedAll,
    /// All groups sorted by `abs_total_cents DESC`, then `txn_count DESC`.
    HighestSpend,
    /// All groups sorted alphabetically by `merchant_label ASC`.
    Alphabetical,
}

impl ReviewSortOrder {
    pub const ALL: &'static [ReviewSortOrder] = &[
        ReviewSortOrder::MostRepeatedIdentifiedFirst,
        ReviewSortOrder::MostRepeatedAll,
        ReviewSortOrder::HighestSpend,
        ReviewSortOrder::Alphabetical,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ReviewSortOrder::MostRepeatedIdentifiedFirst => "Most Repeated (Identified First)",
            ReviewSortOrder::MostRepeatedAll => "Most Repeated (All)",
            ReviewSortOrder::HighestSpend => "Highest Total Spend",
            ReviewSortOrder::Alphabetical => "Alphabetical (A–Z)",
        }
    }
}

/// Filter for the reason a group is in the review queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ReviewReasonFilter {
    #[default]
    All,
    Uncategorized,
    LowConfidence,
}

impl ReviewReasonFilter {
    pub const ALL: &'static [ReviewReasonFilter] = &[
        ReviewReasonFilter::All,
        ReviewReasonFilter::Uncategorized,
        ReviewReasonFilter::LowConfidence,
    ];

    pub fn label(self) -> &'static str {
        match self {
            ReviewReasonFilter::All => "All",
            ReviewReasonFilter::Uncategorized => "Uncategorized",
            ReviewReasonFilter::LowConfidence => "Low Confidence",
        }
    }
}

/// Ephemeral UI filter & sort state persisted across frames in `egui` temp memory.
#[derive(Debug, Clone, Default)]
struct ReviewViewState {
    sort_order: ReviewSortOrder,
    search: String,
    hide_unidentified: bool,
    reason_filter: ReviewReasonFilter,
}

/// Aggregated merchant group shown as a single actionable card in the Review Queue.
#[derive(Debug, Clone)]
pub struct ReviewGroup {
    pub merchant_label: String,
    pub merchant_id: Option<i64>,
    pub items: Vec<TransactionView>,
    pub txn_count: usize,
    pub total_cents: i64,
    pub abs_total_cents: i64,
    pub is_unidentified: bool,
    pub default_cat: Option<i64>,
    pub reason: String,
    pub has_uncategorized: bool,
    pub has_low_confidence: bool,
}

enum ReviewAction {
    CreateCategory {
        name: String,
        kind: CategoryKind,
        merchant_label: String,
    },
    AcceptAndTeach {
        txn_ids: Vec<i64>,
        cat_id: i64,
        merchant_label: String,
    },
    ApplyAllAndCreateRule {
        txn_ids: Vec<i64>,
        unlinked_txn_ids: Vec<i64>,
        cat_id: i64,
        merchant_id: Option<i64>,
        merchant_label: String,
    },
}

/// Returns `true` if a review group label represents a generic, blank, numeric,
/// or otherwise unidentified bank placeholder rather than a real merchant name.
pub fn is_unidentified_group(merchant_id: Option<i64>, label: &str) -> bool {
    let trimmed = label.trim();
    if trimmed.is_empty() {
        return true;
    }

    let normalized: String = trimmed
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_ascii_lowercase();

    if UNIDENTIFIED_PLACEHOLDERS.contains(&normalized.as_str()) {
        return true;
    }

    if UNIDENTIFIED_PREFIXES
        .iter()
        .any(|prefix| normalized.starts_with(prefix))
    {
        return true;
    }

    let alpha_count = trimmed.chars().filter(|c| c.is_alphabetic()).count();
    if alpha_count < 3 {
        return true;
    }

    if merchant_id.is_none()
        && (normalized.starts_with("unknown") || normalized.starts_with("unidentified"))
    {
        return true;
    }

    false
}

fn is_rbc_currency_disclosure(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    lower.contains("dividing the converted canadian dollar")
        || lower.contains("original benchmark rate")
}

fn review_description_label<'a>(clean: &'a str, raw: &'a str) -> &'a str {
    if is_rbc_currency_disclosure(clean) || is_rbc_currency_disclosure(raw) {
        "Foreign Currency Transaction"
    } else if !clean.trim().is_empty() {
        clean.trim()
    } else {
        raw.trim()
    }
}

fn review_merchant_label<'a>(
    merchant_name: Option<&'a str>,
    clean: &'a str,
    raw: &'a str,
) -> &'a str {
    if merchant_name.is_some_and(is_rbc_currency_disclosure)
        || is_rbc_currency_disclosure(clean)
        || is_rbc_currency_disclosure(raw)
    {
        "Foreign Currency Transaction"
    } else if let Some(name) = merchant_name.map(str::trim).filter(|s| !s.is_empty()) {
        name
    } else {
        review_description_label(clean, raw)
    }
}

/// Groups review-queue transactions by merchant label and computes summary metrics for each group.
pub fn group_review_transactions(review_txns: Vec<TransactionView>) -> Vec<ReviewGroup> {
    let mut grouped: BTreeMap<String, Vec<TransactionView>> = BTreeMap::new();
    for tv in review_txns {
        let key = review_merchant_label(
            tv.merchant_name.as_deref(),
            &tv.txn.clean_description,
            &tv.txn.raw_description,
        )
        .to_owned();
        grouped.entry(key).or_default().push(tv);
    }

    let mut groups = Vec::with_capacity(grouped.len());
    for (merchant_label, mut items) in grouped {
        items.sort_by(|a, b| {
            b.txn
                .txn_date
                .cmp(&a.txn.txn_date)
                .then_with(|| b.txn.id.cmp(&a.txn.id))
        });

        let merchant_id = items.iter().find_map(|i| i.txn.merchant_id);
        let txn_count = items.len();
        let total_cents: i64 = items.iter().map(|i| i.txn.amount_cents).sum();
        let abs_total_cents: i64 = items
            .iter()
            .map(|i| i.txn.amount_cents.saturating_abs())
            .sum();

        let default_cat = pick_majority_category(&items);
        let has_uncategorized = items.iter().any(|i| {
            i.txn.category_id.is_none() || i.txn.category_source == CategorySource::Uncategorized
        });
        let has_low_confidence = items.iter().any(|i| {
            i.txn.category_id.is_some() && i.txn.category_source != CategorySource::Uncategorized
        });

        let reason = items
            .iter()
            .find_map(|i| {
                i.txn
                    .review_reason
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
            })
            .map(ToOwned::to_owned)
            .unwrap_or_else(|| {
                if default_cat.is_none() {
                    "Uncategorized".to_string()
                } else {
                    "Low confidence".to_string()
                }
            });

        let is_unidentified = is_unidentified_group(merchant_id, &merchant_label);

        groups.push(ReviewGroup {
            merchant_label,
            merchant_id,
            items,
            txn_count,
            total_cents,
            abs_total_cents,
            is_unidentified,
            default_cat,
            reason,
            has_uncategorized,
            has_low_confidence,
        });
    }

    groups
}

fn pick_majority_category(items: &[TransactionView]) -> Option<i64> {
    let mut counts: HashMap<i64, usize> = HashMap::new();
    for item in items {
        if let Some(cid) = item.txn.category_id {
            *counts.entry(cid).or_insert(0) += 1;
        }
    }
    counts
        .into_iter()
        .max_by(|(cid_a, cnt_a), (cid_b, cnt_b)| cnt_a.cmp(cnt_b).then_with(|| cid_b.cmp(cid_a)))
        .map(|(cid, _)| cid)
}

/// Sorts review groups in-place according to the selected [`ReviewSortOrder`].
pub fn sort_review_groups(groups: &mut [ReviewGroup], order: ReviewSortOrder) {
    let cmp_label = |a: &ReviewGroup, b: &ReviewGroup| {
        a.merchant_label
            .to_ascii_lowercase()
            .cmp(&b.merchant_label.to_ascii_lowercase())
            .then_with(|| a.merchant_label.cmp(&b.merchant_label))
    };

    groups.sort_by(|a, b| match order {
        ReviewSortOrder::MostRepeatedIdentifiedFirst => a
            .is_unidentified
            .cmp(&b.is_unidentified)
            .then_with(|| b.txn_count.cmp(&a.txn_count))
            .then_with(|| b.abs_total_cents.cmp(&a.abs_total_cents))
            .then_with(|| cmp_label(a, b)),
        ReviewSortOrder::MostRepeatedAll => b
            .txn_count
            .cmp(&a.txn_count)
            .then_with(|| b.abs_total_cents.cmp(&a.abs_total_cents))
            .then_with(|| cmp_label(a, b)),
        ReviewSortOrder::HighestSpend => b
            .abs_total_cents
            .cmp(&a.abs_total_cents)
            .then_with(|| b.txn_count.cmp(&a.txn_count))
            .then_with(|| cmp_label(a, b)),
        ReviewSortOrder::Alphabetical => {
            cmp_label(a, b).then_with(|| b.txn_count.cmp(&a.txn_count))
        }
    });
}

/// Filters review groups by search text, unidentified toggle, and review reason.
pub fn filter_review_groups(
    groups: Vec<ReviewGroup>,
    search: &str,
    hide_unidentified: bool,
    reason_filter: ReviewReasonFilter,
) -> Vec<ReviewGroup> {
    let query = search.trim().to_lowercase();
    groups
        .into_iter()
        .filter(|g| {
            if hide_unidentified && g.is_unidentified {
                return false;
            }
            match reason_filter {
                ReviewReasonFilter::All => {}
                ReviewReasonFilter::Uncategorized => {
                    if !g.has_uncategorized {
                        return false;
                    }
                }
                ReviewReasonFilter::LowConfidence => {
                    if !g.has_low_confidence {
                        return false;
                    }
                }
            }
            if !query.is_empty() {
                let matches_label = g.merchant_label.to_lowercase().contains(&query);
                let matches_reason = g.reason.to_lowercase().contains(&query);
                let matches_item = g.items.iter().any(|item| {
                    item.txn.raw_description.to_lowercase().contains(&query)
                        || item.txn.clean_description.to_lowercase().contains(&query)
                });
                if !(matches_label || matches_reason || matches_item) {
                    return false;
                }
            }
            true
        })
        .collect()
}

#[derive(Default, PartialEq, Eq)]
enum Queue {
    #[default]
    Categories,
    Purchases,
    History,
}

#[derive(Default)]
pub(super) struct PurchaseReview {
    queue: Queue,
    purchases: Vec<Purchase>,
    category_count: usize,
    pending: usize,
    drafts: HashMap<i64, String>,
}

impl PurchaseReview {
    pub(super) fn open_pending(&mut self) {
        self.queue = if self.category_count > 0 {
            Queue::Categories
        } else {
            Queue::Purchases
        };
    }
    pub(super) fn refresh(&mut self, db: &crate::db::Database) -> crate::error::Result<usize> {
        self.category_count = db.conn().query_row(
            "SELECT COUNT(*) FROM transactions WHERE needs_review=1",
            [],
            |r| r.get::<_, i64>(0),
        )? as usize;
        self.purchases = db.purchases_over_50()?;
        self.drafts
            .retain(|id, _| self.purchases.iter().any(|p| p.id == *id));
        self.pending = self.purchases.iter().filter(|p| p.reason.is_none()).count();
        if self.category_count == 0 && self.pending > 0 && self.queue == Queue::Categories {
            self.queue = Queue::Purchases;
        }
        Ok(self.category_count
            + self
                .purchases
                .iter()
                .filter(|p| p.reason.is_none() && !p.needs_category)
                .count())
    }
}

fn reason_editor(
    ui: &mut Ui,
    p: &Purchase,
    drafts: &mut HashMap<i64, String>,
) -> Option<(i64, PurchaseReason)> {
    let mut save = None;
    if let Some(reason) = &p.reason {
        ui.label(match reason {
            PurchaseReason::Impulse => "Impulse",
            PurchaseReason::Justified(text) => text.as_str(),
        });
    }
    ui.horizontal_wrapped(|ui| {
        let draft = drafts.entry(p.id).or_insert_with(|| match &p.reason {
            Some(PurchaseReason::Justified(s)) => s.clone(),
            _ => String::new(),
        });
        let width = ui.available_width();
        let text = ui.add(
            egui::TextEdit::singleline(draft)
                .hint_text("Reason for this purchase")
                .desired_width(if width < 500. {
                    width - 20.
                } else {
                    (width - 216.).min(520.)
                }),
        );
        let enter = text.lost_focus() && ui.input(|i| i.key_pressed(egui::Key::Enter));
        let enabled = !draft.trim().is_empty();
        if ui
            .add_enabled(enabled, egui::Button::new("Save reason"))
            .clicked()
            || (enabled && enter)
        {
            save = Some((p.id, PurchaseReason::Justified(draft.clone())));
        }
        if ui.button("Impulse").clicked() {
            save = Some((p.id, PurchaseReason::Impulse));
        }
    });
    save
}

pub(super) fn purchase_detail(app: &mut FinanceApp, ui: &mut Ui, id: i64) {
    let state = &mut app.purchase_review;
    if let Some(p) = state.purchases.iter().find(|p| p.id == id) {
        ui.separator();
        ui.strong("Purchase over $50");
        if let Some((id, reason)) = reason_editor(ui, p, &mut state.drafts) {
            save_reason(app, ui, id, reason);
        }
    }
}

fn show_purchases(app: &mut FinanceApp, ui: &mut Ui) {
    let state = &mut app.purchase_review;
    let history = state.queue == Queue::History;
    let impulse: i64 = state
        .purchases
        .iter()
        .filter(|p| p.reason == Some(PurchaseReason::Impulse))
        .map(|p| p.spent_cents)
        .sum();
    if history {
        ui.label(format!(
            "Impulse spending on purchases over $50 · {} all time",
            format_cents(impulse)
        ));
    } else if state.pending == 0 {
        ui.label("All purchases over $50 have a reason.");
        return;
    } else {
        ui.label("Add a reason or choose Impulse. You can revisit either under Saved reasons. This won’t change your totals.");
    }
    let mut save = None;
    egui::ScrollArea::vertical()
        .id_salt(("purchases", history))
        .show(ui, |ui| {
            for p in state
                .purchases
                .iter()
                .filter(|p| p.reason.is_some() == history)
            {
                ui.push_id(p.id, |ui| {
                    ui.separator();
                    ui.horizontal_wrapped(|ui| {
                        ui.strong(&p.merchant);
                        ui.label(format!(
                            "{} · {}",
                            super::accounts::short_name(&p.account),
                            p.date
                        ));
                        ui.strong(format_cents(p.spent_cents));
                    });
                    if let Some(action) = reason_editor(ui, p, &mut state.drafts) {
                        save = Some(action);
                    }
                });
            }
        });
    if let Some((id, reason)) = save {
        save_reason(app, ui, id, reason);
    }
}

fn save_reason(app: &mut FinanceApp, ui: &Ui, id: i64, reason: PurchaseReason) {
    match app.db.review_purchase(id, &reason) {
        Ok(()) => {
            app.purchase_review.drafts.remove(&id);
            app.mark_dirty();
            ui.ctx().request_repaint();
        }
        Err(e) => app.set_toast(format!("Could not save reason: {e}"), true),
    }
}

pub fn show(app: &mut FinanceApp, ui: &mut Ui) {
    let state = &mut app.purchase_review;
    ui.horizontal_wrapped(|ui| {
        for (queue, label) in [
            (
                Queue::Categories,
                format!("Categories ({})", state.category_count),
            ),
            (Queue::Purchases, format!("Over $50 ({})", state.pending)),
            (Queue::History, "Saved reasons".into()),
        ] {
            if tab(ui, &label, state.queue == queue) {
                state.queue = queue;
            }
        }
    });
    if app.cached_review_count == 0 && state.queue != Queue::History {
        ui.label("No reviews waiting. See what you spent or add another statement.");
        ui.horizontal(|ui| {
            if ui.button("See spending").clicked() {
                app.spending_state.active_tab = super::spending_screen::SpendingSubTab::Overview;
                app.active_screen = super::Screen::Spending;
            }
            if ui.button("Add statements").clicked() {
                app.active_screen = super::Screen::Import;
            }
        });
        return;
    }
    if state.queue != Queue::Categories {
        show_purchases(app, ui);
        return;
    }

    let categories = app.db.list_categories().unwrap_or_default();
    let cat_map = app.db.category_display_map().unwrap_or_default();
    let review_txns = app
        .db
        .query_transactions(&TransactionFilter {
            only_needs_review: true,
            ..Default::default()
        })
        .unwrap_or_default();

    let total_review_txns = review_txns.len();
    let review_txn_ids = review_txns.iter().map(|view| view.txn.id).collect();
    let all_groups = group_review_transactions(review_txns);
    let total_group_count = all_groups.len();
    let dark = ui.visuals().dark_mode;
    let subtle = subtle_text_color(dark);

    ui.label("Check the suggested category for each merchant. Your corrections help Tally sort future purchases.");

    if total_review_txns == 0 {
        section_card(ui, "Categories complete", None, |ui| {
            ui.label(
                RichText::new("No transactions need a category review.")
                    .size(14.0)
                    .color(semantic_color(INCOME_GREEN, dark)),
            );
            if ui.button("Review purchases over $50").clicked() {
                state.queue = Queue::Purchases;
            }
        });
        return;
    }

    // Load persisted view state from egui temp memory
    let state_id = egui::Id::unique("review_screen_view_state");
    let mut view_state = ui
        .ctx()
        .data_mut(|d| d.get_temp::<ReviewViewState>(state_id))
        .unwrap_or_default();

    let mut trigger_reclassify = false;
    let is_busy = app.is_background_busy();

    // Responsive toolbar (wraps cleanly at 960px and below; width captured before Frame to align flush)
    let toolbar_avail_w = ui.available_width();
    egui::Frame::group(ui.style())
        .corner_radius(8.0)
        .inner_margin(egui::Margin::symmetric(12, 8))
        .show(ui, |ui| {
            // Subtract inner_margin (12*2) + 1px border stroke (1*2) so outer width matches KPI strip.
            ui.set_min_width((toolbar_avail_w - 26.0).floor().max(0.0));
            ui.horizontal_wrapped(|ui| {
                ui.label(RichText::new("Sort:").size(12.0).color(subtle));
                egui::ComboBox::from_id_salt("review_sort_order")
                    .width(215.0)
                    .selected_text(view_state.sort_order.label())
                    .show_ui(ui, |ui| {
                        for &order in ReviewSortOrder::ALL {
                            ui.selectable_value(&mut view_state.sort_order, order, order.label());
                        }
                    });

                ui.label(RichText::new("Reason:").size(12.0).color(subtle));
                egui::ComboBox::from_id_salt("review_reason_filter")
                    .width(125.0)
                    .selected_text(view_state.reason_filter.label())
                    .show_ui(ui, |ui| {
                        for &rf in ReviewReasonFilter::ALL {
                            ui.selectable_value(&mut view_state.reason_filter, rf, rf.label());
                        }
                    });

                ui.add(
                    egui::TextEdit::singleline(&mut view_state.search)
                        .hint_text("Search merchant…")
                        .desired_width(170.0),
                );

                ui.checkbox(&mut view_state.hide_unidentified, "Hide unidentified");

                let btn = ui.add_enabled(!is_busy, egui::Button::new("Retry categorization"));
                if btn.clicked() {
                    trigger_reclassify = true;
                }
                if is_busy {
                    btn.on_disabled_hover_text("A background job is already running.");
                }
            });
        });

    // Save updated view state back to egui temp memory
    ui.ctx()
        .data_mut(|d| d.insert_temp(state_id, view_state.clone()));

    if trigger_reclassify {
        app.start_background_categorize_for_ids(ui.ctx(), app.use_ollama_on_import, review_txn_ids);
    }

    let mut visible_groups = filter_review_groups(
        all_groups,
        &view_state.search,
        view_state.hide_unidentified,
        view_state.reason_filter,
    );
    sort_review_groups(&mut visible_groups, view_state.sort_order);

    let visible_txns: usize = visible_groups.iter().map(|g| g.txn_count).sum();
    let filters_active = !view_state.search.trim().is_empty()
        || view_state.hide_unidentified
        || view_state.reason_filter != ReviewReasonFilter::All;

    ui.add_space(6.0);
    ui.horizontal_wrapped(|ui| {
        ui.label(
            RichText::new(format!(
                "Showing {} of {} groups ({} transactions)",
                visible_groups.len(),
                total_group_count,
                visible_txns
            ))
            .size(12.0)
            .color(subtle),
        );
        if filters_active && ui.small_button("Reset filters").clicked() {
            let mut reset_state = view_state.clone();
            reset_state.search.clear();
            reset_state.hide_unidentified = false;
            reset_state.reason_filter = ReviewReasonFilter::All;
            ui.ctx().data_mut(|d| d.insert_temp(state_id, reset_state));
        }
    });
    ui.add_space(6.0);

    if visible_groups.is_empty() {
        section_card(ui, "No Matching Groups", None, |ui| {
            ui.label(
                RichText::new(
                    "No review groups match your current filters. Try clearing the search or unchecking \"Hide unidentified\".",
                )
                .size(12.5)
                .color(subtle),
            );
        });
        return;
    }

    let mut pending_action: Option<ReviewAction> = None;

    egui::ScrollArea::vertical()
        .id_salt("review_queue_scroll")
        .auto_shrink([false, false])
        .show(ui, |ui| {
            for group in &visible_groups {
                let selected_cat = app
                    .review_selected_cats
                    .entry(group.merchant_label.clone())
                    .or_insert(group.default_cat);
                if selected_cat.is_none() && group.default_cat.is_some() {
                    *selected_cat = group.default_cat;
                }

                let display_name = if group.merchant_label.trim().is_empty() {
                    "(Unidentified)"
                } else {
                    group.merchant_label.as_str()
                };

                let count_color = if group.txn_count >= 2 {
                    ACCENT_BLUE
                } else {
                    MUTED_TEXT
                };
                let reason_color = if group.default_cat.is_some() {
                    PURPLE_ACCENT
                } else {
                    WARN_AMBER
                };

                let card_avail_w = ui.available_width();
                egui::Frame::group(ui.style())
                    .corner_radius(8.0)
                    .inner_margin(egui::Margin::symmetric(14, 10))
                    .show(ui, |ui| {
                        // Subtract inner_margin (14*2) + 1px border stroke (1*2) to align flush without overflow.
                        ui.set_min_width((card_avail_w - 30.0).floor().max(0.0));

                        // Header row (wraps cleanly)
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new(display_name).size(15.0).strong());
                            status_badge(
                                ui,
                                &format!("{}× • {}", group.txn_count, format_cents(group.total_cents)),
                                count_color,
                            );
                            if group.is_unidentified {
                                status_badge(ui, "UNIDENTIFIED", WARN_AMBER);
                            }
                            status_badge(ui, &group.reason, reason_color);
                        });

                        ui.add_space(5.0);

                        // Sample rows (up to 4), keeping amounts cleanly right-aligned
                        for sample in group.items.iter().take(4) {
                            let t = &sample.txn;
                            ui.horizontal(|ui| {
                                let row_w = ui.available_width();
                                let date_w = 74.0_f32;
                                let amt_w = 92.0_f32;
                                let desc_w = (row_w - date_w - amt_w - 24.0).max(80.0);

                                ui.add_sized(
                                    [date_w, 16.0],
                                    egui::Label::new(
                                        RichText::new(t.txn_date.format("%Y-%m-%d").to_string())
                                            .size(11.5)
                                            .color(subtle),
                                    ),
                                );

                                ui.allocate_ui_with_layout(
                                    egui::vec2(desc_w, 16.0),
                                    egui::Layout::left_to_right(egui::Align::Center),
                                    |ui| {
                                        ui.set_max_width(desc_w);
                                        ui.add(
                                            egui::Label::new(
                                                RichText::new(review_description_label(
                                                    &t.clean_description,
                                                    &t.raw_description,
                                                ))
                                                .size(11.5),
                                            )
                                            .truncate(),
                                        )
                                        .on_hover_text(&t.raw_description);
                                    },
                                );

                                ui.with_layout(
                                    egui::Layout::right_to_left(egui::Align::Center),
                                    |ui| {
                                        let c = semantic_color(
                                            if t.amount_cents < 0 {
                                                SPEND_RED
                                            } else {
                                                INCOME_GREEN
                                            },
                                            dark,
                                        );
                                        ui.label(
                                            RichText::new(format_cents(t.amount_cents))
                                                .size(11.5)
                                                .strong()
                                                .color(c),
                                        );
                                    },
                                );
                            });
                        }

                        if group.txn_count > 4 {
                            let extra = group.txn_count - 4;
                            ui.add_space(2.0);
                            ui.label(
                                RichText::new(format!(
                                    "…and {} more transaction{}",
                                    extra,
                                    if extra == 1 { "" } else { "s" }
                                ))
                                .size(11.0)
                                .color(subtle),
                            );
                        }

                        ui.add_space(7.0);

                        // Action row (wraps cleanly when narrow)
                        ui.horizontal_wrapped(|ui| {
                            ui.label(RichText::new("Category:").size(12.0).color(subtle));
                            let clbl = (*selected_cat)
                                .and_then(|cid| cat_map.get(&cid).cloned())
                                .unwrap_or_else(|| "Select category…".into());
                            egui::ComboBox::from_id_salt(("rev_cat", &group.merchant_label))
                                .width(220.0)
                                .selected_text(clbl)
                                .close_behavior(egui::PopupCloseBehavior::CloseOnClickOutside)
                                .show_ui(ui, |ui| {
                                    let name = super::category_search(ui);
                                    let filter = name.to_lowercase();
                                    let mut has_match = false;
                                    for c in &categories {
                                        if let Some(lbl) = cat_map.get(&c.id)
                                            .filter(|lbl| lbl.to_lowercase().contains(&filter))
                                        {
                                            has_match = true;
                                            if ui.selectable_value(selected_cat, Some(c.id), lbl).clicked() {
                                                ui.close();
                                            }
                                        }
                                    }
                                    if !has_match && !name.is_empty()
                                        && ui.button(format!("Create \"{name}\"")).clicked()
                                    {
                                        pending_action = Some(ReviewAction::CreateCategory {
                                            name,
                                            kind: if group.total_cents > 0 {
                                                CategoryKind::Income
                                            } else {
                                                CategoryKind::Discretionary
                                            },
                                            merchant_label: group.merchant_label.clone(),
                                        });
                                        ui.close();
                                    }
                                });

                            let txn_ids: Vec<i64> = group.items.iter().map(|i| i.txn.id).collect();
                            let has_cat = selected_cat.is_some();

                            let accept_btn = ui.add_enabled(
                                has_cat,
                                egui::Button::new("Save category"),
                            );
                            if accept_btn.clicked() {
                                if let Some(cid) = *selected_cat {
                                    pending_action = Some(ReviewAction::AcceptAndTeach {
                                        txn_ids: txn_ids.clone(),
                                        cat_id: cid,
                                        merchant_label: group.merchant_label.clone(),
                                    });
                                }
                            } else if !has_cat {
                                accept_btn.on_disabled_hover_text("Select a category first.");
                            }

                            let can_create_rule = has_cat && !group.is_unidentified;
                            let apply_btn = ui.add_enabled(
                                can_create_rule,
                                egui::Button::new("Apply to All Past & Future (Create Rule)"),
                            );
                            if apply_btn.clicked() {
                                if let Some(cid) = *selected_cat {
                                    let unlinked_txn_ids = match group.merchant_id {
                                        Some(mid) => group
                                            .items
                                            .iter()
                                            .filter(|i| i.txn.merchant_id != Some(mid))
                                            .map(|i| i.txn.id)
                                            .collect(),
                                        None => Vec::new(),
                                    };
                                    pending_action = Some(ReviewAction::ApplyAllAndCreateRule {
                                        txn_ids,
                                        unlinked_txn_ids,
                                        cat_id: cid,
                                        merchant_id: group.merchant_id,
                                        merchant_label: group.merchant_label.clone(),
                                    });
                                }
                            } else if !can_create_rule {
                                let tip = if !has_cat {
                                    "Select a category first."
                                } else {
                                    "Choose Save category for a description that doesn’t identify a merchant."
                                };
                                apply_btn.on_disabled_hover_text(tip);
                            }
                        });
                    });
                ui.add_space(6.0);
            }
        });

    // Execute queued classification action
    if let Some(action) = pending_action {
        match action {
            ReviewAction::CreateCategory {
                name,
                kind,
                merchant_label,
            } => match app.db.create_category(None, &name, kind) {
                Ok(id) => {
                    app.review_selected_cats.insert(merchant_label, Some(id));
                    app.set_toast(format!("Created category \"{name}\""), false);
                    app.mark_dirty();
                }
                Err(error) => app.set_toast(format!("Could not create category: {error}"), true),
            },
            ReviewAction::AcceptAndTeach {
                txn_ids,
                cat_id,
                merchant_label,
            } => {
                let mut updated = 0usize;
                let mut first_err: Option<String> = None;
                for tid in &txn_ids {
                    match app
                        .db
                        .record_user_classification(*tid, Some(cat_id), "review_accept")
                    {
                        Ok(()) => updated += 1,
                        Err(e) => {
                            if first_err.is_none() {
                                first_err = Some(e.to_string());
                            }
                        }
                    }
                }
                let cat_name = cat_map
                    .get(&cat_id)
                    .cloned()
                    .unwrap_or_else(|| format!("category #{}", cat_id));
                if let Some(err) = first_err {
                    app.set_toast(
                        format!(
                            "Classified {}/{} txn(s) as '{}', error: {}",
                            updated,
                            txn_ids.len(),
                            cat_name,
                            err
                        ),
                        true,
                    );
                } else {
                    app.review_selected_cats.remove(&merchant_label);
                    app.set_toast(
                        format!("Saved {} transaction(s) as '{}'", updated, cat_name),
                        false,
                    );
                }
                app.mark_dirty();
            }
            ReviewAction::ApplyAllAndCreateRule {
                txn_ids,
                unlinked_txn_ids,
                cat_id,
                merchant_id,
                merchant_label,
            } => {
                let cat_name = cat_map
                    .get(&cat_id)
                    .cloned()
                    .unwrap_or_else(|| format!("category #{}", cat_id));

                if let Some(mid) = merchant_id {
                    match app.db.apply_merchant_category_to_all(mid, cat_id, true) {
                        Ok(mut n) => {
                            let mut first_err: Option<String> = None;
                            for tid in &unlinked_txn_ids {
                                match app.db.record_user_classification(
                                    *tid,
                                    Some(cat_id),
                                    "review_correction",
                                ) {
                                    Ok(()) => n += 1,
                                    Err(e) => {
                                        first_err.get_or_insert_with(|| e.to_string());
                                    }
                                }
                            }
                            if let Some(err) = first_err {
                                app.set_toast(
                                    format!(
                                        "Applied '{}' to {} transaction(s); some could not be updated: {}",
                                        cat_name, n, err
                                    ),
                                    true,
                                );
                            } else {
                                app.review_selected_cats.remove(&merchant_label);
                                app.set_toast(
                                    format!(
                                        "Applied '{}' to {} transaction(s) and saved a merchant rule",
                                        cat_name, n
                                    ),
                                    false,
                                );
                            }
                            app.mark_dirty();
                        }
                        Err(e) => app.set_toast(format!("Failed to apply rule: {}", e), true),
                    }
                } else if !is_unidentified_group(None, &merchant_label) {
                    match app.db.upsert_user_rule(
                        &merchant_label,
                        RuleMatchType::Contains,
                        None,
                        None,
                        None,
                        cat_id,
                        120,
                        "review_correction",
                    ) {
                        Ok(_) => {
                            let mut updated = 0usize;
                            let mut first_err: Option<String> = None;
                            for tid in &txn_ids {
                                match app.db.record_user_classification(
                                    *tid,
                                    Some(cat_id),
                                    "review_correction",
                                ) {
                                    Ok(()) => updated += 1,
                                    Err(e) => {
                                        if first_err.is_none() {
                                            first_err = Some(e.to_string());
                                        }
                                    }
                                }
                            }
                            app.review_selected_cats.remove(&merchant_label);
                            if let Some(err) = first_err {
                                app.set_toast(
                                    format!(
                                        "Saved Contains rule for '{}', classified {}/{} txn(s), error: {}",
                                        merchant_label,
                                        updated,
                                        txn_ids.len(),
                                        err
                                    ),
                                    true,
                                );
                            } else {
                                app.set_toast(
                                    format!(
                                        "Classified {} transaction(s) as '{}' and created a rule for '{}'",
                                        updated, cat_name, merchant_label
                                    ),
                                    false,
                                );
                            }
                            app.mark_dirty();
                        }
                        Err(e) => app.set_toast(format!("Failed to create rule: {}", e), true),
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::Transaction;
    use chrono::NaiveDate;

    fn make_group(
        label: &str,
        merchant_id: Option<i64>,
        txn_count: usize,
        abs_total_cents: i64,
    ) -> ReviewGroup {
        ReviewGroup {
            merchant_label: label.to_string(),
            merchant_id,
            items: Vec::new(),
            txn_count,
            total_cents: -abs_total_cents,
            abs_total_cents,
            is_unidentified: is_unidentified_group(merchant_id, label),
            default_cat: None,
            reason: "Uncategorized".to_string(),
            has_uncategorized: true,
            has_low_confidence: false,
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn make_txn_view(
        id: i64,
        date: &str,
        merchant_id: Option<i64>,
        merchant_name: Option<&str>,
        clean_desc: &str,
        raw_desc: &str,
        amount_cents: i64,
        category_id: Option<i64>,
        source: CategorySource,
        reason: Option<&str>,
    ) -> TransactionView {
        TransactionView {
            txn: Transaction {
                id,
                account_id: 1,
                statement_id: Some(1),
                txn_date: NaiveDate::parse_from_str(date, "%Y-%m-%d").unwrap(),
                post_date: None,
                amount_cents,
                raw_description: raw_desc.to_string(),
                clean_description: clean_desc.to_string(),
                merchant_id,
                category_id,
                category_source: source,
                confidence: if category_id.is_some() { 0.55 } else { 0.0 },
                transfer_group_id: None,
                fingerprint: format!("fp-{}", id),
                reference: None,
                fx_amount: None,
                fx_currency: None,
                source_page: None,
                source_line: None,
                is_one_off: false,
                needs_review: true,
                review_reason: reason.map(ToOwned::to_owned),
                merchant_city: None,
                merchant_province: None,
                merchant_country: None,
                notes: None,
            },
            account_label: "RBC Chequing".to_string(),
            merchant_name: merchant_name.map(ToOwned::to_owned),
            category_name: None,
            category_kind: None,
            statement_filename: None,
            split_count: 0,
        }
    }

    #[test]
    fn unidentified_group_detection_covers_placeholders_numbers_and_real_merchants() {
        // Unidentified cases
        assert!(is_unidentified_group(None, ""));
        assert!(is_unidentified_group(None, "   "));
        assert!(is_unidentified_group(Some(1), "Unknown"));
        assert!(is_unidentified_group(Some(2), "POS Purchase"));
        assert!(is_unidentified_group(None, "  pos   purchase  "));
        assert!(is_unidentified_group(None, "Interac POS Purchase"));
        assert!(is_unidentified_group(None, "Debit Card Purchase"));
        assert!(is_unidentified_group(None, "ATM Withdrawal"));
        assert!(is_unidentified_group(None, "Visa Debit"));
        assert!(is_unidentified_group(None, "N/A"));
        assert!(is_unidentified_group(None, "123456"));
        assert!(is_unidentified_group(Some(3), "#84729"));
        assert!(is_unidentified_group(None, "Unknown Merchant 42"));
        assert!(is_unidentified_group(None, "Unidentified Terminal"));

        // Identified merchant cases
        assert!(!is_unidentified_group(Some(10), "Noodle House"));
        assert!(!is_unidentified_group(None, "Costco"));
        assert!(!is_unidentified_group(Some(11), "Starbucks"));
        assert!(!is_unidentified_group(None, "Shoppers Drug Mart"));
    }

    #[test]
    fn generic_pos_and_bank_prefixes_are_classified_as_unidentified() {
        assert!(is_unidentified_group(
            None,
            "POS PURCHASE OP48213 VANCOUVER"
        ));
        assert!(is_unidentified_group(
            Some(5),
            "POS PURCHASE OP48213 VANCOUVER"
        ));
        assert!(is_unidentified_group(
            Some(7),
            "INTERAC PURCHASE 891234 TORONTO"
        ));
        assert!(is_unidentified_group(None, "Interac POS 112233"));
        assert!(is_unidentified_group(Some(9), "DEBIT CARD PURCHASE #4210"));
        assert!(is_unidentified_group(None, "Debit Purchase 99182"));
        assert!(is_unidentified_group(
            Some(12),
            "Contactless Purchase Terminal 9"
        ));
        assert!(is_unidentified_group(Some(13), "ATM WITHDRAWAL BRANCH 104"));
        assert!(is_unidentified_group(None, "Card Purchase 77441"));
        assert!(is_unidentified_group(Some(14), "VISA DEBIT 551100"));
        assert!(is_unidentified_group(Some(15), "Unknown Merchant 42"));
        assert!(is_unidentified_group(Some(16), "Unidentified Terminal 8"));
    }

    #[test]
    fn sort_most_repeated_identified_first_prioritizes_identified_over_unidentified() {
        let mut groups = vec![
            make_group("POS Purchase", None, 10, 50_000),
            make_group("Costco", Some(1), 3, 25_000),
            make_group("Unknown", None, 12, 90_000),
            make_group("Starbucks", Some(2), 8, 6_400),
            make_group("Noodle House", None, 2, 4_500),
            make_group("Cafe Alpha", Some(3), 2, 4_500),
            make_group("Big Bistro", Some(4), 2, 12_000),
        ];

        sort_review_groups(&mut groups, ReviewSortOrder::MostRepeatedIdentifiedFirst);

        let labels: Vec<&str> = groups.iter().map(|g| g.merchant_label.as_str()).collect();
        assert_eq!(
            labels,
            vec![
                "Starbucks",    // identified, 8x
                "Costco",       // identified, 3x
                "Big Bistro",   // identified, 2x, $120
                "Cafe Alpha",   // identified, 2x, $45, 'C' < 'N'
                "Noodle House", // identified, 2x, $45
                "Unknown",      // unidentified, 12x
                "POS Purchase", // unidentified, 10x
            ]
        );
    }

    #[test]
    fn sort_other_orders_work_correctly() {
        let base = vec![
            make_group("POS Purchase", None, 10, 15_000),
            make_group("Costco", Some(1), 3, 85_000),
            make_group("Starbucks", Some(2), 8, 6_400),
            make_group("bakery house", Some(3), 1, 2_000),
        ];

        // MostRepeatedAll
        let mut by_repeat = base.clone();
        sort_review_groups(&mut by_repeat, ReviewSortOrder::MostRepeatedAll);
        assert_eq!(
            by_repeat
                .iter()
                .map(|g| g.merchant_label.as_str())
                .collect::<Vec<_>>(),
            vec!["POS Purchase", "Starbucks", "Costco", "bakery house"]
        );

        // HighestSpend
        let mut by_spend = base.clone();
        sort_review_groups(&mut by_spend, ReviewSortOrder::HighestSpend);
        assert_eq!(
            by_spend
                .iter()
                .map(|g| g.merchant_label.as_str())
                .collect::<Vec<_>>(),
            vec!["Costco", "POS Purchase", "Starbucks", "bakery house"]
        );

        // Alphabetical (case-insensitive)
        let mut by_alpha = base;
        sort_review_groups(&mut by_alpha, ReviewSortOrder::Alphabetical);
        assert_eq!(
            by_alpha
                .iter()
                .map(|g| g.merchant_label.as_str())
                .collect::<Vec<_>>(),
            vec!["bakery house", "Costco", "POS Purchase", "Starbucks"]
        );
    }

    #[test]
    fn group_and_filter_review_transactions_work_end_to_end() {
        let txns = vec![
            make_txn_view(
                1,
                "2026-01-05",
                Some(10),
                Some("Noodle House"),
                "Noodle House",
                "NOODLE HOUSE TORONTO ON",
                -1850,
                Some(4),
                CategorySource::Llm,
                Some("Low LLM confidence"),
            ),
            make_txn_view(
                2,
                "2026-01-12",
                Some(10),
                Some("Noodle House"),
                "Noodle House",
                "NOODLE HOUSE TORONTO ON #2",
                -2150,
                Some(4),
                CategorySource::Llm,
                Some("Low LLM confidence"),
            ),
            make_txn_view(
                3,
                "2026-01-10",
                None,
                None,
                "POS Purchase",
                "POS PURCHASE 849201",
                -5000,
                None,
                CategorySource::Uncategorized,
                None,
            ),
        ];

        let groups = group_review_transactions(txns);
        assert_eq!(groups.len(), 2);

        // Hide unidentified leaves only Noodle House
        let identified_only =
            filter_review_groups(groups.clone(), "", true, ReviewReasonFilter::All);
        assert_eq!(identified_only.len(), 1);
        assert_eq!(identified_only[0].merchant_label, "Noodle House");
        assert_eq!(identified_only[0].txn_count, 2);
        assert_eq!(identified_only[0].default_cat, Some(4));
        assert_eq!(identified_only[0].items[0].txn.id, 2); // newest first

        // Filter by Uncategorized leaves only POS Purchase
        let uncat_only =
            filter_review_groups(groups.clone(), "", false, ReviewReasonFilter::Uncategorized);
        assert_eq!(uncat_only.len(), 1);
        assert_eq!(uncat_only[0].merchant_label, "POS Purchase");

        // Filter by LowConfidence leaves only Noodle House
        let low_conf_only =
            filter_review_groups(groups.clone(), "", false, ReviewReasonFilter::LowConfidence);
        assert_eq!(low_conf_only.len(), 1);
        assert_eq!(low_conf_only[0].merchant_label, "Noodle House");

        // Search by raw description fragment
        let by_raw = filter_review_groups(groups, "849201", false, ReviewReasonFilter::All);
        assert_eq!(by_raw.len(), 1);
        assert_eq!(by_raw[0].merchant_label, "POS Purchase");
    }

    #[test]
    fn currency_conversion_disclosures_use_a_short_review_label() {
        let disclosure = "Dividing the Converted Canadian Dollar (CAD) Amount, Rounded to the Nearest Cent, by the Transaction Currency Amount.";
        let groups = group_review_transactions(vec![make_txn_view(
            42,
            "2026-12-23",
            None,
            Some(disclosure),
            disclosure,
            disclosure,
            -61264,
            None,
            CategorySource::Uncategorized,
            None,
        )]);

        assert_eq!(groups.len(), 1);
        assert_eq!(groups[0].merchant_label, "Foreign Currency Transaction");
        assert_eq!(
            review_description_label(disclosure, disclosure),
            "Foreign Currency Transaction"
        );
        assert_eq!(
            review_merchant_label(Some(disclosure), disclosure, disclosure),
            "Foreign Currency Transaction"
        );
    }

    #[test]
    fn review_screen_renders_headlessly_at_960px_and_1280px() {
        use crate::config::AppConfig;
        use crate::crypto::{KeySource, MasterKey};
        use crate::db::{Database, NewTransaction};
        use crate::models::AccountType;

        let tmp = tempfile::tempdir().unwrap();
        let cfg = AppConfig::from_data_dir(tmp.path().join("data"));
        cfg.ensure_dirs().unwrap();
        let key = MasterKey::generate();
        let db = Database::open(&cfg.db_path, Some(&key)).unwrap();

        let acct = db
            .upsert_account("RBC", AccountType::Chequing, "1234", Some("Main"), "CAD")
            .unwrap();
        let merch = db.upsert_merchant("Noodle House", None).unwrap();

        for idx in 0..3 {
            let tid = db
                .insert_transaction_dedup(&NewTransaction {
                    account_id: acct.id,
                    statement_id: None,
                    txn_date: NaiveDate::from_ymd_opt(2026, 2, 10 + idx as u32).unwrap(),
                    post_date: None,
                    amount_cents: -1895,
                    raw_description: format!(
                        "NOODLE HOUSE DOWNTOWN TORONTO ONTARIO CANADA VERY LONG BANK STATEMENT DESCRIPTION REF #{:06}",
                        idx
                    ),
                    clean_description: "Noodle House".to_string(),
                    merchant_id: Some(merch.id),
                    category_id: None,
                    category_source: CategorySource::Uncategorized,
                    confidence: 0.0,
                    transfer_group_id: None,
                    fingerprint: format!("rev-test-id-{}", idx),
                    reference: None,
                    fx_amount: None,
                    fx_currency: None,
                    source_page: None,
                    source_line: None,
                    merchant_city: None,
                    merchant_province: None,
                    merchant_country: None,
                })
                .unwrap()
                .unwrap();
            db.update_transaction_category(
                tid,
                None,
                CategorySource::Uncategorized,
                0.0,
                true,
                Some("Uncategorized"),
            )
            .unwrap();
        }

        let unid_tid = db
            .insert_transaction_dedup(&NewTransaction {
                account_id: acct.id,
                statement_id: None,
                txn_date: NaiveDate::from_ymd_opt(2026, 2, 15).unwrap(),
                post_date: None,
                amount_cents: -4500,
                raw_description: "POS PURCHASE 982341".to_string(),
                clean_description: "POS Purchase".to_string(),
                merchant_id: None,
                category_id: None,
                category_source: CategorySource::Uncategorized,
                confidence: 0.0,
                transfer_group_id: None,
                fingerprint: "rev-test-unid-0".to_string(),
                reference: None,
                fx_amount: None,
                fx_currency: None,
                source_page: None,
                source_line: None,
                merchant_city: None,
                merchant_province: None,
                merchant_country: None,
            })
            .unwrap()
            .unwrap();
        db.update_transaction_category(
            unid_tid,
            None,
            CategorySource::Uncategorized,
            0.0,
            true,
            Some("Uncategorized"),
        )
        .unwrap();

        let mut app = FinanceApp::new(db, cfg, key, KeySource::Ephemeral);
        let ctx = egui::Context::default();
        crate::ui::theme::apply_theme(&ctx, true);

        for width in [960.0_f32, 1280.0_f32] {
            let raw = egui::RawInput {
                screen_rect: Some(egui::Rect::from_min_size(
                    egui::Pos2::ZERO,
                    egui::Vec2::new(width, 720.0),
                )),
                ..Default::default()
            };
            let mut output = ctx.run_ui(raw, |ui| {
                egui::CentralPanel::default().show(ui, |ui| {
                    show(&mut app, ui);
                });
            });
            output.textures_delta.clear();
        }
    }
}
