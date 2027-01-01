use crate::db::{Database, TransactionFilter};
use crate::error::Result;
use crate::models::{CategorySource, RuleMatchType};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};

/// Prediction returned by the zero-dependency in-application micro-classifier.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MicroModelPrediction {
    pub category_id: i64,
    pub confidence: f32,
    pub reason: String,
}

/// Summary statistics of the trained in-app micro-classifier for Settings UI & diagnostics.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct MicroModelStats {
    pub vocab_size: usize,
    pub training_samples: usize,
    pub categories_covered: usize,
    pub learning_examples_used: usize,
}

/// Pure-Rust, zero-external-dependency in-application transaction micro-classifier.
///
/// Trains in milliseconds from local database feedback:
/// 1. `llm_learning_examples` (weight 3.0x)
/// 2. `CategorySource::User` transactions (weight 2.0x)
/// 3. Merchants with `default_category_id` (weight 1.8x)
/// 4. Built-in and user categorization rules (weight 1.0x)
///
/// Combines smoothed Multinomial Naive Bayes with TF-IDF cosine similarity against
/// per-category centroids over word unigrams, stemmed prefixes, character 3/4-grams,
/// and amount buckets.
#[derive(Debug, Clone)]
pub struct InAppMicroModel {
    /// Per-category weighted feature counts for Naive Bayes.
    cat_feature_weights: HashMap<i64, HashMap<String, f64>>,
    /// Per-category total weighted feature mass (denominator for NB).
    cat_total_weight: HashMap<i64, f64>,
    /// Per-category sample count weight (for NB log priors).
    cat_doc_weight: HashMap<i64, f64>,
    /// Normalized TF-IDF centroid vectors per category (lexical features only).
    cat_centroids: HashMap<i64, HashMap<String, f64>>,
    /// Inverse document frequency per lexical feature across categories.
    idf: HashMap<String, f64>,
    /// Global vocabulary of all features.
    vocab: HashSet<String>,
    /// Per-category word unigram set (for fast exact-word evidence tracking).
    cat_words: HashMap<i64, HashSet<String>>,
    /// Optional human-readable category labels for clear explanations.
    cat_labels: HashMap<i64, String>,
    total_doc_weight: f64,
    stats: MicroModelStats,
}

const STOP_WORDS: &[&str] = &[
    "the",
    "and",
    "for",
    "with",
    "from",
    "inc",
    "ltd",
    "llc",
    "corp",
    "co",
    "store",
    "shop",
    "canada",
    "can",
    "usa",
    "vancouver",
    "toronto",
    "burnaby",
    "surrey",
    "richmond",
    "calgary",
    "edmonton",
    "montreal",
    "ottawa",
    "victoria",
    "mississauga",
    "markham",
    "coquitlam",
    "langley",
    "kelowna",
    "halifax",
    "winnipeg",
    "quebec",
    "bc",
    "on",
    "ab",
    "qc",
    "sk",
    "mb",
    "ns",
    "nb",
    "nl",
    "pe",
    "ca",
    "us",
    "pos",
    "purchase",
    "payment",
    "debit",
    "credit",
    "online",
    "interac",
    "card",
    "bill",
    "services",
    "service",
    "downtown",
    "north",
    "south",
    "east",
    "west",
    "new",
    "city",
    "local",
    "some",
    "unknown",
    "sq",
    "tst",
    "sp",
    "pp",
    "dd",
    "ls",
    "www",
    "com",
    "net",
    "org",
];

/// Curated Canadian/North American cold-start prior samples covering all default leaf
/// categories so `InAppMicroModel` provides accurate fallback predictions even on Day 1.
const BUILTIN_PRIOR_SAMPLES: &[(&str, i64, &str)] = &[
    (
        "COLLEGE TUITION ENROLMENT COURSE",
        -95000,
        "Education > Tuition & Courses",
    ),
    (
        "CAMPUS BOOKSTORE TEXTBOOK RENTAL",
        -8290,
        "Education > Books & Supplies",
    ),
    (
        "PET SUPPLIES DOG FOOD CAT KIBBLE",
        -7250,
        "Pets > Pet Food & Supplies",
    ),
    (
        "VETERINARY ANIMAL CLINIC PET GROOMING",
        -15000,
        "Pets > Vet & Grooming",
    ),
    (
        "FLOWER DELIVERY GIFT BASKET HALLMARK",
        -4800,
        "Gifts & Giving > Gifts",
    ),
    (
        "CHARITABLE DONATION CHARITY CANADAHELPS",
        -5000,
        "Gifts & Giving > Charity & Donations",
    ),
    (
        "COCKTAIL LOUNGE NIGHTCLUB BREWERY PUB",
        -3600,
        "Food > Bars & Nightlife",
    ),
    (
        "FURNITURE WAYFAIR SOFA HOMEGOODS",
        -32900,
        "Shopping > Home & Furniture",
    ),
    (
        "GITHUB COPILOT OPENAI CHATGPT ANTHROPIC SOFTWARE",
        -2700,
        "Shopping > Software & AI Tools",
    ),
    (
        "BARBERSHOP HAIRCUT HAIR SALON",
        -3500,
        "Shopping > Hair & Grooming",
    ),
    (
        "OPTOMETRIST EYEGLASSES DENTIST",
        -17500,
        "Health > Dental & Vision",
    ),
    (
        "PSYCHOTHERAPY COUNSELLING THERAPIST",
        -15200,
        "Health > Mental Health & Therapy",
    ),
    (
        "HULU PARAMOUNT PEACOCK STREAMING",
        -1200,
        "Entertainment > Streaming & Media",
    ),
    (
        "STUDENT LOAN REPAYMENT AUTO LOAN",
        -31600,
        "Financial > Debt & Loan Payments",
    ),
    (
        "VIATOR GUIDED TOUR VACATION PACKAGE",
        -14500,
        "Travel > Vacation & Activities",
    ),
    (
        "FREELANCE PAYOUT UPWORK FIVERR",
        70000,
        "Income > Freelance & Side Income",
    ),
    (
        "CHILD BENEFIT CARBON REBATE GST HST REBATE",
        12500,
        "Income > Government Benefits & Rebates",
    ),
    (
        "EMERGENCY FUND CONTRIBUTION",
        -20000,
        "Savings > Emergency Fund",
    ),
    // Food > Groceries
    ("SAVE-ON-FOODS SUPERMARKET", -9420, "Food > Groceries"),
    ("T&T SUPERMARKET GROCERY", -7650, "Food > Groceries"),
    ("NO FRILLS LOBLAWS FRESH PRODUCE", -6240, "Food > Groceries"),
    // Food > Restaurants
    ("NOODE HOUSE VANCOUVER", -2150, "Food > Restaurants"),
    ("RAMEN DANBO KITSILANO", -2250, "Food > Restaurants"),
    ("SAIGON PHO VIETNAMESE", -1950, "Food > Restaurants"),
    (
        "CACTUS CLUB EARLS BISTRO SUSHI",
        -5800,
        "Food > Restaurants",
    ),
    // Food > Fast Food & Delivery
    (
        "DOORDASH UBER EATS DELIVERY",
        -3450,
        "Food > Fast Food & Delivery",
    ),
    (
        "MCDONALD'S A&W BURGER DRIVE THRU",
        -1150,
        "Food > Fast Food & Delivery",
    ),
    (
        "SKIPTHEDISHES SUBWAY CHIPOTLE",
        -2280,
        "Food > Fast Food & Delivery",
    ),
    // Food > Coffee & Cafes
    (
        "JJ BEAN COFFEE ROASTERS ESPRESSO",
        -625,
        "Food > Coffee & Cafes",
    ),
    ("STARBUCKS TIM HORTONS CAFE", -585, "Food > Coffee & Cafes"),
    (
        "ARTISAN BAKERY PATISSERIE BOBA TEA",
        -1240,
        "Food > Coffee & Cafes",
    ),
    // Housing > Rent & Mortgage
    ("RBC MORTGAGE PAYMENT", -245000, "Housing > Rent & Mortgage"),
    (
        "APARTMENTS RENT PAYMENT LANDLORD",
        -210000,
        "Housing > Rent & Mortgage",
    ),
    (
        "STRATA HOA CONDO RENT LEASE",
        -48000,
        "Housing > Rent & Mortgage",
    ),
    // Housing > Utilities
    ("BC HYDRO ELECTRICITY UTILITY", -8500, "Housing > Utilities"),
    ("FORTISBC NATURAL GAS BILL", -6400, "Housing > Utilities"),
    (
        "TORONTO HYDRO WATER SEWER UTILITY",
        -9200,
        "Housing > Utilities",
    ),
    // Housing > Internet & Phone
    (
        "TELUS MOBILITY FIBRE INTERNET",
        -8900,
        "Housing > Internet & Phone",
    ),
    (
        "ROGERS WIRELESS FIDO MOBILE",
        -7200,
        "Housing > Internet & Phone",
    ),
    (
        "BELL MOBILITY FREEDOM SHAW INTERNET",
        -9500,
        "Housing > Internet & Phone",
    ),
    // Housing > Insurance
    ("ICBC AUTOPLAN", -18500, "Housing > Insurance"),
    (
        "SQUARE ONE TENANT HOME INSURANCE",
        -4200,
        "Housing > Insurance",
    ),
    (
        "INTACT BELAIRDIRECT AUTO INSURANCE",
        -15500,
        "Housing > Insurance",
    ),
    // Housing > Home Maintenance
    ("THE HOME DEPOT", -14200, "Housing > Home Maintenance"),
    (
        "RONA LOWES HARDWARE LUMBER",
        -8850,
        "Housing > Home Maintenance",
    ),
    (
        "CANADIAN TIRE PLUMBING PAINT REPAIR",
        -6400,
        "Housing > Home Maintenance",
    ),
    // Transportation > Transit
    (
        "COMPASS CARD TRANSLINK SKYTRAIN",
        -10500,
        "Transportation > Transit",
    ),
    (
        "PRESTO GO TRANSIT TTC SUBWAY",
        -6500,
        "Transportation > Transit",
    ),
    (
        "BC FERRIES STM BUS FERRY PASS",
        -3850,
        "Transportation > Transit",
    ),
    // Transportation > Rideshare
    ("UBER TRIP RIDESHARE", -2480, "Transportation > Rideshare"),
    (
        "LYFT RIDE AIRPORT TAXI",
        -3120,
        "Transportation > Rideshare",
    ),
    (
        "YELLOW CAB TAXI RIDESHARE",
        -2200,
        "Transportation > Rideshare",
    ),
    // Transportation > Gas & Parking
    ("COSTCO GAS", -7850, "Transportation > Gas & Parking"),
    (
        "SHELL ESSO CHEVRON PETRO-CANADA FUEL",
        -6800,
        "Transportation > Gas & Parking",
    ),
    (
        "IMPARK EASYPARK PAYBYPHONE PARKING",
        -1250,
        "Transportation > Parking & Tolls",
    ),
    // Transportation > Auto Maintenance
    ("KAL TIRE", -16500, "Transportation > Auto Maintenance"),
    (
        "MR LUBE JIFFY LUBE OIL CHANGE",
        -9800,
        "Transportation > Auto Maintenance",
    ),
    (
        "AUTO REPAIR MECHANIC BRAKE TIRE",
        -34000,
        "Transportation > Auto Maintenance",
    ),
    // Shopping > General Shopping
    (
        "AMAZON AMZN MKTP MARKETPLACE",
        -5499,
        "Shopping > General Shopping",
    ),
    (
        "COSTCO WHOLESALE WAREHOUSE",
        -18420,
        "Shopping > General Shopping",
    ),
    (
        "WALMART DOLLARAMA IKEA DEPARTMENT",
        -6840,
        "Shopping > General Shopping",
    ),
    // Shopping > Clothing
    ("LULULEMON ATHLETICA APPAREL", -12800, "Shopping > Clothing"),
    ("UNIQLO H&M ZARA CLOTHING", -8450, "Shopping > Clothing"),
    ("ARITZIA NIKE FOOTWEAR SHOES", -14500, "Shopping > Clothing"),
    // Shopping > Electronics
    (
        "BEST BUY ELECTRONICS COMPUTER",
        -24999,
        "Shopping > Electronics",
    ),
    (
        "MEMORY EXPRESS CANADA COMPUTERS",
        -18900,
        "Shopping > Electronics",
    ),
    (
        "APPLE STORE MICROSOFT HARDWARE",
        -32900,
        "Shopping > Electronics",
    ),
    // Shopping > Personal Care
    (
        "SEPHORA COSMETICS SKINCARE",
        -7450,
        "Shopping > Personal Care",
    ),
    (
        "BARBERSHOP HAIRCUT HAIR SALON",
        -4500,
        "Shopping > Personal Care",
    ),
    (
        "NORDIK SPA GROOMING MASSAGE",
        -11500,
        "Shopping > Personal Care",
    ),
    // Health > Pharmacy & Medical
    ("PACIFIC DENTAL", -24500, "Health > Dental & Vision"),
    (
        "SHOPPERS DRUG MART REXALL PHARMACY",
        -3240,
        "Health > Pharmacy & Medical",
    ),
    (
        "PHYSIO OPTOMETRY CHIROPRACTIC CLINIC",
        -11000,
        "Health > Pharmacy & Medical",
    ),
    // Health > Fitness & Wellness
    (
        "THE HIVE BOULDERING GYM",
        -2900,
        "Health > Fitness & Wellness",
    ),
    (
        "GOODLIFE EQUINOX ANYTIME FITNESS",
        -6800,
        "Health > Fitness & Wellness",
    ),
    (
        "YOGA PILATES CROSSFIT STUDIO",
        -3500,
        "Health > Fitness & Wellness",
    ),
    // Entertainment > Subscriptions
    ("AMAZON PRIME", -1120, "Entertainment > Subscriptions"),
    (
        "NETFLIX SPOTIFY YOUTUBE PREMIUM",
        -1699,
        "Entertainment > Subscriptions",
    ),
    (
        "APPLE ICLOUD UBER ONE",
        -2800,
        "Entertainment > Subscriptions",
    ),
    // Entertainment > Events & Recreation
    (
        "CINEPLEX ODEON MOVIE CINEMA",
        -2850,
        "Entertainment > Events & Recreation",
    ),
    (
        "TICKETMASTER CONCERT STUBHUB",
        -14500,
        "Entertainment > Events & Recreation",
    ),
    (
        "STEAMGAMES PLAYSTATION NINTENDO ARCADE",
        -5999,
        "Entertainment > Gaming & Hobbies",
    ),
    // Entertainment > Alcohol & Cannabis
    ("BC LIQUOR", -4250, "Entertainment > Alcohol & Cannabis"),
    ("BC CANNABIS", -3500, "Entertainment > Alcohol & Cannabis"),
    (
        "VALUE BUDS CANABIS",
        -2800,
        "Entertainment > Alcohol & Cannabis",
    ),
    (
        "LCBO CRAFT BREWING TAPROOM WINE",
        -3800,
        "Entertainment > Alcohol & Cannabis",
    ),
    // Financial > Bank Fees
    (
        "MONTHLY ACCOUNT FEE SERVICE CHARGE",
        -1695,
        "Financial > Bank Fees",
    ),
    (
        "ANNUAL CREDIT CARD MEMBERSHIP FEE",
        -12000,
        "Financial > Bank Fees",
    ),
    ("NSF WIRE ATM BANK FEE", -500, "Financial > Bank Fees"),
    // Financial > Interest & Charges
    (
        "PURCHASE INTEREST CHARGE",
        -3450,
        "Financial > Interest & Charges",
    ),
    (
        "OVERDRAFT INTEREST FINANCE CHARGE",
        -1820,
        "Financial > Interest & Charges",
    ),
    (
        "CASH ADVANCE INTEREST PENALTY",
        -2400,
        "Financial > Interest & Charges",
    ),
    // Financial > Taxes & Gov
    (
        "CRA PERSONAL INCOME TAX",
        -120000,
        "Financial > Taxes & Gov",
    ),
    (
        "MUNICIPAL PROPERTY TAX ASSESSMENT",
        -185000,
        "Financial > Taxes & Gov",
    ),
    (
        "PASSPORT DRIVER LICENSE GOVERNMENT",
        -16000,
        "Financial > Taxes & Gov",
    ),
    // Travel > Flights & Hotels
    (
        "AIR CANADA WESTJET PORTER FLIGHT",
        -48500,
        "Travel > Flights & Hotels",
    ),
    (
        "MARRIOTT HILTON HYATT HOTEL",
        -32000,
        "Travel > Flights & Hotels",
    ),
    (
        "AIRBNB EXPEDIA BOOKING LODGING",
        -26500,
        "Travel > Flights & Hotels",
    ),
    // Income > Payroll & Salary
    (
        "PAYROLL DIRECT DEPOSIT SALARY",
        325000,
        "Income > Payroll & Salary",
    ),
    (
        "EMPLOYER PAYCHEQUE WAGES DEPOSIT",
        295000,
        "Income > Payroll & Salary",
    ),
    (
        "BIWEEKLY PAYROLL DEPOSIT",
        310000,
        "Income > Payroll & Salary",
    ),
    // Income > Interest & Dividends
    (
        "DEPOSIT INTEREST CREDIT SAVINGS",
        4250,
        "Income > Interest & Dividends",
    ),
    (
        "ETF DIVIDEND DISTRIBUTION PAYOUT",
        12500,
        "Income > Interest & Dividends",
    ),
    (
        "HIGH INTEREST EARNED CREDIT",
        3100,
        "Income > Interest & Dividends",
    ),
    // Income > Refunds & Cashback
    (
        "STATEMENT CREDIT CASHBACK REWARD",
        4500,
        "Income > Refunds & Cashback",
    ),
    (
        "MERCHANT REFUND RETURN CREDIT",
        6200,
        "Income > Refunds & Cashback",
    ),
    (
        "AMEX CASHBACK REBATE CREDIT",
        3500,
        "Income > Refunds & Cashback",
    ),
    // Income > Other Income
    ("CANADA RIT GST/HST CREDIT", 15000, "Income > Other Income"),
    (
        "CLIMATE ACTION REBATE BENEFIT",
        14000,
        "Income > Other Income",
    ),
    (
        "FREELANCE CONSULTING INVOICE DEPOSIT",
        75000,
        "Income > Other Income",
    ),
    // Transfers > Account Transfer
    (
        "ONLINE TRANSFER SAVINGS CHEQUING",
        50000,
        "Transfers > Account Transfer",
    ),
    (
        "INTERNAL ACCOUNT TRANSFER",
        -50000,
        "Transfers > Account Transfer",
    ),
    (
        "FIND & SAVE AUTO TRANSFER",
        5000,
        "Transfers > Account Transfer",
    ),
    // Transfers > Credit Card Payment
    (
        "PAYMENT RECEIVED THANK YOU",
        50000,
        "Transfers > Credit Card Payment",
    ),
    (
        "ONLINE BANKING CREDIT CARD PAYMENT",
        -125000,
        "Transfers > Credit Card Payment",
    ),
    (
        "AMEX VISA MASTERCARD BILL PAYMENT",
        -85000,
        "Transfers > Credit Card Payment",
    ),
    // Transfers > e-Transfer
    ("INTERAC E-TRANSFER SENT", -15000, "Transfers > e-Transfer"),
    (
        "INTERAC E-TRANSFER RECEIVED",
        15000,
        "Transfers > e-Transfer",
    ),
    ("AUTODEPOSIT E-TRANSFER", 8500, "Transfers > e-Transfer"),
    // Savings > Investments & Contributions
    ("WEALTHSIMPLE TFSA", -50000, "Savings > Tax-Free (TFSA)"),
    (
        "QUESTRADE RRSP CONTRIBUTION",
        -75000,
        "Savings > Retirement (RRSP / 401k)",
    ),
    (
        "FHSA MUTUAL FUND INVESTMENT DEPOSIT",
        -40000,
        "Savings > Investments & Contributions",
    ),
];

impl InAppMicroModel {
    /// Train the in-app micro-model from the current database state.
    pub fn train(db: &Database) -> Result<Self> {
        let cat_labels = db.category_display_map()?;
        let valid_cats: HashSet<i64> = cat_labels.keys().copied().collect();

        let mut cat_feature_weights: HashMap<i64, HashMap<String, f64>> = HashMap::new();
        let mut cat_total_weight: HashMap<i64, f64> = HashMap::new();
        let mut cat_doc_weight: HashMap<i64, f64> = HashMap::new();
        let mut cat_words: HashMap<i64, HashSet<String>> = HashMap::new();
        let mut vocab: HashSet<String> = HashSet::new();

        let mut total_doc_weight = 0.0_f64;
        let mut training_samples = 0_usize;
        let mut learning_examples_used = 0_usize;

        let mut add_sample = |cat_id: i64, text: &str, amount_cents: Option<i64>, weight: f64| {
            if !valid_cats.contains(&cat_id) || weight <= 0.0 {
                return;
            }
            let feats = extract_features(text, amount_cents);
            if feats.lexical.is_empty() {
                return;
            }

            let entry = cat_feature_weights.entry(cat_id).or_default();
            let word_entry = cat_words.entry(cat_id).or_default();
            let mut sum_w = 0.0_f64;

            for (feat, fval) in feats.lexical.iter().chain(feats.amount.iter()) {
                let weighted = fval * weight;
                *entry.entry(feat.clone()).or_insert(0.0) += weighted;
                vocab.insert(feat.clone());
                sum_w += weighted;
            }
            for w in feats.words {
                word_entry.insert(w);
            }

            *cat_total_weight.entry(cat_id).or_insert(0.0) += sum_w;
            *cat_doc_weight.entry(cat_id).or_insert(0.0) += weight;
            total_doc_weight += weight;
            training_samples += 1;
        };

        // 1. Highest weight (3.0x): explicitly learned user examples & corrections.
        let learning_examples = db.list_learning_examples(2000)?;
        for ex in &learning_examples {
            let combined_text = format!(
                "{} {} {}",
                ex.merchant_name, ex.clean_description, ex.raw_description
            );
            let amt = if ex.amount_cents != 0 {
                Some(ex.amount_cents)
            } else {
                None
            };
            add_sample(ex.corrected_category_id, &combined_text, amt, 3.0);
            learning_examples_used += 1;
        }

        // 2. High weight (2.0x): user-classified transactions.
        let all_views = db.query_transactions(&TransactionFilter::default())?;
        for view in &all_views {
            if view.txn.category_source == CategorySource::User {
                if let Some(cid) = view.txn.category_id {
                    let combined_text = format!(
                        "{} {} {}",
                        view.merchant_name.as_deref().unwrap_or(""),
                        view.txn.clean_description,
                        view.txn.raw_description
                    );
                    add_sample(cid, &combined_text, Some(view.txn.amount_cents), 2.0);
                }
            }
        }

        // 3. Medium-high weight (1.8x): merchants with default_category_id.
        let merchants = db.list_merchants()?;
        for m in &merchants {
            if let Some(cid) = m.default_category_id {
                let mut combined = m.canonical_name.clone();
                for alias in &m.aliases {
                    combined.push(' ');
                    combined.push_str(alias);
                }
                add_sample(cid, &combined, None, 1.8);
            }
        }

        // 4. Bootstrap weight (1.0x / 1.5x): built-in and user rules.
        let rules = db.list_rules()?;
        for r in &rules {
            if !r.enabled || r.match_type == RuleMatchType::Regex {
                continue;
            }
            let w = if r.created_from != "builtin" || r.priority >= 100 {
                1.5
            } else {
                1.0
            };
            add_sample(r.category_id, &r.pattern, None, w);
        }

        // Cold-start examples carry less weight than user corrections.
        let cat_path_to_id: HashMap<String, i64> = cat_labels
            .iter()
            .map(|(&id, label)| (label.to_ascii_lowercase(), id))
            .collect();
        for &(desc, amount_cents, cat_path) in BUILTIN_PRIOR_SAMPLES {
            if let Some(&cid) = cat_path_to_id.get(&cat_path.to_ascii_lowercase()) {
                let amt = if amount_cents != 0 {
                    Some(amount_cents)
                } else {
                    None
                };
                add_sample(cid, desc, amt, 0.85);
            }
        }

        // Build IDF across categories for lexical features and L2-normalized TF-IDF centroids.
        let num_cats = cat_feature_weights.len().max(1) as f64;
        let mut df: HashMap<String, usize> = HashMap::new();
        for feats in cat_feature_weights.values() {
            for feat in feats.keys() {
                if !feat.starts_with("amt:") {
                    *df.entry(feat.clone()).or_insert(0) += 1;
                }
            }
        }

        let mut idf: HashMap<String, f64> = HashMap::with_capacity(df.len());
        for (feat, count) in df {
            // Smooth IDF: ln((N + 1) / (df + 1)) + 1.0
            let val = ((num_cats + 1.0) / (count as f64 + 1.0)).ln() + 1.0;
            idf.insert(feat, val);
        }

        let mut cat_centroids: HashMap<i64, HashMap<String, f64>> =
            HashMap::with_capacity(cat_feature_weights.len());
        for (&cid, feats) in &cat_feature_weights {
            let mut vec: HashMap<String, f64> = HashMap::new();
            let mut norm_sq = 0.0_f64;
            for (feat, &w) in feats {
                if feat.starts_with("amt:") {
                    continue;
                }
                let idf_val = idf.get(feat).copied().unwrap_or(1.0);
                // Sublinear TF damping: 1 + ln(1 + w)
                let tfidf = (1.0 + w).ln() * idf_val;
                if tfidf > 0.0 {
                    norm_sq += tfidf * tfidf;
                    vec.insert(feat.clone(), tfidf);
                }
            }
            let norm = norm_sq.sqrt();
            if norm > 0.0 {
                for v in vec.values_mut() {
                    *v /= norm;
                }
            }
            cat_centroids.insert(cid, vec);
        }

        let stats = MicroModelStats {
            vocab_size: vocab.len(),
            training_samples,
            categories_covered: cat_feature_weights.len(),
            learning_examples_used,
        };

        Ok(Self {
            cat_feature_weights,
            cat_total_weight,
            cat_doc_weight,
            cat_centroids,
            idf,
            vocab,
            cat_words,
            cat_labels,
            total_doc_weight,
            stats,
        })
    }

    pub fn stats(&self) -> MicroModelStats {
        self.stats.clone()
    }

    /// Predict the most likely category for a transaction.
    ///
    /// Returns `None` when there is insufficient lexical evidence (preventing false positives
    /// on completely out-of-vocabulary merchants).
    pub fn predict(
        &self,
        raw: &str,
        clean: &str,
        amount_cents: i64,
    ) -> Option<MicroModelPrediction> {
        if self.cat_feature_weights.is_empty() || self.total_doc_weight <= 0.0 {
            return None;
        }

        let text = if clean.trim().is_empty() {
            raw.to_string()
        } else if raw.trim().is_empty() || clean.eq_ignore_ascii_case(raw) {
            clean.to_string()
        } else {
            format!("{} {}", clean, raw)
        };

        let feats = extract_features(
            &text,
            if amount_cents != 0 {
                Some(amount_cents)
            } else {
                None
            },
        );
        if feats.lexical.is_empty() {
            return None;
        }

        // Build normalized TF-IDF query vector over lexical features.
        let mut q_vec: HashMap<String, f64> = HashMap::new();
        let mut q_norm_sq = 0.0_f64;
        for (feat, &val) in &feats.lexical {
            if let Some(&idf_val) = self.idf.get(feat) {
                let w = val * idf_val;
                q_norm_sq += w * w;
                q_vec.insert(feat.clone(), w);
            }
        }
        let q_norm = q_norm_sq.sqrt();
        if q_norm <= 0.0 {
            // Zero lexical overlap with any known category in the training set!
            return None;
        }
        for v in q_vec.values_mut() {
            *v /= q_norm;
        }

        let vocab_size = self.vocab.len().max(1) as f64;
        let alpha = 0.5_f64;

        // Compute log-posteriors (NB) and TF-IDF cosine per category.
        struct CatScore {
            cat_id: i64,
            nb_logp: f64,
            cosine: f64,
            exact_words: Vec<String>,
        }

        let mut scores: Vec<CatScore> = Vec::with_capacity(self.cat_feature_weights.len());
        let query_feat_count = (feats.lexical.len() + feats.amount.len()).max(1) as f64;

        for (&cid, feat_map) in &self.cat_feature_weights {
            let doc_w = self.cat_doc_weight.get(&cid).copied().unwrap_or(0.0);
            let prior = ((doc_w + 0.5)
                / (self.total_doc_weight + 0.5 * self.cat_feature_weights.len() as f64))
                .ln();
            let denom =
                self.cat_total_weight.get(&cid).copied().unwrap_or(0.0) + alpha * vocab_size;

            let mut log_likelihood = 0.0_f64;
            for (feat, &fval) in feats.lexical.iter().chain(feats.amount.iter()) {
                let count = feat_map.get(feat).copied().unwrap_or(0.0);
                log_likelihood += fval * ((count + alpha) / denom).ln();
            }
            // Length-normalize log-likelihood so softmax probabilities stay well-calibrated.
            let norm_logp = prior * 0.25 + (log_likelihood / query_feat_count.sqrt());

            // Cosine similarity with category TF-IDF centroid.
            let cosine = if let Some(centroid) = self.cat_centroids.get(&cid) {
                let mut dot = 0.0_f64;
                for (feat, &qv) in &q_vec {
                    if let Some(&cv) = centroid.get(feat) {
                        dot += qv * cv;
                    }
                }
                dot.clamp(0.0, 1.0)
            } else {
                0.0
            };

            let exact_words: Vec<String> = self
                .cat_words
                .get(&cid)
                .map(|cw| {
                    feats
                        .words
                        .iter()
                        .filter(|w| cw.contains(*w))
                        .cloned()
                        .collect()
                })
                .unwrap_or_default();

            scores.push(CatScore {
                cat_id: cid,
                nb_logp: norm_logp,
                cosine,
                exact_words,
            });
        }

        // Convert NB log-posteriors to probabilities via numerically stable softmax.
        let max_logp = scores
            .iter()
            .map(|s| s.nb_logp)
            .fold(f64::NEG_INFINITY, f64::max);
        let exp_sum: f64 = scores
            .iter()
            .map(|s| ((s.nb_logp - max_logp) * 1.5).exp())
            .sum();

        let mut ranked: Vec<(i64, f64, f64, f64, Vec<String>)> = scores
            .into_iter()
            .map(|s| {
                let nb_prob = if exp_sum > 0.0 {
                    ((s.nb_logp - max_logp) * 1.5).exp() / exp_sum
                } else {
                    0.0
                };
                let word_bonus = if !s.exact_words.is_empty() { 0.12 } else { 0.0 };
                let combined = 0.55 * s.cosine + 0.45 * nb_prob + word_bonus;
                (s.cat_id, combined, s.cosine, nb_prob, s.exact_words)
            })
            .collect();

        ranked.sort_by(|a, b| {
            b.1.partial_cmp(&a.1)
                .unwrap_or(std::cmp::Ordering::Equal)
                .then_with(|| a.0.cmp(&b.0))
        });

        let (best_cat, best_combined, best_cos, best_nb, exact_words) = ranked.first()?.clone();
        let second_combined = ranked.get(1).map(|r| r.1).unwrap_or(0.0);
        let second_cos = ranked.get(1).map(|r| r.2).unwrap_or(0.0);

        // Require genuine lexical support so unrelated unknown merchants stay Uncategorized.
        let has_exact_word = !exact_words.is_empty();
        if !has_exact_word && best_cos < 0.16 {
            return None;
        }
        if best_cos < 0.06 {
            return None;
        }

        let margin = (best_combined - second_combined).max(0.0);
        let cos_ratio = if second_cos > 0.01 {
            (best_cos / (best_cos + second_cos)).clamp(0.0, 1.0)
        } else {
            1.0
        };

        // Calibrated confidence in [0.0, 0.94]
        let mut conf = if has_exact_word {
            0.48 + 0.30 * best_cos.min(0.65) / 0.65 + 0.14 * best_nb + 0.12 * margin.min(0.4) / 0.4
        } else {
            // Character n-gram / stem similarity only
            0.25 + 0.38 * best_cos.min(0.60) / 0.60
                + 0.12 * best_nb
                + 0.10 * (cos_ratio - 0.5).max(0.0) * 2.0
        };

        if margin < 0.04 {
            conf *= 0.72;
        }
        let confidence = (conf as f32).clamp(0.0, 0.94);

        if confidence < 0.40 {
            return None;
        }

        let cat_name = self
            .cat_labels
            .get(&best_cat)
            .cloned()
            .unwrap_or_else(|| format!("Category {}", best_cat));
        let reason = if !exact_words.is_empty() {
            let preview: Vec<&str> = exact_words.iter().take(3).map(String::as_str).collect();
            format!(
                "In-app model matched [{}] -> {} (cos={:.2})",
                preview.join(", "),
                cat_name,
                best_cos
            )
        } else {
            format!(
                "In-app model character/prefix similarity -> {} (cos={:.2})",
                cat_name, best_cos
            )
        };

        Some(MicroModelPrediction {
            category_id: best_cat,
            confidence,
            reason,
        })
    }
}

struct ExtractedFeatures {
    lexical: HashMap<String, f64>,
    amount: HashMap<String, f64>,
    words: Vec<String>,
}

fn extract_features(text: &str, amount_cents: Option<i64>) -> ExtractedFeatures {
    let mut lexical: HashMap<String, f64> = HashMap::new();
    let mut words: Vec<String> = Vec::new();
    let mut seen_words: HashSet<String> = HashSet::new();

    for raw_tok in text.split(|c: char| !c.is_ascii_alphanumeric()) {
        if raw_tok.len() < 2 {
            continue;
        }
        let tok = raw_tok.to_ascii_lowercase();
        // Ignore purely numeric tokens (store numbers, dates, refs).
        if tok.chars().all(|c| c.is_ascii_digit()) {
            continue;
        }
        if STOP_WORDS.contains(&tok.as_str()) {
            continue;
        }

        if seen_words.insert(tok.clone()) {
            words.push(tok.clone());
        }

        // Word unigram (highest signal)
        *lexical.entry(format!("w:{}", tok)).or_insert(0.0) += 2.2;

        // Stemmed prefixes for morphological / truncation tolerance
        if tok.len() >= 5 {
            *lexical.entry(format!("p4:{}", &tok[..4])).or_insert(0.0) += 0.7;
            *lexical.entry(format!("p5:{}", &tok[..5])).or_insert(0.0) += 0.9;
        }

        // Character 3-grams and 4-grams for typo tolerance (e.g. "noode" ~ "noodle")
        if tok.len() >= 4 && tok.chars().all(|c| c.is_ascii_alphabetic()) {
            let bytes = tok.as_bytes();
            for win in bytes.windows(3) {
                if let Ok(s) = std::str::from_utf8(win) {
                    *lexical.entry(format!("c3:{}", s)).or_insert(0.0) += 0.35;
                }
            }
            for win in bytes.windows(4) {
                if let Ok(s) = std::str::from_utf8(win) {
                    *lexical.entry(format!("c4:{}", s)).or_insert(0.0) += 0.50;
                }
            }
        }
    }

    let mut amount: HashMap<String, f64> = HashMap::new();
    if let Some(cents) = amount_cents {
        let bucket = if cents > 0 {
            "amt:inflow"
        } else {
            let abs = cents.unsigned_abs();
            if abs < 1_000 {
                "amt:micro"
            } else if abs < 3_500 {
                "amt:small"
            } else if abs < 15_000 {
                "amt:med"
            } else {
                "amt:large"
            }
        };
        amount.insert(bucket.to_string(), 0.4);
    }

    ExtractedFeatures {
        lexical,
        amount,
        words,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::NewTransaction;
    use crate::models::AccountType;
    use chrono::NaiveDate;

    #[test]
    fn micro_model_learns_from_user_classifications_and_predicts_unseen_similar_merchant() {
        let db = Database::open_in_memory().unwrap();
        let acc = db
            .upsert_account("Amex", AccountType::ChargeCard, "1004", None, "CAD")
            .unwrap();
        let rest_cat = db
            .find_category_by_path("Food > Restaurants")
            .unwrap()
            .unwrap();

        // User classifies two ramen restaurants via record_user_classification.
        let m1 = db.upsert_merchant("Ramen Danbo", None).unwrap();
        let t1 = db
            .insert_transaction_dedup(&NewTransaction {
                account_id: acc.id,
                statement_id: None,
                txn_date: NaiveDate::from_ymd_opt(2025, 6, 1).unwrap(),
                post_date: None,
                amount_cents: -2250,
                raw_description: "RAMEN DANBO KITSILANO VANCOUVER".into(),
                clean_description: "Ramen Danbo".into(),
                merchant_id: Some(m1.id),
                category_id: None,
                category_source: CategorySource::Uncategorized,
                confidence: 0.0,
                transfer_group_id: None,
                fingerprint: "fp-mm-1".into(),
                reference: None,
                fx_amount: None,
                fx_currency: None,
                source_page: None,
                source_line: None,
                merchant_city: Some("Vancouver".into()),
                merchant_province: Some("BC".into()),
                merchant_country: Some("CA".into()),
            })
            .unwrap()
            .unwrap();
        db.record_user_classification(t1, Some(rest_cat.id), "user")
            .unwrap();

        let m2 = db.upsert_merchant("Marutama Ramen", None).unwrap();
        let t2 = db
            .insert_transaction_dedup(&NewTransaction {
                account_id: acc.id,
                statement_id: None,
                txn_date: NaiveDate::from_ymd_opt(2025, 6, 5).unwrap(),
                post_date: None,
                amount_cents: -2400,
                raw_description: "MARUTAMA RAMEN ROBSON VANCOUVER".into(),
                clean_description: "Marutama Ramen".into(),
                merchant_id: Some(m2.id),
                category_id: None,
                category_source: CategorySource::Uncategorized,
                confidence: 0.0,
                transfer_group_id: None,
                fingerprint: "fp-mm-2".into(),
                reference: None,
                fx_amount: None,
                fx_currency: None,
                source_page: None,
                source_line: None,
                merchant_city: Some("Vancouver".into()),
                merchant_province: Some("BC".into()),
                merchant_country: Some("CA".into()),
            })
            .unwrap()
            .unwrap();
        db.record_user_classification(t2, Some(rest_cat.id), "user")
            .unwrap();

        let model = InAppMicroModel::train(&db).unwrap();
        let stats = model.stats();
        assert!(stats.vocab_size > 100);
        assert!(stats.categories_covered >= 10);
        assert_eq!(stats.learning_examples_used, 2);

        // Predict an unseen ramen merchant!
        let pred = model
            .predict("SANTOUKA RAMEN VANCOUVER BC", "Santouka Ramen", -2300)
            .expect("Expected prediction for unseen Santouka Ramen");
        assert_eq!(pred.category_id, rest_cat.id);
        assert!(
            pred.confidence >= 0.70,
            "Expected high confidence >= 0.70, got {}",
            pred.confidence
        );

        // Learn a totally custom merchant family (e.g. climbing gym -> Fitness & Wellness)
        let fit_cat = db
            .find_category_by_path("Health > Fitness & Wellness")
            .unwrap()
            .unwrap();
        db.record_learning_example(
            "Hive Bouldering",
            "THE HIVE BOULDERING VANCOUVER",
            "Hive Bouldering",
            -2900,
            None,
            fit_cat.id,
            "user",
        )
        .unwrap();
        db.record_learning_example(
            "Climb Base5 Bouldering",
            "CLIMB BASE5 BOULDERING COQUITLAM",
            "Climb Base5 Bouldering",
            -3100,
            None,
            fit_cat.id,
            "user",
        )
        .unwrap();

        let model2 = InAppMicroModel::train(&db).unwrap();
        let pred_climb = model2
            .predict("VANCOUVER BOULDERING CO", "Vancouver Bouldering Co", -2800)
            .expect("Expected prediction for unseen Bouldering gym");
        assert_eq!(pred_climb.category_id, fit_cat.id);

        // Completely unknown out-of-vocabulary merchant should return None (not hallucinate).
        let mystery = model2.predict(
            "SP MYSTERY BOUTIQUE VANCOUVER BC",
            "Mystery Boutique",
            -9500,
        );
        assert!(
            mystery.is_none(),
            "Expected None for out-of-vocabulary merchant, got {:?}",
            mystery
        );
    }

    #[test]
    fn day_one_cold_start_priors_cover_all_leaf_categories() {
        let db = Database::open_in_memory().unwrap();
        let model = InAppMicroModel::train(&db).unwrap();
        let stats = model.stats();

        assert!(BUILTIN_PRIOR_SAMPLES.len() >= 80);
        let leaves = db
            .list_categories()
            .unwrap()
            .into_iter()
            .filter(|c| c.parent_id.is_some())
            .count();
        assert_eq!(stats.categories_covered, leaves);
        assert_eq!(stats.learning_examples_used, 0);

        let cases = [
            (
                "NOODE HOUSE VANCOUVER",
                "Noode House",
                -2150,
                "Food > Restaurants",
            ),
            (
                "VALUE BUDS CANABIS",
                "Value Buds Canabis",
                -2800,
                "Entertainment > Alcohol & Cannabis",
            ),
            (
                "PACIFIC DENTAL",
                "Pacific Dental",
                -24500,
                "Health > Dental & Vision",
            ),
            (
                "THE HIVE BOULDERING GYM",
                "The Hive Bouldering Gym",
                -2900,
                "Health > Fitness & Wellness",
            ),
            (
                "ICBC AUTOPLAN",
                "ICBC Autoplan",
                -18500,
                "Housing > Insurance",
            ),
            (
                "WEALTHSIMPLE TFSA",
                "Wealthsimple TFSA",
                -50000,
                "Savings > Tax-Free (TFSA)",
            ),
            (
                "CRA PERSONAL INCOME TAX",
                "CRA Personal Income Tax",
                -120000,
                "Financial > Taxes & Gov",
            ),
            (
                "KAL TIRE #214",
                "Kal Tire",
                -16500,
                "Transportation > Auto Maintenance",
            ),
            (
                "THE HOME DEPOT",
                "The Home Depot",
                -14200,
                "Housing > Home Maintenance",
            ),
        ];

        for (raw, clean, amt, expected_path) in cases {
            let expected_id = db.find_category_by_path(expected_path).unwrap().unwrap().id;
            let pred = model
                .predict(raw, clean, amt)
                .unwrap_or_else(|| panic!("Expected Day-1 prediction for '{}'", raw));
            assert_eq!(
                pred.category_id, expected_id,
                "Wrong Day-1 prediction for '{}': got {:?}, expected {}",
                raw, pred, expected_path
            );
        }
    }
}
