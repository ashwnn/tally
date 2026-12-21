use chrono::{DateTime, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AccountType {
    Chequing,
    Savings,
    CreditCard,
    ChargeCard,
}

impl AccountType {
    pub fn as_str(&self) -> &'static str {
        match self {
            AccountType::Chequing => "chequing",
            AccountType::Savings => "savings",
            AccountType::CreditCard => "credit_card",
            AccountType::ChargeCard => "charge_card",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "chequing" => Some(AccountType::Chequing),
            "savings" => Some(AccountType::Savings),
            "credit_card" => Some(AccountType::CreditCard),
            "charge_card" => Some(AccountType::ChargeCard),
            _ => None,
        }
    }

    pub fn is_asset_default(&self) -> bool {
        matches!(self, AccountType::Chequing | AccountType::Savings)
    }

    pub fn label(&self) -> &'static str {
        match self {
            AccountType::Chequing => "Chequing",
            AccountType::Savings => "Savings",
            AccountType::CreditCard => "Credit Card",
            AccountType::ChargeCard => "Charge Card",
        }
    }
}

impl fmt::Display for AccountType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.label())
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Account {
    pub id: i64,
    pub institution: String,
    pub account_type: AccountType,
    pub last4: String,
    pub nickname: String,
    pub currency: String,
    pub is_asset: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Statement {
    pub id: i64,
    pub account_id: i64,
    pub file_sha256: String,
    pub period_start: NaiveDate,
    pub period_end: NaiveDate,
    pub opening_cents: Option<i64>,
    pub closing_cents: Option<i64>,
    pub reconciled: bool,
    pub parser_version: String,
    pub original_filename: String,
    pub archived_path: Option<String>,
    pub imported_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CategoryKind {
    Essential,
    Discretionary,
    Income,
    Transfer,
    Savings,
}

impl CategoryKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            CategoryKind::Essential => "essential",
            CategoryKind::Discretionary => "discretionary",
            CategoryKind::Income => "income",
            CategoryKind::Transfer => "transfer",
            CategoryKind::Savings => "savings",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "essential" => Some(CategoryKind::Essential),
            "discretionary" => Some(CategoryKind::Discretionary),
            "income" => Some(CategoryKind::Income),
            "transfer" => Some(CategoryKind::Transfer),
            "savings" => Some(CategoryKind::Savings),
            _ => None,
        }
    }

    pub fn all() -> &'static [CategoryKind] {
        &[
            CategoryKind::Essential,
            CategoryKind::Discretionary,
            CategoryKind::Income,
            CategoryKind::Transfer,
            CategoryKind::Savings,
        ]
    }
}

impl fmt::Display for CategoryKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CategoryKind::Essential => f.write_str("Essential"),
            CategoryKind::Discretionary => f.write_str("Discretionary"),
            CategoryKind::Income => f.write_str("Income"),
            CategoryKind::Transfer => f.write_str("Transfer"),
            CategoryKind::Savings => f.write_str("Savings"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Category {
    pub id: i64,
    pub parent_id: Option<i64>,
    pub name: String,
    pub kind: CategoryKind,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CategorySource {
    Rule,
    MerchantMemory,
    Embedding,
    Llm,
    User,
    Uncategorized,
}

impl CategorySource {
    pub fn as_str(&self) -> &'static str {
        match self {
            CategorySource::Rule => "rule",
            CategorySource::MerchantMemory => "merchant_memory",
            CategorySource::Embedding => "embedding",
            CategorySource::Llm => "llm",
            CategorySource::User => "user",
            CategorySource::Uncategorized => "uncategorized",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "rule" => CategorySource::Rule,
            "merchant_memory" => CategorySource::MerchantMemory,
            "embedding" => CategorySource::Embedding,
            "llm" => CategorySource::Llm,
            "user" => CategorySource::User,
            _ => CategorySource::Uncategorized,
        }
    }
}

impl fmt::Display for CategorySource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CategorySource::Rule => f.write_str("Rule"),
            CategorySource::MerchantMemory => f.write_str("Memory"),
            CategorySource::Embedding => f.write_str("Embedding"),
            CategorySource::Llm => f.write_str("LLM"),
            CategorySource::User => f.write_str("User"),
            CategorySource::Uncategorized => f.write_str("Uncategorized"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Transaction {
    pub id: i64,
    pub account_id: i64,
    pub statement_id: Option<i64>,
    pub txn_date: NaiveDate,
    pub post_date: Option<NaiveDate>,
    /// Negative means money out of pocket across ALL account types.
    pub amount_cents: i64,
    pub raw_description: String,
    pub clean_description: String,
    pub merchant_id: Option<i64>,
    pub category_id: Option<i64>,
    pub category_source: CategorySource,
    pub confidence: f32,
    pub transfer_group_id: Option<String>,
    pub fingerprint: String,
    pub reference: Option<String>,
    pub fx_amount: Option<f64>,
    pub fx_currency: Option<String>,
    pub source_page: Option<i32>,
    pub source_line: Option<i32>,
    pub is_one_off: bool,
    pub needs_review: bool,
    pub review_reason: Option<String>,
    pub merchant_city: Option<String>,
    pub merchant_province: Option<String>,
    pub merchant_country: Option<String>,
    pub notes: Option<String>,
}

/// Enriched transaction row for UI display & analytics.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransactionView {
    pub txn: Transaction,
    pub account_label: String,
    pub merchant_name: Option<String>,
    pub category_name: Option<String>,
    pub category_kind: Option<CategoryKind>,
    pub statement_filename: Option<String>,
    pub split_count: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TransactionSplit {
    pub id: i64,
    pub transaction_id: i64,
    pub category_id: i64,
    pub amount_cents: i64,
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Merchant {
    pub id: i64,
    pub canonical_name: String,
    pub aliases: Vec<String>,
    pub default_category_id: Option<i64>,
    pub embedding: Option<Vec<f32>>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum RuleMatchType {
    #[default]
    Contains,
    Regex,
    Merchant,
}

impl RuleMatchType {
    pub fn as_str(&self) -> &'static str {
        match self {
            RuleMatchType::Contains => "contains",
            RuleMatchType::Regex => "regex",
            RuleMatchType::Merchant => "merchant",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "contains" => Some(RuleMatchType::Contains),
            "regex" => Some(RuleMatchType::Regex),
            "merchant" => Some(RuleMatchType::Merchant),
            _ => None,
        }
    }
}

impl fmt::Display for RuleMatchType {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RuleMatchType::Contains => f.write_str("Contains"),
            RuleMatchType::Regex => f.write_str("Regex"),
            RuleMatchType::Merchant => f.write_str("Merchant"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Rule {
    pub id: i64,
    pub pattern: String,
    pub match_type: RuleMatchType,
    pub account_filter: Option<i64>,
    pub amount_min_cents: Option<i64>,
    pub amount_max_cents: Option<i64>,
    pub category_id: i64,
    /// Higher priority evaluates first. User rules typically >= 100, built-in rules < 100.
    pub priority: i32,
    pub created_from: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetKind {
    Investment,
    Property,
    Vehicle,
    Loan,
    Other,
}

impl AssetKind {
    pub fn as_str(&self) -> &'static str {
        match self {
            AssetKind::Investment => "investment",
            AssetKind::Property => "property",
            AssetKind::Vehicle => "vehicle",
            AssetKind::Loan => "loan",
            AssetKind::Other => "other",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        match s {
            "investment" => Some(AssetKind::Investment),
            "property" => Some(AssetKind::Property),
            "vehicle" => Some(AssetKind::Vehicle),
            "loan" => Some(AssetKind::Loan),
            "other" => Some(AssetKind::Other),
            _ => None,
        }
    }

    pub fn all() -> &'static [AssetKind] {
        &[
            AssetKind::Investment,
            AssetKind::Property,
            AssetKind::Vehicle,
            AssetKind::Loan,
            AssetKind::Other,
        ]
    }
}

impl fmt::Display for AssetKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            AssetKind::Investment => f.write_str("Investment (TFSA/RRSP/etc.)"),
            AssetKind::Property => f.write_str("Property"),
            AssetKind::Vehicle => f.write_str("Vehicle"),
            AssetKind::Loan => f.write_str("Loan / Debt"),
            AssetKind::Other => f.write_str("Other"),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ManualAsset {
    pub id: i64,
    pub name: String,
    pub kind: AssetKind,
    pub is_liability: bool,
    pub currency: String,
    pub notes: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct BalanceSnapshot {
    pub id: i64,
    pub account_id: Option<i64>,
    pub manual_asset_id: Option<i64>,
    pub date: NaiveDate,
    pub balance_cents: i64,
    pub source: String,
    pub contribution_cents: Option<i64>,
    pub market_change_cents: Option<i64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GoalAssumptions {
    /// Expected nominal annual investment return (e.g. 0.05 = 5.0%).
    pub expected_annual_return: f64,
    /// Expected annual inflation rate (e.g. 0.02 = 2.0%).
    pub inflation_rate: f64,
    /// Expected annual income growth rate (e.g. 0.02 = 2.0%).
    pub expected_income_growth: f64,
    /// Whether projections should be computed in inflation-adjusted real terms.
    pub use_real_return: bool,
}

impl Default for GoalAssumptions {
    fn default() -> Self {
        Self {
            expected_annual_return: 0.05,
            inflation_rate: 0.02,
            expected_income_growth: 0.02,
            use_real_return: false,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Goal {
    pub id: i64,
    pub name: String,
    pub target_cents: i64,
    pub target_date: NaiveDate,
    pub monthly_contribution_cents: i64,
    pub assumptions: GoalAssumptions,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Budget {
    pub id: i64,
    pub category_id: i64,
    /// Display path, e.g. `"Food > Groceries"`.
    pub category_name: String,
    pub monthly_cents: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Recommendation {
    pub id: i64,
    pub goal_id: Option<i64>,
    pub created_at: DateTime<Utc>,
    pub model: String,
    pub prompt_hash: String,
    pub text: String,
    pub inputs_json: String,
    pub status: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AuditEntry {
    pub id: i64,
    pub at: DateTime<Utc>,
    pub action: String,
    pub entity: String,
    pub before: Option<String>,
    pub after: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LlmLearningExample {
    pub id: i64,
    pub merchant_name: String,
    pub raw_description: String,
    pub clean_description: String,
    pub amount_cents: i64,
    pub predicted_category_id: Option<i64>,
    pub corrected_category_id: i64,
    pub source: String,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

/// Format integer cents as CAD currency string, e.g. `-123456` -> `-$1,234.56`.
pub fn format_cents(cents: i64) -> String {
    let sign = if cents < 0 { "-" } else { "" };
    let abs = cents.unsigned_abs();
    let dollars = abs / 100;
    let rem = abs % 100;
    let dollars_str = format_with_commas(dollars);
    format!("{}${}.{:02}", sign, dollars_str, rem)
}

/// Format integer cents with explicit `+` or `-` sign.
pub fn format_cents_signed(cents: i64) -> String {
    if cents > 0 {
        format!("+{}", format_cents(cents))
    } else {
        format_cents(cents)
    }
}

fn format_with_commas(n: u64) -> String {
    let s = n.to_string();
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len() + s.len() / 3);
    for (i, &b) in bytes.iter().enumerate() {
        if i > 0 && (bytes.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(b as char);
    }
    out
}

/// Parse a dollar string like `-$1,234.56`, `(45.00)`, `12.99`, `12.99 CR` into exact integer cents.
/// Note: callers apply account-specific sign normalization after parsing raw printed amounts.
pub fn parse_amount_cents(raw: &str) -> Option<i64> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }

    let mut negative = false;
    let mut cleaned = s.to_string();

    if cleaned.starts_with('(') && cleaned.ends_with(')') {
        negative = true;
        cleaned = cleaned[1..cleaned.len() - 1].trim().to_string();
    }
    if cleaned.ends_with("CR") || cleaned.ends_with("cr") {
        negative = true;
        cleaned = cleaned[..cleaned.len() - 2].trim().to_string();
    }
    if cleaned.starts_with('-') || cleaned.starts_with('−') {
        negative = !negative;
        cleaned = cleaned
            .chars()
            .skip(1)
            .collect::<String>()
            .trim()
            .to_string();
    } else if cleaned.ends_with('-') {
        negative = !negative;
        cleaned = cleaned[..cleaned.len() - 1].trim().to_string();
    }
    if cleaned.starts_with('+') {
        cleaned = cleaned[1..].trim().to_string();
    }

    cleaned = cleaned.replace(['$', ',', ' '], "");
    if cleaned.is_empty() {
        return None;
    }

    let parts: Vec<&str> = cleaned.split('.').collect();
    if parts.len() > 2 || !parts.iter().all(|p| p.bytes().all(|b| b.is_ascii_digit())) {
        return None;
    }

    let dollars: i64 = if parts[0].is_empty() {
        0
    } else {
        parts[0].parse().ok()?
    };

    let cents: i64 = if parts.len() == 2 {
        let frac = parts[1];
        if frac.is_empty() {
            0
        } else if frac.len() == 1 {
            frac.parse::<i64>().ok()? * 10
        } else if frac.len() == 2 {
            frac.parse::<i64>().ok()?
        } else {
            // Round half away from zero if more than 2 decimals appear
            let first_two: i64 = frac[..2].parse().ok()?;
            let third: u32 = frac.chars().nth(2)?.to_digit(10)?;
            if third >= 5 {
                first_two + 1
            } else {
                first_two
            }
        }
    } else {
        0
    };

    let total = dollars.checked_mul(100)?.checked_add(cents)?;
    Some(if negative { -total } else { total })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn money_formatting_and_parsing() {
        assert_eq!(format_cents(0), "$0.00");
        assert_eq!(format_cents(123456), "$1,234.56");
        assert_eq!(format_cents(-4205), "-$42.05");
        assert_eq!(format_cents(100000000), "$1,000,000.00");

        assert_eq!(parse_amount_cents("$1,234.56"), Some(123456));
        assert_eq!(parse_amount_cents("-$42.05"), Some(-4205));
        assert_eq!(parse_amount_cents("(45.00)"), Some(-4500));
        assert_eq!(parse_amount_cents("125.50 CR"), Some(-12550));
        assert_eq!(parse_amount_cents("8.5"), Some(850));
        assert_eq!(parse_amount_cents("0.00"), Some(0));
    }

    #[test]
    fn malformed_amounts_are_rejected_without_panicking() {
        assert_eq!(parse_amount_cents("1.\u{20ac}"), None);
        assert_eq!(parse_amount_cents("1.-5"), None);
        assert_eq!(parse_amount_cents("1.+5"), None);
        assert_eq!(parse_amount_cents("--5.00"), None);
        assert_eq!(parse_amount_cents("+-5.00"), None);
        assert_eq!(parse_amount_cents("12.995"), Some(1300));
        assert_eq!(parse_amount_cents("1,234.56-"), Some(-123456));
    }
}
