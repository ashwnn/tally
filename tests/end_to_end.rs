use chrono::NaiveDate;
use tally::advisor::levers::compute_levers;
use tally::advisor::llm_advisor::{
    answer_freeform_question, generate_recommendations, validate_numbers_against_brief,
};
use tally::advisor::projection::project_goal;
use tally::analytics::anomalies::detect_anomalies;
use tally::analytics::burn::{compute_burn, BurnWindow};
use tally::analytics::cashflow::compute_cash_flow;
use tally::analytics::networth::compute_net_worth;
use tally::analytics::recurring::detect_recurring;
use tally::analytics::spending::compute_spending_breakdown;
use tally::categorize::{evaluate_labelled_set, LabelledSample};
use tally::config::AppConfig;
use tally::crypto::{read_archived_file, MasterKey};
use tally::db::{Database, TransactionFilter};
use tally::import::pipeline::ImportOutcome;
use tally::import_and_categorize_bytes;
use tally::models::{AssetKind, Goal, GoalAssumptions};

#[test]
fn full_end_to_end_pipeline_import_dedupe_analytics_advisor_and_backup() {
    let tmp = tempfile::tempdir().unwrap();
    let cfg = AppConfig::from_data_dir(tmp.path().to_path_buf());
    cfg.ensure_dirs().unwrap();
    let key = MasterKey::generate();
    let db = Database::open(&cfg.db_path, Some(&key)).unwrap();

    // 1. Import Amex Canada CSV fixture twice -> zero duplicates!
    let amex_bytes = include_bytes!("fixtures/amex_canada_jul2025.csv");
    let first = import_and_categorize_bytes(
        &db,
        &cfg,
        Some(&key),
        "Amex_card-1008_Statement_2025-07-01.csv",
        amex_bytes,
        None,
        None,
        false,
    )
    .unwrap();

    let summary = match first.outcome {
        ImportOutcome::Imported(s) => s,
        other => panic!("Expected Imported, got {:?}", other),
    };
    assert_eq!(summary.inserted_count, 13);
    assert_eq!(summary.skipped_duplicates, 0);
    assert!(summary.reconciled);

    // Verify encrypted source archive can be decrypted back to exact original bytes
    let archived = summary.archived_path.as_deref().unwrap();
    let decrypted = read_archived_file(std::path::Path::new(archived), &key).unwrap();
    assert_eq!(decrypted, amex_bytes);

    // Second import of identical file -> SkippedDuplicateFile, zero new rows
    let second = import_and_categorize_bytes(
        &db,
        &cfg,
        Some(&key),
        "Amex_card-1008_Statement_2025-07-01.csv",
        amex_bytes,
        None,
        None,
        false,
    )
    .unwrap();
    assert!(matches!(
        second.outcome,
        ImportOutcome::SkippedDuplicateFile { .. }
    ));

    // Overlapping re-export (same rows, extra trailing newline -> different SHA-256!)
    let mut overlapping = amex_bytes.to_vec();
    overlapping.push(b'\n');
    let third = import_and_categorize_bytes(
        &db,
        &cfg,
        Some(&key),
        "Amex_card-1008_Statement_2025-07-01_reexport.csv",
        &overlapping,
        None,
        None,
        false,
    )
    .unwrap();
    let retained_statement_id = match third.outcome {
        ImportOutcome::Imported(s) => {
            assert_eq!(
                s.inserted_count, 0,
                "Overlapping statement must create zero duplicates"
            );
            assert_eq!(s.skipped_duplicates, 13);
            s.statement_id
        }
        other => panic!("Expected Imported with 0 new rows, got {:?}", other),
    };

    // 2. Verify categorization cascade classified deterministic rules
    let cascade = first.cascade.unwrap();
    assert!(cascade.builtin_rule >= 8);
    let all_txns = db
        .query_transactions(&TransactionFilter::default())
        .unwrap();
    assert_eq!(all_txns.len(), 13);

    // 3. Add manual TFSA asset & balance snapshots for net worth
    let tfsa_id = db
        .upsert_manual_asset(
            "Wealthsimple TFSA",
            AssetKind::Investment,
            false,
            "CAD",
            None,
        )
        .unwrap();
    db.record_balance_snapshot(
        None,
        Some(tfsa_id),
        NaiveDate::from_ymd_opt(2025, 6, 30).unwrap(),
        4_500_000,
        "manual",
        Some(100_000),
        Some(35_000),
    )
    .unwrap();

    // 4. Analytics checks
    let burn = compute_burn(&db, &BurnWindow::default()).unwrap();
    assert!(burn.gross_monthly_cents > 0);
    let cf = compute_cash_flow(&db, burn.essential_monthly_cents).unwrap();
    let nw = compute_net_worth(&db).unwrap();
    assert!(nw.current_assets_cents >= 4_500_000);
    let breakdown = compute_spending_breakdown(
        &db,
        NaiveDate::from_ymd_opt(2025, 6, 1).unwrap(),
        NaiveDate::from_ymd_opt(2025, 6, 30).unwrap(),
    )
    .unwrap();
    assert!(!breakdown.categories.is_empty());
    let _rec = detect_recurring(&db).unwrap();
    let _anoms = detect_anomalies(&db, 20_000).unwrap();

    // 5. Goal projection, levers, and grounded advisor
    let as_of = NaiveDate::from_ymd_opt(2025, 7, 1).unwrap();
    let goal = Goal {
        id: 0,
        name: "100k Net Worth".into(),
        target_cents: 10_000_000,
        target_date: NaiveDate::from_ymd_opt(2028, 7, 1).unwrap(),
        monthly_contribution_cents: 150_000,
        assumptions: GoalAssumptions::default(),
    };
    let gid = db.upsert_goal(&goal).unwrap();
    let goal = Goal { id: gid, ..goal };
    let proj = project_goal(&goal, nw.current_net_worth_cents, 150_000, as_of);
    assert!(proj.required_monthly_pmt_cents > 0);
    let _levers = compute_levers(&db, &goal, nw.current_net_worth_cents, 150_000, as_of).unwrap();

    let rec = generate_recommendations(&db, &cfg, &goal, as_of, false).unwrap();
    assert_eq!(rec.status, "deterministic");
    let check = validate_numbers_against_brief(&rec.text, &rec.inputs_json);
    assert!(
        check.valid,
        "Deterministic recommendation numbers must match brief: {:?}",
        check
    );

    let qa = answer_freeform_question(&db, &cfg, "Why was June expensive?", false).unwrap();
    assert!(!qa.is_empty());

    // 6. Export CSV and verify Encrypted Backup & Restore
    let csv_out = tmp.path().join("ledger.csv");
    let exported = db.export_ledger_csv(&csv_out).unwrap();
    assert_eq!(exported, 13);

    let backup_out = tmp.path().join("vault.tally.enc");
    db.export_encrypted_backup(&backup_out, "my-test-passphrase")
        .unwrap();
    let restored_db = tmp.path().join("restored.db");
    let restored_count =
        Database::restore_encrypted_backup(&backup_out, "my-test-passphrase", &restored_db)
            .unwrap();
    assert_eq!(restored_count, 13);
    assert!(!cf.monthly.is_empty());

    db.delete_statement(summary.statement_id).unwrap();
    let retained = db
        .query_transactions(&TransactionFilter::default())
        .unwrap();
    assert_eq!(retained.len(), 13);
    assert!(retained
        .iter()
        .all(|row| row.txn.statement_id == Some(retained_statement_id)));
    assert_eq!(
        retained
            .iter()
            .map(|row| (row.txn.id, row.txn.category_id))
            .collect::<Vec<_>>(),
        all_txns
            .iter()
            .map(|row| (row.txn.id, row.txn.category_id))
            .collect::<Vec<_>>()
    );
    db.delete_statement(retained_statement_id).unwrap();
    assert!(db
        .query_transactions(&TransactionFilter::default())
        .unwrap()
        .is_empty());
}

#[test]
fn amex_export_without_digits_requires_an_explicit_account() {
    use tally::models::AccountType;

    let db = Database::open_in_memory().unwrap();
    let cfg = AppConfig::default();
    let bytes = include_bytes!("fixtures/amex_canada_jul2025.csv");
    let import = |parser, account| {
        import_and_categorize_bytes(
            &db,
            &cfg,
            None,
            "activity.csv",
            bytes,
            parser,
            account,
            false,
        )
    };
    for parser in [None, Some("amex_csv")] {
        assert!(matches!(
            import(parser, None).unwrap().outcome,
            ImportOutcome::NeedsConfirmation {
                account_required: true,
                ..
            }
        ));
        assert!(db.list_statements().unwrap().is_empty());
        assert!(db.list_accounts().unwrap().is_empty());
    }
    let bank = db
        .upsert_account("RBC", AccountType::Chequing, "1111", None, "CAD")
        .unwrap();
    assert!(import(None, Some(bank.id)).is_err());
    let card = db
        .upsert_account("Amex", AccountType::ChargeCard, "1008", None, "CAD")
        .unwrap();
    let result = import(None, Some(card.id)).unwrap();
    assert!(
        matches!(result.outcome, ImportOutcome::Imported(summary) if summary.account.id == card.id && summary.inserted_count == 13)
    );
}

#[test]
fn labelled_categorization_benchmark_passes_deterministic_accuracy_threshold() {
    let db = Database::open_in_memory().unwrap();
    let cfg = AppConfig::default();
    let raw = include_str!("fixtures/labelled_categorization_set.json");
    let samples: Vec<LabelledSample> = serde_json::from_str(raw).unwrap();
    let report = evaluate_labelled_set(&db, &cfg, &samples, false).unwrap();
    assert_eq!(report.total, samples.len());
    assert!(
        report.accuracy >= 0.90,
        "Expected >= 90% deterministic accuracy on built-in set, got {:.1}% ({}/{})",
        report.accuracy * 100.0,
        report.correct,
        report.total
    );
}

#[test]
fn expanded_default_rules_categorize_specific_merchants_without_substring_collisions() {
    let db = Database::open_in_memory().unwrap();
    let samples = [
        ("OPENAI *CHATGPT", -2000, "Shopping > Software & AI Tools"),
        ("PET VALU #22", -5200, "Pets > Pet Food & Supplies"),
        ("SPRUCE VET CLINIC", -9500, "Pets > Vet & Grooming"),
        ("STEAM PURCHASE", -3900, "Entertainment > Gaming & Hobbies"),
        ("PARAMOUNT+", -1199, "Entertainment > Streaming & Media"),
        (
            "CRA CHILD BENEFIT",
            15000,
            "Income > Government Benefits & Rebates",
        ),
        (
            "STEAMWORKS BREWING CO BURNABY",
            -3400,
            "Entertainment > Alcohol & Cannabis",
        ),
        (
            "CRA PERSONAL INCOME TAX",
            -120000,
            "Financial > Taxes & Gov",
        ),
    ]
    .map(
        |(raw_description, amount_cents, expected_category)| LabelledSample {
            raw_description: raw_description.into(),
            amount_cents,
            merchant_city: None,
            expected_category: expected_category.into(),
        },
    );
    let report = evaluate_labelled_set(&db, &AppConfig::default(), &samples, false).unwrap();
    assert_eq!(report.correct, samples.len(), "{:?}", report.per_category);
}
