use crate::advisor::levers::{compute_levers, LeverImpact, LeverKind};
use crate::advisor::projection::project_goal;
use crate::analytics::anomalies::{detect_anomalies, AnomalyItem};
use crate::analytics::burn::{compute_burn, BurnReport, BurnWindow};
use crate::analytics::cashflow::{compute_cash_flow, CashFlowSummary};
use crate::analytics::networth::{compute_net_worth, NetWorthSummary};
use crate::analytics::recurring::{detect_recurring, RecurringCharge};
use crate::analytics::spending::{
    compute_month_bridge, compute_spending_breakdown, MonthBridge, SpendingBreakdown,
};
use crate::categorize::local_runtime::LlamaOpenAiClient;
use crate::categorize::ollama::OllamaClient;
use crate::config::{AiBackendMode, AppConfig};
use crate::crypto::sha256_hex;
use crate::db::Database;
use crate::error::Result;
use crate::models::{format_cents, format_cents_signed, CategoryKind, Goal, Recommendation};
use chrono::{NaiveDate, Utc};
use once_cell::sync::Lazy;
use regex::Regex;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::HashSet;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BriefGoalSummary {
    pub name: String,
    pub target_cents: i64,
    pub target_dollars: f64,
    pub target_date: String,
    pub months_to_target: u32,
    pub current_net_worth_cents: i64,
    pub current_net_worth_dollars: f64,
    pub current_monthly_savings_cents: i64,
    pub current_monthly_savings_dollars: f64,
    pub required_monthly_pmt_cents: i64,
    pub required_monthly_pmt_dollars: f64,
    pub monthly_gap_cents: i64,
    pub monthly_gap_dollars: f64,
    pub on_track: bool,
    pub projected_goal_date: Option<String>,
    pub months_at_current_pace: Option<u32>,
    pub expected_annual_return_pct: f64,
    pub inflation_rate_pct: f64,
    pub use_real_return: bool,
    pub conservative_return_pct: f64,
    pub conservative_months_to_goal: Option<u32>,
    pub optimistic_return_pct: f64,
    pub optimistic_months_to_goal: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BriefBurnAndCashFlow {
    pub window_months: usize,
    pub gross_monthly_burn_cents: i64,
    pub essential_monthly_burn_cents: i64,
    pub trimmed_median_monthly_burn_cents: i64,
    pub trimmed_mean_monthly_burn_cents: i64,
    pub yoy_burn_change_pct: Option<f64>,
    pub trailing_12m_income_cents: i64,
    pub trailing_12m_spending_cents: i64,
    pub trailing_12m_saved_cents: i64,
    pub trailing_12m_avg_monthly_savings_cents: i64,
    pub trailing_12m_savings_rate_pct: Option<f64>,
    pub liquid_assets_cents: i64,
    pub runway_months: Option<f64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BriefCategoryTrend {
    pub category_name: String,
    pub kind: CategoryKind,
    pub spend_cents: i64,
    pub prev_window_spend_cents: i64,
    pub delta_cents: i64,
    pub delta_pct: Option<f64>,
    pub share_pct: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BriefRecurringItem {
    pub merchant_name: String,
    pub category_name: String,
    pub avg_amount_cents: i64,
    pub cadence_label: String,
    pub estimated_annual_cents: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AdvisorBrief {
    pub as_of: String,
    pub goal: BriefGoalSummary,
    pub cash_flow: BriefBurnAndCashFlow,
    pub top_categories: Vec<BriefCategoryTrend>,
    pub recurring_charges: Vec<BriefRecurringItem>,
    pub levers: Vec<LeverImpact>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct NumberValidationResult {
    pub valid: bool,
    pub grounded_numbers: Vec<String>,
    pub ungrounded_numbers: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
struct FactsBundle {
    burn: BurnReport,
    cash_flow: CashFlowSummary,
    net_worth: NetWorthSummary,
    latest_spending: Option<SpendingBreakdown>,
    month_bridge: Option<MonthBridge>,
    recurring: Vec<RecurringCharge>,
    anomalies: Vec<AnomalyItem>,
}

const ADVISOR_DISCLAIMER: &str = "Disclaimer: This is a planning aid based solely on your local ledger, not licensed financial advice. Registered account room (TFSA/RRSP/FHSA) and tax effects are user-entered and not automatically modeled.";

static ISO_DATE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\b(?:19|20)\d{2}-(?:0[1-9]|1[0-2])(?:-(?:0[1-9]|[12]\d|3[01]))?\b").unwrap());
static ORDINAL_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?i)\b\d+(?:st|nd|rd|th)\b").unwrap());
static LIST_BULLET_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^(?:\s*#+\s*)?\s*\d+[.)]\s+").unwrap());
static CURRENCY_OR_PCT_IN_STR_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"[+-]?\$[+-]?[0-9]+(?:,[0-9]{3})*(?:\.[0-9]+)?|[+-]?[0-9]+(?:,[0-9]{3})*(?:\.[0-9]+)?%").unwrap()
});
static NUMERIC_TOKEN_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"[+-]?\$[+-]?[0-9]+(?:,[0-9]{3})*(?:\.[0-9]+)?|[+-]?[0-9]+(?:,[0-9]{3})*(?:\.[0-9]+)?%?").unwrap()
});

/// Loopback-only chat backend for advisor phrasing, honoring the configured AI backend mode.
enum AdvisorLlm {
    LlamaCpp(LlamaOpenAiClient),
    Ollama(OllamaClient, String),
}

impl AdvisorLlm {
    fn connect(config: &AppConfig) -> Option<Self> {
        let llama = || {
            LlamaOpenAiClient::from_config(config)
                .ok()
                .filter(|c| c.health_check().is_ok())
                .map(AdvisorLlm::LlamaCpp)
        };
        let ollama = || {
            OllamaClient::new(config)
                .ok()
                .map(|c| AdvisorLlm::Ollama(c, config.ollama_model.clone()))
        };
        match config.ai_backend {
            AiBackendMode::InAppMicroModel => None,
            AiBackendMode::Ollama => ollama(),
            AiBackendMode::ManagedLlamaCpp => llama(),
            AiBackendMode::Auto => llama().or_else(ollama),
        }
    }

    fn model(&self) -> String {
        match self {
            AdvisorLlm::LlamaCpp(c) => c.model_name().to_string(),
            AdvisorLlm::Ollama(_, model) => model.clone(),
        }
    }

    fn chat_plain(&self, system_prompt: &str, user_payload: &str) -> Result<String> {
        match self {
            AdvisorLlm::LlamaCpp(c) => c.chat_plain(system_prompt, user_payload),
            AdvisorLlm::Ollama(c, _) => c.chat_plain(system_prompt, user_payload),
        }
    }
}

/// Build the complete deterministic JSON brief fed to either the local LLM or the deterministic formatter.
pub fn build_advisor_brief(
    db: &Database,
    config: &AppConfig,
    goal: &Goal,
    as_of: NaiveDate,
) -> Result<AdvisorBrief> {
    let burn = compute_burn(
        db,
        &BurnWindow {
            months: 12,
            excluded_category_ids: Vec::new(),
            outlier_threshold_cents: config.outlier_threshold_cents,
        },
    )?;
    let cash_flow = compute_cash_flow(db, burn.essential_monthly_cents)?;
    let net_worth = compute_net_worth(db)?;
    let proj = project_goal(
        goal,
        net_worth.current_net_worth_cents,
        cash_flow.trailing_12m_avg_monthly_savings_cents,
        as_of,
    );
    let levers = compute_levers(
        db,
        goal,
        net_worth.current_net_worth_cents,
        cash_flow.trailing_12m_avg_monthly_savings_cents,
        as_of,
    )?;

    let (start_window, end_window) = latest_30d_or_month_bounds(&cash_flow, as_of);
    let spending = compute_spending_breakdown(db, start_window, end_window)?;
    let top_categories = spending
        .categories
        .into_iter()
        .take(8)
        .map(|c| BriefCategoryTrend {
            category_name: c.category_name,
            kind: c.kind,
            spend_cents: c.spend_cents,
            prev_window_spend_cents: c.prev_window_spend_cents,
            delta_cents: c.delta_cents,
            delta_pct: c.delta_pct,
            share_pct: c.share_pct,
        })
        .collect();

    let recurring_charges = detect_recurring(db)?
        .into_iter()
        .take(10)
        .map(|r| BriefRecurringItem {
            merchant_name: r.merchant_name,
            category_name: r.category_name,
            avg_amount_cents: r.avg_amount_cents,
            cadence_label: r.cadence_label,
            estimated_annual_cents: r.estimated_annual_cents,
        })
        .collect();

    Ok(AdvisorBrief {
        as_of: as_of.format("%Y-%m-%d").to_string(),
        goal: BriefGoalSummary {
            name: goal.name.clone(),
            target_cents: goal.target_cents,
            target_dollars: goal.target_cents as f64 / 100.0,
            target_date: goal.target_date.format("%Y-%m-%d").to_string(),
            months_to_target: proj.months_to_target,
            current_net_worth_cents: proj.current_net_worth_cents,
            current_net_worth_dollars: proj.current_net_worth_cents as f64 / 100.0,
            current_monthly_savings_cents: proj.current_monthly_savings_cents,
            current_monthly_savings_dollars: proj.current_monthly_savings_cents as f64 / 100.0,
            required_monthly_pmt_cents: proj.required_monthly_pmt_cents,
            required_monthly_pmt_dollars: proj.required_monthly_pmt_cents as f64 / 100.0,
            monthly_gap_cents: proj.monthly_gap_cents,
            monthly_gap_dollars: proj.monthly_gap_cents as f64 / 100.0,
            on_track: proj.on_track,
            projected_goal_date: proj
                .projected_goal_date
                .map(|d| d.format("%Y-%m-%d").to_string()),
            months_at_current_pace: proj.months_at_current_pace,
            expected_annual_return_pct: proj.effective_annual_return * 100.0,
            inflation_rate_pct: goal.assumptions.inflation_rate * 100.0,
            use_real_return: goal.assumptions.use_real_return,
            conservative_return_pct: proj.sensitivity.conservative_rate * 100.0,
            conservative_months_to_goal: proj.sensitivity.conservative_months_to_goal,
            optimistic_return_pct: proj.sensitivity.optimistic_rate * 100.0,
            optimistic_months_to_goal: proj.sensitivity.optimistic_months_to_goal,
        },
        cash_flow: BriefBurnAndCashFlow {
            window_months: burn.window_months,
            gross_monthly_burn_cents: burn.gross_monthly_cents,
            essential_monthly_burn_cents: burn.essential_monthly_cents,
            trimmed_median_monthly_burn_cents: burn.trimmed_median_monthly_cents,
            trimmed_mean_monthly_burn_cents: burn.trimmed_mean_monthly_cents,
            yoy_burn_change_pct: burn.yoy_change_pct,
            trailing_12m_income_cents: cash_flow.trailing_12m_income_cents,
            trailing_12m_spending_cents: cash_flow.trailing_12m_spending_cents,
            trailing_12m_saved_cents: cash_flow.trailing_12m_saved_cents,
            trailing_12m_avg_monthly_savings_cents: cash_flow
                .trailing_12m_avg_monthly_savings_cents,
            trailing_12m_savings_rate_pct: cash_flow.trailing_12m_savings_rate_pct,
            liquid_assets_cents: cash_flow.liquid_assets_cents,
            runway_months: cash_flow.runway_months,
        },
        top_categories,
        recurring_charges,
        levers,
    })
}

/// Validate that every numeric claim in `text` is grounded in `brief_json`.
/// Ignores leading list bullets (`1.`, `2.`), ordinals (`1st`, `2nd`), and numbers embedded in model/word identifiers.
pub fn validate_numbers_against_brief(text: &str, brief_json: &str) -> NumberValidationResult {
    let (grounded_floats, grounded_dates) = extract_grounded_set(brief_json);

    let mut grounded_numbers = Vec::new();
    let mut ungrounded_numbers = Vec::new();

    for raw_line in text.lines() {
        // Strip leading list bullet such as "1. " or "2) "
        let line = LIST_BULLET_RE.replace(raw_line, "");
        // Mask ordinals (e.g. "1st", "2nd") with spaces so their indices aren't affected
        let line_no_ord = ORDINAL_RE.replace_all(&line, |caps: &regex::Captures| {
            " ".repeat(caps[0].len())
        });

        let mut masked_spans: Vec<(usize, usize)> = Vec::new();
        for m in ISO_DATE_RE.find_iter(&line_no_ord) {
            let date_str = m.as_str();
            let year_val: Option<f64> = date_str[..4].parse().ok();
            let date_ok = grounded_dates.contains(date_str)
                || year_val
                    .map(|y| is_float_grounded(y, &grounded_floats))
                    .unwrap_or(false);
            if date_ok {
                grounded_numbers.push(date_str.to_string());
            } else {
                ungrounded_numbers.push(date_str.to_string());
            }
            masked_spans.push((m.start(), m.end()));
        }

        let bytes = line_no_ord.as_bytes();
        for m in NUMERIC_TOKEN_RE.find_iter(&line_no_ord) {
            let start = m.start();
            let end = m.end();
            if masked_spans
                .iter()
                .any(|&(s, e)| start >= s && end <= e)
            {
                continue;
            }

            let tok = m.as_str();

            // Ignore tokens embedded inside alphanumeric identifiers like "qwen2.5:7b" or "LFM01".
            if start > 0 {
                let prev = bytes[start - 1];
                if prev.is_ascii_alphanumeric() {
                    continue;
                }
                // If token begins with '-' right after a digit (e.g. "3-5" range), skip '-' sign interpretation
                // by ensuring range expressions still inspect the positive number cleanly.
            }
            // Currency amounts stay checked even with a magnitude suffix ("$250k", "$1.2M").
            let mut scale = 1.0;
            if end < bytes.len() && bytes[end].is_ascii_alphanumeric() {
                if !tok.contains('$') {
                    continue;
                }
                let suffix_ends = bytes
                    .get(end + 1)
                    .map_or(true, |b| !b.is_ascii_alphanumeric());
                scale = match bytes[end].to_ascii_lowercase() {
                    b'k' if suffix_ends => 1e3,
                    b'm' if suffix_ends => 1e6,
                    _ => 1.0,
                };
            }

            // Handle range dash mistake: if token starts with '-' and previous char was digit/space?
            // Wait: if someone writes "3-5 months", NUMERIC_TOKEN_RE matches "3" then "-5".
            // If previous byte of "-5" is a digit, strip leading '-' so "5" is checked positively (same abs anyway).
            let Some(val) = parse_token_magnitude(tok) else {
                continue;
            };
            let shown = if scale > 1.0 { &line_no_ord[start..=end] } else { tok };

            if is_float_grounded(val * scale, &grounded_floats) {
                grounded_numbers.push(shown.to_string());
            } else {
                ungrounded_numbers.push(shown.to_string());
            }
        }
    }

    NumberValidationResult {
        valid: ungrounded_numbers.is_empty(),
        grounded_numbers,
        ungrounded_numbers,
    }
}

fn parse_token_magnitude(tok: &str) -> Option<f64> {
    let cleaned = tok
        .trim()
        .replace(['$', ',', '%', '+'], "");
    cleaned.parse::<f64>().ok().map(|v| v.abs())
}

fn is_float_grounded(val: f64, grounded: &[f64]) -> bool {
    grounded.iter().any(|&g| (g - val).abs() <= 0.011)
}

fn push_grounded_variants(out: &mut Vec<f64>, val: f64) {
    if !val.is_finite() {
        return;
    }
    let a = val.abs();
    out.push(a);
    out.push(a.round());
    out.push(a.trunc());
    out.push((a * 10.0).round() / 10.0);
    out.push((a * 100.0).round() / 100.0);
}

fn extract_grounded_set(brief_json: &str) -> (Vec<f64>, HashSet<String>) {
    let mut floats = Vec::new();
    let mut dates = HashSet::new();

    if let Ok(val) = serde_json::from_str::<Value>(brief_json) {
        collect_json_values("", &val, &mut floats, &mut dates);
    } else {
        for m in ISO_DATE_RE.find_iter(brief_json) {
            dates.insert(m.as_str().to_string());
            if let Ok(y) = m.as_str()[..4].parse::<f64>() {
                push_grounded_variants(&mut floats, y);
            }
        }
        for m in NUMERIC_TOKEN_RE.find_iter(brief_json) {
            if let Some(v) = parse_token_magnitude(m.as_str()) {
                push_grounded_variants(&mut floats, v);
            }
        }
    }

    floats.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    floats.dedup_by(|a, b| (*a - *b).abs() < 1e-6);
    (floats, dates)
}

fn collect_json_values(
    key: &str,
    val: &Value,
    floats: &mut Vec<f64>,
    dates: &mut HashSet<String>,
) {
    let is_id_key = key == "id" || key.ends_with("_id") || key.ends_with("_ids");
    match val {
        Value::Number(n) => {
            if is_id_key {
                return;
            }
            if let Some(v) = n.as_f64() {
                push_grounded_variants(floats, v);
                if key.ends_with("_cents") || key == "cents" {
                    push_grounded_variants(floats, v / 100.0);
                }
                if (key.contains("rate")
                    || key.contains("return")
                    || key.contains("inflation")
                    || key.contains("growth"))
                    && !key.ends_with("_pct")
                    && v.abs() <= 1.5
                {
                    push_grounded_variants(floats, v * 100.0);
                }
            }
        }
        Value::String(s) => {
            if is_id_key {
                return;
            }
            for m in ISO_DATE_RE.find_iter(s) {
                dates.insert(m.as_str().to_string());
                if let Ok(y) = m.as_str()[..4].parse::<f64>() {
                    push_grounded_variants(floats, y);
                }
            }
            if key == "title" || key == "detail" {
                for m in NUMERIC_TOKEN_RE.find_iter(s) {
                    if let Some(v) = parse_token_magnitude(m.as_str()) {
                        push_grounded_variants(floats, v);
                    }
                }
            } else {
                for m in CURRENCY_OR_PCT_IN_STR_RE.find_iter(s) {
                    if let Some(v) = parse_token_magnitude(m.as_str()) {
                        push_grounded_variants(floats, v);
                    }
                }
            }
        }
        Value::Array(arr) => {
            for item in arr {
                collect_json_values(key, item, floats, dates);
            }
        }
        Value::Object(map) => {
            for (k, v) in map {
                collect_json_values(k, v, floats, dates);
            }
        }
        Value::Null | Value::Bool(_) => {}
    }
}

/// Generate grounded goal recommendations (via Ollama when enabled and reachable, with
/// numeric hallucination checking + 1 retry + deterministic fallback), and persist to `recommendations`.
pub fn generate_recommendations(
    db: &Database,
    config: &AppConfig,
    goal: &Goal,
    as_of: NaiveDate,
    use_ollama: bool,
) -> Result<Recommendation> {
    let brief = build_advisor_brief(db, config, goal, as_of)?;
    let brief_json = serde_json::to_string_pretty(&brief)?;

    let system_prompt = "You are a strict, grounded personal finance planning assistant. \
        Provide 3 to 5 ranked, plain-language recommendations to help the user reach their net worth goal. \
        RULES: \
        1) Cite ONLY exact numbers (dollars, percentages, months, dates) present in the provided JSON brief. Do NOT invent, estimate, or recalculate new numbers. \
        2) For each recommendation, name the exact lever, the monthly dollar change, and the months saved. \
        3) End with a brief disclaimer that this is a planning aid (not financial advice; TFSA/RRSP/FHSA contribution room and tax effects are user-entered).";

    let prompt_hash = sha256_hex(format!("{}\n{}", system_prompt, brief_json).as_bytes());
    let deterministic_text = format_deterministic_recommendations(&brief);

    let (final_text, model_used, status) = if use_ollama {
        match AdvisorLlm::connect(config) {
            Some(client) => {
                let model = client.model();
                let user_payload = format!(
                    "Goal & Ledger JSON Brief:\n{}\n\nProduce 3-5 ranked plain-language recommendations citing ONLY numbers from this JSON.",
                    brief_json
                );
                match client.chat_plain(system_prompt, &user_payload) {
                    Ok(reply) => {
                        let check = validate_numbers_against_brief(&reply, &brief_json);
                        if check.valid && !reply.trim().is_empty() {
                            (reply, model, "verified".to_string())
                        } else {
                            let retry_payload = format!(
                                "{}\n\nIMPORTANT CORRECTION: Your previous draft used numbers not present in the JSON brief ({}). Rewrite using ONLY exact numbers from the JSON brief.",
                                user_payload,
                                check.ungrounded_numbers.join(", ")
                            );
                            match client.chat_plain(system_prompt, &retry_payload) {
                                Ok(reply2)
                                    if validate_numbers_against_brief(&reply2, &brief_json).valid
                                        && !reply2.trim().is_empty() =>
                                {
                                    (reply2, model, "verified".to_string())
                                }
                                _ => (
                                    deterministic_text,
                                    model,
                                    "grounded_fallback".to_string(),
                                ),
                            }
                        }
                    }
                    Err(_) => (
                        deterministic_text,
                        "deterministic".to_string(),
                        "deterministic".to_string(),
                    ),
                }
            }
            None => (
                deterministic_text,
                "deterministic".to_string(),
                "deterministic".to_string(),
            ),
        }
    } else {
        (
            deterministic_text,
            "deterministic".to_string(),
            "deterministic".to_string(),
        )
    };

    let saved_id = db.save_recommendation(
        Some(goal.id),
        &model_used,
        &prompt_hash,
        &final_text,
        &brief_json,
        &status,
    )?;

    if let Some(found) = db
        .list_recommendations(Some(goal.id))?
        .into_iter()
        .find(|r| r.id == saved_id)
    {
        return Ok(found);
    }

    Ok(Recommendation {
        id: saved_id,
        goal_id: Some(goal.id),
        created_at: Utc::now(),
        model: model_used,
        prompt_hash,
        text: final_text,
        inputs_json: brief_json,
        status,
    })
}

fn format_deterministic_recommendations(brief: &AdvisorBrief) -> String {
    let g = &brief.goal;
    let cf = &brief.cash_flow;

    let mut lines = Vec::new();
    lines.push(format!(
        "Goal Plan for {} (Target: {} by {})",
        g.name,
        format_cents(g.target_cents),
        g.target_date
    ));

    let pace_text = match g.months_at_current_pace {
        Some(m) => format!(
            "{} months ({})",
            m,
            g.projected_goal_date.as_deref().unwrap_or(&g.target_date)
        ),
        None => "not reached within horizon at current pace".to_string(),
    };

    let rate_text = cf
        .trailing_12m_savings_rate_pct
        .map(|r| format!("{:.1}%", r))
        .unwrap_or_else(|| "N/A".to_string());
    let runway_text = cf
        .runway_months
        .map(|r| format!("{:.1} months", r))
        .unwrap_or_else(|| "N/A".to_string());

    lines.push(format!(
        "Current Net Worth: {} | Monthly Savings: {} | Required Monthly Savings: {} | Monthly Gap: {} | Pace: {} | Savings Rate: {} | Emergency Runway: {}",
        format_cents(g.current_net_worth_cents),
        format_cents(g.current_monthly_savings_cents),
        format_cents(g.required_monthly_pmt_cents),
        format_cents(g.monthly_gap_cents),
        pace_text,
        rate_text,
        runway_text
    ));
    lines.push(String::new());
    lines.push("Top Ranked Levers:".to_string());

    let selected = select_diverse_top_levers(&brief.levers, 5);
    if selected.is_empty() {
        lines.push("1. Add more transaction history or increase monthly contributions to compute actionable levers.".to_string());
    } else {
        for (idx, lever) in selected.iter().enumerate() {
            lines.push(format!(
                "{}. {} — +{}/month ({}/year), saving {} months.",
                idx + 1,
                lever.title,
                format_cents(lever.monthly_savings_delta_cents),
                format_cents(lever.annual_impact_cents),
                lever.months_saved
            ));
        }
    }

    if let Some(sens) = brief
        .levers
        .iter()
        .find(|l| l.kind == LeverKind::ReturnSensitivity && l.title.contains("+1.5%"))
    {
        lines.push(String::new());
        lines.push(format!(
            "Sensitivity Check (Not a Promise): At {:.1}% conservative return vs {:.1}% base vs {:.1}% optimistic return, +1.5% return shifts the timeline by {} months.",
            g.conservative_return_pct,
            g.expected_annual_return_pct,
            g.optimistic_return_pct,
            sens.months_saved
        ));
    }

    lines.push(String::new());
    lines.push(ADVISOR_DISCLAIMER.to_string());
    lines.join("\n")
}

fn select_diverse_top_levers<'a>(levers: &'a [LeverImpact], max_items: usize) -> Vec<&'a LeverImpact> {
    let mut picked = Vec::new();
    let mut seen_category_prefixes = HashSet::new();

    for lever in levers {
        if lever.kind == LeverKind::ReturnSensitivity || lever.monthly_savings_delta_cents <= 0 {
            continue;
        }
        // Avoid repeating the same category across both 6m-low and 10%/25%/50% cuts in the top list.
        let group_key = if let Some(rest) = lever.id.strip_prefix("cat_low_") {
            format!("cat_{}", rest)
        } else if let Some(rest) = lever.id.strip_prefix("cat_pct_") {
            rest.split('_')
                .nth(1)
                .map(|cid| format!("cat_{}", cid))
                .unwrap_or_else(|| lever.id.clone())
        } else {
            lever.id.clone()
        };

        if seen_category_prefixes.contains(&group_key) {
            continue;
        }
        seen_category_prefixes.insert(group_key);
        picked.push(lever);
        if picked.len() >= max_items {
            break;
        }
    }

    picked
}

/// Answer a free-form financial question using a fixed bundle of deterministic ledger queries.
/// If `use_ollama` is true and Ollama is reachable, validates all numbers in Ollama's reply against
/// the facts bundle and falls back to a clean deterministic summary if needed.
pub fn answer_freeform_question(
    db: &Database,
    config: &AppConfig,
    question: &str,
    use_ollama: bool,
) -> Result<String> {
    let burn = compute_burn(
        db,
        &BurnWindow {
            months: 12,
            excluded_category_ids: Vec::new(),
            outlier_threshold_cents: config.outlier_threshold_cents,
        },
    )?;
    let cash_flow = compute_cash_flow(db, burn.essential_monthly_cents)?;
    let net_worth = compute_net_worth(db)?;
    let recurring = detect_recurring(db)?;
    let anomalies = detect_anomalies(db, 20_000)?;

    let latest_spending = if let Some(last_m) = cash_flow.monthly.last() {
        if let Some((start, end)) = month_date_bounds(&last_m.month) {
            Some(compute_spending_breakdown(db, start, end)?)
        } else {
            None
        }
    } else {
        None
    };

    let month_bridge = resolve_question_bridge(db, question, &cash_flow)?;

    let bundle = FactsBundle {
        burn,
        cash_flow,
        net_worth,
        latest_spending,
        month_bridge,
        recurring,
        anomalies,
    };
    let bundle_json = serde_json::to_string_pretty(&bundle)?;
    let deterministic = format_deterministic_qa_answer(question, &bundle);

    if !use_ollama {
        return Ok(deterministic);
    }

    let system_prompt = "You are a local personal finance analyst. Answer the user's question directly and concisely \
        using ONLY the exact numbers in the provided JSON facts bundle. Do NOT invent or extrapolate any figures.";
    let user_payload = format!(
        "Question: {}\n\nFacts Bundle JSON:\n{}",
        question, bundle_json
    );

    let Some(client) = AdvisorLlm::connect(config) else {
        return Ok(deterministic);
    };

    match client.chat_plain(system_prompt, &user_payload) {
        Ok(reply) => {
            let check = validate_numbers_against_brief(&reply, &bundle_json);
            if check.valid && !reply.trim().is_empty() {
                Ok(reply)
            } else {
                let retry_payload = format!(
                    "{}\n\nYour previous reply included ungrounded numbers ({}). Rewrite using ONLY numbers present in the JSON facts bundle.",
                    user_payload,
                    check.ungrounded_numbers.join(", ")
                );
                match client.chat_plain(system_prompt, &retry_payload) {
                    Ok(reply2)
                        if validate_numbers_against_brief(&reply2, &bundle_json).valid
                            && !reply2.trim().is_empty() =>
                    {
                        Ok(reply2)
                    }
                    _ => Ok(deterministic),
                }
            }
        }
        Err(_) => Ok(deterministic),
    }
}

fn format_deterministic_qa_answer(question: &str, bundle: &FactsBundle) -> String {
    let q = question.to_lowercase();
    let mut parts = Vec::new();

    let wants_bridge = q.contains("why")
        || q.contains("more")
        || q.contains("higher")
        || q.contains("bridge")
        || q.contains("compare")
        || extract_mentioned_month_num(&q).is_some();
    let wants_burn = q.contains("burn") || q.contains("spend") || q.contains("essential");
    let wants_cashflow = q.contains("save")
        || q.contains("saving")
        || q.contains("cash flow")
        || q.contains("income")
        || q.contains("runway");
    let wants_nw = q.contains("net worth")
        || q.contains("asset")
        || q.contains("liabilit")
        || q.contains("debt");
    let wants_recurring =
        q.contains("recurring") || q.contains("subscription") || q.contains("bill");
    let wants_anomalies =
        q.contains("anomal") || q.contains("spike") || q.contains("duplicate") || q.contains("unusual");

    let any_specific = wants_bridge
        || wants_burn
        || wants_cashflow
        || wants_nw
        || wants_recurring
        || wants_anomalies;

    if wants_bridge || !any_specific {
        if let Some(ref br) = bundle.month_bridge {
            let drivers: Vec<String> = br
                .items
                .iter()
                .take(4)
                .map(|i| {
                    format!(
                        "{}: {} ({} -> {})",
                        i.category_name,
                        format_cents_signed(i.delta_cents),
                        format_cents(i.prev_cents),
                        format_cents(i.curr_cents)
                    )
                })
                .collect();
            parts.push(format!(
                "Month-over-Month Bridge ({} -> {}): total {} ({} -> {}). Top drivers: {}",
                br.prev_month,
                br.curr_month,
                format_cents_signed(br.total_delta_cents),
                format_cents(br.prev_total_cents),
                format_cents(br.curr_total_cents),
                if drivers.is_empty() {
                    "none".to_string()
                } else {
                    drivers.join("; ")
                }
            ));
        }
    }

    if wants_burn || !any_specific {
        let yoy = bundle
            .burn
            .yoy_burn_change_pct()
            .unwrap_or_else(|| "N/A".to_string());
        parts.push(format!(
            "Monthly Burn ({}-month window): Gross {}, Essential {}, Trimmed Median {}, Trimmed Mean {}, YoY {}.",
            bundle.burn.window_months,
            format_cents(bundle.burn.gross_monthly_cents),
            format_cents(bundle.burn.essential_monthly_cents),
            format_cents(bundle.burn.trimmed_median_monthly_cents),
            format_cents(bundle.burn.trimmed_mean_monthly_cents),
            yoy
        ));
    }

    if wants_cashflow || !any_specific {
        let cf = &bundle.cash_flow;
        let sr = cf
            .trailing_12m_savings_rate_pct
            .map(|v| format!("{:.1}%", v))
            .unwrap_or_else(|| "N/A".to_string());
        let runway = cf
            .runway_months
            .map(|v| format!("{:.1} months", v))
            .unwrap_or_else(|| "N/A".to_string());
        parts.push(format!(
            "Trailing 12M Cash Flow: Income {}, Spending {}, Saved {} ({}/mo avg, {} savings rate). Liquid assets {} ({} runway).",
            format_cents(cf.trailing_12m_income_cents),
            format_cents(cf.trailing_12m_spending_cents),
            format_cents(cf.trailing_12m_saved_cents),
            format_cents(cf.trailing_12m_avg_monthly_savings_cents),
            sr,
            format_cents(cf.liquid_assets_cents),
            runway
        ));
    }

    if wants_nw || !any_specific {
        let nw = &bundle.net_worth;
        parts.push(format!(
            "Net Worth: {} (Assets {}, Liabilities {}, Liquid Cash {}).",
            format_cents(nw.current_net_worth_cents),
            format_cents(nw.current_assets_cents),
            format_cents(nw.current_liabilities_cents),
            format_cents(nw.liquid_assets_cents)
        ));
    }

    if wants_recurring {
        if bundle.recurring.is_empty() {
            parts.push("Recurring Charges: None detected yet.".to_string());
        } else {
            let top: Vec<String> = bundle
                .recurring
                .iter()
                .take(5)
                .map(|r| {
                    format!(
                        "{} ({} {}, {}/yr)",
                        r.merchant_name,
                        r.cadence_label,
                        format_cents(r.avg_amount_cents),
                        format_cents(r.estimated_annual_cents)
                    )
                })
                .collect();
            parts.push(format!("Recurring Charges: {}", top.join("; ")));
        }
    }

    if wants_anomalies {
        if bundle.anomalies.is_empty() {
            parts.push("Anomalies: None detected.".to_string());
        } else {
            let top: Vec<String> = bundle
                .anomalies
                .iter()
                .take(5)
                .map(|a| format!("{} ({}): {}", a.txn_date, a.merchant_name, a.explanation))
                .collect();
            parts.push(format!("Detected Anomalies: {}", top.join("; ")));
        }
    }

    if parts.is_empty() {
        "No ledger data available yet. Import statements to run analytics.".to_string()
    } else {
        parts.join("\n")
    }
}

trait BurnYoyFmt {
    fn yoy_burn_change_pct(&self) -> Option<String>;
}

impl BurnYoyFmt for BurnReport {
    fn yoy_burn_change_pct(&self) -> Option<String> {
        self.yoy_change_pct.map(|v| format!("{:+.1}%", v))
    }
}

fn resolve_question_bridge(
    db: &Database,
    question: &str,
    cash_flow: &CashFlowSummary,
) -> Result<Option<MonthBridge>> {
    if cash_flow.monthly.len() < 2 {
        return Ok(None);
    }

    let q_lower = question.to_lowercase();
    if let Some(m_num) = extract_mentioned_month_num(&q_lower) {
        let suffix = format!("-{:02}", m_num);
        // An explicit `YYYY-MM` pins the year; a bare month name means its latest occurrence.
        let explicit_ym = ISO_DATE_RE.find(&q_lower).map(|m| &m.as_str()[..7]);
        if let Some(idx) = cash_flow.monthly.iter().rposition(|m| match explicit_ym {
            Some(ym) => m.month == ym,
            None => m.month.ends_with(&suffix),
        }) {
            if idx > 0 {
                return Ok(Some(compute_month_bridge(
                    db,
                    &cash_flow.monthly[idx - 1].month,
                    &cash_flow.monthly[idx].month,
                )?));
            }
        }
    }

    let n = cash_flow.monthly.len();
    Ok(Some(compute_month_bridge(
        db,
        &cash_flow.monthly[n - 2].month,
        &cash_flow.monthly[n - 1].month,
    )?))
}

fn extract_mentioned_month_num(q_lower: &str) -> Option<u32> {
    if let Some(m) = ISO_DATE_RE.find(q_lower) {
        if m.as_str().len() >= 7 {
            if let Ok(month) = m.as_str()[5..7].parse::<u32>() {
                return Some(month);
            }
        }
    }
    const MONTHS: &[(&str, &str, u32)] = &[
        ("january", "jan", 1),
        ("february", "feb", 2),
        ("march", "mar", 3),
        ("april", "apr", 4),
        ("may", "may", 5),
        ("june", "jun", 6),
        ("july", "jul", 7),
        ("august", "aug", 8),
        ("september", "sep", 9),
        ("october", "oct", 10),
        ("november", "nov", 11),
        ("december", "dec", 12),
    ];
    for &(full, short, num) in MONTHS {
        if q_lower.split(|c: char| !c.is_ascii_alphabetic()).any(|w| w == full || w == short) {
            return Some(num);
        }
    }
    None
}

fn latest_30d_or_month_bounds(cash_flow: &CashFlowSummary, as_of: NaiveDate) -> (NaiveDate, NaiveDate) {
    if let Some(last) = cash_flow.monthly.last() {
        if let Some(bounds) = month_date_bounds(&last.month) {
            return bounds;
        }
    }
    (as_of - chrono::Duration::days(29), as_of)
}

fn month_date_bounds(ym: &str) -> Option<(NaiveDate, NaiveDate)> {
    let mut parts = ym.split('-');
    let year: i32 = parts.next()?.parse().ok()?;
    let month: u32 = parts.next()?.parse().ok()?;
    let start = NaiveDate::from_ymd_opt(year, month, 1)?;
    let next_month_start = if month == 12 {
        NaiveDate::from_ymd_opt(year + 1, 1, 1)?
    } else {
        NaiveDate::from_ymd_opt(year, month + 1, 1)?
    };
    let end = next_month_start - chrono::Duration::days(1);
    Some((start, end))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::NewTransaction;
    use crate::models::{AccountType, CategorySource, GoalAssumptions};

    #[test]
    fn number_validator_allows_grounded_and_rounded_and_catches_hallucinations() {
        let brief = serde_json::json!({
            "goal": {
                "target_cents": 10_000_000,
                "target_date": "2028-12-31",
                "monthly_gap_cents": 420_050,
                "expected_annual_return": 0.05
            },
            "cash_flow": {
                "trailing_12m_savings_rate_pct": 18.43,
                "runway_months": 6.2
            },
            "levers": [
                {
                    "id": "cat_low_99",
                    "title": "Cut Dining",
                    "monthly_savings_delta_cents": 15_000,
                    "annual_impact_cents": 180_000,
                    "months_saved": 7
                }
            ]
        })
        .to_string();

        // Grounded: uses exact values, whole-dollar rounding ($4,201), comma-less ($4200.50), 1-decimal pct (18.4%), list bullets (1., 2.), and target date
        let valid_text = "1. Close your $4,201/month gap ($4200.50 exact) by 2028-12-31 using a 5.0% return assumption.\n\
                          2. Cut Dining by $150.00/mo ($1,800/yr) to save 7 months while keeping your 18.4% savings rate and 6.2 months runway.";
        let res_ok = validate_numbers_against_brief(valid_text, &brief);
        assert!(
            res_ok.valid,
            "Expected valid text, got ungrounded: {:?}",
            res_ok.ungrounded_numbers
        );

        // Hallucinated numbers ($999, 12 months, 9.5%, and lever id '99' must NOT leak as grounded)
        let bad_text = "1. Cut Dining by $999.00/mo to save 12 months at 9.5% return (id 99).";
        let res_bad = validate_numbers_against_brief(bad_text, &brief);
        assert!(!res_bad.valid);
        assert!(res_bad.ungrounded_numbers.iter().any(|s| s.contains("999")));
        assert!(res_bad.ungrounded_numbers.iter().any(|s| s == "12"));
        assert!(res_bad.ungrounded_numbers.iter().any(|s| s.contains("9.5")));
        assert!(res_bad.ungrounded_numbers.iter().any(|s| s == "99"));

        // Abbreviated currency amounts are still validated instead of being skipped.
        assert!(validate_numbers_against_brief("Reach $100k with qwen2.5:7b.", &brief).valid);
        let res_k = validate_numbers_against_brief("Reach $999k soon.", &brief);
        assert_eq!(res_k.ungrounded_numbers, vec!["$999k".to_string()]);
    }

    #[test]
    fn deterministic_recommendations_and_qa_are_grounded_and_persisted() {
        let db = Database::open_in_memory().unwrap();
        let cfg = AppConfig::default();

        let chq = db
            .upsert_account("RBC", AccountType::Chequing, "1234", None, "CAD")
            .unwrap();
        let payroll = db
            .find_category_by_path("Income > Payroll & Salary")
            .unwrap()
            .unwrap();
        let dining = db
            .find_category_by_path("Food > Restaurants")
            .unwrap()
            .unwrap();

        let add = |date: &str, amt: i64, cid: i64, fp: &str| {
            db.insert_transaction_dedup(&NewTransaction {
                account_id: chq.id,
                statement_id: None,
                txn_date: NaiveDate::parse_from_str(date, "%Y-%m-%d").unwrap(),
                post_date: None,
                amount_cents: amt,
                raw_description: fp.to_string(),
                clean_description: fp.to_string(),
                merchant_id: None,
                category_id: Some(cid),
                category_source: CategorySource::User,
                confidence: 1.0,
                transfer_group_id: None,
                fingerprint: fp.to_string(),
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
        };

        add("2024-10-05", -10_000, dining.id, "oct24-d");
        add("2024-11-05", -30_000, dining.id, "nov24-d");
        add("2025-09-01", 500_000, payroll.id, "sep-p");
        add("2025-09-10", -40_000, dining.id, "sep-d");
        add("2025-10-01", 500_000, payroll.id, "oct-p");
        add("2025-10-12", -90_000, dining.id, "oct-d");

        let mut goal = Goal {
            id: 0,
            name: "Emergency + Index Portfolio".into(),
            target_cents: 10_000_000,
            target_date: NaiveDate::from_ymd_opt(2028, 10, 1).unwrap(),
            monthly_contribution_cents: 0,
            assumptions: GoalAssumptions::default(),
        };
        goal.id = db.upsert_goal(&goal).unwrap();

        let rec = generate_recommendations(
            &db,
            &cfg,
            &goal,
            NaiveDate::from_ymd_opt(2025, 10, 31).unwrap(),
            false,
        )
        .unwrap();

        assert_eq!(rec.status, "deterministic");
        assert!(rec.text.contains("Disclaimer:"));
        let check = validate_numbers_against_brief(&rec.text, &rec.inputs_json);
        assert!(
            check.valid,
            "Deterministic output had ungrounded numbers: {:?}",
            check.ungrounded_numbers
        );

        let stored = db.list_recommendations(Some(goal.id)).unwrap();
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].id, rec.id);

        let answer = answer_freeform_question(&db, &cfg, "Why did October cost more?", false).unwrap();
        assert!(answer.contains("2025-09 -> 2025-10"));
        assert!(answer.contains("Food > Restaurants"));

        // An explicit year-month selects that month rather than the latest month with the same number.
        let answer = answer_freeform_question(&db, &cfg, "Why was 2024-11 expensive?", false).unwrap();
        assert!(answer.contains("2024-10 -> 2024-11"));

        // The in-app micro-model cannot chat, so the advisor must not call out to another backend.
        let mut in_app_cfg = cfg.clone();
        in_app_cfg.ai_backend = AiBackendMode::InAppMicroModel;
        assert!(AdvisorLlm::connect(&in_app_cfg).is_none());
    }
}
