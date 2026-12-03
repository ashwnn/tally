pub mod levers;
pub mod llm_advisor;
pub mod projection;

pub use levers::{compute_levers, LeverImpact, LeverKind};
pub use llm_advisor::{
    answer_freeform_question, build_advisor_brief, generate_recommendations,
    validate_numbers_against_brief, AdvisorBrief, BriefBurnAndCashFlow, BriefCategoryTrend,
    BriefGoalSummary, BriefRecurringItem, NumberValidationResult,
};
pub use projection::{
    project_goal, required_monthly_pmt, simulate_months_to_goal, GoalProjection, ProjectionPoint,
    SensitivityBand,
};
