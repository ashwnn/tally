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

pub struct RbcSavingsParser;

static ACCOUNT_NUM_RE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)(?:account\s*(?:number|no\.?|#)?\s*:?\s*)([0-9Xx*•\- ]{5,})").unwrap()
});
static RBC_ACCT_DIGITS_RE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\b\d{5}[- ]\d{3}[- ]?\d{3,4}\b|\b\d{5}[- ]\d{7}\b").unwrap());

impl StatementParser for RbcSavingsParser {
    fn name(&self) -> &'static str {
        "rbc_savings"
    }

    fn version(&self) -> &'static str {
        "1.0.0"
    }

    fn detect(&self, input: &ParserInput) -> f32 {
        detect_rbc_deposit(input, AccountType::Savings)
    }

    fn detect_pdf(&self, _input: &ParserInput, text: &str) -> f32 {
        score_rbc_deposit(text, AccountType::Savings)
    }

    fn parse(&self, input: &ParserInput) -> Result<StatementResult> {
        self.parse_pdf(input, &super::pdf::extract_statement_pdf(input)?)
    }

    fn parse_pdf(&self, input: &ParserInput, doc: &PdfDocumentData) -> Result<StatementResult> {
        parse_rbc_deposit_statement(
            self.name(),
            self.version(),
            input,
            doc,
            AccountType::Savings,
        )
    }
}

/// Shared detection logic for RBC deposit accounts (Savings vs Chequing).
pub(crate) fn detect_rbc_deposit(input: &ParserInput, target: AccountType) -> f32 {
    super::detect_pdf_input(input, |text| score_rbc_deposit(text, target))
}

pub(crate) fn score_rbc_deposit(text: &str, target: AccountType) -> f32 {
    let lower = text.to_ascii_lowercase();

    let is_rbc = lower.contains("rbc") || lower.contains("royal bank");
    if !is_rbc {
        return 0.0;
    }

    // Reject credit card statements cleanly
    let looks_like_card = (lower.contains("previous balance") && lower.contains("new balance"))
        || lower.contains("minimum payment")
        || lower.contains("credit limit");
    if looks_like_card {
        return 0.0;
    }

    let has_table_markers = has_deposit_columns(&lower) && lower.contains("balance");

    // Inspect page 1 header/top lines before transaction list so transfer descriptions
    // mentioning another account type don't skew classification.
    let header_lower = text
        .lines()
        .take_while(|l| {
            let low = l.to_ascii_lowercase();
            !has_deposit_columns(&low)
        })
        .take(12)
        .collect::<Vec<_>>()
        .join("\n")
        .to_ascii_lowercase();

    let header_savings = header_lower.contains("esavings")
        || header_lower.contains("high interest")
        || header_lower.contains("savings");
    let header_chequing = header_lower.contains("chequing")
        || header_lower.contains("your rbc personal banking")
        || header_lower.contains("day to day banking")
        || header_lower.contains("signature no limit")
        || header_lower.contains("advantage banking")
        || header_lower.contains("vip banking")
        || header_lower.contains("student banking");

    let body_savings = lower.contains("high interest esavings")
        || lower.contains("esavings")
        || lower.contains("day to day savings")
        || lower.contains("savings account");
    let body_chequing = lower.contains("chequing")
        || lower.contains("day to day banking")
        || lower.contains("signature no limit")
        || lower.contains("advantage banking")
        || lower.contains("vip banking");

    match target {
        AccountType::Savings => {
            if header_savings && has_table_markers && !header_chequing {
                0.97
            } else if header_savings && !header_chequing {
                0.90
            } else if body_savings && has_table_markers && !header_chequing {
                0.91
            } else if header_chequing {
                0.08
            } else if has_table_markers {
                0.40
            } else {
                0.15
            }
        }
        AccountType::Chequing => {
            if header_chequing && has_table_markers && !header_savings {
                0.97
            } else if header_chequing && !header_savings {
                0.90
            } else if body_chequing && has_table_markers && !header_savings {
                0.91
            } else if header_savings {
                0.08
            } else if has_table_markers {
                0.45
            } else {
                0.15
            }
        }
        _ => 0.0,
    }
}

fn has_deposit_columns(lower: &str) -> bool {
    (lower.contains("withdrawals") || lower.contains("debits"))
        && (lower.contains("deposits") || lower.contains("credits"))
}

#[derive(Debug, Clone, Copy)]
struct DepositColumns {
    date_x: f32,
    desc_x: f32,
    withdraw_center: f32,
    deposit_center: f32,
    balance_center: f32,
    numeric_x_min: f32,
}

impl Default for DepositColumns {
    fn default() -> Self {
        Self {
            date_x: 45.0,
            desc_x: 105.0,
            withdraw_center: 370.0,
            deposit_center: 445.0,
            balance_center: 525.0,
            numeric_x_min: 305.0,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum DepositMoneyCol {
    Withdraw,
    Deposit,
    Balance,
}

#[derive(Debug, Clone)]
struct PendingTxn {
    txn_date: NaiveDate,
    amount_cents: Option<i64>,
    raw_description: String,
    source_page: i32,
    source_line: i32,
}

/// Shared parser engine for RBC Savings & RBC Chequing deposit PDF statements.
pub(crate) fn parse_rbc_deposit_statement(
    parser_name: &str,
    parser_version: &str,
    input: &ParserInput,
    doc: &PdfDocumentData,
    account_type: AccountType,
) -> Result<StatementResult> {
    let mut warnings = Vec::new();

    // Continuation pages can start their transaction date column near x = 16.
    let mut pages_rows: Vec<Vec<PdfRow>> = Vec::with_capacity(doc.page_count);
    for (page_idx, page_spans) in doc.pages.iter().enumerate() {
        let page_num = page_idx + 1;
        let rows = group_spans_into_rows(
            page_spans,
            page_num,
            3.0,
            Some(if page_idx == 0 { 35.0 } else { 12.0 }),
            None,
        );
        pages_rows.push(rows);
    }

    let (period_start, period_end) = extract_period_from_pages(&pages_rows).ok_or_else(|| {
        FinanceError::Parse(format!(
            "Could not extract statement period from {} '{}'.",
            account_type.label(),
            input.filename
        ))
    })?;

    let last4 = extract_deposit_account_last4(&pages_rows).unwrap_or_else(|| {
        warnings.push("Could not locate account number; defaulting last4 to 0000".into());
        "0000".to_string()
    });

    let (mut opening_cents, mut closing_cents) = extract_summary_balances(&pages_rows);

    let mut cols = DepositColumns::default();
    let mut transactions: Vec<RawTransaction> = Vec::new();
    let mut pending: Option<PendingTxn> = None;
    let mut current_date: Option<NaiveDate> = None;

    for page_rows in &pages_rows {
        let mut in_table = false;

        for (row_idx, row) in page_rows.iter().enumerate() {
            let row_text = row.text();
            let lower = row_text.to_ascii_lowercase();

            if let Some(detected_cols) = detect_deposit_header_row(row) {
                cols = detected_cols;
                in_table = true;
                continue;
            }

            if is_deposit_footer_or_boilerplate(row, &lower) || is_page_counter(&lower) {
                if lower.contains("closing balance") {
                    if closing_cents.is_none() {
                        closing_cents = last_money_in_row(row);
                    }
                    if let Some(p) = pending.take() {
                        finalize_pending(p, &mut transactions, &mut warnings);
                    }
                    in_table = false;
                } else if lower.contains("opening balance") && opening_cents.is_none() {
                    opening_cents = last_money_in_row(row);
                }
                continue;
            }

            if !in_table {
                continue;
            }

            if lower.contains("opening balance") {
                if opening_cents.is_none() {
                    opening_cents = last_money_in_row(row);
                }
                if let Some(p) = pending.take() {
                    finalize_pending(p, &mut transactions, &mut warnings);
                }
                continue;
            }
            if lower.contains("closing balance") {
                if closing_cents.is_none() {
                    closing_cents = last_money_in_row(row);
                }
                if let Some(p) = pending.take() {
                    finalize_pending(p, &mut transactions, &mut warnings);
                }
                in_table = false;
                continue;
            }

            let desc_boundary = (cols.desc_x - 8.0).max(cols.date_x + 25.0);
            let mut date_parts = Vec::new();
            let mut desc_parts = Vec::new();
            let mut withdraw_cents: Option<i64> = None;
            let mut deposit_cents: Option<i64> = None;

            for span in &row.spans {
                if span.x < desc_boundary {
                    date_parts.push(span.text.trim());
                } else if span.x >= cols.numeric_x_min {
                    if let Some(cents) = parse_pdf_money_cents(&span.text) {
                        match classify_money_span(span, &cols) {
                            DepositMoneyCol::Withdraw => {
                                withdraw_cents = Some(cents);
                            }
                            DepositMoneyCol::Deposit => {
                                deposit_cents = Some(cents);
                            }
                            DepositMoneyCol::Balance => {}
                        }
                    } else {
                        desc_parts.push(span.text.trim());
                    }
                } else {
                    desc_parts.push(span.text.trim());
                }
            }

            let date_str = date_parts.join(" ");
            let parsed_md = extract_month_days(&date_str);
            let row_date = parsed_md
                .first()
                .and_then(|&(m, d)| assign_year_with_rollover(m, d, period_start, period_end));

            let desc_text = {
                let mut owned: Vec<String> = Vec::new();
                if row_date.is_none() && !date_str.trim().is_empty() {
                    owned.push(date_str.trim().to_string());
                }
                for s in &desc_parts {
                    if !s.is_empty() {
                        owned.push((*s).to_string());
                    }
                }
                collapse_whitespace(&owned.join(" "))
            };

            let row_amount = if let Some(w) = withdraw_cents {
                Some(normalize_sign(w, account_type, false))
            } else {
                deposit_cents.map(|d| normalize_sign(d, account_type, true))
            };

            if withdraw_cents.is_some() && deposit_cents.is_some() {
                warnings.push(format!(
                    "Page {} line {}: row had both withdrawal and deposit values; prioritized withdrawal.",
                    row.page, row.line_num
                ));
            }

            match (row_date, row_amount) {
                (Some(d), Some(amt)) => {
                    current_date = Some(d);
                    if let Some(p) = pending.take() {
                        finalize_pending(p, &mut transactions, &mut warnings);
                    }
                    pending = Some(PendingTxn {
                        txn_date: d,
                        amount_cents: Some(amt),
                        raw_description: desc_text,
                        source_page: row.page as i32,
                        source_line: row.line_num as i32,
                    });
                }
                (Some(d), None) => {
                    current_date = Some(d);
                    if !desc_text.is_empty() {
                        if let Some(p) = pending.take() {
                            finalize_pending(p, &mut transactions, &mut warnings);
                        }
                        pending = Some(PendingTxn {
                            txn_date: d,
                            amount_cents: None,
                            raw_description: desc_text,
                            source_page: row.page as i32,
                            source_line: row.line_num as i32,
                        });
                    }
                }
                (None, Some(amt)) => {
                    if let Some(ref mut p) = pending {
                        if p.amount_cents.is_none() {
                            p.amount_cents = Some(amt);
                            if !desc_text.is_empty() {
                                if !p.raw_description.is_empty() {
                                    p.raw_description.push(' ');
                                }
                                p.raw_description.push_str(&desc_text);
                            }
                            continue;
                        }
                    }
                    // Carry-forward date for same-day transactions omitting the Date column
                    if let Some(d) = current_date {
                        if let Some(p) = pending.take() {
                            finalize_pending(p, &mut transactions, &mut warnings);
                        }
                        pending = Some(PendingTxn {
                            txn_date: d,
                            amount_cents: Some(amt),
                            raw_description: desc_text,
                            source_page: row.page as i32,
                            source_line: row.line_num as i32,
                        });
                    } else {
                        warnings.push(format!(
                            "Page {} line {}: skipped amount row without active date ('{}').",
                            row.page, row.line_num, row_text
                        ));
                    }
                }
                (None, None) => {
                    // A new description at the column margin can start another
                    // same-day transaction whose amount is on the indented line below.
                    let starts_transaction = row
                        .spans
                        .first()
                        .is_some_and(|span| (span.x - cols.desc_x).abs() <= 4.0)
                        && page_rows.get(row_idx + 1).is_some_and(|next| {
                            next.spans.first().is_some_and(|span| {
                                span.x > cols.desc_x + 4.0 && span.x < cols.numeric_x_min
                            }) && next.spans.iter().any(|span| {
                                span.x >= cols.numeric_x_min
                                    && parse_pdf_money_cents(&span.text).is_some()
                                    && !matches!(
                                        classify_money_span(span, &cols),
                                        DepositMoneyCol::Balance
                                    )
                            })
                        });
                    if starts_transaction
                        && !desc_text.is_empty()
                        && pending.as_ref().is_some_and(|p| p.amount_cents.is_some())
                    {
                        let previous = pending.take().unwrap();
                        let txn_date = previous.txn_date;
                        finalize_pending(previous, &mut transactions, &mut warnings);
                        pending = Some(PendingTxn {
                            txn_date,
                            amount_cents: None,
                            raw_description: desc_text,
                            source_page: row.page as i32,
                            source_line: row.line_num as i32,
                        });
                    } else if !desc_text.is_empty() {
                        if let Some(ref mut p) = pending {
                            if !p.raw_description.is_empty() {
                                p.raw_description.push(' ');
                            }
                            p.raw_description.push_str(&desc_text);
                        }
                    }
                }
            }
        }
    }

    if let Some(p) = pending.take() {
        finalize_pending(p, &mut transactions, &mut warnings);
    }

    let (reconciled, reconciliation_diff_cents) = match (opening_cents, closing_cents) {
        (Some(open), Some(close)) => {
            let sum_txns: i64 = transactions.iter().map(|t| t.amount_cents).sum();
            let diff = close - (open + sum_txns);
            if diff != 0 {
                warnings.push(format!(
                    "Reconciliation mismatch: opening {} + sum(txns) {} != closing {} (diff {} cents).",
                    open, sum_txns, close, diff
                ));
            }
            (diff == 0, Some(diff))
        }
        _ => {
            warnings.push(
                "Missing opening or closing balance; statement could not be reconciled.".into(),
            );
            (false, None)
        }
    };

    Ok(StatementResult {
        parser_name: parser_name.to_string(),
        parser_version: parser_version.to_string(),
        account: DetectedAccount {
            institution: "RBC".to_string(),
            account_type,
            last4,
            currency: "CAD".to_string(),
        },
        period_start,
        period_end,
        opening_cents,
        closing_cents,
        reconciled,
        reconciliation_diff_cents,
        transactions,
        warnings,
    })
}

fn finalize_pending(
    p: PendingTxn,
    transactions: &mut Vec<RawTransaction>,
    warnings: &mut Vec<String>,
) {
    let Some(amount_cents) = p.amount_cents else {
        if !p.raw_description.is_empty() {
            warnings.push(format!(
                "Page {} line {}: dropped row without transaction amount ('{}').",
                p.source_page, p.source_line, p.raw_description
            ));
        }
        return;
    };
    transactions.push(RawTransaction {
        txn_date: p.txn_date,
        post_date: None,
        amount_cents,
        raw_description: collapse_whitespace(&p.raw_description),
        reference: None,
        fx_amount: None,
        fx_currency: None,
        source_page: Some(p.source_page),
        source_line: Some(p.source_line),
        merchant_hint: None,
        merchant_city: None,
        merchant_province: None,
        merchant_country: None,
    });
}

fn extract_period_from_pages(pages_rows: &[Vec<PdfRow>]) -> Option<(NaiveDate, NaiveDate)> {
    if let Some(page1) = pages_rows.first() {
        for row in page1 {
            if let Some(period) = parse_statement_period(&row.text()) {
                return Some(period);
            }
        }
        let top_joined = page1
            .iter()
            .take(20)
            .map(|r| r.text())
            .collect::<Vec<_>>()
            .join(" ");
        if let Some(period) = parse_statement_period(&top_joined) {
            return Some(period);
        }
    }
    for page in pages_rows.iter().skip(1) {
        for row in page {
            if let Some(period) = parse_statement_period(&row.text()) {
                return Some(period);
            }
        }
    }
    None
}

fn extract_deposit_account_last4(pages_rows: &[Vec<PdfRow>]) -> Option<String> {
    for page in pages_rows {
        for row in page.iter().take(25) {
            let text = row.text();
            if let Some(caps) = ACCOUNT_NUM_RE.captures(&text) {
                if let Some(m) = caps.get(1) {
                    let digits: String =
                        m.as_str().chars().filter(|c| c.is_ascii_digit()).collect();
                    if digits.len() >= 4 {
                        return Some(digits[digits.len() - 4..].to_string());
                    }
                }
            }
            if let Some(m) = RBC_ACCT_DIGITS_RE.find(&text) {
                let digits: String = m.as_str().chars().filter(|c| c.is_ascii_digit()).collect();
                if digits.len() >= 4 {
                    return Some(digits[digits.len() - 4..].to_string());
                }
            }
        }
    }
    None
}

fn extract_summary_balances(pages_rows: &[Vec<PdfRow>]) -> (Option<i64>, Option<i64>) {
    let mut opening = None;
    let mut closing = None;

    for page in pages_rows {
        for row in page {
            let text = row.text();
            let lower = text.to_ascii_lowercase();
            if opening.is_none()
                && (lower.contains("your opening balance") || lower.starts_with("opening balance"))
            {
                if let Some(val) = last_money_in_row(row) {
                    opening = Some(val);
                }
            }
            if closing.is_none()
                && (lower.contains("your closing balance") || lower.starts_with("closing balance"))
            {
                if let Some(val) = last_money_in_row(row) {
                    closing = Some(val);
                }
            }
        }
    }
    (opening, closing)
}

fn last_money_in_row(row: &PdfRow) -> Option<i64> {
    for span in row.spans.iter().rev() {
        if let Some(cents) = parse_pdf_money_cents(span.text.trim_start_matches('=').trim()) {
            return Some(cents);
        }
    }
    None
}

fn span_center_x(span: &PositionedSpan) -> f32 {
    span.x + (span.text.trim().len() as f32 * 5.2) * 0.5
}

fn detect_deposit_header_row(row: &PdfRow) -> Option<DepositColumns> {
    let lower = row.text().to_ascii_lowercase();
    if !((lower.contains("withdraw") || lower.contains("debit"))
        && (lower.contains("deposit") || lower.contains("credit"))
        && lower.contains("balance"))
        || row
            .spans
            .iter()
            .any(|span| parse_pdf_money_cents(&span.text).is_some())
    {
        return None;
    }

    let mut cols = DepositColumns::default();
    let mut found_w = false;
    let mut found_d = false;
    let mut found_b = false;

    for span in &row.spans {
        let s_low = span.text.to_ascii_lowercase();
        if s_low.contains("date") && !found_w {
            cols.date_x = span.x;
        } else if s_low.contains("description") || s_low.contains("details") {
            cols.desc_x = span.x;
        } else if s_low.contains("withdraw") || s_low.contains("debit") {
            cols.withdraw_center = span_center_x(span);
            cols.numeric_x_min = (span.x - 28.0).max(cols.desc_x + 40.0);
            found_w = true;
        } else if s_low.contains("deposit") || s_low.contains("credit") {
            cols.deposit_center = span_center_x(span);
            found_d = true;
        } else if s_low.contains("balance") {
            cols.balance_center = span_center_x(span);
            found_b = true;
        }
    }

    if found_w && found_d && found_b {
        Some(cols)
    } else {
        // Header row was combined into a single span; keep sensible defaults
        Some(DepositColumns::default())
    }
}

fn classify_money_span(span: &PositionedSpan, cols: &DepositColumns) -> DepositMoneyCol {
    let c = span_center_x(span);
    let dw = (c - cols.withdraw_center).abs();
    let dd = (c - cols.deposit_center).abs();
    let db = (c - cols.balance_center).abs();

    if dw <= dd && dw <= db {
        DepositMoneyCol::Withdraw
    } else if dd <= db {
        DepositMoneyCol::Deposit
    } else {
        DepositMoneyCol::Balance
    }
}

fn is_page_counter(text: &str) -> bool {
    text.split_once(" of ").is_some_and(|(page, total)| {
        page.parse::<usize>().is_ok() && total.parse::<usize>().is_ok()
    })
}

fn is_deposit_footer_or_boilerplate(row: &PdfRow, lower: &str) -> bool {
    let trimmed = lower.trim();
    if trimmed.is_empty()
        || trimmed
            .chars()
            .all(|c| matches!(c, '(' | ')' | '$' | ' ' | '-' | '_' | '•'))
    {
        return true;
    }
    // Page counters and running totals are never transactions even when they carry
    // a money value.
    if lower.starts_with("page ")
        || (lower.contains("page ") && lower.contains(" of "))
        || lower.contains("total deposits")
        || lower.contains("total withdrawals")
        || lower.contains("balance forward")
        || lower.contains("balance carried forward")
    {
        return true;
    }
    // A real transaction row can legitimately mention phrases like "Account fees";
    // the remaining boilerplate phrases only apply when the row carries no money.
    if row
        .spans
        .iter()
        .any(|s| parse_pdf_money_cents(&s.text).is_some())
    {
        return false;
    }
    lower.contains("continued on next page")
        || lower.contains("continued from previous page")
        || lower.contains("important information")
        || lower.contains("please check this statement")
        || lower.contains("account fees")
        || lower.contains("summary of your account")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::pdf::test_pdf_builder::build_test_pdf;

    fn make_rbc_savings_pdf() -> Vec<u8> {
        build_test_pdf(vec![vec![
            (15.0, 650.0, "PRINTER_CODE_LEFT_MARGIN_IGNORE"),
            (50.0, 740.0, "RBC Royal Bank"),
            (50.0, 722.0, "Your RBC High Interest eSavings Statement"),
            (50.0, 704.0, "Account number: 01234-5678901"),
            (50.0, 688.0, "From Sep 22, 2020 to Oct 5, 2020"),
            (50.0, 665.0, "Your opening balance on Sep 22, 2020"),
            (490.0, 665.0, "$1,000.00"),
            (50.0, 648.0, "Total deposits"),
            (430.0, 648.0, "+$500.25"),
            (50.0, 632.0, "Total withdrawals"),
            (360.0, 632.0, "-$125.00"),
            (50.0, 616.0, "Your closing balance on Oct 5, 2020"),
            (490.0, 616.0, "$1,375.25"),
            // Table header
            (50.0, 580.0, "Date"),
            (110.0, 580.0, "Description"),
            (350.0, 580.0, "Withdrawals ($)"),
            (430.0, 580.0, "Deposits ($)"),
            (505.0, 580.0, "Balance ($)"),
            // Opening balance row
            (50.0, 560.0, "22 Sep"),
            (110.0, 560.0, "Opening Balance"),
            (505.0, 560.0, "1,000.00"),
            // Transaction 1: deposit with wrapped continuation line
            (50.0, 540.0, "24 Sep"),
            (110.0, 540.0, "Online Transfer from Chequing"),
            (435.0, 540.0, "500.00"),
            (505.0, 540.0, "1,500.00"),
            (110.0, 526.0, "Ref #99887766"),
            // Transaction 2: withdrawal
            (50.0, 506.0, "01 Oct"),
            (110.0, 506.0, "Online Transfer to Chequing"),
            (360.0, 506.0, "125.00"),
            (505.0, 506.0, "1,375.00"),
            // Transaction 3: interest deposit
            (50.0, 486.0, "05 Oct"),
            (110.0, 486.0, "Deposit Interest"),
            (442.0, 486.0, "0.25"),
            (505.0, 486.0, "1,375.25"),
            // Closing balance row
            (50.0, 466.0, "05 Oct"),
            (110.0, 466.0, "Closing Balance"),
            (505.0, 466.0, "1,375.25"),
        ]])
    }

    #[test]
    fn transaction_wrapped_across_a_page_break_keeps_its_amount() {
        let header = |y: f32| {
            vec![
                (50.0, y, "Date"),
                (110.0, y, "Description"),
                (350.0, y, "Withdrawals ($)"),
                (430.0, y, "Deposits ($)"),
                (505.0, y, "Balance ($)"),
            ]
        };
        let mut page1 = vec![
            (50.0, 740.0, "RBC Royal Bank"),
            (50.0, 722.0, "Your RBC High Interest eSavings Statement"),
            (50.0, 704.0, "Account number: 01234-5678901"),
            (50.0, 688.0, "From May 1, 2024 to May 31, 2024"),
            (50.0, 665.0, "Your opening balance on May 1, 2024"),
            (490.0, 665.0, "$500.00"),
            (50.0, 648.0, "Your closing balance on May 31, 2024"),
            (490.0, 648.0, "$450.00"),
        ];
        page1.extend(header(610.0));
        page1.extend([
            (50.0, 100.0, "28 May"),
            (110.0, 100.0, "Online Transfer to Chequing"),
        ]);
        let mut page2 = vec![(50.0, 760.0, "Page 2 of 2")];
        page2.extend(header(720.0));
        page2.extend([
            (120.0, 700.0, "Ref 12345"),
            (360.0, 700.0, "50.00"),
            (505.0, 700.0, "450.00"),
        ]);
        let input = ParserInput::from_bytes("savings.pdf", build_test_pdf(vec![page1, page2]));
        let res = RbcSavingsParser.parse(&input).unwrap();
        assert_eq!(res.transactions.len(), 1, "{:?}", res.warnings);
        assert_eq!(res.transactions[0].amount_cents, -5_000);
        assert_eq!(
            res.transactions[0].txn_date,
            NaiveDate::from_ymd_opt(2024, 5, 28).unwrap()
        );
        assert_eq!(
            res.transactions[0].raw_description,
            "Online Transfer to Chequing Ref 12345"
        );
        assert!(res.reconciled);
    }

    #[test]
    fn detects_and_reconciles_rbc_savings_pdf() {
        let pdf = make_rbc_savings_pdf();
        let parser = RbcSavingsParser;
        let input = ParserInput::from_bytes("rbc_savings_oct2020.pdf", pdf);
        assert!(parser.detect(&input) >= 0.95);

        let res = parser.parse(&input).unwrap();
        assert_eq!(res.account.institution, "RBC");
        assert_eq!(res.account.account_type, AccountType::Savings);
        assert_eq!(res.account.last4, "8901");
        assert_eq!(
            res.period_start,
            NaiveDate::from_ymd_opt(2020, 9, 22).unwrap()
        );
        assert_eq!(
            res.period_end,
            NaiveDate::from_ymd_opt(2020, 10, 5).unwrap()
        );
        assert_eq!(res.opening_cents, Some(100_000));
        assert_eq!(res.closing_cents, Some(137_525));
        assert!(res.reconciled);
        assert_eq!(res.reconciliation_diff_cents, Some(0));
        assert_eq!(res.transactions.len(), 3);

        assert_eq!(res.transactions[0].amount_cents, 50_000);
        assert_eq!(
            res.transactions[0].raw_description,
            "Online Transfer from Chequing Ref #99887766"
        );
        assert_eq!(res.transactions[1].amount_cents, -12_500);
        assert_eq!(res.transactions[2].amount_cents, 25);
        assert!(!res
            .transactions
            .iter()
            .any(|t| t.raw_description.contains("PRINTER_CODE")));
    }

    #[test]
    fn transaction_described_as_account_fees_is_not_dropped_as_boilerplate() {
        let pdf = build_test_pdf(vec![vec![
            (50.0, 740.0, "RBC Royal Bank"),
            (50.0, 722.0, "Your RBC High Interest eSavings Statement"),
            (50.0, 704.0, "Account number: 01234-5678901"),
            (50.0, 688.0, "From Sep 22, 2020 to Oct 5, 2020"),
            (50.0, 665.0, "Your opening balance on Sep 22, 2020"),
            (490.0, 665.0, "$1,000.00"),
            (50.0, 616.0, "Your closing balance on Oct 5, 2020"),
            (490.0, 616.0, "$995.00"),
            (50.0, 580.0, "Date"),
            (110.0, 580.0, "Description"),
            (350.0, 580.0, "Withdrawals ($)"),
            (430.0, 580.0, "Deposits ($)"),
            (505.0, 580.0, "Balance ($)"),
            (50.0, 560.0, "22 Sep"),
            (110.0, 560.0, "Opening Balance"),
            (505.0, 560.0, "1,000.00"),
            // Real charge whose description contains "Account fees"
            (50.0, 540.0, "30 Sep"),
            (110.0, 540.0, "Account fees"),
            (360.0, 540.0, "5.00"),
            (505.0, 540.0, "995.00"),
            // Genuine boilerplate mention with no money value is still skipped
            (50.0, 520.0, "Account fees for the period are shown above"),
            (50.0, 500.0, "05 Oct"),
            (110.0, 500.0, "Closing Balance"),
            (505.0, 500.0, "995.00"),
        ]]);
        let input = ParserInput::from_bytes("rbc_savings_fees.pdf", pdf);
        let res = RbcSavingsParser.parse(&input).unwrap();
        assert_eq!(res.transactions.len(), 1, "{:?}", res.warnings);
        assert_eq!(res.transactions[0].amount_cents, -500);
        assert_eq!(res.transactions[0].raw_description, "Account fees");
        assert!(res.reconciled);
    }
}
