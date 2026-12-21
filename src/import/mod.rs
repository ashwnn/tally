pub mod amex_csv;
pub mod pdf;
pub mod pipeline;
pub mod rbc_chequing;
pub mod rbc_credit_card;
pub mod rbc_savings;

use crate::error::Result;
use crate::models::{parse_amount_cents, AccountType};
use chrono::{Datelike, NaiveDate};
use once_cell::sync::Lazy;
use regex::Regex;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::cmp::Ordering;

/// Input payload passed to statement parsers.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ParserInput {
    pub filename: String,
    pub bytes: Vec<u8>,
    pub keep_full_addresses: bool,
    pub max_statement_bytes: u64,
    pub max_pdf_pages: usize,
}

impl ParserInput {
    /// Construct a `ParserInput` with standard application defaults.
    pub fn from_bytes(filename: impl Into<String>, bytes: Vec<u8>) -> Self {
        Self {
            filename: filename.into(),
            bytes,
            keep_full_addresses: false,
            max_statement_bytes: 25 * 1024 * 1024,
            max_pdf_pages: 100,
        }
    }
}

/// Account metadata extracted from a statement.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct DetectedAccount {
    pub institution: String,
    pub account_type: AccountType,
    pub last4: String,
    pub currency: String,
}

/// Normalized transaction parsed from a single statement row.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RawTransaction {
    pub txn_date: NaiveDate,
    pub post_date: Option<NaiveDate>,
    /// Negative means money out of pocket across ALL account types.
    pub amount_cents: i64,
    pub raw_description: String,
    pub reference: Option<String>,
    pub fx_amount: Option<f64>,
    pub fx_currency: Option<String>,
    pub source_page: Option<i32>,
    pub source_line: Option<i32>,
    pub merchant_hint: Option<String>,
    pub merchant_city: Option<String>,
    pub merchant_province: Option<String>,
    pub merchant_country: Option<String>,
}

/// Full parsed statement result including reconciliation status.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StatementResult {
    pub parser_name: String,
    pub parser_version: String,
    pub account: DetectedAccount,
    pub period_start: NaiveDate,
    pub period_end: NaiveDate,
    pub opening_cents: Option<i64>,
    pub closing_cents: Option<i64>,
    pub reconciled: bool,
    pub reconciliation_diff_cents: Option<i64>,
    pub transactions: Vec<RawTransaction>,
    pub warnings: Vec<String>,
}

/// Common trait implemented by all statement format parsers.
pub trait StatementParser: Send + Sync {
    fn name(&self) -> &'static str;
    fn version(&self) -> &'static str;
    /// Return a confidence score in `[0.0, 1.0]` indicating whether this parser handles `input`.
    fn detect(&self, input: &ParserInput) -> f32;
    fn parse(&self, input: &ParserInput) -> Result<StatementResult>;

    #[doc(hidden)]
    fn detect_pdf(&self, input: &ParserInput, _text: &str) -> f32 {
        self.detect(input)
    }

    #[doc(hidden)]
    fn parse_pdf(
        &self,
        input: &ParserInput,
        _doc: &pdf::PdfDocumentData,
    ) -> Result<StatementResult> {
        self.parse(input)
    }
}

/// Return all registered statement parsers.
pub fn all_parsers() -> Vec<Box<dyn StatementParser>> {
    vec![
        Box::new(amex_csv::AmexCsvParser),
        Box::new(rbc_savings::RbcSavingsParser),
        Box::new(rbc_chequing::RbcChequingParser),
        Box::new(rbc_credit_card::RbcCreditCardParser),
    ]
}

fn detect_pdf_input(input: &ParserInput, score: impl FnOnce(&str) -> f32) -> f32 {
    if !pdf::has_pdf_header(&input.bytes) {
        return 0.0;
    }
    match pdf::extract_statement_pdf(input) {
        Ok(doc) => score(&pdf::extract_plain_text(&doc)),
        Err(_) => 0.0,
    }
}

/// Score all parsers against `input` and return `(parser_name, score)` sorted descending by confidence.
pub fn detect_best_parser(input: &ParserInput) -> Vec<(String, f32)> {
    let doc = pdf::has_pdf_header(&input.bytes).then(|| pdf::extract_statement_pdf(input));
    match doc {
        Some(Ok(doc)) => score_parsers(input, Some(&doc)),
        Some(Err(_)) => score_parsers_with_text(input, Some("")),
        None => score_parsers(input, None),
    }
}

pub(crate) fn score_parsers(
    input: &ParserInput,
    doc: Option<&pdf::PdfDocumentData>,
) -> Vec<(String, f32)> {
    let text = doc.map(pdf::extract_plain_text);
    score_parsers_with_text(input, text.as_deref())
}

fn score_parsers_with_text(input: &ParserInput, text: Option<&str>) -> Vec<(String, f32)> {
    let mut scores: Vec<(String, f32)> = all_parsers()
        .into_iter()
        .map(|p| {
            let score = match text {
                Some(text) => p.detect_pdf(input, text),
                None => p.detect(input),
            }
            .clamp(0.0, 1.0);
            (p.name().to_string(), score)
        })
        .collect();

    scores.sort_by(|a, b| {
        b.1.partial_cmp(&a.1)
            .unwrap_or(Ordering::Equal)
            .then_with(|| a.0.cmp(&b.0))
    });
    scores
}

/// Normalize transaction sign so negative ALWAYS means money out of pocket across ALL account types.
///
/// - When `is_credit_or_deposit` is `true` (bank deposit, interest earned, card payment, refund/credit),
///   returns `+raw_cents.saturating_abs()`.
/// - When `is_credit_or_deposit` is `false` (bank withdrawal, fee, card purchase, interest charge),
///   returns `-raw_cents.saturating_abs()`.
pub fn normalize_sign(
    raw_cents: i64,
    account_type: AccountType,
    is_credit_or_deposit: bool,
) -> i64 {
    let mag = raw_cents.saturating_abs();
    match account_type {
        AccountType::Chequing
        | AccountType::Savings
        | AccountType::CreditCard
        | AccountType::ChargeCard => {
            if is_credit_or_deposit {
                mag
            } else {
                -mag
            }
        }
    }
}

/// Assign a year to a `(month, day)` transaction date within `[period_start, period_end]`,
/// cleanly handling Dec -> Jan year rollovers and leap years.
pub fn assign_year_with_rollover(
    month: u32,
    day: u32,
    period_start: NaiveDate,
    period_end: NaiveDate,
) -> Option<NaiveDate> {
    if period_start > period_end || !(1..=12).contains(&month) || !(1..=31).contains(&day) {
        return None;
    }

    let start_year = period_start.year();
    let end_year = period_end.year();

    // First pass: exact hit inside the statement period.
    for y in start_year..=end_year {
        if let Some(d) = NaiveDate::from_ymd_opt(y, month, day) {
            if d >= period_start && d <= period_end {
                return Some(d);
            }
        }
    }

    // Second pass: handle boundary transactions (e.g., Dec 30 txn posting Jan 2 on a Jan statement)
    // within a 60-day proximity window so invalid leap-day dates in non-leap years still return None.
    let mut best: Option<(i64, NaiveDate)> = None;
    for y in (start_year - 1)..=(end_year + 1) {
        if let Some(d) = NaiveDate::from_ymd_opt(y, month, day) {
            let dist = if d < period_start {
                (period_start - d).num_days()
            } else if d > period_end {
                (d - period_end).num_days()
            } else {
                0
            };
            if dist <= 60 && best.is_none_or(|(b_dist, _)| dist < b_dist) {
                best = Some((dist, d));
            }
        }
    }
    best.map(|(_, d)| d)
}

/// Normalize a raw transaction description for deterministic deduplication fingerprinting.
pub fn normalize_desc_for_fingerprint(raw: &str) -> String {
    raw.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_uppercase()
}

/// Compute a deterministic SHA-256 hex fingerprint for a transaction.
///
/// When `reference` is `Some` and non-empty, `reference` is included instead of `occurrence` so
/// same-day repeat charges with distinct references never collide and overlapping CSV exports
/// deduplicate cleanly.
pub fn compute_fingerprint(
    account_id: i64,
    txn_date: NaiveDate,
    amount_cents: i64,
    normalized_desc: &str,
    reference: Option<&str>,
    occurrence: usize,
) -> String {
    let mut hasher = Sha256::new();
    hasher.update(account_id.to_string().as_bytes());
    hasher.update(b"|");
    hasher.update(txn_date.format("%Y-%m-%d").to_string().as_bytes());
    hasher.update(b"|");
    hasher.update(amount_cents.to_string().as_bytes());
    hasher.update(b"|");
    hasher.update(normalized_desc.as_bytes());
    hasher.update(b"|");
    if let Some(r) = reference.map(str::trim).filter(|s| !s.is_empty()) {
        hasher.update(b"ref:");
        hasher.update(r.as_bytes());
    } else {
        hasher.update(b"occ:");
        hasher.update(occurrence.to_string().as_bytes());
    }
    hex::encode(hasher.finalize())
}

/// Parse English month abbreviations ("Jan".."Dec", "Sept") and full month names ("January".."December").
pub fn parse_month_abbrev(s: &str) -> Option<u32> {
    let clean = s
        .trim()
        .trim_end_matches('.')
        .trim_end_matches(',')
        .to_ascii_lowercase();
    match clean.as_str() {
        "jan" | "january" => Some(1),
        "feb" | "february" => Some(2),
        "mar" | "march" => Some(3),
        "apr" | "april" => Some(4),
        "may" => Some(5),
        "jun" | "june" => Some(6),
        "jul" | "july" => Some(7),
        "aug" | "august" => Some(8),
        "sep" | "sept" | "september" => Some(9),
        "oct" | "october" => Some(10),
        "nov" | "november" => Some(11),
        "dec" | "december" => Some(12),
        _ => None,
    }
}

// ---------------------------------------------------------------------------
// Shared internal parsing helpers used across PDF parsers
// ---------------------------------------------------------------------------

static PDF_MONEY_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"^[+\-−(]?\s*\$?\s*(?:\d{1,3}(?:,\d{3})+|\d+)\.\d{2}\s*[)\-]?(?:\s*(?i:CR))?$")
        .unwrap()
});

static PERIOD_RANGE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)(?:from\s+)?(?P<s_mon>[A-Za-z]{3,9})\.?\s+(?P<s_day>\d{1,2})(?:,?\s+(?P<s_year>\d{4}))?\s+(?:to|-|–)\s+(?P<e_mon>[A-Za-z]{3,9})\.?\s+(?P<e_day>\d{1,2}),?\s+(?P<e_year>\d{4})|(?:from\s+)?(?P<s2_day>\d{1,2})\s+(?P<s2_mon>[A-Za-z]{3,9})\.?(?:,?\s+(?P<s2_year>\d{4}))?\s+(?:to|-|–)\s+(?P<e2_day>\d{1,2})\s+(?P<e2_mon>[A-Za-z]{3,9})\.?,?\s+(?P<e2_year>\d{4})|(?P<s3>\d{4}-\d{2}-\d{2})\s+(?:to|-|–)\s+(?P<e3>\d{4}-\d{2}-\d{2})",
    )
    .unwrap()
});

static MONTH_DAY_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?i)\b(?:(?P<d1>\d{1,2})\s*-?\s*(?P<m1>[A-Za-z]{3,9})\.?|(?P<m2>[A-Za-z]{3,9})\.?\s*-?\s*(?P<d2>\d{1,2}))\b",
    )
    .unwrap()
});

/// Collapse runs of whitespace to single ASCII spaces and trim.
pub(crate) fn collapse_whitespace(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Strictly parse a printed PDF monetary value containing `.dd` cents into integer cents.
pub(crate) fn parse_pdf_money_cents(raw: &str) -> Option<i64> {
    let trimmed = raw.trim();
    if !PDF_MONEY_RE.is_match(trimmed) {
        return None;
    }
    parse_amount_cents(&trimmed.to_ascii_uppercase())
}

/// Extract statement `(period_start, period_end)` from text like:
/// - `Sep 22, 2020 to Oct 5, 2020`
/// - `December 18, 2023 to January 17, 2024`
/// - `Dec 18 to Jan 17, 2024`
/// - `22 Sep 2020 to 05 Oct 2020`
pub(crate) fn parse_statement_period(text: &str) -> Option<(NaiveDate, NaiveDate)> {
    for caps in PERIOD_RANGE_RE.captures_iter(text) {
        if let (Some(s3), Some(e3)) = (caps.name("s3"), caps.name("e3")) {
            let (Ok(start), Ok(end)) = (
                NaiveDate::parse_from_str(s3.as_str(), "%Y-%m-%d"),
                NaiveDate::parse_from_str(e3.as_str(), "%Y-%m-%d"),
            ) else {
                continue;
            };
            if start <= end {
                return Some((start, end));
            }
        }
        if let (Some(sm), Some(sd), Some(em), Some(ed), Some(ey)) = (
            caps.name("s_mon"),
            caps.name("s_day"),
            caps.name("e_mon"),
            caps.name("e_day"),
            caps.name("e_year"),
        ) {
            if let (Some(s_month), Some(e_month)) = (
                parse_month_abbrev(sm.as_str()),
                parse_month_abbrev(em.as_str()),
            ) {
                let (Ok(s_day), Ok(e_day), Ok(e_year)) = (
                    sd.as_str().parse::<u32>(),
                    ed.as_str().parse::<u32>(),
                    ey.as_str().parse::<i32>(),
                ) else {
                    continue;
                };
                let s_year: i32 = if let Some(sy) = caps.name("s_year") {
                    let Ok(y) = sy.as_str().parse::<i32>() else {
                        continue;
                    };
                    y
                } else if s_month > e_month {
                    e_year - 1
                } else {
                    e_year
                };
                if let (Some(start), Some(end)) = (
                    NaiveDate::from_ymd_opt(s_year, s_month, s_day),
                    NaiveDate::from_ymd_opt(e_year, e_month, e_day),
                ) {
                    if start <= end {
                        return Some((start, end));
                    }
                }
            }
        }
        if let (Some(sd), Some(sm), Some(ed), Some(em), Some(ey)) = (
            caps.name("s2_day"),
            caps.name("s2_mon"),
            caps.name("e2_day"),
            caps.name("e2_mon"),
            caps.name("e2_year"),
        ) {
            if let (Some(s_month), Some(e_month)) = (
                parse_month_abbrev(sm.as_str()),
                parse_month_abbrev(em.as_str()),
            ) {
                let (Ok(s_day), Ok(e_day), Ok(e_year)) = (
                    sd.as_str().parse::<u32>(),
                    ed.as_str().parse::<u32>(),
                    ey.as_str().parse::<i32>(),
                ) else {
                    continue;
                };
                let s_year: i32 = if let Some(sy) = caps.name("s2_year") {
                    let Ok(y) = sy.as_str().parse::<i32>() else {
                        continue;
                    };
                    y
                } else if s_month > e_month {
                    e_year - 1
                } else {
                    e_year
                };
                if let (Some(start), Some(end)) = (
                    NaiveDate::from_ymd_opt(s_year, s_month, s_day),
                    NaiveDate::from_ymd_opt(e_year, e_month, e_day),
                ) {
                    if start <= end {
                        return Some((start, end));
                    }
                }
            }
        }
    }
    None
}

/// Extract all `(month, day)` tokens from a date-column slice (e.g., `"22 Sep"`, `"OCT 20"`, `"OCT 20 OCT 22"`).
pub(crate) fn extract_month_days(s: &str) -> Vec<(u32, u32)> {
    let mut out = Vec::new();
    for caps in MONTH_DAY_RE.captures_iter(s) {
        if let (Some(d), Some(m)) = (caps.name("d1"), caps.name("m1")) {
            if let (Some(month), Ok(day)) =
                (parse_month_abbrev(m.as_str()), d.as_str().parse::<u32>())
            {
                if (1..=31).contains(&day) {
                    out.push((month, day));
                }
            }
        } else if let (Some(m), Some(d)) = (caps.name("m2"), caps.name("d2")) {
            if let (Some(month), Ok(day)) =
                (parse_month_abbrev(m.as_str()), d.as_str().parse::<u32>())
            {
                if (1..=31).contains(&day) {
                    out.push((month, day));
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_normalization_invariant_across_all_account_types() {
        for typ in [
            AccountType::Chequing,
            AccountType::Savings,
            AccountType::CreditCard,
            AccountType::ChargeCard,
        ] {
            // Money out of pocket -> always negative
            assert_eq!(normalize_sign(1599, typ, false), -1599);
            assert_eq!(normalize_sign(-1599, typ, false), -1599);
            // Credits / deposits / payments -> always positive
            assert_eq!(normalize_sign(25000, typ, true), 25000);
            assert_eq!(normalize_sign(-25000, typ, true), 25000);
            // Zero stays zero
            assert_eq!(normalize_sign(0, typ, false), 0);
            assert_eq!(normalize_sign(0, typ, true), 0);
        }
    }

    #[test]
    fn year_rollover_and_leap_year_handling() {
        let start = NaiveDate::from_ymd_opt(2023, 12, 18).unwrap();
        let end = NaiveDate::from_ymd_opt(2024, 1, 17).unwrap();

        assert_eq!(
            assign_year_with_rollover(12, 24, start, end),
            Some(NaiveDate::from_ymd_opt(2023, 12, 24).unwrap())
        );
        assert_eq!(
            assign_year_with_rollover(1, 5, start, end),
            Some(NaiveDate::from_ymd_opt(2024, 1, 5).unwrap())
        );
        // Boundary pre-statement auth on Dec 30 for a Jan statement
        let jan_start = NaiveDate::from_ymd_opt(2024, 1, 1).unwrap();
        let jan_end = NaiveDate::from_ymd_opt(2024, 1, 31).unwrap();
        assert_eq!(
            assign_year_with_rollover(12, 30, jan_start, jan_end),
            Some(NaiveDate::from_ymd_opt(2023, 12, 30).unwrap())
        );

        // Leap day valid in 2024
        let leap_start = NaiveDate::from_ymd_opt(2024, 2, 15).unwrap();
        let leap_end = NaiveDate::from_ymd_opt(2024, 3, 14).unwrap();
        assert_eq!(
            assign_year_with_rollover(2, 29, leap_start, leap_end),
            Some(NaiveDate::from_ymd_opt(2024, 2, 29).unwrap())
        );

        // Leap day invalid in non-leap year 2023
        let non_leap_start = NaiveDate::from_ymd_opt(2023, 2, 15).unwrap();
        let non_leap_end = NaiveDate::from_ymd_opt(2023, 3, 14).unwrap();
        assert_eq!(
            assign_year_with_rollover(2, 29, non_leap_start, non_leap_end),
            None
        );
    }

    #[test]
    fn fingerprint_uses_reference_when_present_and_occurrence_otherwise() {
        let d = NaiveDate::from_ymd_opt(2024, 6, 15).unwrap();
        let desc = normalize_desc_for_fingerprint("  TIM   HORTONS   #123  ");
        assert_eq!(desc, "TIM HORTONS #123");

        // Distinct references never collide even with same occurrence
        let fp1 = compute_fingerprint(1, d, -450, &desc, Some("REF001"), 0);
        let fp2 = compute_fingerprint(1, d, -450, &desc, Some("REF002"), 0);
        assert_ne!(fp1, fp2);

        // Same reference produces identical fingerprint regardless of occurrence index
        let fp1_reexport = compute_fingerprint(1, d, -450, &desc, Some("REF001"), 4);
        assert_eq!(fp1, fp1_reexport);

        // Without reference, occurrence disambiguates repeat same-day charges
        let no_ref_0 = compute_fingerprint(1, d, -450, &desc, None, 0);
        let no_ref_1 = compute_fingerprint(1, d, -450, &desc, None, 1);
        assert_ne!(no_ref_0, no_ref_1);
    }

    #[test]
    fn pdf_money_parses_credit_suffix_in_any_case() {
        assert_eq!(parse_pdf_money_cents("125.49 CR"), Some(-12_549));
        assert_eq!(parse_pdf_money_cents("125.49 Cr"), Some(-12_549));
        assert_eq!(parse_pdf_money_cents("$1,234.56cr"), Some(-123_456));
        assert_eq!(parse_pdf_money_cents("(1,234.56)"), Some(-123_456));
        assert_eq!(parse_pdf_money_cents("1,234.56-"), Some(-123_456));
    }

    #[test]
    fn month_abbreviations_and_period_parsing() {
        assert_eq!(parse_month_abbrev("Jan"), Some(1));
        assert_eq!(parse_month_abbrev("JANUARY"), Some(1));
        assert_eq!(parse_month_abbrev("Sept."), Some(9));
        assert_eq!(parse_month_abbrev("December"), Some(12));
        assert_eq!(parse_month_abbrev("Smarch"), None);

        assert_eq!(
            parse_statement_period("From Sep 22, 2020 to Oct 5, 2020"),
            Some((
                NaiveDate::from_ymd_opt(2020, 9, 22).unwrap(),
                NaiveDate::from_ymd_opt(2020, 10, 5).unwrap(),
            ))
        );
        assert_eq!(
            parse_statement_period("DEC 18 TO JAN 17, 2024"),
            Some((
                NaiveDate::from_ymd_opt(2023, 12, 18).unwrap(),
                NaiveDate::from_ymd_opt(2024, 1, 17).unwrap(),
            ))
        );
    }

    #[test]
    fn period_parsing_skips_invalid_date_matches() {
        // An earlier regex match whose dates don't exist (Feb 30) must not abort
        // the search for a later valid range.
        assert_eq!(
            parse_statement_period(
                "FEB 30, 2020 TO MAR 5, 2020 — From Sep 22, 2020 to Oct 5, 2020"
            ),
            Some((
                NaiveDate::from_ymd_opt(2020, 9, 22).unwrap(),
                NaiveDate::from_ymd_opt(2020, 10, 5).unwrap(),
            ))
        );
    }
}
