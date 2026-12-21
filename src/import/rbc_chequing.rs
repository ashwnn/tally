use super::pdf::PdfDocumentData;
use crate::error::Result;
use crate::import::rbc_savings::{
    detect_rbc_deposit, parse_rbc_deposit_statement, score_rbc_deposit,
};
use crate::import::{ParserInput, StatementParser, StatementResult};
use crate::models::AccountType;

pub struct RbcChequingParser;

impl StatementParser for RbcChequingParser {
    fn name(&self) -> &'static str {
        "rbc_chequing"
    }

    fn version(&self) -> &'static str {
        "1.0.0"
    }

    fn detect(&self, input: &ParserInput) -> f32 {
        detect_rbc_deposit(input, AccountType::Chequing)
    }

    fn detect_pdf(&self, _input: &ParserInput, text: &str) -> f32 {
        score_rbc_deposit(text, AccountType::Chequing)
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
            AccountType::Chequing,
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::import::pdf::test_pdf_builder::build_test_pdf;
    use chrono::NaiveDate;

    fn make_rbc_chequing_pdf() -> Vec<u8> {
        build_test_pdf(vec![vec![
            (18.0, 610.0, "SIDEWAYS_MARGIN_CODE_888"),
            (50.0, 742.0, "RBC Royal Bank"),
            (50.0, 724.0, "RBC Advantage Banking - Chequing Account"),
            (50.0, 706.0, "Account number: 05555-1234567"),
            (50.0, 688.0, "From December 20, 2023 to January 19, 2024"),
            (50.0, 665.0, "Your opening balance on Dec 20, 2023"),
            (490.0, 665.0, "$2,500.00"),
            (50.0, 648.0, "Your closing balance on Jan 19, 2024"),
            (490.0, 648.0, "$3,932.50"),
            // Table header
            (50.0, 610.0, "Date"),
            (110.0, 610.0, "Description"),
            (350.0, 610.0, "Withdrawals ($)"),
            (430.0, 610.0, "Deposits ($)"),
            (505.0, 610.0, "Balance ($)"),
            // Opening balance row
            (50.0, 590.0, "20 Dec"),
            (110.0, 590.0, "Opening Balance"),
            (505.0, 590.0, "2,500.00"),
            // Day 1: two transactions on 22 Dec (second omits date)
            (50.0, 570.0, "22 Dec"),
            (110.0, 570.0, "Direct Deposit - ACME CORP"),
            (432.0, 570.0, "2,000.00"),
            (505.0, 570.0, "4,500.00"),
            (110.0, 554.0, "Contactless Interac Purchase"),
            (356.0, 554.0, "55.50"),
            (505.0, 554.0, "4,444.50"),
            (110.0, 540.0, "SAVE-ON-FOODS #123 VANCOUVER"),
            // Day 2: year rollover to January
            (50.0, 518.0, "02 Jan"),
            (110.0, 518.0, "Online Banking Payment - RBC"),
            (356.0, 518.0, "500.00"),
            (505.0, 518.0, "3,944.50"),
            (110.0, 504.0, "AVION VISA"),
            // Day 2 second txn omitting date
            (110.0, 486.0, "Monthly Fee"),
            (360.0, 486.0, "12.00"),
            (505.0, 486.0, "3,932.50"),
            // Closing balance row
            (50.0, 466.0, "19 Jan"),
            (110.0, 466.0, "Closing Balance"),
            (505.0, 466.0, "3,932.50"),
        ]])
    }

    #[test]
    fn parses_rbc_chequing_with_date_carryforward_wrapped_lines_and_rollover() {
        let pdf = make_rbc_chequing_pdf();
        let parser = RbcChequingParser;
        let input = ParserInput::from_bytes("rbc_chequing_jan2024.pdf", pdf);
        assert!(parser.detect(&input) >= 0.95);

        let res = parser.parse(&input).unwrap();
        assert_eq!(res.account.institution, "RBC");
        assert_eq!(res.account.account_type, AccountType::Chequing);
        assert_eq!(res.account.last4, "4567");
        assert_eq!(res.opening_cents, Some(250_000));
        assert_eq!(res.closing_cents, Some(393_250));
        assert!(res.reconciled);
        assert_eq!(res.reconciliation_diff_cents, Some(0));
        assert_eq!(res.transactions.len(), 4);

        assert_eq!(
            res.transactions[0].txn_date,
            NaiveDate::from_ymd_opt(2023, 12, 22).unwrap()
        );
        assert_eq!(res.transactions[0].amount_cents, 200_000);

        // Second txn carries forward 2023-12-22 and merges wrapped merchant line
        assert_eq!(
            res.transactions[1].txn_date,
            NaiveDate::from_ymd_opt(2023, 12, 22).unwrap()
        );
        assert_eq!(res.transactions[1].amount_cents, -5_550);
        assert_eq!(
            res.transactions[1].raw_description,
            "Contactless Interac Purchase SAVE-ON-FOODS #123 VANCOUVER"
        );

        // Year rollover to 2024-01-02 + wrapped continuation
        assert_eq!(
            res.transactions[2].txn_date,
            NaiveDate::from_ymd_opt(2024, 1, 2).unwrap()
        );
        assert_eq!(res.transactions[2].amount_cents, -50_000);
        assert_eq!(
            res.transactions[2].raw_description,
            "Online Banking Payment - RBC AVION VISA"
        );

        // Second txn on 2024-01-02 omitting date
        assert_eq!(
            res.transactions[3].txn_date,
            NaiveDate::from_ymd_opt(2024, 1, 2).unwrap()
        );
        assert_eq!(res.transactions[3].amount_cents, -1_200);
    }

    #[test]
    fn parses_cheques_and_debits_deposits_and_credits_columns() {
        let pdf = build_test_pdf(vec![vec![
            (50.0, 742.0, "RBC Royal Bank"),
            (50.0, 724.0, "Your RBC personal banking account statement"),
            (50.0, 706.0, "Account number: 05555-7654321"),
            (50.0, 688.0, "From May 1, 2024 to May 31, 2024"),
            (50.0, 665.0, "Your opening balance on May 1, 2024"),
            (490.0, 665.0, "$1,000.00"),
            (50.0, 648.0, "Your closing balance on May 31, 2024"),
            (490.0, 648.0, "$1,650.00"),
            (50.0, 630.0, "Details of your account activity"),
            (50.0, 610.0, "Date"),
            (110.0, 610.0, "Description"),
            (330.0, 610.0, "Cheques & Debits ($)"),
            (420.0, 610.0, "Deposits & Credits ($)"),
            (515.0, 610.0, "Balance ($)"),
            (50.0, 590.0, "03 May"),
            (110.0, 590.0, "Payroll Deposit ACME CORP"),
            (440.0, 590.0, "1,000.00"),
            (515.0, 590.0, "2,000.00"),
            (50.0, 570.0, "15 May"),
            (110.0, 570.0, "Online Banking payment - VISA"),
            (350.0, 570.0, "350.00"),
            (515.0, 570.0, "1,650.00"),
        ]]);
        let input = ParserInput::from_bytes("statement.pdf", pdf);
        let scores = crate::import::detect_best_parser(&input);
        assert_eq!(scores[0].0, "rbc_chequing", "{:?}", scores);
        assert!(scores[0].1 >= 0.9 && scores[1].1 < 0.8, "{:?}", scores);

        let res = RbcChequingParser.parse(&input).unwrap();
        assert_eq!(res.transactions.len(), 2);
        assert_eq!(res.transactions[0].amount_cents, 100_000);
        assert_eq!(res.transactions[1].amount_cents, -35_000);
        assert!(res.reconciled, "{:?}", res.warnings);
    }

    #[test]
    fn gracefully_rejects_58_byte_server_error_file() {
        let server_err = b"Error 500: Unable to generate your PDF statement right now";
        assert_eq!(server_err.len(), 58);
        let parser = RbcChequingParser;
        let input = ParserInput::from_bytes("statement.pdf", server_err.to_vec());
        assert_eq!(parser.detect(&input), 0.0);
        let err = parser.parse(&input).unwrap_err();
        let msg = err.to_string();
        assert!(msg.contains("58 bytes"));
        assert!(msg.contains("missing %PDF- header"));
    }
}
