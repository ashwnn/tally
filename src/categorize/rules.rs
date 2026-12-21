use crate::models::{Rule, RuleMatchType, Transaction};
use regex::{Regex, RegexBuilder};
use std::cmp::Reverse;
use std::collections::HashMap;

#[derive(Debug)]
enum CompiledMatcher {
    Contains(String),
    Merchant(String),
    Regex(Option<Regex>),
    Empty,
}

#[derive(Debug)]
struct CompiledRule {
    rule: Rule,
    matcher: CompiledMatcher,
}

/// Pre-sorted and pre-compiled rule set that compiles every regex pattern once per cascade run.
#[derive(Debug, Default)]
pub struct CompiledRules {
    user_rules: Vec<CompiledRule>,
    builtin_rules: Vec<CompiledRule>,
    all_rules: Vec<CompiledRule>,
}

impl CompiledRules {
    pub fn compile(rules: &[Rule]) -> Self {
        let mut enabled: Vec<&Rule> = rules.iter().filter(|r| r.enabled).collect();
        enabled.sort_by_key(|r| (Reverse(r.priority), r.id));

        let mut user_rules = Vec::new();
        let mut builtin_rules = Vec::new();
        let mut all_rules = Vec::with_capacity(enabled.len());

        for r in enabled {
            let compiled_all = compile_single_rule(r);
            if is_user_rule(r) {
                user_rules.push(compile_single_rule(r));
            } else {
                builtin_rules.push(compile_single_rule(r));
            }
            all_rules.push(compiled_all);
        }

        Self {
            user_rules,
            builtin_rules,
            all_rules,
        }
    }

    pub fn match_user<'a>(
        &'a self,
        txn: &Transaction,
        merchant_name: Option<&str>,
    ) -> Option<&'a Rule> {
        eval_compiled(&self.user_rules, txn, merchant_name)
    }

    pub fn match_builtin<'a>(
        &'a self,
        txn: &Transaction,
        merchant_name: Option<&str>,
    ) -> Option<&'a Rule> {
        eval_compiled(&self.builtin_rules, txn, merchant_name)
    }

    pub fn match_any<'a>(
        &'a self,
        txn: &Transaction,
        merchant_name: Option<&str>,
    ) -> Option<&'a Rule> {
        eval_compiled(&self.all_rules, txn, merchant_name)
    }
}

fn compile_single_rule(rule: &Rule) -> CompiledRule {
    let matcher = if rule.pattern.trim().is_empty() {
        CompiledMatcher::Empty
    } else {
        match rule.match_type {
            RuleMatchType::Contains => CompiledMatcher::Contains(rule.pattern.to_lowercase()),
            RuleMatchType::Merchant => {
                CompiledMatcher::Merchant(rule.pattern.trim().to_lowercase())
            }
            RuleMatchType::Regex => {
                match RegexBuilder::new(&rule.pattern)
                    .case_insensitive(true)
                    .build()
                {
                    Ok(re) => CompiledMatcher::Regex(Some(re)),
                    Err(err) => {
                        log::warn!(
                            "Ignoring rule #{} with invalid regex '{}': {}",
                            rule.id,
                            rule.pattern,
                            err
                        );
                        CompiledMatcher::Regex(None)
                    }
                }
            }
        }
    };
    CompiledRule {
        rule: rule.clone(),
        matcher,
    }
}

fn eval_compiled<'a>(
    rules: &'a [CompiledRule],
    txn: &Transaction,
    merchant_name: Option<&str>,
) -> Option<&'a Rule> {
    if rules.is_empty() {
        return None;
    }
    let abs_amount = txn.amount_cents.saturating_abs();
    let raw_lower = txn.raw_description.to_lowercase();
    let clean_lower = txn.clean_description.to_lowercase();
    let merchant_lower = merchant_name.map(|m| m.to_lowercase());

    for cr in rules {
        let rule = &cr.rule;
        if let Some(acc_id) = rule.account_filter {
            if txn.account_id != acc_id {
                continue;
            }
        }
        if let Some(min_cents) = rule.amount_min_cents {
            if abs_amount < min_cents {
                continue;
            }
        }
        if let Some(max_cents) = rule.amount_max_cents {
            if abs_amount > max_cents {
                continue;
            }
        }
        // Smart built-in REFUND guard: only route positive inflows to Income > Refunds & Cashback.
        if rule.created_from == "builtin"
            && rule.pattern.eq_ignore_ascii_case("REFUND")
            && txn.amount_cents <= 0
        {
            continue;
        }

        let matched = match &cr.matcher {
            CompiledMatcher::Empty => false,
            CompiledMatcher::Contains(pat_lower) => {
                raw_lower.contains(pat_lower.as_str())
                    || clean_lower.contains(pat_lower.as_str())
                    || merchant_lower
                        .as_deref()
                        .is_some_and(|m| m.contains(pat_lower.as_str()))
            }
            CompiledMatcher::Merchant(pat_lower) => {
                merchant_lower
                    .as_deref()
                    .is_some_and(|m| m == pat_lower.as_str() || m.contains(pat_lower.as_str()))
                    || clean_lower == pat_lower.as_str()
                    || clean_lower.contains(pat_lower.as_str())
            }
            CompiledMatcher::Regex(Some(re)) => {
                re.is_match(&txn.raw_description)
                    || re.is_match(&txn.clean_description)
                    || merchant_name.is_some_and(|m| re.is_match(m))
            }
            CompiledMatcher::Regex(None) => false,
        };

        if matched {
            return Some(rule);
        }
    }

    None
}

/// Curated category keyword lexicons for typo-tolerant lexical classification.
/// Order matters slightly when breaking exact ties (more specific categories first).
const FUZZY_LEXICON: &[(&str, &[&str])] = &[
    (
        "Entertainment > Alcohol & Cannabis",
        &[
            "liquor",
            "cannabis",
            "dispensary",
            "brewery",
            "winery",
            "distillery",
            "liquorstore",
            "wine",
            "spirits",
        ],
    ),
    (
        "Food > Coffee & Cafes",
        &[
            "coffee",
            "cafe",
            "espresso",
            "roasters",
            "roastery",
            "teahouse",
            "boba",
            "patisserie",
            "bakery",
        ],
    ),
    (
        "Food > Restaurants",
        &[
            "noodle",
            "noodles",
            "sushi",
            "ramen",
            "pizza",
            "burger",
            "burgers",
            "restaurant",
            "bistro",
            "kitchen",
            "grill",
            "shawarma",
            "donair",
            "taqueria",
            "dumpling",
            "dumplings",
            "steakhouse",
            "seafood",
            "eatery",
            "diner",
            "teriyaki",
            "izakaya",
            "trattoria",
            "cantina",
            "brasserie",
            "kebab",
            "falafel",
            "bbq",
            "chicken",
            "wings",
            "pasta",
            "curry",
            "thai",
            "tacos",
            "pho",
            "hotpot",
            "poke",
        ],
    ),
    (
        "Food > Groceries",
        &[
            "grocery",
            "groceries",
            "supermarket",
            "market",
            "produce",
            "butcher",
            "foods",
        ],
    ),
    (
        "Transportation > Gas & Parking",
        &[
            "parking", "parkade", "gasoline", "petro", "fuel", "chevron", "shell", "esso",
        ],
    ),
    (
        "Health > Pharmacy & Medical",
        &[
            "pharmacy",
            "dental",
            "dentist",
            "medical",
            "clinic",
            "optometry",
            "physio",
            "chiro",
        ],
    ),
    (
        "Health > Fitness & Wellness",
        &["fitness", "pilates", "crossfit", "gym", "yoga"],
    ),
    (
        "Entertainment > Events & Recreation",
        &[
            "cinema", "theatre", "theater", "bowling", "arcade", "tickets", "museum",
        ],
    ),
];

/// Safe 5-letter domain keywords that have no common unrelated English words at OSA distance 1.
const SAFE_FIVE_CHAR_FUZZY: &[&str] = &["pizza", "sushi", "ramen", "kebab", "petro"];

/// Real words one edit away from a lexicon keyword ("rental" vs "dental"); never treated as typos.
const FUZZY_REAL_WORDS: &[&str] = &[
    "rental", "rentals", "spirit", "poodle", "poodles", "packing", "parting", "barking", "marking",
    "product", "products", "witness",
];

/// Typo-tolerant lexical heuristic matcher.
///
/// Tokenizes normalized merchant/clean/raw text into alphabetic words and matches against curated
/// category lexicons with exact matches and OSA edit distance <= 1 for longer tokens (e.g.
/// `"Noode House"` -> `osa_distance("noode", "noodle") == 1` -> `Food > Restaurants`).
///
/// Returns `Some((category_id, confidence, reason))`.
pub fn match_fuzzy_keyword_category(
    raw: &str,
    clean: &str,
    merchant: Option<&str>,
    cat_path_to_id: &HashMap<String, i64>,
) -> Option<(i64, f32, String)> {
    let mut tokens: Vec<String> = Vec::new();
    for source in [merchant.unwrap_or(""), clean, raw] {
        for tok in tokenize_alpha(source) {
            if !tokens.contains(&tok) {
                tokens.push(tok);
            }
        }
    }

    if tokens.is_empty() {
        return None;
    }

    let has_house_cue = tokens.iter().any(|t| t == "house");
    let mut best: Option<(i64, f32, String)> = None;

    for &(cat_path, keywords) in FUZZY_LEXICON {
        let Some(&cat_id) = lookup_cat_id(cat_path_to_id, cat_path) else {
            continue;
        };

        for tok in &tokens {
            for &kw in keywords {
                // 1. Exact token match
                if tok == kw {
                    let conf = if has_house_cue
                        && matches!(cat_path, "Food > Restaurants" | "Food > Coffee & Cafes")
                    {
                        0.90_f32
                    } else if kw.len() >= 4 {
                        0.88_f32
                    } else {
                        // 3-char exact keyword like "pho", "bbq", "gym"
                        0.85_f32
                    };
                    let reason = if has_house_cue
                        && matches!(cat_path, "Food > Restaurants" | "Food > Coffee & Cafes")
                    {
                        format!("Keyword match '{}' + 'house' -> {}", tok, cat_path)
                    } else {
                        format!("Keyword match '{}' -> {}", tok, cat_path)
                    };
                    let replace = best.as_ref().is_none_or(|(_, bc, _)| conf > *bc);
                    if replace {
                        best = Some((cat_id, conf, reason));
                    }
                    continue;
                }

                // 2. Typo-tolerant match (OSA distance == 1)
                // Require token length >= 5 and either keyword length >= 6 or a safe 5-char domain word
                // so short common words ("goods" vs "foods", "kings" vs "wings") never false-positive.
                let eligible_for_fuzzy = tok.len() >= 5
                    && !FUZZY_REAL_WORDS.contains(&tok.as_str())
                    && (kw.len() >= 6 || SAFE_FIVE_CHAR_FUZZY.contains(&kw))
                    && (tok.len() as isize - kw.len() as isize).abs() <= 1;

                if eligible_for_fuzzy && strsim::osa_distance(tok, kw) == 1 {
                    let conf = if has_house_cue
                        && matches!(cat_path, "Food > Restaurants" | "Food > Coffee & Cafes")
                    {
                        0.86_f32
                    } else {
                        0.83_f32
                    };
                    let reason = if has_house_cue
                        && matches!(cat_path, "Food > Restaurants" | "Food > Coffee & Cafes")
                    {
                        format!(
                            "Fuzzy keyword match '{}' ~ '{}' + 'house' -> {}",
                            tok, kw, cat_path
                        )
                    } else {
                        format!("Fuzzy keyword match '{}' ~ '{}' -> {}", tok, kw, cat_path)
                    };
                    let replace = best.as_ref().is_none_or(|(_, bc, _)| conf > *bc);
                    if replace {
                        best = Some((cat_id, conf, reason));
                    }
                }
            }
        }
    }

    best
}

fn lookup_cat_id<'a>(map: &'a HashMap<String, i64>, path: &str) -> Option<&'a i64> {
    map.get(path).or_else(|| {
        map.iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(path))
            .map(|(_, v)| v)
    })
}

fn tokenize_alpha(text: &str) -> Vec<String> {
    text.split(|c: char| !c.is_ascii_alphabetic())
        .filter(|s| s.len() >= 3)
        .map(|s| s.to_ascii_lowercase())
        .collect()
}

/// Evaluate enabled categorization rules against `txn` in descending priority order.
///
/// - `user_rules_only == Some(true)`: only non-builtin rules (`created_from != "builtin"` or `priority >= 100`).
/// - `user_rules_only == Some(false)`: only built-in rules (`created_from == "builtin"` and `priority < 100`).
/// - `user_rules_only == None`: all enabled rules.
pub fn match_rules<'a>(
    rules: &'a [Rule],
    txn: &Transaction,
    merchant_name: Option<&str>,
    user_rules_only: Option<bool>,
) -> Option<&'a Rule> {
    let mut candidates: Vec<&'a Rule> = rules
        .iter()
        .filter(|r| r.enabled)
        .filter(|r| match user_rules_only {
            Some(true) => is_user_rule(r),
            Some(false) => !is_user_rule(r),
            None => true,
        })
        .collect();

    // Sort by descending priority, tie-breaking deterministically by ascending rule id.
    candidates.sort_by_key(|r| (Reverse(r.priority), r.id));

    let abs_amount = txn.amount_cents.saturating_abs();
    let raw_lower = txn.raw_description.to_lowercase();
    let clean_lower = txn.clean_description.to_lowercase();
    let merchant_lower = merchant_name.map(|m| m.to_lowercase());

    for rule in candidates {
        if let Some(acc_id) = rule.account_filter {
            if txn.account_id != acc_id {
                continue;
            }
        }
        if let Some(min_cents) = rule.amount_min_cents {
            if abs_amount < min_cents {
                continue;
            }
        }
        if let Some(max_cents) = rule.amount_max_cents {
            if abs_amount > max_cents {
                continue;
            }
        }
        // Smart built-in REFUND guard: only route positive inflows to Income > Refunds & Cashback.
        if rule.created_from == "builtin"
            && rule.pattern.eq_ignore_ascii_case("REFUND")
            && txn.amount_cents <= 0
        {
            continue;
        }

        if matches_pattern(
            rule,
            txn,
            merchant_name,
            &raw_lower,
            &clean_lower,
            merchant_lower.as_deref(),
        ) {
            return Some(rule);
        }
    }

    None
}

pub fn is_user_rule(rule: &Rule) -> bool {
    rule.created_from != "builtin" || rule.priority >= 100
}

fn matches_pattern(
    rule: &Rule,
    txn: &Transaction,
    merchant_name: Option<&str>,
    raw_lower: &str,
    clean_lower: &str,
    merchant_lower: Option<&str>,
) -> bool {
    if rule.pattern.trim().is_empty() {
        return false;
    }

    match rule.match_type {
        RuleMatchType::Contains => {
            let pat_lower = rule.pattern.to_lowercase();
            raw_lower.contains(&pat_lower)
                || clean_lower.contains(&pat_lower)
                || merchant_lower.is_some_and(|m| m.contains(&pat_lower))
        }
        RuleMatchType::Regex => match RegexBuilder::new(&rule.pattern)
            .case_insensitive(true)
            .build()
        {
            Ok(re) => {
                re.is_match(&txn.raw_description)
                    || re.is_match(&txn.clean_description)
                    || merchant_name.is_some_and(|m| re.is_match(m))
            }
            Err(err) => {
                log::warn!(
                    "Ignoring rule #{} with invalid regex '{}': {}",
                    rule.id,
                    rule.pattern,
                    err
                );
                false
            }
        },
        RuleMatchType::Merchant => {
            let pat_lower = rule.pattern.trim().to_lowercase();
            merchant_lower.is_some_and(|m| m == pat_lower || m.contains(&pat_lower))
                || clean_lower == pat_lower
                || clean_lower.contains(&pat_lower)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::CategorySource;
    use chrono::NaiveDate;

    fn sample_txn(account_id: i64, amount_cents: i64, raw: &str, clean: &str) -> Transaction {
        Transaction {
            id: 1,
            account_id,
            statement_id: None,
            txn_date: NaiveDate::from_ymd_opt(2025, 5, 10).unwrap(),
            post_date: None,
            amount_cents,
            raw_description: raw.to_string(),
            clean_description: clean.to_string(),
            merchant_id: None,
            category_id: None,
            category_source: CategorySource::Uncategorized,
            confidence: 0.0,
            transfer_group_id: None,
            fingerprint: "fp-1".to_string(),
            reference: None,
            fx_amount: None,
            fx_currency: None,
            source_page: None,
            source_line: None,
            is_one_off: false,
            needs_review: false,
            review_reason: None,
            merchant_city: None,
            merchant_province: None,
            merchant_country: None,
            notes: None,
        }
    }

    fn rule(
        id: i64,
        pattern: &str,
        match_type: RuleMatchType,
        category_id: i64,
        priority: i32,
        created_from: &str,
    ) -> Rule {
        Rule {
            id,
            pattern: pattern.to_string(),
            match_type,
            account_filter: None,
            amount_min_cents: None,
            amount_max_cents: None,
            category_id,
            priority,
            created_from: created_from.to_string(),
            enabled: true,
        }
    }

    #[test]
    fn priority_and_user_builtin_filtering() {
        let rules = vec![
            rule(1, "STARBUCKS", RuleMatchType::Contains, 10, 38, "builtin"),
            rule(2, "STARBUCKS", RuleMatchType::Merchant, 20, 120, "user"),
            rule(3, "STARBUCKS", RuleMatchType::Contains, 30, 150, "user"),
        ];
        // Disable highest priority rule #3 to verify enabled filter
        let mut rules = rules;
        rules[2].enabled = false;

        let txn = sample_txn(1, -650, "STARBUCKS #1234 VANCOUVER", "Starbucks");

        let user_match = match_rules(&rules, &txn, Some("Starbucks"), Some(true)).unwrap();
        assert_eq!(user_match.id, 2);

        let builtin_match = match_rules(&rules, &txn, Some("Starbucks"), Some(false)).unwrap();
        assert_eq!(builtin_match.id, 1);

        let any_match = match_rules(&rules, &txn, Some("Starbucks"), None).unwrap();
        assert_eq!(any_match.id, 2);
    }

    #[test]
    fn account_and_amount_bounds_and_regex() {
        let mut metro_rule = rule(
            10,
            r"\bMETRO\s+#?\d+",
            RuleMatchType::Regex,
            42,
            25,
            "builtin",
        );
        metro_rule.account_filter = Some(2);
        metro_rule.amount_min_cents = Some(1000);
        metro_rule.amount_max_cents = Some(50000);

        let rules = vec![metro_rule];

        // Wrong account
        let t_wrong_acc = sample_txn(1, -4500, "METRO #123 TORONTO", "Metro");
        assert!(match_rules(&rules, &t_wrong_acc, Some("Metro"), Some(false)).is_none());

        // Amount below min (abs(-500) < 1000)
        let t_small = sample_txn(2, -500, "METRO #123 TORONTO", "Metro");
        assert!(match_rules(&rules, &t_small, Some("Metro"), Some(false)).is_none());

        // Amount above max (abs(-60000) > 50000)
        let t_large = sample_txn(2, -60000, "METRO #123 TORONTO", "Metro");
        assert!(match_rules(&rules, &t_large, Some("Metro"), Some(false)).is_none());

        // Exact match on negative outflow using abs()
        let t_ok = sample_txn(2, -4500, "metro #123 toronto", "Metro");
        let matched = match_rules(&rules, &t_ok, Some("Metro"), Some(false)).unwrap();
        assert_eq!(matched.category_id, 42);
    }

    #[test]
    fn contains_checks_raw_clean_and_merchant() {
        let rules = vec![rule(
            1,
            "APPLE.COM/BILL",
            RuleMatchType::Contains,
            55,
            35,
            "builtin",
        )];
        let txn = sample_txn(1, -1499, "APPLE.COM/BILL ITUNES", "Apple");
        let matched = match_rules(&rules, &txn, Some("Apple"), Some(false)).unwrap();
        assert_eq!(matched.category_id, 55);

        let merch_rules = vec![rule(
            2,
            "Kamura Sushi",
            RuleMatchType::Merchant,
            66,
            110,
            "review_correction",
        )];
        let dd_txn = sample_txn(
            1,
            -3200,
            "DOORDASHKAMURASUSHI DOWNTOWN TORONT",
            "DoorDash / Kamura Sushi",
        );
        let m = match_rules(
            &merch_rules,
            &dd_txn,
            Some("DoorDash / Kamura Sushi"),
            Some(true),
        )
        .unwrap();
        assert_eq!(m.category_id, 66);
    }

    #[test]
    fn compiled_rules_match_same_as_match_rules() {
        let mut metro = rule(
            10,
            r"\bMETRO\s+#?\d+",
            RuleMatchType::Regex,
            42,
            25,
            "builtin",
        );
        metro.amount_min_cents = Some(500);
        let rules = vec![
            rule(1, "STARBUCKS", RuleMatchType::Contains, 10, 38, "builtin"),
            rule(2, "STARBUCKS", RuleMatchType::Merchant, 20, 120, "user"),
            metro,
            rule(
                99,
                "[invalid-regex",
                RuleMatchType::Regex,
                77,
                50,
                "builtin",
            ),
        ];
        let compiled = CompiledRules::compile(&rules);

        let sb = sample_txn(1, -650, "STARBUCKS #1234", "Starbucks");
        assert_eq!(
            compiled.match_user(&sb, Some("Starbucks")).map(|r| r.id),
            Some(2)
        );
        assert_eq!(
            compiled.match_builtin(&sb, Some("Starbucks")).map(|r| r.id),
            Some(1)
        );
        assert_eq!(
            compiled.match_any(&sb, Some("Starbucks")).map(|r| r.id),
            Some(2)
        );

        let m_txn = sample_txn(1, -2400, "METRO #412 TORONTO", "Metro");
        assert_eq!(
            compiled
                .match_builtin(&m_txn, Some("Metro"))
                .map(|r| r.category_id),
            Some(42)
        );
    }

    #[test]
    fn fuzzy_keyword_catches_typos_without_false_positives() {
        let mut cats = HashMap::new();
        cats.insert("Food > Restaurants".to_string(), 101);
        cats.insert("Food > Groceries".to_string(), 102);
        cats.insert("Entertainment > Alcohol & Cannabis".to_string(), 103);
        cats.insert("Food > Coffee & Cafes".to_string(), 104);

        // Typo "Noode House" -> matches "noodle" (OSA distance 1) + "house" cue -> Restaurants!
        let noode = match_fuzzy_keyword_category(
            "NOODE HOUSE VANCOUVER",
            "Noode House",
            Some("Noode House"),
            &cats,
        )
        .unwrap();
        assert_eq!(noode.0, 101);
        assert!(noode.1 >= 0.85);

        // Typo "Canabis" -> Alcohol & Cannabis
        let canabis =
            match_fuzzy_keyword_category("LOCAL CANABIS SHOP", "Local Canabis Shop", None, &cats)
                .unwrap();
        assert_eq!(canabis.0, 103);

        // "Home Goods" must NOT falsely match "foods"!
        let goods = match_fuzzy_keyword_category(
            "HOME GOODS STORE",
            "Home Goods Store",
            Some("Home Goods Store"),
            &cats,
        );
        assert!(goods.is_none());

        // Completely unknown merchant must NOT match.
        let mystery = match_fuzzy_keyword_category(
            "SP MYSTERY BOUTIQUE VANCOUVER BC",
            "Mystery Boutique",
            Some("Mystery Boutique"),
            &cats,
        );
        assert!(mystery.is_none());

        // "bakery" aligns with seed.rs -> Food > Coffee & Cafes (not Restaurants).
        let bakery = match_fuzzy_keyword_category(
            "BEACHSIDE BAKERY VANCOUVER",
            "Beachside Bakery",
            Some("Beachside Bakery"),
            &cats,
        )
        .unwrap();
        assert_eq!(bakery.0, 104);
    }

    #[test]
    fn builtin_refund_matches_positive_inflows_only_and_overrides_merchant() {
        let rules = vec![
            rule(1, "AMAZON", RuleMatchType::Contains, 10, 35, "builtin"),
            rule(2, "REFUND", RuleMatchType::Contains, 20, 44, "builtin"),
        ];
        let compiled = CompiledRules::compile(&rules);

        let refund_inflow = sample_txn(1, 4299, "AMAZON REFUND", "Amazon Refund");
        assert_eq!(
            compiled
                .match_builtin(&refund_inflow, Some("Amazon Refund"))
                .map(|r| r.category_id),
            Some(20)
        );
        assert_eq!(
            match_rules(&rules, &refund_inflow, Some("Amazon Refund"), Some(false))
                .map(|r| r.category_id),
            Some(20)
        );

        let refund_fee_outflow = sample_txn(
            1,
            -1500,
            "AMAZON REFUND PROCESSING FEE",
            "Amazon Refund Processing Fee",
        );
        assert_eq!(
            compiled
                .match_builtin(&refund_fee_outflow, Some("Amazon Refund Processing Fee"))
                .map(|r| r.category_id),
            Some(10)
        );
    }

    #[test]
    fn seeded_word_boundary_rules_avoid_false_positives_and_match_end_of_string() {
        let db = crate::db::Database::open_in_memory().unwrap();
        let rules = db.list_rules().unwrap();
        let compiled = CompiledRules::compile(&rules);

        let rest_cat = db
            .find_category_by_path("Food > Restaurants")
            .unwrap()
            .unwrap()
            .id;
        let alc_cat = db
            .find_category_by_path("Entertainment > Alcohol & Cannabis")
            .unwrap()
            .unwrap()
            .id;
        let gas_cat = db
            .find_category_by_path("Transportation > Gas & Parking")
            .unwrap()
            .unwrap()
            .id;
        let sub_cat = db
            .find_category_by_path("Entertainment > Subscriptions")
            .unwrap()
            .unwrap()
            .id;

        // End-of-string PHO and POKE match!
        let pho = sample_txn(1, -1850, "SAIGON PHO", "Saigon Pho");
        assert_eq!(
            compiled
                .match_builtin(&pho, Some("Saigon Pho"))
                .map(|r| r.category_id),
            Some(rest_cat)
        );
        let poke = sample_txn(1, -1950, "PACIFIC POKE", "Pacific Poke");
        assert_eq!(
            compiled
                .match_builtin(&poke, Some("Pacific Poke"))
                .map(|r| r.category_id),
            Some(rest_cat)
        );

        // CROCS / DOCS must NOT match OCS -> Alcohol & Cannabis!
        let crocs = sample_txn(1, -6500, "CROCS OUTLET BURNABY", "Crocs Outlet");
        assert!(compiled
            .match_builtin(&crocs, Some("Crocs Outlet"))
            .is_none());

        // COMPASS GROUP cafeteria must NOT match Compass Transit!
        let compass_group = sample_txn(1, -1250, "COMPASS GROUP CANADA", "Compass Group");
        assert!(compiled
            .match_builtin(&compass_group, Some("Compass Group"))
            .is_none());

        // STEAMWORKS BREWING must match Alcohol & Cannabis, NOT Steam Events & Recreation!
        let steamworks = sample_txn(1, -3400, "STEAMWORKS BREWING CO", "Steamworks Brewing Co");
        assert_eq!(
            compiled
                .match_builtin(&steamworks, Some("Steamworks Brewing Co"))
                .map(|r| r.category_id),
            Some(alc_cat)
        );

        // COSTCO GAS beats COSTCO; AMAZON PRIME beats AMAZON!
        let costco_gas = sample_txn(1, -7800, "COSTCO GAS W1234", "Costco Gas");
        assert_eq!(
            compiled
                .match_builtin(&costco_gas, Some("Costco Gas"))
                .map(|r| r.category_id),
            Some(gas_cat)
        );
        let amzn_prime = sample_txn(1, -1119, "AMAZON PRIME*2K9L1", "Amazon Prime");
        assert_eq!(
            compiled
                .match_builtin(&amzn_prime, Some("Amazon Prime"))
                .map(|r| r.category_id),
            Some(sub_cat)
        );
    }

    #[test]
    fn fuzzy_keyword_ignores_real_words_one_edit_from_keywords() {
        let mut cats = HashMap::new();
        cats.insert("Food > Restaurants".to_string(), 101);
        cats.insert("Food > Groceries".to_string(), 102);
        cats.insert("Entertainment > Alcohol & Cannabis".to_string(), 103);
        cats.insert("Health > Pharmacy & Medical".to_string(), 105);
        cats.insert("Transportation > Gas & Parking".to_string(), 106);
        cats.insert("Health > Fitness & Wellness".to_string(), 107);

        for (raw, clean) in [
            ("BUDGET CAR RENTAL VANCOUVER BC", "Budget Car Rental"),
            ("SPIRIT HALLOWEEN #602", "Spirit Halloween"),
            ("POODLE PARLOUR", "Poodle Parlour"),
            ("UPS PACKING SUPPLIES", "UPS Packing Supplies"),
            ("APPLE PRODUCT SUPPORT", "Apple Product Support"),
            ("WITNESS FEE", "Witness Fee"),
        ] {
            assert!(
                match_fuzzy_keyword_category(raw, clean, Some(clean), &cats).is_none(),
                "'{}' must not fuzzy-match a category keyword",
                raw
            );
        }

        let typo = match_fuzzy_keyword_category(
            "DOWNTOWN DENTL CENTRE",
            "Downtown Dentl Centre",
            None,
            &cats,
        )
        .unwrap();
        assert_eq!(typo.0, 105);
    }
}
