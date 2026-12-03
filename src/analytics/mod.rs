pub mod anomalies;
pub mod burn;
pub mod cashflow;
pub mod networth;
pub mod recurring;
pub mod spending;

pub use anomalies::{detect_anomalies, AnomalyItem, AnomalyKind};
pub use burn::{compute_burn, BurnReport, BurnWindow, MonthlyBurnPoint};
pub use cashflow::{compute_cash_flow, CashFlowSummary, MonthlyCashFlow};
pub use networth::{compute_liquid_assets_cents, compute_net_worth, NetWorthPoint, NetWorthSummary};
pub use recurring::{detect_recurring, RecurringCharge};
pub use spending::{
    compute_month_bridge, compute_spending_breakdown, CategoryRanking, MerchantRanking,
    MonthBridge, MonthBridgeItem, SpendingBreakdown,
};
