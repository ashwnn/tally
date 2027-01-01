pub mod anomalies;
pub mod burn;
pub mod cashflow;
pub mod insights;
pub mod networth;
pub mod recurring;
pub mod spending;

pub use anomalies::{detect_anomalies, AnomalyItem, AnomalyKind};
pub use burn::{compute_burn, BurnReport, BurnWindow, MonthlyBurnPoint};
pub use cashflow::{compute_cash_flow, CashFlowSummary, MonthlyCashFlow};
pub use insights::{
    compute_budget_status, compute_insights, compute_month_pace, suggest_budgets, BudgetState,
    BudgetStatus, BudgetSuggestion, Insight, InsightDrill, InsightKind, MonthPace,
};
pub use networth::{
    compute_liquid_assets_cents, compute_net_worth, NetWorthPoint, NetWorthSummary,
};
pub use recurring::{detect_recurring, RecurringCharge, RecurringClass};
pub use spending::{
    compute_month_bridge, compute_spending_breakdown, CategoryRanking, MerchantRanking,
    MonthBridge, MonthBridgeItem, SpendingBreakdown,
};

pub(crate) fn is_likely_unlinked_transfer(raw_description: &str) -> bool {
    const MARKERS: &[&str] = &[
        "CREDIT CARD PAYMENT",
        "AMEX BILL PAYMENT",
        "MB-CREDIT CARD",
        "PAYMENT - THANK YOU",
        "PAYMENT RECEIVED",
        "PAYMENT THANK YOU",
        "ONLINE BANKING PAYMENT",
        "ONLINE TRANSFER",
        "INTERNAL TRANSFER",
        "MB-TRANSFER",
        "WWW TRANSFER",
        "FIND & SAVE",
        "AUTOPAY",
        "AUTOMATIC PAYMENT",
        "TFR-TO",
        "TFR-FR",
        "LOC PAY",
    ];
    let description = raw_description.to_ascii_uppercase();
    MARKERS.iter().any(|marker| description.contains(marker))
}
