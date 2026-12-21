use crate::error::{FinanceError, Result};
use crate::import::{
    collapse_whitespace, normalize_sign, parse_month_abbrev, DetectedAccount, ParserInput,
    RawTransaction, StatementParser, StatementResult,
};
use crate::models::{parse_amount_cents, AccountType};
use chrono::NaiveDate;
use once_cell::sync::Lazy;
use regex::Regex;
use std::collections::HashMap;

pub struct AmexCsvParser;

static LAST4_EXPLICIT_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?:^|[^a-z])(?:x+|[*•]+|card|acct|account|last4)[-_ ]*([0-9]{4,5})\b").unwrap()
});
static LAST4_TRAIL_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(?:^|[^0-9])([0-9]{4,5})(?:[^0-9]|$)").unwrap());
static DATE_STAMP_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\b(?:19|20)[0-9]{2}[-_][0-9]{2}(?:[-_][0-9]{2})?\b").unwrap());
static FX_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)^\s*(?:(?P<cur1>[A-Z]{3})\s*)?(?P<num>[+-]?(?:\d{1,3}(?:,\d{3})*|\d+)(?:\.\d+)?)\s*(?P<cur2>[A-Z]{3})?\s*$").unwrap()
});
static CURRENCY_CODE_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\b(USD|EUR|GBP|JPY|CHF|AUD|NZD|MXN|HKD|SGD|CNY|CAD)\b").unwrap());

impl StatementParser for AmexCsvParser {
    fn name(&self) -> &'static str {
        "amex_csv"
    }

    fn version(&self) -> &'static str {
        "1.0.0"
    }

    fn detect(&self, input: &ParserInput) -> f32 {
        if input.bytes.is_empty() || input.bytes.starts_with(b"%PDF-") {
            return 0.0;
        }
        let lower_name = input.filename.to_ascii_lowercase();
        if lower_name.ends_with(".pdf") {
            return 0.0;
        }

        let text = decode_csv_text(&input.bytes);
        let first_line = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("");
        let mut rdr = csv::ReaderBuilder::new()
            .has_headers(false)
            .flexible(true)
            .from_reader(first_line.as_bytes());
        let Some(Ok(headers)) = rdr.records().next() else {
            return 0.0;
        };

        let norm_headers: Vec<String> = headers
            .iter()
            .map(|h| h.trim().to_ascii_lowercase())
            .collect();

        let has = |col: &str| norm_headers.iter().any(|h| h == col);

        let has_core = has("date") && has("description") && has("amount");
        if !has_core {
            return 0.0;
        }

        let has_amex_cols = has("date processed")
            && has("reference")
            && (has("foreign spend amount")
                || has("city / province")
                || has("merchant")
                || has("additional information"));

        if has_amex_cols {
            0.98
        } else if has("date processed") && has("reference") {
            0.92
        } else if lower_name.contains("amex") || lower_name.contains("american") {
            0.85
        } else {
            0.35
        }
    }

    fn parse(&self, input: &ParserInput) -> Result<StatementResult> {
        let text = decode_csv_text(&input.bytes);
        let mut rdr = csv::ReaderBuilder::new()
            .has_headers(true)
            .flexible(true)
            .trim(csv::Trim::All)
            .from_reader(text.as_bytes());

        let headers = rdr.headers()?.clone();
        let mut col_idx: HashMap<String, usize> = HashMap::new();
        for (i, h) in headers.iter().enumerate() {
            col_idx.insert(h.trim().to_ascii_lowercase(), i);
        }

        let date_col = *col_idx
            .get("date")
            .ok_or_else(|| FinanceError::Parse("Amex CSV missing 'Date' column".into()))?;
        let desc_col = *col_idx
            .get("description")
            .ok_or_else(|| FinanceError::Parse("Amex CSV missing 'Description' column".into()))?;
        let amount_col = *col_idx
            .get("amount")
            .ok_or_else(|| FinanceError::Parse("Amex CSV missing 'Amount' column".into()))?;

        let post_date_col = col_idx.get("date processed").copied();
        let fx_col = col_idx.get("foreign spend amount").copied();
        let add_info_col = col_idx.get("additional information").copied();
        let merchant_col = col_idx.get("merchant").copied();
        let address_col = col_idx.get("address").copied();
        let city_prov_col = col_idx.get("city / province").copied();
        let country_col = col_idx.get("country").copied();
        let ref_col = col_idx.get("reference").copied();

        let mut transactions = Vec::new();
        let mut warnings = Vec::new();
        let mut min_date: Option<NaiveDate> = None;
        let mut max_date: Option<NaiveDate> = None;

        for (row_idx, rec_res) in rdr.records().enumerate() {
            let line_num = (row_idx + 2) as i32;
            let rec = rec_res?;

            let get_field = |idx: usize| -> String {
                rec.get(idx)
                    .map(|s| s.trim().to_string())
                    .unwrap_or_default()
            };
            let get_opt = |idx: Option<usize>| -> Option<String> {
                idx.and_then(|i| rec.get(i))
                    .map(|s| s.trim().to_string())
                    .filter(|s| !s.is_empty())
            };

            let date_raw = get_field(date_col);
            let amount_raw = get_field(amount_col);
            let desc_raw = get_field(desc_col);

            if date_raw.is_empty() && amount_raw.is_empty() && desc_raw.is_empty() {
                continue;
            }

            let txn_date = parse_amex_date(&date_raw).ok_or_else(|| {
                FinanceError::Parse(format!(
                    "Amex CSV line {}: invalid Date '{}'",
                    line_num, date_raw
                ))
            })?;

            let post_date = match get_opt(post_date_col) {
                Some(ref s) => match parse_amex_date(s) {
                    Some(d) => Some(d),
                    None => {
                        warnings.push(format!(
                            "Line {}: could not parse Date Processed '{}'",
                            line_num, s
                        ));
                        None
                    }
                },
                None => None,
            };

            let raw_cents = parse_amount_cents(&amount_raw).ok_or_else(|| {
                FinanceError::Parse(format!(
                    "Amex CSV line {}: invalid Amount '{}'",
                    line_num, amount_raw
                ))
            })?;

            // Amex CSV convention: positive = charge (money out), negative = payment/credit (money in)
            let is_credit_or_deposit = raw_cents < 0;
            let amount_cents =
                normalize_sign(raw_cents, AccountType::ChargeCard, is_credit_or_deposit);

            let reference = get_opt(ref_col)
                .map(|r| clean_reference(&r))
                .filter(|r| !r.is_empty());

            let additional_info = get_opt(add_info_col);
            let (fx_amount, fx_currency) =
                parse_fx_field(get_opt(fx_col).as_deref(), additional_info.as_deref());

            let merchant_hint = get_opt(merchant_col).map(|m| collapse_whitespace(&m));
            let (merchant_city, merchant_province) =
                parse_city_province(get_opt(city_prov_col).as_deref());
            let merchant_country = get_opt(country_col).map(|c| collapse_whitespace(&c));

            let mut raw_description = collapse_whitespace(&desc_raw);
            if raw_description.is_empty() {
                if let Some(ref hint) = merchant_hint {
                    raw_description = hint.clone();
                }
            }
            if input.keep_full_addresses {
                if let Some(addr) = get_opt(address_col).map(|a| collapse_whitespace(&a)) {
                    if !raw_description
                        .to_lowercase()
                        .contains(&addr.to_lowercase())
                    {
                        raw_description = format!("{} | {}", raw_description, addr);
                    }
                }
            }

            min_date = Some(min_date.map_or(txn_date, |d| d.min(txn_date)));
            max_date = Some(max_date.map_or(txn_date, |d| d.max(txn_date)));

            transactions.push(RawTransaction {
                txn_date,
                post_date,
                amount_cents,
                raw_description,
                reference,
                fx_amount,
                fx_currency,
                source_page: None,
                source_line: Some(line_num),
                merchant_hint,
                merchant_city,
                merchant_province,
                merchant_country,
            });
        }

        if transactions.is_empty() {
            return Err(FinanceError::Parse(
                "Amex CSV contains no valid transaction rows.".into(),
            ));
        }

        let period_start = min_date.unwrap();
        let period_end = max_date.unwrap();
        let last4 = extract_amex_last4_from_filename(&input.filename);

        Ok(StatementResult {
            parser_name: self.name().to_string(),
            parser_version: self.version().to_string(),
            account: DetectedAccount {
                institution: "Amex".to_string(),
                account_type: AccountType::ChargeCard,
                last4,
                currency: "CAD".to_string(),
            },
            period_start,
            period_end,
            opening_cents: None,
            closing_cents: None,
            reconciled: true,
            reconciliation_diff_cents: None,
            transactions,
            warnings,
        })
    }
}

fn decode_csv_text(bytes: &[u8]) -> String {
    let raw = String::from_utf8_lossy(bytes);
    raw.trim_start_matches('\u{FEFF}').to_string()
}

fn clean_reference(raw: &str) -> String {
    raw.trim()
        .trim_matches('\'')
        .trim_matches('"')
        .trim()
        .to_string()
}

fn parse_city_province(raw: Option<&str>) -> (Option<String>, Option<String>) {
    let Some(text) = raw else {
        return (None, None);
    };
    let parts: Vec<String> = text
        .split(['\n', '\r', ','])
        .map(collapse_whitespace)
        .filter(|s| !s.is_empty())
        .collect();

    if parts.is_empty() {
        return (None, None);
    }
    if parts.len() >= 2 {
        return (Some(parts[0].clone()), Some(parts[1].clone()));
    }

    let single = &parts[0];
    let tokens: Vec<&str> = single.split_whitespace().collect();
    if tokens.len() >= 2 {
        let last = tokens[tokens.len() - 1];
        if last.len() == 2 && last.chars().all(|c| c.is_ascii_alphabetic()) {
            let city = tokens[..tokens.len() - 1].join(" ");
            return (Some(city), Some(last.to_ascii_uppercase()));
        }
    }
    (Some(single.clone()), None)
}

fn parse_fx_field(fx_raw: Option<&str>, add_info: Option<&str>) -> (Option<f64>, Option<String>) {
    let Some(raw) = fx_raw.map(str::trim).filter(|s| !s.is_empty()) else {
        return (None, None);
    };
    let Some(caps) = FX_RE.captures(raw) else {
        return (None, None);
    };
    let num_str = caps
        .name("num")
        .map(|m| m.as_str().replace(',', ""))
        .unwrap_or_default();
    let Ok(val) = num_str.parse::<f64>() else {
        return (None, None);
    };
    if val.abs() < 0.0001 {
        return (None, None);
    }

    let cur = caps
        .name("cur1")
        .or_else(|| caps.name("cur2"))
        .map(|m| m.as_str().to_ascii_uppercase())
        .or_else(|| {
            add_info.and_then(|info| {
                CURRENCY_CODE_RE
                    .find(&info.to_ascii_uppercase())
                    .map(|m| m.as_str().to_string())
            })
        });

    (Some(val), cur)
}

pub(crate) fn parse_amex_date(raw: &str) -> Option<NaiveDate> {
    let s = collapse_whitespace(raw);
    if s.is_empty() {
        return None;
    }

    for fmt in [
        "%d %b %Y",
        "%d %B %Y",
        "%m/%d/%Y",
        "%Y-%m-%d",
        "%b %d, %Y",
        "%B %d, %Y",
        "%b %d %Y",
    ] {
        if let Ok(d) = NaiveDate::parse_from_str(&s, fmt) {
            return Some(d);
        }
    }

    // Handle single-digit m/d/yyyy (e.g. "1/5/2025")
    if let Some((a, rest)) = s.split_once('/') {
        if let Some((b, c)) = rest.split_once('/') {
            if let (Ok(m), Ok(d), Ok(y)) = (a.parse::<u32>(), b.parse::<u32>(), c.parse::<i32>()) {
                return NaiveDate::from_ymd_opt(y, m, d);
            }
        }
    }

    // Handle "5 Jan 2025" or "Jan 5, 2025"
    let clean = s.replace(',', "");
    let parts: Vec<&str> = clean.split_whitespace().collect();
    if parts.len() == 3 {
        if let (Ok(day), Some(mon), Ok(yr)) = (
            parts[0].parse::<u32>(),
            parse_month_abbrev(parts[1]),
            parts[2].parse::<i32>(),
        ) {
            return NaiveDate::from_ymd_opt(yr, mon, day);
        }
        if let (Some(mon), Ok(day), Ok(yr)) = (
            parse_month_abbrev(parts[0]),
            parts[1].parse::<u32>(),
            parts[2].parse::<i32>(),
        ) {
            return NaiveDate::from_ymd_opt(yr, mon, day);
        }
    }

    None
}

fn extract_amex_last4_from_filename(filename: &str) -> String {
    let stem = std::path::Path::new(filename)
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or(filename);

    if let Some(caps) = LAST4_EXPLICIT_RE.captures(stem) {
        if let Some(m) = caps.get(1) {
            let digits = m.as_str();
            return digits[digits.len().saturating_sub(4)..].to_string();
        }
    }

    // Remove YYYY-MM-DD / YYYY-MM date stamps before scanning generic digit groups
    let without_dates = DATE_STAMP_RE.replace_all(stem, " ");
    for caps in LAST4_TRAIL_RE.captures_iter(&without_dates) {
        let Some(m) = caps.get(1) else {
            continue;
        };
        let digits = m.as_str();
        if digits.len() == 4 {
            if let Ok(year_like) = digits.parse::<u32>() {
                if (1990..=2099).contains(&year_like) {
                    continue;
                }
            }
        }
        return digits[digits.len().saturating_sub(4)..].to_string();
    }

    "AMEX".to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    const SAMPLE_AMEX_CSV: &str = "\
Date,Date Processed,Description,Amount,Foreign Spend Amount,Commission,Exchange Rate,Additional Information,Merchant,Address,City / Province,Postal Code,Country,Reference
15 Jun 2024,17 Jun 2024,TIM HORTONS #1234,4.75,,,,,Tim Hortons,100 MAIN ST,\"VANCOUVER\nBC\",V6B 1A1,CANADA,'320241670000111111'
15 Jun 2024,17 Jun 2024,TIM HORTONS #1234,4.75,,,,,Tim Hortons,100 MAIN ST,\"VANCOUVER\nBC\",V6B 1A1,CANADA,'320241670000222222'
06/18/2024,06/19/2024,OPENAI *CHATGPT SUBSCR,28.10,20.00 USD,0.70,1.4050,USD FOREIGN CHARGE,OpenAI,3180 18TH ST,\"SAN FRANCISCO\nCA\",94110,UNITED STATES,'320241700000333333'
2024-06-20,2024-06-21,PAYMENT RECEIVED - THANK YOU,-500.00,,,,,,,,,'320241720000444444'
";

    #[test]
    fn parses_multiline_amex_csv_and_preserves_distinct_reference_repeats() {
        let parser = AmexCsvParser;
        let input =
            ParserInput::from_bytes("amex_cobalt_41008.csv", SAMPLE_AMEX_CSV.as_bytes().to_vec());
        assert!(parser.detect(&input) >= 0.95);

        let res = parser.parse(&input).unwrap();
        assert_eq!(res.account.institution, "Amex");
        assert_eq!(res.account.account_type, AccountType::ChargeCard);
        assert_eq!(res.account.last4, "1008");
        assert!(res.reconciled);
        assert_eq!(res.opening_cents, None);
        assert_eq!(res.closing_cents, None);
        assert_eq!(res.transactions.len(), 4);

        // Two same-day charges preserved with distinct references and stripped street address
        let t0 = &res.transactions[0];
        let t1 = &res.transactions[1];
        assert_eq!(t0.amount_cents, -475);
        assert_eq!(t0.reference.as_deref(), Some("320241670000111111"));
        assert_eq!(t1.reference.as_deref(), Some("320241670000222222"));
        assert_eq!(t0.merchant_city.as_deref(), Some("VANCOUVER"));
        assert_eq!(t0.merchant_province.as_deref(), Some("BC"));
        assert_eq!(t0.merchant_country.as_deref(), Some("CANADA"));
        assert!(!t0.raw_description.contains("100 MAIN ST"));

        // Foreign currency transaction
        let t2 = &res.transactions[2];
        assert_eq!(t2.txn_date, NaiveDate::from_ymd_opt(2024, 6, 18).unwrap());
        assert_eq!(t2.amount_cents, -2810);
        assert_eq!(t2.fx_amount, Some(20.0));
        assert_eq!(t2.fx_currency.as_deref(), Some("USD"));
        assert_eq!(t2.merchant_city.as_deref(), Some("SAN FRANCISCO"));
        assert_eq!(t2.merchant_province.as_deref(), Some("CA"));

        // Payment normalized to positive cents
        let t3 = &res.transactions[3];
        assert_eq!(t3.amount_cents, 50000);
    }

    #[test]
    fn keeps_address_only_when_keep_full_addresses_is_true() {
        let parser = AmexCsvParser;
        let mut input =
            ParserInput::from_bytes("activity.csv", SAMPLE_AMEX_CSV.as_bytes().to_vec());
        input.keep_full_addresses = true;

        let res = parser.parse(&input).unwrap();
        assert_eq!(res.account.last4, "AMEX");
        assert!(res.transactions[0].raw_description.contains("100 MAIN ST"));
    }

    #[test]
    fn supports_month_day_year_comma_format() {
        assert_eq!(
            parse_amex_date("Jun 15, 2024"),
            Some(NaiveDate::from_ymd_opt(2024, 6, 15).unwrap())
        );
        assert_eq!(
            parse_amex_date("1/5/2025"),
            Some(NaiveDate::from_ymd_opt(2025, 1, 5).unwrap())
        );
    }

    #[test]
    fn last4_from_filename_ignores_years_and_non_ascii_digits() {
        assert_eq!(extract_amex_last4_from_filename("amex 2025.csv"), "AMEX");
        assert_eq!(
            extract_amex_last4_from_filename("amex-2025-07-01.csv"),
            "AMEX"
        );
        assert_eq!(
            extract_amex_last4_from_filename("amex_x1008_2025-07.csv"),
            "1008"
        );
        assert_eq!(extract_amex_last4_from_filename("XXXX-41008.csv"), "1008");
        assert_eq!(
            extract_amex_last4_from_filename("activity_card-2024.csv"),
            "2024"
        );
        assert_eq!(
            extract_amex_last4_from_filename("card_\u{967}\u{968}\u{969}\u{96A}.csv"),
            "AMEX"
        );
    }
}
