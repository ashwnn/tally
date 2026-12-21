use crate::advisor::projection::{effective_annual_return, simulate_months_to_goal};
use crate::analytics::cashflow::compute_cash_flow;
use crate::analytics::recurring::detect_recurring;
use crate::db::Database;
use crate::error::Result;
use crate::models::{format_cents, CategoryKind, Goal};
use chrono::NaiveDate;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeverKind {
    CategoryCutToSixMonthLow,
    CategoryPercentCut,
    CancelRecurring,
    CapHabitVisits,
    RaiseSavingsRate,
    ReturnSensitivity,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LeverImpact {
    pub id: String,
    pub kind: LeverKind,
    pub title: String,
    pub detail: String,
    pub monthly_savings_delta_cents: i64,
    pub annual_impact_cents: i64,
    pub months_saved: i32,
    pub ease_score: f32,
}

/// Compute all 5 deterministic goal-acceleration lever categories over the ledger and
/// simulate exact months saved for each lever using `simulate_months_to_goal`.
pub fn compute_levers(
    db: &Database,
    goal: &Goal,
    current_nw_cents: i64,
    trailing_monthly_savings_cents: i64,
    _as_of: NaiveDate,
) -> Result<Vec<LeverImpact>> {
    let eff_return = effective_annual_return(&goal.assumptions);
    let base_contrib = if goal.monthly_contribution_cents > 0 {
        goal.monthly_contribution_cents
    } else {
        trailing_monthly_savings_cents
    };

    let base_months = simulate_months_to_goal(
        current_nw_cents,
        goal.target_cents,
        base_contrib,
        eff_return,
        goal.assumptions.expected_income_growth,
        1200,
    );

    let calc_months_saved = |new_contrib: i64, rate: f64| -> i32 {
        let after = simulate_months_to_goal(
            current_nw_cents,
            goal.target_cents,
            new_contrib,
            rate,
            goal.assumptions.expected_income_growth,
            1200,
        );
        match (base_months, after) {
            (Some(b), Some(a)) => b as i32 - a as i32,
            (None, Some(a)) => 1200_i32 - a as i32,
            (Some(b), None) => -(1200_i32 - b as i32),
            (None, None) => 0,
        }
    };

    let mut levers = Vec::new();
    let cat_labels = db.category_display_map()?;
    let categories = db.list_categories()?;
    let cat_kind_by_id: HashMap<i64, CategoryKind> =
        categories.iter().map(|c| (c.id, c.kind)).collect();

    // Determine the trailing up to 6 active non-transfer ledger months.
    let trailing_months = get_trailing_active_months(db, 6)?;
    let window_len = trailing_months.len().max(1);
    let month_set: HashSet<String> = trailing_months.iter().cloned().collect();

    // -------------------------------------------------------------------------
    // 1. Top discretionary categories: cut to 6-month low + 10% / 25% / 50% cuts
    // -------------------------------------------------------------------------
    if !trailing_months.is_empty() {
        let mut cat_monthly: HashMap<i64, HashMap<String, i64>> = HashMap::new();
        {
            let mut stmt = db.conn().prepare(
                "SELECT e.category_id, e.month, COALESCE(SUM(-e.amount_cents), 0)
                 FROM v_effective_transactions e
                 INNER JOIN categories c ON c.id = e.category_id
                 WHERE e.transfer_group_id IS NULL
                   AND c.kind = 'discretionary'
                 GROUP BY e.category_id, e.month",
            )?;
            let rows = stmt.query_map([], |r| {
                Ok((
                    r.get::<_, i64>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                ))
            })?;
            for row in rows {
                let (cat_id, ym, spend) = row?;
                if month_set.contains(&ym) && spend > 0 {
                    cat_monthly.entry(cat_id).or_default().insert(ym, spend);
                }
            }
        }

        let mut cat_stats: Vec<(i64, String, i64, Option<i64>)> = cat_monthly
            .into_iter()
            .filter_map(|(cat_id, by_month)| {
                let total: i64 = by_month.values().sum();
                let avg = (total as f64 / window_len as f64).round() as i64;
                if avg < 2_000 {
                    return None;
                }
                let low = if by_month.len() >= 2 {
                    by_month.values().copied().min()
                } else {
                    None
                };
                let label = cat_labels
                    .get(&cat_id)
                    .cloned()
                    .unwrap_or_else(|| format!("Category #{}", cat_id));
                Some((cat_id, label, avg, low))
            })
            .collect();

        cat_stats.sort_by(|a, b| b.2.cmp(&a.2).then_with(|| a.1.cmp(&b.1)));

        for (cat_id, label, avg_cents, low_opt) in cat_stats.iter().take(5) {
            if let Some(low_cents) = low_opt {
                let delta = avg_cents - low_cents;
                if delta >= 500 {
                    let months_saved = calc_months_saved(base_contrib + delta, eff_return);
                    levers.push(LeverImpact {
                        id: format!("cat_low_{}", cat_id),
                        kind: LeverKind::CategoryCutToSixMonthLow,
                        title: format!("Match your {}-month low in {}", window_len, label),
                        detail: format!(
                            "Reduce {} from avg {}/mo to your achieved {}-month low of {}/mo (saves {}/mo).",
                            label,
                            format_cents(*avg_cents),
                            window_len,
                            format_cents(*low_cents),
                            format_cents(delta)
                        ),
                        monthly_savings_delta_cents: delta,
                        annual_impact_cents: delta * 12,
                        months_saved,
                        ease_score: 0.85,
                    });
                }
            }
        }

        for (cat_id, label, avg_cents, _) in cat_stats.iter().take(3) {
            for (pct, ease) in [(10, 0.80_f32), (25, 0.60_f32), (50, 0.35_f32)] {
                let delta = (*avg_cents as f64 * pct as f64 / 100.0).round() as i64;
                if delta >= 500 {
                    let months_saved = calc_months_saved(base_contrib + delta, eff_return);
                    levers.push(LeverImpact {
                        id: format!("cat_pct_{}_{}", pct, cat_id),
                        kind: LeverKind::CategoryPercentCut,
                        title: format!("Cut {} by {}%", label, pct),
                        detail: format!(
                            "Cut {} ({}/mo avg) by {}% to free up {}/mo.",
                            label,
                            format_cents(*avg_cents),
                            pct,
                            format_cents(delta)
                        ),
                        monthly_savings_delta_cents: delta,
                        annual_impact_cents: delta * 12,
                        months_saved,
                        ease_score: ease,
                    });
                }
            }
        }

        // ---------------------------------------------------------------------
        // 3. Cap top high-frequency discretionary merchants / habits
        // ---------------------------------------------------------------------
        let mut stmt = db.conn().prepare(
            "SELECT e.merchant_id,
                    COALESCE(m.canonical_name, NULLIF(trim(t.clean_description), ''), t.raw_description) AS label,
                    e.month,
                    e.transaction_id,
                    -e.amount_cents AS spend_cents
             FROM v_effective_transactions e
             INNER JOIN transactions t ON t.id = e.transaction_id
             LEFT JOIN categories c ON c.id = e.category_id
             LEFT JOIN merchants m ON m.id = e.merchant_id
             WHERE e.transfer_group_id IS NULL
               AND COALESCE(c.kind, 'discretionary') = 'discretionary'
               AND e.amount_cents < 0",
        )?;

        struct HabitAgg {
            merchant_id: Option<i64>,
            name: String,
            txn_ids: HashSet<i64>,
            total_spend: i64,
        }

        let mut habit_map: HashMap<String, HabitAgg> = HashMap::new();
        let habit_rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, Option<i64>>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, i64>(3)?,
                r.get::<_, i64>(4)?,
            ))
        })?;

        for row in habit_rows {
            let (merchant_id, name, ym, txn_id, spend_cents) = row?;
            if !month_set.contains(&ym) {
                continue;
            }
            let key = match merchant_id {
                Some(mid) => format!("m_{}", mid),
                None => format!("d_{}", name.to_lowercase()),
            };
            let entry = habit_map.entry(key).or_insert_with(|| HabitAgg {
                merchant_id,
                name,
                txn_ids: HashSet::new(),
                total_spend: 0,
            });
            entry.txn_ids.insert(txn_id);
            entry.total_spend += spend_cents;
        }

        let mut habits: Vec<HabitAgg> = habit_map
            .into_values()
            .filter(|h| h.txn_ids.len() >= 3)
            .collect();
        habits.sort_by(|a, b| {
            b.total_spend
                .cmp(&a.total_spend)
                .then_with(|| a.name.cmp(&b.name))
        });

        let mut habit_count = 0usize;
        for h in habits {
            if habit_count >= 3 {
                break;
            }
            let txn_count = h.txn_ids.len();
            let freq_per_month = txn_count as f64 / window_len as f64;
            if freq_per_month < 2.0 || txn_count == 0 {
                continue;
            }
            let avg_ticket = (h.total_spend as f64 / txn_count as f64).round() as i64;
            let target_visits = (freq_per_month / 2.0).floor().max(1.0);
            let saved_visits = (freq_per_month - target_visits).max(0.0);
            let delta = (saved_visits * avg_ticket as f64).round() as i64;
            if delta >= 500 {
                let months_saved = calc_months_saved(base_contrib + delta, eff_return);
                let id_suffix = h
                    .merchant_id
                    .map(|id| id.to_string())
                    .unwrap_or_else(|| format!("desc_{}", habit_count));
                levers.push(LeverImpact {
                    id: format!("habit_{}", id_suffix),
                    kind: LeverKind::CapHabitVisits,
                    title: format!("Cap {} visits to {:.0}/month", h.name, target_visits),
                    detail: format!(
                        "Currently {:.1} visits/mo at {} avg ticket; capping to {:.0}/mo saves {}/mo.",
                        freq_per_month,
                        format_cents(avg_ticket),
                        target_visits,
                        format_cents(delta)
                    ),
                    monthly_savings_delta_cents: delta,
                    annual_impact_cents: delta * 12,
                    months_saved,
                    ease_score: 0.70,
                });
                habit_count += 1;
            }
        }
    }

    // -------------------------------------------------------------------------
    // 2. Cancel or downgrade detected recurring charges
    // -------------------------------------------------------------------------
    let recurring = detect_recurring(db)?;
    let cat_id_by_label: HashMap<String, i64> = cat_labels
        .iter()
        .map(|(&id, lbl)| (lbl.clone(), id))
        .collect();
    for charge in recurring.into_iter().take(5) {
        let monthly_delta = (charge.estimated_annual_cents as f64 / 12.0).round() as i64;
        if monthly_delta < 300 {
            continue;
        }
        let kind = cat_id_by_label
            .get(&charge.category_name)
            .and_then(|cid| cat_kind_by_id.get(cid).copied())
            .unwrap_or(CategoryKind::Discretionary);
        let ease = if kind == CategoryKind::Essential {
            0.30
        } else {
            0.75
        };
        let months_saved = calc_months_saved(base_contrib + monthly_delta, eff_return);
        levers.push(LeverImpact {
            id: format!("rec_{}", charge.merchant_id),
            kind: LeverKind::CancelRecurring,
            title: format!(
                "Cancel or downgrade {} ({})",
                charge.merchant_name, charge.cadence_label
            ),
            detail: format!(
                "{} charge ({}, ~{}/yr) adds {}/mo toward your goal.",
                charge.merchant_name,
                charge.cadence_label,
                format_cents(charge.estimated_annual_cents),
                format_cents(monthly_delta)
            ),
            monthly_savings_delta_cents: monthly_delta,
            annual_impact_cents: charge.estimated_annual_cents,
            months_saved,
            ease_score: ease,
        });
    }

    // -------------------------------------------------------------------------
    // 4. Raise savings rate (+5%, +10% of monthly income, or +$250/mo)
    // -------------------------------------------------------------------------
    let cashflow = compute_cash_flow(db, 0)?;
    let tail_start = cashflow.monthly.len().saturating_sub(12);
    let tail = &cashflow.monthly[tail_start..];
    let avg_monthly_income_cents = if tail.is_empty() {
        0
    } else {
        (cashflow.trailing_12m_income_cents as f64 / tail.len() as f64).round() as i64
    };

    let mut emitted_savings_deltas = Vec::new();
    if avg_monthly_income_cents > 0 {
        for (pct, ease) in [(5, 0.65_f32), (10, 0.45_f32)] {
            let delta = (avg_monthly_income_cents as f64 * pct as f64 / 100.0).round() as i64;
            if delta >= 500 {
                let months_saved = calc_months_saved(base_contrib + delta, eff_return);
                levers.push(LeverImpact {
                    id: format!("save_rate_{}", pct),
                    kind: LeverKind::RaiseSavingsRate,
                    title: format!("Raise savings rate by +{}% of income", pct),
                    detail: format!(
                        "+{}% of {}/mo average income adds {}/mo ({}/yr).",
                        pct,
                        format_cents(avg_monthly_income_cents),
                        format_cents(delta),
                        format_cents(delta * 12)
                    ),
                    monthly_savings_delta_cents: delta,
                    annual_impact_cents: delta * 12,
                    months_saved,
                    ease_score: ease,
                });
                emitted_savings_deltas.push(delta);
            }
        }
    }

    let fixed_bump = 25_000i64;
    if !emitted_savings_deltas
        .iter()
        .any(|&d| (d - fixed_bump).abs() < 1_000)
    {
        let months_saved = calc_months_saved(base_contrib + fixed_bump, eff_return);
        levers.push(LeverImpact {
            id: "save_fixed_250".into(),
            kind: LeverKind::RaiseSavingsRate,
            title: "Increase monthly contribution by +$250.00/mo".into(),
            detail: format!(
                "Saving an extra $250.00/mo ($3,000.00/yr) saves {} months.",
                months_saved
            ),
            monthly_savings_delta_cents: fixed_bump,
            annual_impact_cents: fixed_bump * 12,
            months_saved,
            ease_score: 0.60,
        });
    }

    // -------------------------------------------------------------------------
    // 5. Return assumption sensitivity (+1.5% / -1.5% — NOT a promise)
    // -------------------------------------------------------------------------
    for (label_sign, delta_rate) in [("+", 0.015_f64), ("-", -0.015_f64)] {
        let test_rate = eff_return + delta_rate;
        let months_saved = calc_months_saved(base_contrib, test_rate);
        levers.push(LeverImpact {
            id: format!("return_sens_{}", if delta_rate > 0.0 { "up" } else { "down" }),
            kind: LeverKind::ReturnSensitivity,
            title: format!(
                "Return sensitivity ({}1.5% annual return, not a promise)",
                label_sign
            ),
            detail: format!(
                "Sensitivity check at {:.1}% vs base {:.1}% annual return shifts timeline by {} months.",
                test_rate * 100.0,
                eff_return * 100.0,
                months_saved
            ),
            monthly_savings_delta_cents: 0,
            annual_impact_cents: 0,
            months_saved,
            ease_score: 0.10,
        });
    }

    levers.sort_by(|a, b| {
        let a_sens = a.kind == LeverKind::ReturnSensitivity;
        let b_sens = b.kind == LeverKind::ReturnSensitivity;
        a_sens
            .cmp(&b_sens)
            .then_with(|| b.months_saved.cmp(&a.months_saved))
            .then_with(|| b.annual_impact_cents.cmp(&a.annual_impact_cents))
            .then_with(|| a.title.cmp(&b.title))
    });

    Ok(levers)
}

fn get_trailing_active_months(db: &Database, limit: usize) -> Result<Vec<String>> {
    let mut stmt = db.conn().prepare(
        "SELECT DISTINCT e.month
         FROM v_effective_transactions e
         LEFT JOIN categories c ON c.id = e.category_id
         WHERE e.transfer_group_id IS NULL
           AND COALESCE(c.kind, 'discretionary') != 'transfer'
         ORDER BY e.month DESC
         LIMIT ?1",
    )?;
    let rows = stmt.query_map([limit as i64], |r| r.get::<_, String>(0))?;
    let mut months: Vec<String> = rows.collect::<std::result::Result<Vec<_>, _>>()?;
    months.reverse();
    Ok(months)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::NewTransaction;
    use crate::models::{AccountType, CategorySource, GoalAssumptions};

    #[test]
    fn computes_all_five_lever_types_with_months_saved() {
        let db = Database::open_in_memory().unwrap();
        let chq = db
            .upsert_account("RBC", AccountType::Chequing, "1234", None, "CAD")
            .unwrap();
        let card = db
            .upsert_account("Amex", AccountType::ChargeCard, "1004", None, "CAD")
            .unwrap();

        let payroll = db
            .find_category_by_path("Income > Payroll & Salary")
            .unwrap()
            .unwrap();
        let dining = db
            .find_category_by_path("Food > Restaurants")
            .unwrap()
            .unwrap();
        let coffee = db
            .find_category_by_path("Food > Coffee & Cafes")
            .unwrap()
            .unwrap();
        let subs = db
            .find_category_by_path("Entertainment > Subscriptions")
            .unwrap()
            .unwrap();

        let m_netflix = db.upsert_merchant("Netflix", None).unwrap();
        let m_coffee = db.upsert_merchant("Starbucks", None).unwrap();
        let m_dining = db.upsert_merchant("Bistro", None).unwrap();

        let mut fp_seq = 0usize;
        let mut add = |acc_id: i64, date: &str, amt: i64, mid: Option<i64>, cid: i64| {
            fp_seq += 1;
            db.insert_transaction_dedup(&NewTransaction {
                account_id: acc_id,
                statement_id: None,
                txn_date: NaiveDate::parse_from_str(date, "%Y-%m-%d").unwrap(),
                post_date: None,
                amount_cents: amt,
                raw_description: format!("txn-{}", fp_seq),
                clean_description: format!("txn-{}", fp_seq),
                merchant_id: mid,
                category_id: Some(cid),
                category_source: CategorySource::User,
                confidence: 1.0,
                transfer_group_id: None,
                fingerprint: format!("lev-{}", fp_seq),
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

        // 3 months of income ($6,000/mo), dining ($600, $200, $500 -> low $200),
        // recurring Netflix ($20/mo), and frequent Starbucks (4 visits/mo @ $7 = $28/mo)
        for (idx, ym) in ["2025-01", "2025-02", "2025-03"].iter().enumerate() {
            add(chq.id, &format!("{}-01", ym), 600_000, None, payroll.id);
            let dining_amt = match idx {
                0 => -60_000,
                1 => -20_000,
                _ => -50_000,
            };
            add(
                card.id,
                &format!("{}-10", ym),
                dining_amt,
                Some(m_dining.id),
                dining.id,
            );
            add(
                card.id,
                &format!("{}-15", ym),
                -2_000,
                Some(m_netflix.id),
                subs.id,
            );
            for day in ["03", "09", "18", "24"] {
                add(
                    card.id,
                    &format!("{}-{}", ym, day),
                    -700,
                    Some(m_coffee.id),
                    coffee.id,
                );
            }
        }

        let goal = Goal {
            id: 1,
            name: "House Down Payment".into(),
            target_cents: 15_000_000, // $150k
            target_date: NaiveDate::from_ymd_opt(2028, 3, 1).unwrap(),
            monthly_contribution_cents: 0,
            assumptions: GoalAssumptions::default(),
        };

        let levers = compute_levers(
            &db,
            &goal,
            3_000_000, // $30k current NW
            150_000,   // $1.5k/mo trailing savings
            NaiveDate::from_ymd_opt(2025, 3, 31).unwrap(),
        )
        .unwrap();

        assert!(levers
            .iter()
            .any(|l| l.kind == LeverKind::CategoryCutToSixMonthLow));
        assert!(levers
            .iter()
            .any(|l| l.kind == LeverKind::CategoryPercentCut));
        assert!(levers.iter().any(|l| l.kind == LeverKind::CancelRecurring));
        assert!(levers.iter().any(|l| l.kind == LeverKind::CapHabitVisits));
        assert!(levers.iter().any(|l| l.kind == LeverKind::RaiseSavingsRate));
        assert!(levers
            .iter()
            .any(|l| l.kind == LeverKind::ReturnSensitivity));

        // Positive savings levers should never hurt the goal date, and meaningful ones save >= 1 month
        assert!(levers
            .iter()
            .filter(|l| l.monthly_savings_delta_cents > 0)
            .all(|l| l.months_saved >= 0));
        assert!(levers
            .iter()
            .filter(|l| l.monthly_savings_delta_cents > 0)
            .any(|l| l.months_saved >= 1));
    }

    #[test]
    fn category_levers_net_refunds() {
        let db = Database::open_in_memory().unwrap();
        let card = db
            .upsert_account("Amex", AccountType::ChargeCard, "1008", None, "CAD")
            .unwrap();
        let dining = db
            .find_category_by_path("Food > Restaurants")
            .unwrap()
            .unwrap();
        let add = |date: &str, amt: i64, fp: &str| {
            db.insert_transaction_dedup(&NewTransaction {
                account_id: card.id,
                statement_id: None,
                txn_date: NaiveDate::parse_from_str(date, "%Y-%m-%d").unwrap(),
                post_date: None,
                amount_cents: amt,
                raw_description: fp.to_string(),
                clean_description: fp.to_string(),
                merchant_id: None,
                category_id: Some(dining.id),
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
        // January nets to $150 after a $450 refund; February and March are $400 each.
        add("2025-01-05", -60_000, "lr1");
        add("2025-01-20", 45_000, "lr2");
        add("2025-02-05", -40_000, "lr3");
        add("2025-03-05", -40_000, "lr4");

        let goal = Goal {
            id: 1,
            name: "Test".into(),
            target_cents: 5_000_000,
            target_date: NaiveDate::from_ymd_opt(2027, 1, 1).unwrap(),
            monthly_contribution_cents: 0,
            assumptions: GoalAssumptions::default(),
        };
        let levers = compute_levers(
            &db,
            &goal,
            0,
            100_000,
            NaiveDate::from_ymd_opt(2025, 3, 31).unwrap(),
        )
        .unwrap();
        let low = levers
            .iter()
            .find(|l| l.kind == LeverKind::CategoryCutToSixMonthLow)
            .unwrap();
        assert_eq!(low.monthly_savings_delta_cents, 31_667 - 15_000);
    }
}
