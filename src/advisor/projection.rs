use crate::models::{Goal, GoalAssumptions};
use chrono::{Datelike, NaiveDate};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProjectionPoint {
    pub month_index: u32,
    pub date: NaiveDate,
    pub projected_cents: i64,
    pub low_return_cents: i64,
    pub high_return_cents: i64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SensitivityBand {
    pub conservative_rate: f64,
    pub base_rate: f64,
    pub optimistic_rate: f64,
    pub conservative_months_to_goal: Option<u32>,
    pub base_months_to_goal: Option<u32>,
    pub optimistic_months_to_goal: Option<u32>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GoalProjection {
    pub current_net_worth_cents: i64,
    pub target_cents: i64,
    pub target_date: NaiveDate,
    pub months_to_target: u32,
    pub effective_annual_return: f64,
    pub current_monthly_savings_cents: i64,
    pub required_monthly_pmt_cents: i64,
    pub monthly_gap_cents: i64,
    pub on_track: bool,
    pub projected_goal_date: Option<NaiveDate>,
    pub months_at_current_pace: Option<u32>,
    pub series: Vec<ProjectionPoint>,
    pub sensitivity: SensitivityBand,
}

/// Convert nominal annual return to real return when `use_real_return` is enabled:
/// `((1 + nom) / (1 + inf)) - 1`.
pub fn effective_annual_return(assumptions: &GoalAssumptions) -> f64 {
    if assumptions.use_real_return && (1.0 + assumptions.inflation_rate).abs() > 1e-12 {
        (1.0 + assumptions.expected_annual_return) / (1.0 + assumptions.inflation_rate) - 1.0
    } else {
        assumptions.expected_annual_return
    }
}

/// Exact monthly savings payment required to grow `pv_cents` to `fv_cents` over `months`
/// using `r = annual_return / 12.0` (consistent with `simulate_months_to_goal`).
pub fn required_monthly_pmt(
    pv_cents: i64,
    fv_cents: i64,
    annual_return: f64,
    months: u32,
) -> i64 {
    if months == 0 {
        return (fv_cents - pv_cents).max(0);
    }

    let pv = pv_cents as f64;
    let fv = fv_cents as f64;
    let n = months as f64;
    let r = annual_return / 12.0;

    let pmt = if r.abs() < 1e-12 {
        (fv - pv) / n
    } else {
        let factor = (1.0 + r).powf(n);
        if (factor - 1.0).abs() < 1e-12 {
            (fv - pv) / n
        } else {
            ((fv - pv * factor) * r) / (factor - 1.0)
        }
    };

    pmt.round().max(0.0) as i64
}

/// Simulate monthly compounding until `balance >= fv_cents` using `r = annual_return / 12.0`
/// and annual step contribution growth `annual_income_growth`.
pub fn simulate_months_to_goal(
    pv_cents: i64,
    fv_cents: i64,
    monthly_contrib_cents: i64,
    annual_return: f64,
    annual_income_growth: f64,
    max_months: u32,
) -> Option<u32> {
    if pv_cents >= fv_cents {
        return Some(0);
    }

    let r = (annual_return / 12.0).max(-0.99);
    let g = annual_income_growth.max(-0.99);
    let base_contrib = monthly_contrib_cents as f64;

    // If neither return nor contributions can grow the balance, target is unreachable.
    if r <= 0.0 && base_contrib <= 0.0 {
        return None;
    }

    let mut balance = pv_cents as f64;
    for month in 1..=max_months {
        let year_idx = ((month - 1) / 12) as i32;
        let contrib = base_contrib * (1.0 + g).powi(year_idx);
        balance = balance * (1.0 + r) + contrib;
        if balance.round() as i64 >= fv_cents {
            return Some(month);
        }
    }

    None
}

/// Project net worth toward `goal` starting at `as_of`, including required monthly savings,
/// current pace completion date, trajectory series, and ±2% return sensitivity band.
pub fn project_goal(
    goal: &Goal,
    current_nw_cents: i64,
    trailing_monthly_savings_cents: i64,
    as_of: NaiveDate,
) -> GoalProjection {
    let eff_return = effective_annual_return(&goal.assumptions);
    let months_to_target = months_between(as_of, goal.target_date);
    let current_monthly_savings_cents = if goal.monthly_contribution_cents > 0 {
        goal.monthly_contribution_cents
    } else {
        trailing_monthly_savings_cents
    };

    let required_monthly_pmt_cents = required_monthly_pmt(
        current_nw_cents,
        goal.target_cents,
        eff_return,
        months_to_target,
    );
    let monthly_gap_cents = (required_monthly_pmt_cents - current_monthly_savings_cents).max(0);

    let max_sim_months = 1200u32;
    let months_at_current_pace = simulate_months_to_goal(
        current_nw_cents,
        goal.target_cents,
        current_monthly_savings_cents,
        eff_return,
        goal.assumptions.expected_income_growth,
        max_sim_months,
    );
    let projected_goal_date = months_at_current_pace.map(|m| add_months(as_of, m));

    let on_track = if current_nw_cents >= goal.target_cents {
        true
    } else if months_to_target == 0 {
        false
    } else {
        months_at_current_pace
            .map(|m| m <= months_to_target)
            .unwrap_or(false)
    };

    let conservative_rate = eff_return - 0.02;
    let optimistic_rate = eff_return + 0.02;

    let conservative_months_to_goal = simulate_months_to_goal(
        current_nw_cents,
        goal.target_cents,
        current_monthly_savings_cents,
        conservative_rate,
        goal.assumptions.expected_income_growth,
        max_sim_months,
    );
    let optimistic_months_to_goal = simulate_months_to_goal(
        current_nw_cents,
        goal.target_cents,
        current_monthly_savings_cents,
        optimistic_rate,
        goal.assumptions.expected_income_growth,
        max_sim_months,
    );

    let horizon = months_to_target
        .max(
            months_at_current_pace
                .unwrap_or(months_to_target)
                .min(months_to_target.saturating_add(60)),
        )
        .clamp(1, 600);

    let series = build_projection_series(
        current_nw_cents,
        current_monthly_savings_cents,
        eff_return,
        conservative_rate,
        optimistic_rate,
        goal.assumptions.expected_income_growth,
        as_of,
        horizon,
    );

    GoalProjection {
        current_net_worth_cents: current_nw_cents,
        target_cents: goal.target_cents,
        target_date: goal.target_date,
        months_to_target,
        effective_annual_return: eff_return,
        current_monthly_savings_cents,
        required_monthly_pmt_cents,
        monthly_gap_cents,
        on_track,
        projected_goal_date,
        months_at_current_pace,
        series,
        sensitivity: SensitivityBand {
            conservative_rate,
            base_rate: eff_return,
            optimistic_rate,
            conservative_months_to_goal,
            base_months_to_goal: months_at_current_pace,
            optimistic_months_to_goal,
        },
    }
}

#[allow(clippy::too_many_arguments)]
fn build_projection_series(
    pv_cents: i64,
    monthly_contrib_cents: i64,
    base_rate: f64,
    low_rate: f64,
    high_rate: f64,
    annual_income_growth: f64,
    as_of: NaiveDate,
    horizon: u32,
) -> Vec<ProjectionPoint> {
    let r_base = (base_rate / 12.0).max(-0.99);
    let r_low = (low_rate / 12.0).max(-0.99);
    let r_high = (high_rate / 12.0).max(-0.99);
    let g = annual_income_growth.max(-0.99);
    let base_contrib = monthly_contrib_cents as f64;

    let mut bal_base = pv_cents as f64;
    let mut bal_low = pv_cents as f64;
    let mut bal_high = pv_cents as f64;

    let mut points = Vec::with_capacity(horizon as usize + 1);
    points.push(ProjectionPoint {
        month_index: 0,
        date: as_of,
        projected_cents: pv_cents,
        low_return_cents: pv_cents,
        high_return_cents: pv_cents,
    });

    for month in 1..=horizon {
        let year_idx = ((month - 1) / 12) as i32;
        let contrib = base_contrib * (1.0 + g).powi(year_idx);
        bal_base = bal_base * (1.0 + r_base) + contrib;
        bal_low = bal_low * (1.0 + r_low) + contrib;
        bal_high = bal_high * (1.0 + r_high) + contrib;

        points.push(ProjectionPoint {
            month_index: month,
            date: add_months(as_of, month),
            projected_cents: bal_base.round() as i64,
            low_return_cents: bal_low.round() as i64,
            high_return_cents: bal_high.round() as i64,
        });
    }

    points
}

pub(crate) fn months_between(from: NaiveDate, to: NaiveDate) -> u32 {
    let diff = (to.year() - from.year()) * 12 + (to.month() as i32 - from.month() as i32);
    diff.max(0) as u32
}

pub(crate) fn add_months(date: NaiveDate, months: u32) -> NaiveDate {
    let total_months = date.year() * 12 + (date.month() as i32 - 1) + months as i32;
    let new_year = total_months.div_euclid(12);
    let new_month = (total_months.rem_euclid(12) + 1) as u32;
    let max_day = days_in_month(new_year, new_month);
    let new_day = date.day().min(max_day);
    NaiveDate::from_ymd_opt(new_year, new_month, new_day).unwrap_or(date)
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 => {
            if (year % 4 == 0 && year % 100 != 0) || year % 400 == 0 {
                29
            } else {
                28
            }
        }
        _ => 30,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pmt_zero_return_and_compound_match_simulation() {
        // Zero return: $0 -> $12,000 in 12 months => $1,000/mo
        let pmt0 = required_monthly_pmt(0, 1_200_000, 0.0, 12);
        assert_eq!(pmt0, 100_000);
        assert_eq!(
            simulate_months_to_goal(0, 1_200_000, pmt0, 0.0, 0.0, 100),
            Some(12)
        );

        // Compound 6% annual return: $10,000 -> $100,000 in 60 months
        let pv = 1_000_000;
        let fv = 10_000_000;
        let pmt = required_monthly_pmt(pv, fv, 0.06, 60);
        // Closed-form check: r=0.005, (1.005)^60 = 1.34885015
        // PMT = (100000 - 10000*1.34885015)*0.005 / 0.34885015 = $1,239.95 => 123_995 cents
        assert!((pmt - 123_995).abs() <= 1);

        // Simulation with pmt + 1 cent (compensating for integer cent rounding) hits goal in 60 months
        let months = simulate_months_to_goal(pv, fv, pmt + 1, 0.06, 0.0, 120);
        assert_eq!(months, Some(60));
    }

    #[test]
    fn project_goal_real_return_and_sensitivity_band() {
        let as_of = NaiveDate::from_ymd_opt(2025, 1, 1).unwrap();
        let goal = Goal {
            id: 1,
            name: "FI Target".into(),
            target_cents: 20_000_000, // $200k
            target_date: NaiveDate::from_ymd_opt(2030, 1, 1).unwrap(),
            monthly_contribution_cents: 0, // falls back to trailing_monthly_savings_cents
            assumptions: GoalAssumptions {
                expected_annual_return: 0.07,
                inflation_rate: 0.02,
                expected_income_growth: 0.0,
                use_real_return: true,
            },
        };

        let proj = project_goal(&goal, 5_000_000, 150_000, as_of);
        let expected_real = (1.07 / 1.02) - 1.0;
        assert!((proj.effective_annual_return - expected_real).abs() < 1e-9);
        assert_eq!(proj.months_to_target, 60);
        assert_eq!(proj.current_monthly_savings_cents, 150_000);
        assert!(proj.required_monthly_pmt_cents > 150_000);
        assert!(!proj.on_track);
        assert!(proj.monthly_gap_cents > 0);

        // Optimistic rate reaches goal in fewer months than base, conservative takes more
        let base_m = proj.sensitivity.base_months_to_goal.unwrap();
        let opt_m = proj.sensitivity.optimistic_months_to_goal.unwrap();
        let cons_m = proj.sensitivity.conservative_months_to_goal.unwrap();
        assert!(opt_m < base_m);
        assert!(cons_m > base_m);
        assert_eq!(proj.series[0].projected_cents, 5_000_000);
    }
}
