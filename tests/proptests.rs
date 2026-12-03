use chrono::{Datelike, NaiveDate};
use tally::advisor::projection::required_monthly_pmt;
use tally::import::{
    assign_year_with_rollover, compute_fingerprint, normalize_desc_for_fingerprint, normalize_sign,
};
use tally::models::AccountType;
use proptest::prelude::*;

fn arb_account_type() -> impl Strategy<Value = AccountType> {
    prop_oneof![
        Just(AccountType::Chequing),
        Just(AccountType::Savings),
        Just(AccountType::CreditCard),
        Just(AccountType::ChargeCard),
    ]
}

proptest! {
    #[test]
    fn sign_normalization_guarantees_negative_for_outflow_positive_for_inflow(
        raw in -10_000_000i64..=10_000_000i64,
        acct in arb_account_type(),
        is_credit in any::<bool>(),
    ) {
        let norm = normalize_sign(raw, acct, is_credit);
        if raw == 0 {
            prop_assert_eq!(norm, 0);
        } else if is_credit {
            prop_assert!(norm > 0, "Credit/deposit must always be positive, got {}", norm);
        } else {
            prop_assert!(norm < 0, "Debit/charge/withdrawal must always be negative, got {}", norm);
        }
        prop_assert_eq!(norm.unsigned_abs(), raw.unsigned_abs());
    }

    #[test]
    fn year_rollover_always_lands_within_statement_period(
        start_year in 2015i32..=2026i32,
        start_month in 1u32..=12u32,
        span_days in 1i64..=60i64,
        offset_frac in 0.0f64..=1.0f64,
    ) {
        let start = NaiveDate::from_ymd_opt(start_year, start_month, 15).unwrap();
        let end = start + chrono::Duration::days(span_days);
        let offset = ((span_days as f64) * offset_frac).round() as i64;
        let actual = start + chrono::Duration::days(offset);

        let resolved = assign_year_with_rollover(actual.month(), actual.day(), start, end);
        prop_assert_eq!(resolved, Some(actual));
    }

    #[test]
    fn dedupe_fingerprint_is_deterministic_and_respects_reference(
        account_id in 1i64..1000i64,
        day in 1u32..=28u32,
        amount in -500_000i64..=500_000i64,
        desc in "[A-Za-z0-9 *#-]{3,40}",
        ref_a in "[0-9]{10,20}",
        ref_b in "[0-9]{10,20}",
    ) {
        prop_assume!(ref_a != ref_b);
        let date = NaiveDate::from_ymd_opt(2025, 6, day).unwrap();
        let norm = normalize_desc_for_fingerprint(&desc);

        // Deterministic across repeated calls
        let fp1 = compute_fingerprint(account_id, date, amount, &norm, Some(&ref_a), 0);
        let fp2 = compute_fingerprint(account_id, date, amount, &norm, Some(&ref_a), 5);
        // When a reference is present, occurrence index does not change fingerprint (overlapping statements dedupe!)
        prop_assert_eq!(&fp1, &fp2);

        // Distinct references on same-day identical charges produce distinct fingerprints!
        let fp_other = compute_fingerprint(account_id, date, amount, &norm, Some(&ref_b), 0);
        prop_assert_ne!(fp1, fp_other);

        // Without reference, distinct occurrence indices stay distinct
        let fp_occ0 = compute_fingerprint(account_id, date, amount, &norm, None, 0);
        let fp_occ1 = compute_fingerprint(account_id, date, amount, &norm, None, 1);
        prop_assert_ne!(fp_occ0, fp_occ1);
    }

    #[test]
    fn required_pmt_decreases_as_expected_return_increases(
        pv_dollars in 1_000i64..=100_000i64,
        gap_dollars in 20_000i64..=500_000i64,
        months in 12u32..=240u32,
        low_rate in 0.0f64..=0.05f64,
        extra_rate in 0.01f64..=0.05f64,
    ) {
        let pv = pv_dollars * 100;
        let fv = (pv_dollars + gap_dollars) * 100;
        let pmt_low = required_monthly_pmt(pv, fv, low_rate, months);
        let pmt_high = required_monthly_pmt(pv, fv, low_rate + extra_rate, months);
        prop_assert!(pmt_high <= pmt_low);
    }
}
