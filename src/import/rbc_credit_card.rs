use crate::error::{FinanceError, Result};
use crate::import::pdf::{group_spans_into_rows, PdfDocumentData, PdfRow, PositionedSpan};
use crate::import::{
    assign_year_with_rollover, collapse_whitespace, extract_month_days, normalize_sign,
    parse_pdf_money_cents, parse_statement_period, DetectedAccount, ParserInput, RawTransaction,
    StatementParser, StatementResult,
};
use crate::models::AccountType;
use chrono::NaiveDate;
use once_cell::sync::Lazy;
use regex::Regex;

pub struct RbcCreditCardParser;

static MASKED_CARD_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?:[452]\d{3}|[*•X]{4})[- ]?(?:[\d*•X]{4})[- ]?(?:[\d*•X]{4})[- ]?(\d{4})\b")
        .unwrap()
});
static CARD_LABEL_LAST4_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?:card\s*(?:number|no\.?|#)|account\s*(?:number|no\.?|#))[:\s]+[0-9Xx*•\- ]*(\d{4})\b")
        .unwrap()
});
static REF_23_RE: Lazy<Regex> = Lazy::new(|| Regex::new(r"\b(\d{20,26})\b").unwrap());
static FX_LINE_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?:(?P<c1>USD|EUR|GBP|JPY|CHF|AUD|NZD|MXN)\s*(?P<a1>\d[\d,]*\.\d{2})|(?P<a2>\d[\d,]*\.\d{2})\s*(?P<c2>USD|EUR|GBP|JPY|CHF|AUD|NZD|MXN))").unwrap()
});

impl StatementParser for RbcCreditCardParser {
    fn name(&self) -> &'static str {
        "rbc_credit_card"
    }

    fn version(&self) -> &'static str {
        "1.0.0"
    }

    fn detect(&self, input: &ParserInput) -> f32 {
        super::detect_pdf_input(input, |text| self.detect_pdf(input, text))
    }

    fn detect_pdf(&self, _input: &ParserInput, text: &str) -> f32 {
        let lower = text.to_ascii_lowercase();

        let is_rbc = lower.contains("rbc") || lower.contains("royal bank");
        if !is_rbc {
            return 0.0;
        }

        let has_card_brand = lower.contains("visa")
            || lower.contains("mastercard")
            || lower.contains("avion")
            || lower.contains("rewards+")
            || lower.contains("cash back");

        let has_card_markers = lower.contains("previous balance")
            || lower.contains("new balance")
            || lower.contains("minimum payment")
            || lower.contains("credit limit")
            || lower.contains("posting date")
            || lower.contains("transaction date");

        if has_card_brand && has_card_markers {
            0.97
        } else if lower.contains("previous balance") && lower.contains("new balance") {
            0.92
        } else if has_card_brand
            && !lower.contains("details of your account activity")
            && !(lower.contains("withdrawals") && lower.contains("deposits"))
            && !lower.contains("cheques & debits")
        {
            0.86
        } else {
            0.0
        }
    }

    fn parse(&self, input: &ParserInput) -> Result<StatementResult> {
        self.parse_pdf(input, &super::pdf::extract_statement_pdf(input)?)
    }

    fn parse_pdf(&self, input: &ParserInput, doc: &PdfDocumentData) -> Result<StatementResult> {
        let mut warnings = Vec::new();

        // Pass 1: Read uncropped rows (only dropping left-margin printer codes) to extract metadata,
        // summary balances (which may sit inside the right-hand panel), and right-panel x-bound.
        let mut uncropped_pages: Vec<Vec<PdfRow>> = Vec::with_capacity(doc.page_count);
        for (page_idx, page_spans) in doc.pages.iter().enumerate() {
            let page_num = page_idx + 1;
            uncropped_pages.push(group_spans_into_rows(
                page_spans,
                page_num,
                3.0,
                Some(25.0),
                None,
            ));
        }

        let (period_start, period_end) =
            extract_card_period(&uncropped_pages).ok_or_else(|| {
                FinanceError::Parse(format!(
                    "Could not extract statement period from RBC credit card PDF '{}'.",
                    input.filename
                ))
            })?;

        let last4 = extract_card_last4(&uncropped_pages).unwrap_or_else(|| {
            warnings.push("Could not locate credit card last 4 digits; defaulting to 0000".into());
            "0000".to_string()
        });

        let (previous_balance, new_balance) = extract_card_balances(&uncropped_pages);
        let x_max_crop = detect_right_panel_x_max(&uncropped_pages);

        // Pass 2: Re-group rows with right-hand panel cropped out so rewards/payment-due/rates
        // never leak into transaction parsing.
        let mut cropped_pages: Vec<Vec<PdfRow>> = Vec::with_capacity(doc.page_count);
        for (page_idx, page_spans) in doc.pages.iter().enumerate() {
            let page_num = page_idx + 1;
            cropped_pages.push(group_spans_into_rows(
                page_spans,
                page_num,
                3.0,
                Some(25.0),
                Some(x_max_crop),
            ));
        }

        let mut cols = CardColumns::default();
        let mut transactions: Vec<RawTransaction> = Vec::new();

        for page_rows in &cropped_pages {
            let mut in_table = false;

            for (idx, row) in page_rows.iter().enumerate() {
                let row_text = row.text();
                let lower = row_text.to_ascii_lowercase();

                if let Some(detected) = detect_card_header_row(row) {
                    cols = detected;
                    if !lower.contains("date")
                        && page_rows.get(idx + 1).is_some_and(|next| {
                            (row.y - next.y).abs() < 15.0
                                && next.text().to_ascii_lowercase().contains("date")
                        })
                    {
                        if let Some(post_x) = cols.post_date_x {
                            cols.desc_x = post_x + 33.0;
                        }
                    }
                    in_table = true;
                    continue;
                }

                // Multi-cardholder section headers or subtotals keep table parsing active
                // for subsequent cardholders, without attaching to prior transactions.
                if is_card_section_or_subtotal(&lower) {
                    continue;
                }

                if is_card_summary_or_footer(&lower) {
                    in_table = false;
                    continue;
                }

                if !in_table {
                    continue;
                }

                // Split row spans into date region, description region, and amount region
                let desc_start = (cols.desc_x - 8.0).max(cols.txn_date_x + 40.0);
                let amount_min = (cols.amount_x - 45.0).max(desc_start + 60.0);

                let mut txn_date_parts: Vec<&str> = Vec::new();
                let mut post_date_parts: Vec<&str> = Vec::new();
                let mut desc_parts: Vec<&str> = Vec::new();
                let mut amount_spans: Vec<&PositionedSpan> = Vec::new();

                for span in &row.spans {
                    if span.x < desc_start {
                        if let Some(post_x) = cols.post_date_x {
                            if span.x < post_x - 6.0 {
                                txn_date_parts.push(span.text.trim());
                            } else {
                                post_date_parts.push(span.text.trim());
                            }
                        } else {
                            txn_date_parts.push(span.text.trim());
                        }
                    } else if span.x >= amount_min {
                        amount_spans.push(span);
                    } else {
                        desc_parts.push(span.text.trim());
                    }
                }

                let raw_amount = parse_card_amount_spans(&amount_spans, &mut desc_parts);

                // Parse transaction & posting dates
                let txn_md = extract_month_days(&txn_date_parts.join(" "));
                let post_md = extract_month_days(&post_date_parts.join(" "));

                let (txn_date_opt, post_date_opt) = if cols.post_date_x.is_some() {
                    let td = txn_md.first().and_then(|&(m, d)| {
                        assign_year_with_rollover(m, d, period_start, period_end)
                    });
                    let pd = post_md.first().and_then(|&(m, d)| {
                        assign_year_with_rollover(m, d, period_start, period_end)
                    });
                    if td.is_none() && txn_md.is_empty() && pd.is_some() {
                        // Single date printed in posting date column (e.g., Interest Charge)
                        (pd, None)
                    } else {
                        (td, pd)
                    }
                } else {
                    let td = txn_md.first().and_then(|&(m, d)| {
                        assign_year_with_rollover(m, d, period_start, period_end)
                    });
                    let pd = txn_md.get(1).and_then(|&(m, d)| {
                        assign_year_with_rollover(m, d, period_start, period_end)
                    });
                    (td, pd)
                };

                let desc_text = collapse_whitespace(&desc_parts.join(" "));

                if let (Some(txn_date), Some(raw_cents)) = (txn_date_opt, raw_amount) {
                    // Positive on credit card statement = purchase/fee/interest -> negative cents.
                    // Negative or CR on statement = payment/credit/refund -> positive cents.
                    let is_credit_or_payment = raw_cents < 0;
                    let amount_cents =
                        normalize_sign(raw_cents, AccountType::CreditCard, is_credit_or_payment);

                    transactions.push(RawTransaction {
                        txn_date,
                        post_date: post_date_opt,
                        amount_cents,
                        raw_description: desc_text,
                        reference: None,
                        fx_amount: None,
                        fx_currency: None,
                        source_page: Some(row.page as i32),
                        source_line: Some(row.line_num as i32),
                        merchant_hint: None,
                        merchant_city: None,
                        merchant_province: None,
                        merchant_country: None,
                    });
                } else if txn_date_opt.is_some() {
                    warnings.push(format!(
                        "Skipped row on page {} line {}: no amount",
                        row.page, row.line_num
                    ));
                } else if raw_amount.is_some() {
                    warnings.push(format!(
                        "Skipped row on page {} line {}: no date",
                        row.page, row.line_num
                    ));
                } else if !desc_text.is_empty() {
                    // Continuation line beneath the last transaction
                    if let Some(last_txn) = transactions.last_mut() {
                        process_continuation_line(last_txn, &desc_text);
                    }
                }
            }
        }

        let (reconciled, reconciliation_diff_cents) = match (previous_balance, new_balance) {
            (Some(prev), Some(new_bal)) => {
                // Since purchases are negative and payments are positive in our ledger:
                // expected_new = previous_balance - sum(txn.amount_cents)
                let sum_txns: i64 = transactions.iter().map(|t| t.amount_cents).sum();
                let expected_new = prev - sum_txns;
                let diff = new_bal - expected_new;
                if diff != 0 {
                    warnings.push(format!(
                        "Reconciliation mismatch: previous {} - sum(txns) {} = {} != new balance {} (diff {} cents).",
                        prev, sum_txns, expected_new, new_bal, diff
                    ));
                }
                (diff == 0, Some(diff))
            }
            _ => {
                warnings.push(
                    "Missing Previous Balance or New Balance; statement could not be reconciled."
                        .into(),
                );
                (false, None)
            }
        };

        Ok(StatementResult {
            parser_name: self.name().to_string(),
            parser_version: self.version().to_string(),
            account: DetectedAccount {
                institution: "RBC".to_string(),
                account_type: AccountType::CreditCard,
                last4,
                currency: "CAD".to_string(),
            },
            period_start,
            period_end,
            opening_cents: previous_balance,
            closing_cents: new_balance,
            reconciled,
            reconciliation_diff_cents,
            transactions,
            warnings,
        })
    }
}

#[derive(Debug, Clone, Copy)]
struct CardColumns {
    txn_date_x: f32,
    post_date_x: Option<f32>,
    desc_x: f32,
    amount_x: f32,
}

impl Default for CardColumns {
    fn default() -> Self {
        Self {
            txn_date_x: 42.0,
            post_date_x: Some(95.0),
            desc_x: 150.0,
            amount_x: 360.0,
        }
    }
}

fn process_continuation_line(txn: &mut RawTransaction, line: &str) {
    // Extract 23-digit reference numbers cleanly into txn.reference without cluttering description
    if let Some(m) = REF_23_RE.find(line) {
        if txn.reference.is_none() {
            txn.reference = Some(m.as_str().to_string());
        }
        let remainder = collapse_whitespace(
            &REF_23_RE
                .replace_all(line, "")
                .replace("REF #", "")
                .replace("Ref #", "")
                .replace("REFERENCE", ""),
        );
        if !remainder.is_empty() && remainder != "#" && remainder != ":" {
            if !txn.raw_description.is_empty() {
                txn.raw_description.push(' ');
            }
            txn.raw_description.push_str(&remainder);
        }
        return;
    }

    // Check for foreign currency continuation detail
    if let Some(caps) = FX_LINE_RE.captures(line) {
        if txn.fx_amount.is_none() {
            let cur = caps
                .name("c1")
                .or_else(|| caps.name("c2"))
                .map(|m| m.as_str().to_ascii_uppercase());
            let amt = caps
                .name("a1")
                .or_else(|| caps.name("a2"))
                .and_then(|m| m.as_str().replace(',', "").parse::<f64>().ok());
            if let (Some(a), Some(c)) = (amt, cur) {
                txn.fx_amount = Some(a);
                txn.fx_currency = Some(c);
            }
        }
    }

    if !txn.raw_description.is_empty() {
        txn.raw_description.push(' ');
    }
    txn.raw_description.push_str(line);
}

fn parse_card_amount_spans<'a>(
    amount_spans: &[&'a PositionedSpan],
    desc_parts: &mut Vec<&'a str>,
) -> Option<i64> {
    if amount_spans.is_empty() {
        return None;
    }

    // Check if an amount span is followed immediately by a standalone "CR" or "-" token
    let mut parsed_amount: Option<i64> = None;
    let mut consumed_idx: Option<usize> = None;

    for (idx, span) in amount_spans.iter().enumerate().rev() {
        if let Some(cents) = parse_pdf_money_cents(&span.text) {
            parsed_amount = Some(cents);
            consumed_idx = Some(idx);
            break;
        }
    }

    if let (Some(mut cents), Some(amt_idx)) = (parsed_amount, consumed_idx) {
        let mut cr_idx: Option<usize> = None;
        if let Some(next_span) = amount_spans.get(amt_idx + 1) {
            let next_up = next_span.text.trim().to_ascii_uppercase();
            if next_up == "CR" || next_up == "-" {
                cents = -cents.abs();
                cr_idx = Some(amt_idx + 1);
            }
        }
        // Any non-amount spans to the left of the matched amount belong to Description
        for (i, span) in amount_spans.iter().enumerate() {
            if i < amt_idx && Some(i) != cr_idx {
                desc_parts.push(span.text.trim());
            }
        }
        return Some(cents);
    }

    for span in amount_spans {
        desc_parts.push(span.text.trim());
    }
    None
}

fn detect_right_panel_x_max(pages_rows: &[Vec<PdfRow>]) -> f32 {
    let mut amount_header_x: Option<f32> = None;
    let mut panel_header_x: Option<f32> = None;

    for page in pages_rows {
        for row in page {
            let row_low = row.text().to_ascii_lowercase();
            if (row_low.contains("transaction") || row_low.contains("posting"))
                && row_low.contains("amount")
            {
                for span in &row.spans {
                    if span.text.to_ascii_lowercase().contains("amount") {
                        amount_header_x = Some(span.x);
                    }
                }
            }

            for span in &row.spans {
                if span.x > 380.0 {
                    let s_low = span.text.to_ascii_lowercase();
                    if s_low.contains("minimum payment")
                        || s_low.contains("payment due")
                        || s_low.contains("credit limit")
                        || s_low.contains("available credit")
                        || s_low.contains("interest rate")
                        || s_low.contains("annual interest")
                        || s_low.contains("rewards")
                        || s_low.contains("avion points")
                        || s_low.contains("payment information")
                        || s_low.contains("important information")
                        || s_low.contains("statement summary")
                        || s_low.contains("calculating your")
                    {
                        panel_header_x = Some(panel_header_x.map_or(span.x, |cur| cur.min(span.x)));
                    }
                }
            }
        }
    }

    match (panel_header_x, amount_header_x) {
        (Some(px), Some(ax)) => (px - 4.0).min(420.0).max(ax + 42.0),
        (Some(px), None) => (px - 4.0).min(420.0),
        (None, Some(ax)) if ax <= 405.0 => 420.0,
        (None, Some(_)) => 585.0,
        (None, None) => 420.0,
    }
}

fn detect_card_header_row(row: &PdfRow) -> Option<CardColumns> {
    let lower = row.text().to_ascii_lowercase();
    let has_txn_or_date = lower.contains("transaction") || lower.contains("date");
    let has_desc = lower.contains("description") || lower.contains("activity");
    let has_amt = lower.contains("amount");

    if !(has_txn_or_date && has_desc && has_amt) {
        return None;
    }

    let mut cols = CardColumns::default();
    let mut seen_first_date = false;
    let mut found_post = false;

    for span in &row.spans {
        let s_low = span.text.to_ascii_lowercase();
        if (s_low.contains("transaction") || s_low == "date") && !seen_first_date {
            cols.txn_date_x = span.x;
            seen_first_date = true;
        } else if s_low.contains("posting") || (s_low == "date" && seen_first_date && !found_post) {
            cols.post_date_x = Some(span.x);
            found_post = true;
        } else if s_low.contains("description") || s_low.contains("activity") {
            cols.desc_x = span.x;
        } else if s_low.contains("amount") {
            cols.amount_x = span.x;
        }
    }

    if !found_post {
        // Check if transaction and posting headers weren't separated cleanly
        if !lower.contains("posting") {
            cols.post_date_x = None;
        }
    }

    Some(cols)
}

fn extract_card_period(pages_rows: &[Vec<PdfRow>]) -> Option<(NaiveDate, NaiveDate)> {
    for page in pages_rows {
        for row in page.iter().take(30) {
            if let Some(p) = parse_statement_period(&row.text()) {
                return Some(p);
            }
        }
        let joined = page
            .iter()
            .take(25)
            .map(|r| r.text())
            .collect::<Vec<_>>()
            .join(" ");
        if let Some(p) = parse_statement_period(&joined) {
            return Some(p);
        }
    }
    None
}

fn extract_card_last4(pages_rows: &[Vec<PdfRow>]) -> Option<String> {
    for page in pages_rows {
        for row in page {
            let text = row.text();
            if let Some(caps) = MASKED_CARD_RE.captures(&text) {
                if let Some(m) = caps.get(1) {
                    return Some(m.as_str().to_string());
                }
            }
            if let Some(caps) = CARD_LABEL_LAST4_RE.captures(&text) {
                if let Some(m) = caps.get(1) {
                    return Some(m.as_str().to_string());
                }
            }
        }
    }
    None
}

fn extract_card_balances(pages_rows: &[Vec<PdfRow>]) -> (Option<i64>, Option<i64>) {
    let mut prev_bal = None;
    let mut new_bal = None;

    for page in pages_rows {
        for (idx, row) in page.iter().enumerate() {
            let lower = row.text().to_ascii_lowercase();
            if prev_bal.is_none()
                && (lower.contains("previous balance")
                    || lower.contains("previous statement balance")
                    || lower.contains("previous account balance"))
            {
                prev_bal = find_balance_amount_near_label(
                    page,
                    idx,
                    &[
                        "previous balance",
                        "previous statement balance",
                        "previous account balance",
                    ],
                );
            }
            if new_bal.is_none()
                && (lower.contains("new balance")
                    || lower.contains("total balance")
                    || lower.contains("total account balance"))
                && !lower.contains("calculating your")
            {
                new_bal = find_balance_amount_near_label(
                    page,
                    idx,
                    &["new balance", "total balance", "total account balance"],
                );
            }
        }
    }
    (prev_bal, new_bal)
}

fn find_balance_amount_near_label(
    page_rows: &[PdfRow],
    row_idx: usize,
    labels: &[&str],
) -> Option<i64> {
    let row = &page_rows[row_idx];
    let label_span = row.spans.iter().find(|s| {
        let low = s.text.to_ascii_lowercase();
        labels.iter().any(|lbl| low.contains(lbl))
    })?;
    let label_x = label_span.x;

    // Look for money on the same row to the right of the label (and in the same horizontal panel)
    let in_right_panel = label_x >= 380.0;
    let same_row_money: Vec<&PositionedSpan> = row
        .spans
        .iter()
        .filter(|s| s.x >= label_x)
        .filter(|s| {
            if in_right_panel {
                s.x >= 380.0
            } else {
                s.x < 420.0
            }
        })
        .filter(|s| parse_pdf_money_cents(&s.text).is_some())
        .collect();

    if let Some(first_money) = same_row_money.first() {
        return parse_pdf_money_cents(&first_money.text);
    }

    // Fallback: look one or two rows underneath if label and value are stacked vertically
    for next_row in page_rows.iter().skip(row_idx + 1).take(2) {
        if (row.y - next_row.y).abs() > 24.0 {
            break;
        }
        for s in &next_row.spans {
            if s.x >= label_x - 20.0
                && (if in_right_panel {
                    s.x >= 380.0
                } else {
                    s.x < 420.0
                })
            {
                if let Some(cents) = parse_pdf_money_cents(&s.text) {
                    return Some(cents);
                }
            }
        }
    }
    None
}

fn is_card_section_or_subtotal(lower: &str) -> bool {
    lower.contains("subtotal")
        || lower.contains("card number")
        || lower.contains("payments & credits")
        || lower.contains("purchases & debits")
        || lower.contains("cash advances")
        || lower.contains("total account activity")
        || lower.contains("total new balance")
        || lower.starts_with("page ")
        || (lower.contains("page ") && lower.contains(" of "))
        || lower.trim() == "($)"
}

fn is_card_summary_or_footer(lower: &str) -> bool {
    lower.contains("calculating your")
        || lower.contains("important information")
        || lower.contains("interest rate summary")
        || lower.contains("time to pay")
        || lower.contains("please detach")
        || lower.contains("dividing the converted canadian dollar")
        || lower.contains("original benchmark rate")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::pdf::test_pdf_builder::build_test_pdf;

    fn make_rbc_credit_card_pdf() -> Vec<u8> {
        build_test_pdf(vec![vec![
            (50.0, 750.0, "RBC Avion Visa Infinite"),
            (50.0, 732.0, "4512 34** **** 5678"),
            (50.0, 714.0, "STATEMENT FROM DEC 18, 2023 TO JAN 17, 2024"),
            // Right-hand panel (x > 420)
            (430.0, 750.0, "STATEMENT SUMMARY"),
            (430.0, 732.0, "Previous Balance"),
            (525.0, 732.0, "$1,000.00"),
            (430.0, 714.0, "New Balance"),
            (525.0, 714.0, "$662.50"),
            (430.0, 690.0, "Minimum Payment"),
            (525.0, 690.0, "$10.00"),
            (430.0, 672.0, "Credit Limit"),
            (515.0, 672.0, "$15,000.00"),
            (430.0, 654.0, "Avion Points"),
            (515.0, 654.0, "42,500"),
            // Transaction table headers (left panel <= 420)
            (42.0, 640.0, "TRANSACTION DATE"),
            (95.0, 640.0, "POSTING DATE"),
            (150.0, 640.0, "ACTIVITY DESCRIPTION"),
            (360.0, 640.0, "AMOUNT ($)"),
            // Cardholder 1
            (42.0, 618.0, "JANE DOE  CARD NUMBER 4512 34** **** 5678"),
            (42.0, 600.0, "DEC 20"),
            (95.0, 600.0, "DEC 22"),
            (150.0, 600.0, "SAVE-ON-FOODS #988 VANCOUVER BC"),
            (365.0, 600.0, "$120.50"),
            (150.0, 586.0, "74512343295001234567890"),
            (430.0, 600.0, "Interest Rate 20.99%"),
            // Payment with CR
            (42.0, 566.0, "DEC 28"),
            (95.0, 566.0, "DEC 29"),
            (150.0, 566.0, "PAYMENT - THANK YOU"),
            (360.0, 566.0, "-$500.00"),
            // Cardholder 2 across Jan rollover
            (42.0, 540.0, "SUBTOTAL FOR JANE DOE -$379.50"),
            (42.0, 522.0, "JOHN DOE  CARD NUMBER 4512 34** **** 9012"),
            (42.0, 504.0, "JAN 03"),
            (95.0, 504.0, "JAN 05"),
            (150.0, 504.0, "STARBUCKS COFFEE #4012"),
            (368.0, 504.0, "$42.00"),
            (150.0, 490.0, "TORONTO ON"),
            (150.0, 476.0, "74512344005009876543210"),
            // Currency conversion disclosure printed after the transaction table.
            (42.0, 458.0, "Dividing the Converted Canadian Dollar (CAD) Amount, Rounded to the Nearest Cent, by the Transaction Currency Amount."),
        ]])
    }

    #[test]
    fn parses_rbc_credit_card_crops_right_panel_extracts_23_digit_ref_and_reconciles() {
        let pdf = make_rbc_credit_card_pdf();
        let parser = RbcCreditCardParser;
        let input = ParserInput::from_bytes("rbc_avion_jan2024.pdf", pdf);
        assert!(parser.detect(&input) >= 0.95);

        let res = parser.parse(&input).unwrap();
        assert_eq!(res.account.institution, "RBC");
        assert_eq!(res.account.account_type, AccountType::CreditCard);
        assert_eq!(res.account.last4, "5678");
        assert_eq!(
            res.period_start,
            NaiveDate::from_ymd_opt(2023, 12, 18).unwrap()
        );
        assert_eq!(
            res.period_end,
            NaiveDate::from_ymd_opt(2024, 1, 17).unwrap()
        );
        assert_eq!(res.opening_cents, Some(100_000));
        assert_eq!(res.closing_cents, Some(66_250));
        assert!(res.reconciled);
        assert_eq!(res.reconciliation_diff_cents, Some(0));
        assert_eq!(res.transactions.len(), 3);

        // Purchase -> negative cents, 23-digit reference separated from description
        let t0 = &res.transactions[0];
        assert_eq!(t0.txn_date, NaiveDate::from_ymd_opt(2023, 12, 20).unwrap());
        assert_eq!(
            t0.post_date,
            Some(NaiveDate::from_ymd_opt(2023, 12, 22).unwrap())
        );
        assert_eq!(t0.amount_cents, -12_050);
        assert_eq!(t0.reference.as_deref(), Some("74512343295001234567890"));
        assert!(!t0.raw_description.contains("74512343295001234567890"));
        assert!(!t0.raw_description.contains("20.99%"));

        // Payment -> positive cents
        let t1 = &res.transactions[1];
        assert_eq!(t1.amount_cents, 50_000);

        // Second cardholder across Dec -> Jan rollover with wrapped city line + 23-digit ref
        let t2 = &res.transactions[2];
        assert_eq!(t2.txn_date, NaiveDate::from_ymd_opt(2024, 1, 3).unwrap());
        assert_eq!(
            t2.post_date,
            Some(NaiveDate::from_ymd_opt(2024, 1, 5).unwrap())
        );
        assert_eq!(t2.amount_cents, -4_200);
        assert_eq!(t2.raw_description, "STARBUCKS COFFEE #4012 TORONTO ON");
        assert_eq!(t2.reference.as_deref(), Some("74512344005009876543210"));
        assert!(!t2
            .raw_description
            .contains("Dividing the Converted Canadian Dollar"));
    }

    #[test]
    fn partial_rows_missing_date_or_amount_emit_warnings_not_txns() {
        let pdf = build_test_pdf(vec![vec![
            (50.0, 750.0, "RBC Avion Visa Infinite"),
            (50.0, 732.0, "4512 34** **** 5678"),
            (50.0, 714.0, "STATEMENT FROM DEC 18, 2023 TO JAN 17, 2024"),
            (430.0, 750.0, "STATEMENT SUMMARY"),
            (430.0, 732.0, "Previous Balance"),
            (525.0, 732.0, "$1,000.00"),
            (430.0, 714.0, "New Balance"),
            (525.0, 714.0, "$662.50"),
            (42.0, 640.0, "TRANSACTION DATE"),
            (95.0, 640.0, "POSTING DATE"),
            (150.0, 640.0, "ACTIVITY DESCRIPTION"),
            (360.0, 640.0, "AMOUNT ($)"),
            (42.0, 600.0, "DEC 20"),
            (95.0, 600.0, "DEC 22"),
            (150.0, 600.0, "SAVE-ON-FOODS #988 VANCOUVER BC"),
            (365.0, 600.0, "$120.50"),
            // Date but no amount -> "no amount" warning
            (42.0, 584.0, "DEC 24"),
            (95.0, 584.0, "DEC 26"),
            (150.0, 584.0, "MYSTERY HOLD"),
            // Amount but no date -> "no date" warning
            (150.0, 570.0, "ORPHAN CHARGE"),
            (365.0, 570.0, "$9.99"),
        ]]);
        let input = ParserInput::from_bytes("rbc_avion_partial.pdf", pdf);
        let res = RbcCreditCardParser.parse(&input).unwrap();
        assert_eq!(res.transactions.len(), 1);
        assert!(
            res.warnings
                .iter()
                .any(|w| w.contains("no amount") && w.contains("page 1")),
            "{:?}",
            res.warnings
        );
        assert!(
            res.warnings
                .iter()
                .any(|w| w.contains("no date") && w.contains("page 1")),
            "{:?}",
            res.warnings
        );
    }

    #[test]
    fn deposit_statement_mentioning_a_card_payment_is_not_detected_as_card() {
        let pdf = build_test_pdf(vec![vec![
            (50.0, 740.0, "RBC Royal Bank"),
            (50.0, 722.0, "Your account statement"),
            (50.0, 704.0, "Account number: 01111-2223334"),
            (50.0, 686.0, "From Jun 1, 2024 to Jun 30, 2024"),
            (50.0, 610.0, "Date"),
            (110.0, 610.0, "Description"),
            (350.0, 610.0, "Withdrawals ($)"),
            (430.0, 610.0, "Deposits ($)"),
            (505.0, 610.0, "Balance ($)"),
            (50.0, 585.0, "10 Jun"),
            (110.0, 585.0, "Online Banking Payment - VISA"),
            (360.0, 585.0, "200.00"),
            (505.0, 585.0, "2,800.00"),
        ]]);
        let input = ParserInput::from_bytes("statement.pdf", pdf);
        assert_eq!(RbcCreditCardParser.detect(&input), 0.0);
        let scores = crate::import::detect_best_parser(&input);
        assert!(scores[0].1 < 0.8, "unexpected auto-selection: {:?}", scores);
    }
}
