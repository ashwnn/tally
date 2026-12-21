use lopdf::content::{Content, Operation};
use lopdf::{dictionary, Document, Object, Stream};
use tally::import::amex_csv::AmexCsvParser;
use tally::import::rbc_chequing::RbcChequingParser;
use tally::import::rbc_credit_card::RbcCreditCardParser;
use tally::import::rbc_savings::RbcSavingsParser;
use tally::import::{ParserInput, StatementParser};

/// Helper that generates a real, valid, coordinate-positioned PDF in memory using `lopdf`.
fn build_positioned_pdf(pages: &[Vec<(f32, f32, &str)>]) -> Vec<u8> {
    let mut doc = Document::with_version("1.5");
    let pages_id = doc.new_object_id();
    let font_id = doc.add_object(dictionary! {
        "Type" => "Font",
        "Subtype" => "Type1",
        "BaseFont" => "Helvetica",
    });
    let resources_id = doc.add_object(dictionary! {
        "Font" => dictionary! {
            "F1" => font_id,
        },
    });

    let mut page_ids = Vec::new();
    for page_spans in pages {
        let mut ops = Vec::new();
        for &(x, y, text) in page_spans {
            ops.push(Operation::new("BT", vec![]));
            ops.push(Operation::new("Tf", vec!["F1".into(), 10.into()]));
            ops.push(Operation::new(
                "Tm",
                vec![1.into(), 0.into(), 0.into(), 1.into(), x.into(), y.into()],
            ));
            ops.push(Operation::new("Tj", vec![Object::string_literal(text)]));
            ops.push(Operation::new("ET", vec![]));
        }
        let content = Content { operations: ops };
        let stream = Stream::new(dictionary! {}, content.encode().unwrap());
        let content_id = doc.add_object(stream);
        let page_id = doc.add_object(dictionary! {
            "Type" => "Page",
            "Parent" => pages_id,
            "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
            "Resources" => resources_id,
            "Contents" => content_id,
        });
        page_ids.push(Object::Reference(page_id));
    }

    let pages_dict = dictionary! {
        "Type" => "Pages",
        "Kids" => page_ids.clone(),
        "Count" => page_ids.len() as i64,
    };
    doc.objects.insert(pages_id, Object::Dictionary(pages_dict));
    let catalog_id = doc.add_object(dictionary! {
        "Type" => "Catalog",
        "Pages" => pages_id,
    });
    doc.trailer.set("Root", catalog_id);

    let mut buf = Vec::new();
    doc.save_to(&mut buf).unwrap();
    buf
}

#[test]
fn snapshot_amex_canada_csv_fixture() {
    let bytes = include_bytes!("fixtures/amex_canada_jul2025.csv").to_vec();
    let input = ParserInput {
        filename: "Amex_Statement_2025-07-01.csv".into(),
        bytes,
        keep_full_addresses: false,
        max_statement_bytes: 25 * 1024 * 1024,
        max_pdf_pages: 100,
    };
    let parser = AmexCsvParser;
    assert!(parser.detect(&input) >= 0.9);
    let result = parser.parse(&input).unwrap();
    assert!(result.reconciled);
    assert_eq!(result.transactions.len(), 13);
    // Verify DoorDash trusted Address city ("VANCOUVER") over Description ("TORONT")
    assert_eq!(
        result.transactions[0].merchant_city.as_deref(),
        Some("VANCOUVER")
    );
    // Verify same-day repeat charges preserved with distinct references
    assert_eq!(
        result.transactions[3].reference.as_deref(),
        Some("320251610000001004")
    );
    assert_eq!(
        result.transactions[4].reference.as_deref(),
        Some("320251610000001005")
    );
    // Verify payment normalized to positive cents
    assert_eq!(result.transactions[12].amount_cents, 50_000);

    insta::assert_yaml_snapshot!("amex_canada_jul2025", result);
}

#[test]
fn snapshot_rbc_savings_pdf_reconciles_to_the_cent() {
    let pdf = build_positioned_pdf(&[vec![
        // Left-margin sideways printer code (x = 12, must be dropped!)
        (12.0, 500.0, "PRT-0019283-SIDEWAYS"),
        (50.0, 750.0, "RBC Royal Bank"),
        (50.0, 735.0, "RBC High Interest eSavings Statement"),
        (50.0, 720.0, "Account number: 00123-5021234"),
        (50.0, 705.0, "From September 22, 2020 to October 5, 2020"),
        // Summary box
        (50.0, 675.0, "Opening balance"),
        (240.0, 675.0, "$1,000.00"),
        (50.0, 660.0, "Total deposits"),
        (240.0, 660.0, "$250.50"),
        (50.0, 645.0, "Total withdrawals"),
        (240.0, 645.0, "$100.00"),
        (50.0, 630.0, "Closing balance"),
        (240.0, 630.0, "$1,150.50"),
        // Table Header
        (50.0, 595.0, "Date"),
        (120.0, 595.0, "Description"),
        (360.0, 595.0, "Withdrawals ($)"),
        (445.0, 595.0, "Deposits ($)"),
        (525.0, 595.0, "Balance ($)"),
        // Rows
        (120.0, 575.0, "Opening Balance"),
        (525.0, 575.0, "1,000.00"),
        (50.0, 555.0, "24 Sep"),
        (120.0, 555.0, "Find & Save from Deposit Account"),
        (445.0, 555.0, "250.00"),
        (525.0, 555.0, "1,250.00"),
        (50.0, 535.0, "30 Sep"),
        (120.0, 535.0, "Deposit Interest"),
        (445.0, 535.0, "0.50"),
        (525.0, 535.0, "1,250.50"),
        (50.0, 515.0, "02 Oct"),
        (120.0, 515.0, "Online Transfer to Chequing"),
        (360.0, 515.0, "100.00"),
        (525.0, 515.0, "1,150.50"),
        (120.0, 495.0, "Closing Balance"),
        (525.0, 495.0, "1,150.50"),
    ]]);

    let input = ParserInput {
        filename: "SAVINGS__1234_Statement-1234_2020-10-05.pdf".into(),
        bytes: pdf,
        keep_full_addresses: false,
        max_statement_bytes: 25 * 1024 * 1024,
        max_pdf_pages: 100,
    };
    let parser = RbcSavingsParser;
    assert!(parser.detect(&input) >= 0.85);
    let result = parser.parse(&input).unwrap();
    assert!(result.reconciled, "Expected exact cent reconciliation");
    assert_eq!(result.reconciliation_diff_cents, Some(0));
    assert_eq!(result.transactions.len(), 3);
    assert_eq!(result.account.last4, "1234");

    insta::assert_yaml_snapshot!("rbc_savings_1234", result);
}

#[test]
fn snapshot_rbc_chequing_pdf_carry_forward_and_wrapped_lines() {
    let pdf = build_positioned_pdf(&[vec![
        (10.0, 400.0, "SIDEWAYS-PRINTER-CODE"),
        (50.0, 750.0, "RBC Royal Bank"),
        (50.0, 735.0, "RBC Day to Day Banking Chequing Statement"),
        (50.0, 720.0, "Account number: 00123-1002345"),
        (50.0, 705.0, "From March 3, 2020 to April 3, 2020"),
        (50.0, 675.0, "Opening balance"),
        (240.0, 675.0, "$2,000.00"),
        (50.0, 660.0, "Closing balance"),
        (240.0, 660.0, "$4,246.00"),
        // Table headers
        (50.0, 610.0, "Date"),
        (120.0, 610.0, "Description"),
        (360.0, 610.0, "Withdrawals ($)"),
        (445.0, 610.0, "Deposits ($)"),
        (525.0, 610.0, "Balance ($)"),
        // Rows: two txns on 15 Mar (second omits date), plus wrapped description
        (50.0, 585.0, "15 Mar"),
        (120.0, 585.0, "Payroll Deposit"),
        (445.0, 585.0, "3,000.00"),
        (525.0, 585.0, "5,000.00"),
        (120.0, 572.0, "ACME CORP BIWEEKLY"),
        // Second txn same day (no date printed!)
        (120.0, 550.0, "Online Banking Payment AMEX"),
        (360.0, 550.0, "500.00"),
        (525.0, 550.0, "4,500.00"),
        (50.0, 525.0, "24 Mar"),
        (120.0, 525.0, "Find & Save to Savings"),
        (360.0, 525.0, "250.00"),
        (525.0, 525.0, "4,250.00"),
        (50.0, 505.0, "03 Apr"),
        (120.0, 505.0, "Monthly Fee"),
        (360.0, 505.0, "4.00"),
        (525.0, 505.0, "4,246.00"),
    ]]);

    let input = ParserInput {
        filename: "CHEQUING_2345_2020-04-03.pdf".into(),
        bytes: pdf,
        keep_full_addresses: false,
        max_statement_bytes: 25 * 1024 * 1024,
        max_pdf_pages: 100,
    };
    let parser = RbcChequingParser;
    assert!(parser.detect(&input) >= 0.85);
    let result = parser.parse(&input).unwrap();
    assert!(result.reconciled);
    assert_eq!(result.transactions.len(), 4);
    assert_eq!(
        result.transactions[0].txn_date,
        result.transactions[1].txn_date
    );
    assert!(result.transactions[0].raw_description.contains("ACME CORP"));

    insta::assert_yaml_snapshot!("rbc_chequing_2345", result);
}

#[test]
fn rbc_chequing_rejects_58_byte_server_error_gracefully() {
    let bytes = include_bytes!("fixtures/rbc_chequing_error.pdf").to_vec();
    let input = ParserInput {
        filename: "CHEQUING_2345_2020-04-03.pdf".into(),
        bytes,
        keep_full_addresses: false,
        max_statement_bytes: 25 * 1024 * 1024,
        max_pdf_pages: 100,
    };
    let parser = RbcChequingParser;
    assert!(parser.parse(&input).is_err());
}

#[test]
fn snapshot_rbc_credit_card_pdf_year_rollover_and_right_panel_crop() {
    let pdf = build_positioned_pdf(&[vec![
        (50.0, 755.0, "RBC Rewards+ Visa"),
        (
            50.0,
            740.0,
            "Statement from December 15, 2021 to January 14, 2022",
        ),
        (50.0, 725.0, "Card number: 4514 **** **** 3456"),
        (50.0, 705.0, "Previous Balance"),
        (200.0, 705.0, "$400.00"),
        (50.0, 690.0, "New Balance"),
        (200.0, 690.0, "$175.49"),
        // Right-hand summary panel that shares same y rows (x = 460 -> must be cropped!)
        (460.0, 650.0, "RBC Rewards Points Summary"),
        (460.0, 610.0, "Minimum Payment Due $10.00"),
        (460.0, 585.0, "Annual Interest Rate 20.99%"),
        // Transaction table header
        (45.0, 650.0, "TRANSACTION DATE"),
        (105.0, 650.0, "POSTING DATE"),
        (170.0, 650.0, "ACTIVITY DESCRIPTION"),
        (360.0, 650.0, "AMOUNT ($)"),
        // Transactions crossing year Dec 2021 -> Jan 2022 with 23-digit references
        (45.0, 625.0, "DEC 20"),
        (105.0, 625.0, "DEC 21"),
        (170.0, 625.0, "SAVE-ON-FOODS #987 BURNABY BC"),
        (360.0, 625.0, "$125.49"),
        (170.0, 613.0, "74512345678901234567890"),
        (45.0, 590.0, "DEC 28"),
        (105.0, 590.0, "DEC 29"),
        (170.0, 590.0, "PAYMENT - THANK YOU / PAIEMENT - MERCI"),
        (360.0, 590.0, "-$400.00"),
        (45.0, 565.0, "JAN 05"),
        (105.0, 565.0, "JAN 06"),
        (170.0, 565.0, "TRANSLINK COMPASS VANCOUVER BC"),
        (360.0, 565.0, "$50.00"),
        (170.0, 553.0, "74599999999999999999991"),
    ]]);

    let input = ParserInput {
        filename: "MasterCard_4567_2022-01-14.pdf".into(),
        bytes: pdf,
        keep_full_addresses: false,
        max_statement_bytes: 25 * 1024 * 1024,
        max_pdf_pages: 100,
    };
    let parser = RbcCreditCardParser;
    assert!(parser.detect(&input) >= 0.85);
    let result = parser.parse(&input).unwrap();
    assert!(
        result.reconciled,
        "Credit card statement must reconcile to the cent"
    );
    assert_eq!(result.reconciliation_diff_cents, Some(0));
    assert_eq!(result.account.last4, "3456");
    assert_eq!(result.transactions.len(), 3);
    assert_eq!(result.transactions[0].txn_date.to_string(), "2021-12-20");
    assert_eq!(
        result.transactions[0].reference.as_deref(),
        Some("74512345678901234567890")
    );
    assert_eq!(result.transactions[1].amount_cents, 40_000);
    assert_eq!(result.transactions[2].txn_date.to_string(), "2022-01-05");

    insta::assert_yaml_snapshot!("rbc_credit_card_3456", result);
}
