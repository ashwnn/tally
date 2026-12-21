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
