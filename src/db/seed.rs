use crate::error::Result;
use crate::models::{CategoryKind, RuleMatchType};
use rusqlite::{params, Connection};
use std::collections::HashMap;

pub(super) const EXPANDED_CATEGORY_DEFAULTS: &str = r#"
    WITH parents(name, kind) AS (
        VALUES ('Education', 'essential'), ('Pets', 'essential'), ('Gifts & Giving', 'discretionary')
    )
    INSERT INTO categories (parent_id, name, kind)
    SELECT NULL, p.name, p.kind FROM parents p
    WHERE EXISTS (SELECT 1 FROM categories)
      AND NOT EXISTS (
        SELECT 1 FROM categories c WHERE c.parent_id IS NULL AND c.name = p.name COLLATE NOCASE
      );

    WITH children(parent_name, name, kind) AS (
        VALUES
            ('Education', 'Tuition & Courses', 'essential'),
            ('Education', 'Books & Supplies', 'essential'),
            ('Pets', 'Pet Food & Supplies', 'essential'),
            ('Pets', 'Vet & Grooming', 'essential'),
            ('Gifts & Giving', 'Gifts', 'discretionary'),
            ('Gifts & Giving', 'Charity & Donations', 'discretionary'),
            ('Food', 'Bars & Nightlife', 'discretionary'),
            ('Shopping', 'Home & Furniture', 'discretionary'),
            ('Shopping', 'Software & AI Tools', 'discretionary'),
            ('Shopping', 'Hair & Grooming', 'discretionary'),
            ('Health', 'Dental & Vision', 'essential'),
            ('Health', 'Mental Health & Therapy', 'essential'),
            ('Entertainment', 'Gaming & Hobbies', 'discretionary'),
            ('Entertainment', 'Streaming & Media', 'discretionary'),
            ('Transportation', 'Parking & Tolls', 'essential'),
            ('Financial', 'Debt & Loan Payments', 'essential'),
            ('Travel', 'Vacation & Activities', 'discretionary'),
            ('Income', 'Freelance & Side Income', 'income'),
            ('Income', 'Government Benefits & Rebates', 'income'),
            ('Savings', 'Emergency Fund', 'savings'),
            ('Savings', 'Retirement (RRSP / 401k)', 'savings'),
            ('Savings', 'Tax-Free (TFSA)', 'savings')
    )
    INSERT INTO categories (parent_id, name, kind)
    SELECT p.id, n.name, n.kind
    FROM children n
    JOIN categories p ON p.id = (
        SELECT MIN(id) FROM categories WHERE parent_id IS NULL AND name = n.parent_name COLLATE NOCASE
    )
    WHERE NOT EXISTS (
        SELECT 1 FROM categories c WHERE c.parent_id = p.id AND c.name = n.name COLLATE NOCASE
    );

    WITH expanded(pattern, parent_name, child_name, priority) AS (
        VALUES
            ('(?i)\b(?:TUITION|UDEMY|COURSERA|UNIVERSITY)\b', 'Education', 'Tuition & Courses', 40),
            ('(?i)\b(?:CAMPUS BOOKSTORE|UNIVERSITY BOOKSTORE|TEXTBOOK RENTAL|CHEGG)\b', 'Education', 'Books & Supplies', 43),
            ('(?i)\b(?:PETSMART|PET ?VALU(?:E)?|PETLAND|CHEWY\.COM)\b', 'Pets', 'Pet Food & Supplies', 40),
            ('(?i)\b(?:VETERINARY|VET CLINIC|ANIMAL HOSPITAL|PET GROOMING)\b', 'Pets', 'Vet & Grooming', 41),
            ('(?i)\b(?:HALLMARK|GIFT BASKET|FLOWER DELIVERY)\b', 'Gifts & Giving', 'Gifts', 40),
            ('(?i)\b(?:CANADAHELPS|CHARITY DONATION|CHARITABLE DONATION|UNITED WAY)\b', 'Gifts & Giving', 'Charity & Donations', 42),
            ('(?i)\b(?:PUB|BREWERY|NIGHTCLUB|COCKTAIL LOUNGE)\b', 'Food', 'Bars & Nightlife', 39),
            ('(?i)\b(?:IKEA|HOMEGOODS|WAYFAIR|HOME DEPOT FURNITURE|STRUCTUBE)\b', 'Shopping', 'Home & Furniture', 41),
            ('(?i)\b(?:OPENAI|ANTHROPIC|CLAUDE(?:\.AI)?|GITHUB|CURSOR(?:\.SH|\.COM| AI)|VERCEL|CLOUDFLARE|DIGITALOCEAN|AWS|AMAZON WEB SERVICES)\b', 'Shopping', 'Software & AI Tools', 42),
            ('(?i)\b(?:BARBER(?:SHOP)?|HAIR SALON|SALON|GREAT CLIPS)\b', 'Shopping', 'Hair & Grooming', 40),
            ('(?i)\b(?:DENTIST|OPTOMETRIST|DENTAL (?:CARE|CENTRE|CENTER|GROUP|OFFICE)|LENSCRAFTERS|SPECSAVERS)\b', 'Health', 'Dental & Vision', 41),
            ('(?i)\b(?:PSYCHOTHERAPY|PSYCHOLOGY CLINIC|MENTAL HEALTH|BETTERHELP|TALKSPACE)\b', 'Health', 'Mental Health & Therapy', 41),
            ('(?i)\b(?:STEAM|PLAYSTATION|XBOX|NINTENDO|GOG\.COM)\b', 'Entertainment', 'Gaming & Hobbies', 41),
            ('(?i)\b(?:(?:CRUNCHYROLL|HULU|PARAMOUNT PLUS|PEACOCK TV|MUBI)\b|PARAMOUNT\+(?:[^\w]|$))', 'Entertainment', 'Streaming & Media', 40),
            ('(?i)\b(?:IMPARK PARKING|EASYPARK|INDIGO PARK|407 ETR|PAYBYPHONE|PARKMOBILE|E-ZPASS)\b', 'Transportation', 'Parking & Tolls', 41),
            ('(?i)\b(?:AUTO LOAN|STUDENT LOAN|PERSONAL LOAN|LOAN REPAYMENT)\b', 'Financial', 'Debt & Loan Payments', 41),
            ('(?i)\b(?:GETYOURGUIDE|VIATOR|VACATION PACKAGE|GUIDED TOUR)\b', 'Travel', 'Vacation & Activities', 40),
            ('(?i)\b(?:UPWORK PAYOUT|FIVERR PAYOUT|FREELANCE (?:INCOME|PAYOUT)|GIG PAYOUT)\b', 'Income', 'Freelance & Side Income', 41),
            ('(?i)\b(?:CRA (?:BENEFIT|CHILD BENEFIT)|CANADA CHILD BENEFIT|GST/HST REBATE|CARBON REBATE|CLIMATE ACTION INCENTIVE)\b', 'Income', 'Government Benefits & Rebates', 42),
            ('(?i)\bEMERGENCY FUND\b', 'Savings', 'Emergency Fund', 41),
            ('(?i)\b(?:RRSP|401K) (?:CONTRIB(?:UTION)?|DEPOSIT)\b', 'Savings', 'Retirement (RRSP / 401k)', 42),
            ('(?i)\b(?:TFSA DEPOSIT|TAX-FREE SAVINGS CONTRIBUTION)\b', 'Savings', 'Tax-Free (TFSA)', 42)
    )
    INSERT INTO rules (pattern, match_type, category_id, priority, created_from, enabled)
    SELECT e.pattern, 'regex', c.id, e.priority, 'builtin', 1
    FROM expanded e
    JOIN categories p ON p.id = (
        SELECT MIN(id) FROM categories WHERE parent_id IS NULL AND name = e.parent_name COLLATE NOCASE
    )
    JOIN categories c ON c.id = (
        SELECT MIN(id) FROM categories WHERE parent_id = p.id AND name = e.child_name COLLATE NOCASE
    )
    WHERE NOT EXISTS (
        SELECT 1 FROM rules r WHERE r.pattern = e.pattern COLLATE NOCASE AND r.match_type = 'regex'
    )
    AND NOT EXISTS (
        SELECT 1 FROM app_settings WHERE key = 'deleted_builtin_rule:regex:' || lower(e.pattern)
    );
"#;

/// Seed the default two-level category tree and built-in deterministic rules on first launch.
pub fn seed_defaults(conn: &Connection) -> Result<()> {
    let existing_cats: i64 = conn.query_row("SELECT COUNT(*) FROM categories", [], |r| r.get(0))?;
    if existing_cats > 0 {
        return Ok(());
    }

    let mut ids: HashMap<String, i64> = HashMap::new();

    let parents: &[(&str, CategoryKind)] = &[
        ("Food", CategoryKind::Discretionary),
        ("Housing", CategoryKind::Essential),
        ("Transportation", CategoryKind::Essential),
        ("Shopping", CategoryKind::Discretionary),
        ("Health", CategoryKind::Essential),
        ("Entertainment", CategoryKind::Discretionary),
        ("Financial", CategoryKind::Essential),
        ("Travel", CategoryKind::Discretionary),
        ("Income", CategoryKind::Income),
        ("Transfers", CategoryKind::Transfer),
        ("Savings", CategoryKind::Savings),
    ];

    for (name, kind) in parents {
        conn.execute(
            "INSERT INTO categories (parent_id, name, kind) VALUES (NULL, ?1, ?2)",
            params![name, kind.as_str()],
        )?;
        ids.insert((*name).to_string(), conn.last_insert_rowid());
    }

    let children: &[(&str, &str, CategoryKind)] = &[
        // Food
        ("Food", "Groceries", CategoryKind::Essential),
        ("Food", "Restaurants", CategoryKind::Discretionary),
        ("Food", "Fast Food & Delivery", CategoryKind::Discretionary),
        ("Food", "Coffee & Cafes", CategoryKind::Discretionary),
        // Housing
        ("Housing", "Rent & Mortgage", CategoryKind::Essential),
        ("Housing", "Utilities", CategoryKind::Essential),
        ("Housing", "Internet & Phone", CategoryKind::Essential),
        ("Housing", "Insurance", CategoryKind::Essential),
        ("Housing", "Home Maintenance", CategoryKind::Essential),
        // Transportation
        ("Transportation", "Transit", CategoryKind::Essential),
        ("Transportation", "Rideshare", CategoryKind::Discretionary),
        ("Transportation", "Gas & Parking", CategoryKind::Essential),
        (
            "Transportation",
            "Auto Maintenance",
            CategoryKind::Essential,
        ),
        // Shopping
        ("Shopping", "General Shopping", CategoryKind::Discretionary),
        ("Shopping", "Clothing", CategoryKind::Discretionary),
        ("Shopping", "Electronics", CategoryKind::Discretionary),
        ("Shopping", "Personal Care", CategoryKind::Essential),
        // Health
        ("Health", "Pharmacy & Medical", CategoryKind::Essential),
        ("Health", "Fitness & Wellness", CategoryKind::Discretionary),
        // Entertainment
        (
            "Entertainment",
            "Subscriptions",
            CategoryKind::Discretionary,
        ),
        (
            "Entertainment",
            "Events & Recreation",
            CategoryKind::Discretionary,
        ),
        (
            "Entertainment",
            "Alcohol & Cannabis",
            CategoryKind::Discretionary,
        ),
        // Financial
        ("Financial", "Bank Fees", CategoryKind::Essential),
        ("Financial", "Interest & Charges", CategoryKind::Essential),
        ("Financial", "Taxes & Gov", CategoryKind::Essential),
        // Travel
        ("Travel", "Flights & Hotels", CategoryKind::Discretionary),
        // Income
        ("Income", "Payroll & Salary", CategoryKind::Income),
        ("Income", "Interest & Dividends", CategoryKind::Income),
        ("Income", "Refunds & Cashback", CategoryKind::Income),
        ("Income", "Other Income", CategoryKind::Income),
        // Transfers
        ("Transfers", "Account Transfer", CategoryKind::Transfer),
        ("Transfers", "Credit Card Payment", CategoryKind::Transfer),
        ("Transfers", "e-Transfer", CategoryKind::Transfer),
        // Savings
        (
            "Savings",
            "Investments & Contributions",
            CategoryKind::Savings,
        ),
    ];

    for (parent, child, kind) in children {
        let parent_id = ids[*parent];
        conn.execute(
            "INSERT INTO categories (parent_id, name, kind) VALUES (?1, ?2, ?3)",
            params![parent_id, child, kind.as_str()],
        )?;
        let key = format!("{} > {}", parent, child);
        ids.insert(key, conn.last_insert_rowid());
    }

    // Built-in rules (priority 10..49; user rules default to priority 100+)
    let transfer_rules = [
        ("MB-CREDIT CARD", "Credit Card Payment", 45),
        ("CREDIT CARD PAYMENT", "Credit Card Payment", 45),
        ("BILL PAYMENT", "Credit Card Payment", 35),
        ("VISA PAYMENT", "Credit Card Payment", 45),
        ("MASTERCARD PAYMENT", "Credit Card Payment", 45),
        ("AUTOPAY", "Credit Card Payment", 40),
        ("AUTOMATIC PAYMENT", "Credit Card Payment", 40),
        ("MB-TRANSFER", "Account Transfer", 45),
        ("WWW TRANSFER", "Account Transfer", 45),
        ("TRANSFER TO", "Account Transfer", 35),
        ("TRANSFER FROM", "Account Transfer", 35),
        ("TFR-TO", "Account Transfer", 40),
        ("TFR-FR", "Account Transfer", 40),
        ("E-TFR", "e-Transfer", 35),
        ("INTERAC E-TFR", "e-Transfer", 40),
        ("LOC PAY", "Account Transfer", 40),
    ];
    for (pattern, category, priority) in transfer_rules {
        if let Some(&cat_id) = ids.get(&format!("Transfers > {category}")) {
            conn.execute(
                "INSERT INTO rules (pattern, match_type, category_id, priority, created_from, enabled)
                 VALUES (?1, 'contains', ?2, ?3, 'builtin', 1)",
                params![pattern, cat_id, priority],
            )?;
        }
    }

    let builtin_rules: &[(&str, RuleMatchType, &str, i32)] = &[
        // Transfers & Card Payments
        (
            "FIND & SAVE",
            RuleMatchType::Contains,
            "Transfers > Account Transfer",
            45,
        ),
        (
            "PAYMENT - THANK YOU",
            RuleMatchType::Contains,
            "Transfers > Credit Card Payment",
            45,
        ),
        (
            "PAYMENT RECEIVED",
            RuleMatchType::Contains,
            "Transfers > Credit Card Payment",
            45,
        ),
        (
            "PAYMENT THANK YOU",
            RuleMatchType::Contains,
            "Transfers > Credit Card Payment",
            45,
        ),
        (
            "ONLINE BANKING PAYMENT",
            RuleMatchType::Contains,
            "Transfers > Credit Card Payment",
            45,
        ),
        (
            "RBC CREDIT CARD",
            RuleMatchType::Contains,
            "Transfers > Credit Card Payment",
            40,
        ),
        (
            "AMEX BILL PAYMENT",
            RuleMatchType::Contains,
            "Transfers > Credit Card Payment",
            45,
        ),
        (
            "AMERICAN EXPRESS",
            RuleMatchType::Contains,
            "Transfers > Credit Card Payment",
            40,
        ),
        (
            "ONLINE TRANSFER",
            RuleMatchType::Contains,
            "Transfers > Account Transfer",
            40,
        ),
        (
            "INTERNAL TRANSFER",
            RuleMatchType::Contains,
            "Transfers > Account Transfer",
            40,
        ),
        (
            "INTERAC E-TRANSFER",
            RuleMatchType::Contains,
            "Transfers > e-Transfer",
            30,
        ),
        // Bank Fees & Interest
        (
            "MEMBERSHIP FEE INSTALLMENT",
            RuleMatchType::Contains,
            "Financial > Bank Fees",
            45,
        ),
        (
            "MONTHLY FEE",
            RuleMatchType::Contains,
            "Financial > Bank Fees",
            40,
        ),
        (
            "ANNUAL FEE",
            RuleMatchType::Contains,
            "Financial > Bank Fees",
            40,
        ),
        (
            "SERVICE CHARGE",
            RuleMatchType::Contains,
            "Financial > Bank Fees",
            40,
        ),
        (
            "DEPOSIT INTEREST",
            RuleMatchType::Contains,
            "Income > Interest & Dividends",
            45,
        ),
        (
            "INTEREST CREDIT",
            RuleMatchType::Contains,
            "Income > Interest & Dividends",
            45,
        ),
        (
            "PAYROLL",
            RuleMatchType::Contains,
            "Income > Payroll & Salary",
            45,
        ),
        (
            "DIRECT DEPOSIT",
            RuleMatchType::Contains,
            "Income > Payroll & Salary",
            35,
        ),
        // Alcohol & Cannabis
        (
            "BC LIQUOR",
            RuleMatchType::Contains,
            "Entertainment > Alcohol & Cannabis",
            40,
        ),
        (
            "LIQUOR STORE",
            RuleMatchType::Contains,
            "Entertainment > Alcohol & Cannabis",
            38,
        ),
        (
            "LCBO",
            RuleMatchType::Contains,
            "Entertainment > Alcohol & Cannabis",
            40,
        ),
        // Rideshare & Transit
        (
            "UBER TRIP",
            RuleMatchType::Contains,
            "Transportation > Rideshare",
            40,
        ),
        (
            "UBER *TRIP",
            RuleMatchType::Contains,
            "Transportation > Rideshare",
            40,
        ),
        (
            "LYFT",
            RuleMatchType::Contains,
            "Transportation > Rideshare",
            40,
        ),
        (
            "COMPASS CARD",
            RuleMatchType::Contains,
            "Transportation > Transit",
            38,
        ),
        (
            "COMPASS VENDING",
            RuleMatchType::Contains,
            "Transportation > Transit",
            38,
        ),
        (
            "COMPASS AUTOLOAD",
            RuleMatchType::Contains,
            "Transportation > Transit",
            38,
        ),
        (
            "TRANSLINK",
            RuleMatchType::Contains,
            "Transportation > Transit",
            40,
        ),
        (
            "PRESTO",
            RuleMatchType::Contains,
            "Transportation > Transit",
            38,
        ),
        // Fast food & delivery & coffee
        (
            "DOORDASH",
            RuleMatchType::Contains,
            "Food > Fast Food & Delivery",
            40,
        ),
        (
            "UBER EATS",
            RuleMatchType::Contains,
            "Food > Fast Food & Delivery",
            40,
        ),
        (
            "SKIPTHEDISHES",
            RuleMatchType::Contains,
            "Food > Fast Food & Delivery",
            40,
        ),
        (
            "MCDONALD",
            RuleMatchType::Contains,
            "Food > Fast Food & Delivery",
            38,
        ),
        (
            "TIM HORTONS",
            RuleMatchType::Contains,
            "Food > Coffee & Cafes",
            38,
        ),
        (
            "STARBUCKS",
            RuleMatchType::Contains,
            "Food > Coffee & Cafes",
            38,
        ),
        (
            "JJ BEAN",
            RuleMatchType::Contains,
            "Food > Coffee & Cafes",
            38,
        ),
        // Groceries
        (
            "SAVE-ON-FOODS",
            RuleMatchType::Contains,
            "Food > Groceries",
            38,
        ),
        ("SAFEWAY", RuleMatchType::Contains, "Food > Groceries", 38),
        (
            "SUPERSTORE",
            RuleMatchType::Contains,
            "Food > Groceries",
            38,
        ),
        ("NO FRILLS", RuleMatchType::Contains, "Food > Groceries", 38),
        (
            "WHOLE FOODS",
            RuleMatchType::Contains,
            "Food > Groceries",
            38,
        ),
        (
            "T&T SUPERMARKET",
            RuleMatchType::Contains,
            "Food > Groceries",
            38,
        ),
        (
            "TRADER JOE",
            RuleMatchType::Contains,
            "Food > Groceries",
            38,
        ),
        ("FRESHCO", RuleMatchType::Contains, "Food > Groceries", 38),
        ("METRO", RuleMatchType::Regex, "Food > Groceries", 25),
        // Shopping (multi-category merchants default to General Shopping per outline)
        (
            "AMAZON",
            RuleMatchType::Contains,
            "Shopping > General Shopping",
            35,
        ),
        (
            "AMZN MKTP",
            RuleMatchType::Contains,
            "Shopping > General Shopping",
            35,
        ),
        (
            "COSTCO",
            RuleMatchType::Contains,
            "Shopping > General Shopping",
            35,
        ),
        (
            "WALMART",
            RuleMatchType::Contains,
            "Shopping > General Shopping",
            35,
        ),
        ("H&M", RuleMatchType::Contains, "Shopping > Clothing", 35),
        ("UNIQLO", RuleMatchType::Contains, "Shopping > Clothing", 35),
        (
            "LULULEMON",
            RuleMatchType::Contains,
            "Shopping > Clothing",
            35,
        ),
        // Utilities / Internet / Phone
        (
            "BC HYDRO",
            RuleMatchType::Contains,
            "Housing > Utilities",
            40,
        ),
        (
            "FORTISBC",
            RuleMatchType::Contains,
            "Housing > Utilities",
            40,
        ),
        (
            "TELUS",
            RuleMatchType::Contains,
            "Housing > Internet & Phone",
            38,
        ),
        (
            "ROGERS",
            RuleMatchType::Contains,
            "Housing > Internet & Phone",
            38,
        ),
        (
            "BELL MOBILITY",
            RuleMatchType::Contains,
            "Housing > Internet & Phone",
            38,
        ),
        (
            "FREEDOM MOBILE",
            RuleMatchType::Contains,
            "Housing > Internet & Phone",
            38,
        ),
        (
            "FIDO",
            RuleMatchType::Contains,
            "Housing > Internet & Phone",
            38,
        ),
        // Subscriptions
        (
            "NETFLIX",
            RuleMatchType::Contains,
            "Entertainment > Subscriptions",
            38,
        ),
        (
            "SPOTIFY",
            RuleMatchType::Contains,
            "Entertainment > Subscriptions",
            38,
        ),
        (
            "APPLE.COM/BILL",
            RuleMatchType::Contains,
            "Entertainment > Subscriptions",
            35,
        ),
        (
            "OPENAI",
            RuleMatchType::Contains,
            "Entertainment > Subscriptions",
            35,
        ),
        (
            "YOUTUBE PREMIUM",
            RuleMatchType::Contains,
            "Entertainment > Subscriptions",
            38,
        ),
        // Pharmacy / Health
        (
            "SHOPPERS DRUG MART",
            RuleMatchType::Contains,
            "Health > Pharmacy & Medical",
            35,
        ),
        (
            "LONDON DRUGS",
            RuleMatchType::Contains,
            "Health > Pharmacy & Medical",
            35,
        ),
        (
            r"(?i)\bGNC\b",
            RuleMatchType::Regex,
            "Health > Pharmacy & Medical",
            35,
        ),
        (
            "REXALL",
            RuleMatchType::Contains,
            "Health > Pharmacy & Medical",
            35,
        ),
    ];

    for (pattern, match_type, cat_key, priority) in builtin_rules {
        if let Some(&cat_id) = ids.get(*cat_key) {
            let final_pattern = if *match_type == RuleMatchType::Regex && *pattern == "METRO" {
                r"(?i)\bMETRO\s+#?\d+"
            } else {
                *pattern
            };
            conn.execute(
                "INSERT INTO rules (pattern, match_type, category_id, priority, created_from, enabled)
                 VALUES (?1, ?2, ?3, ?4, 'builtin', 1)",
                params![final_pattern, match_type.as_str(), cat_id, priority],
            )?;
        }
    }

    conn.execute_batch(EXPANDED_CATEGORY_DEFAULTS)?;
    Ok(())
}

/// Idempotently ensures post-migration categories (`Entertainment > Alcohol & Cannabis`) and the
/// expanded built-in rule set exist on both fresh and migrated databases without disturbing
/// user-created rules.
pub fn ensure_post_migration_rules(conn: &Connection) -> Result<()> {
    conn.execute_batch(
        r#"
        INSERT OR IGNORE INTO categories (parent_id, name, kind)
        SELECT id, 'Alcohol & Cannabis', 'discretionary'
        FROM categories
        WHERE parent_id IS NULL AND name = 'Entertainment';

        UPDATE rules
        SET category_id = (
            SELECT c.id
            FROM categories c
            INNER JOIN categories p ON p.id = c.parent_id
            WHERE p.parent_id IS NULL AND p.name = 'Entertainment' AND c.name = 'Alcohol & Cannabis'
            LIMIT 1
        )
        WHERE created_from = 'builtin'
          AND category_id IN (
              SELECT c.id
              FROM categories c
              INNER JOIN categories p ON p.id = c.parent_id
              WHERE p.parent_id IS NULL AND p.name = 'Food' AND c.name = 'Alcohol'
          )
          AND EXISTS (
              SELECT 1
              FROM categories c
              INNER JOIN categories p ON p.id = c.parent_id
              WHERE p.parent_id IS NULL AND p.name = 'Entertainment' AND c.name = 'Alcohol & Cannabis'
          );

        -- Fix category contradiction: move medical/dental/physio/clinic built-in rules to Health > Pharmacy & Medical.
        UPDATE rules
        SET category_id = (
            SELECT c.id
            FROM categories c
            INNER JOIN categories p ON p.id = c.parent_id
            WHERE p.parent_id IS NULL AND p.name = 'Health' AND c.name = 'Pharmacy & Medical'
            LIMIT 1
        )
        WHERE created_from = 'builtin'
          AND upper(pattern) IN ('PHYSIO', 'DENTAL', 'DENTIST', 'OPTOMETR', 'CLINIC', 'CHIROPRACT')
          AND EXISTS (
              SELECT 1
              FROM categories c
              INNER JOIN categories p ON p.id = c.parent_id
              WHERE p.parent_id IS NULL AND p.name = 'Health' AND c.name = 'Pharmacy & Medical'
          );

        -- Remove legacy false-positive / trailing-space built-in substring rules so safer
        -- word-boundary / specific rules inserted below replace them cleanly without touching user rules.
        DELETE FROM rules
        WHERE created_from = 'builtin'
          AND match_type = 'contains'
          AND upper(pattern) IN ('OCS', 'STEAM', 'SHELL', 'GNC', 'COMPASS', 'PHO ', 'POKE ', 'IGA ', 'SPA ');
        "#,
    )?;

    let mut cat_ids: HashMap<String, i64> = HashMap::new();
    {
        let mut stmt = conn.prepare(
            "SELECT p.name || ' > ' || c.name, c.id
             FROM categories c
             INNER JOIN categories p ON p.id = c.parent_id
             WHERE p.parent_id IS NULL",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))?;
        for row in rows {
            let (k, id) = row?;
            cat_ids.insert(k, id);
        }
    }

    let expanded_rules: &[(&str, RuleMatchType, &str, i32)] = &[
        // High-priority overrides (42-46) that beat broader brand rules
        (
            "COSTCO GAS",
            RuleMatchType::Contains,
            "Transportation > Gas & Parking",
            44,
        ),
        (
            "AMAZON PRIME",
            RuleMatchType::Contains,
            "Entertainment > Subscriptions",
            44,
        ),
        (
            "AMZN PRIME",
            RuleMatchType::Contains,
            "Entertainment > Subscriptions",
            44,
        ),
        (
            "PRIME VIDEO",
            RuleMatchType::Contains,
            "Entertainment > Subscriptions",
            44,
        ),
        (
            "UBER ONE",
            RuleMatchType::Contains,
            "Entertainment > Subscriptions",
            44,
        ),
        (
            "CASHBACK",
            RuleMatchType::Contains,
            "Income > Refunds & Cashback",
            44,
        ),
        (
            "STATEMENT CREDIT",
            RuleMatchType::Contains,
            "Income > Refunds & Cashback",
            44,
        ),
        (
            "REFUND",
            RuleMatchType::Contains,
            "Income > Refunds & Cashback",
            44,
        ),
        (
            "GST/HST CREDIT",
            RuleMatchType::Contains,
            "Income > Other Income",
            44,
        ),
        (
            "CANADA RIT",
            RuleMatchType::Contains,
            "Income > Other Income",
            44,
        ),
        // Entertainment > Alcohol & Cannabis
        (
            "BC LIQUOR",
            RuleMatchType::Contains,
            "Entertainment > Alcohol & Cannabis",
            40,
        ),
        (
            "BCLDB",
            RuleMatchType::Contains,
            "Entertainment > Alcohol & Cannabis",
            40,
        ),
        (
            "LIQUOR STORE",
            RuleMatchType::Contains,
            "Entertainment > Alcohol & Cannabis",
            38,
        ),
        (
            "LIQUOR DEPOT",
            RuleMatchType::Contains,
            "Entertainment > Alcohol & Cannabis",
            38,
        ),
        (
            "LIQUOR BARN",
            RuleMatchType::Contains,
            "Entertainment > Alcohol & Cannabis",
            38,
        ),
        (
            "EVERYTHING WINE",
            RuleMatchType::Contains,
            "Entertainment > Alcohol & Cannabis",
            38,
        ),
        (
            "WINE & BEYOND",
            RuleMatchType::Contains,
            "Entertainment > Alcohol & Cannabis",
            38,
        ),
        (
            "LCBO",
            RuleMatchType::Contains,
            "Entertainment > Alcohol & Cannabis",
            40,
        ),
        (
            "THE BEER STORE",
            RuleMatchType::Contains,
            "Entertainment > Alcohol & Cannabis",
            38,
        ),
        (
            "SAQ",
            RuleMatchType::Contains,
            "Entertainment > Alcohol & Cannabis",
            38,
        ),
        (
            "NSLC",
            RuleMatchType::Contains,
            "Entertainment > Alcohol & Cannabis",
            38,
        ),
        (
            "CANNABIS",
            RuleMatchType::Contains,
            "Entertainment > Alcohol & Cannabis",
            39,
        ),
        (
            "BC CANNABIS",
            RuleMatchType::Contains,
            "Entertainment > Alcohol & Cannabis",
            40,
        ),
        (
            r"(?i)\bOCS\b",
            RuleMatchType::Regex,
            "Entertainment > Alcohol & Cannabis",
            38,
        ),
        (
            "ONTARIO CANNABIS",
            RuleMatchType::Contains,
            "Entertainment > Alcohol & Cannabis",
            38,
        ),
        (
            "SQDC",
            RuleMatchType::Contains,
            "Entertainment > Alcohol & Cannabis",
            38,
        ),
        (
            "CANNA CABANA",
            RuleMatchType::Contains,
            "Entertainment > Alcohol & Cannabis",
            38,
        ),
        (
            "VALUE BUDS",
            RuleMatchType::Contains,
            "Entertainment > Alcohol & Cannabis",
            38,
        ),
        (
            "TOKYO SMOKE",
            RuleMatchType::Contains,
            "Entertainment > Alcohol & Cannabis",
            38,
        ),
        (
            "SPIRITLEAF",
            RuleMatchType::Contains,
            "Entertainment > Alcohol & Cannabis",
            38,
        ),
        (
            "FIRE & FLOWER",
            RuleMatchType::Contains,
            "Entertainment > Alcohol & Cannabis",
            38,
        ),
        (
            "DISPENSARY",
            RuleMatchType::Contains,
            "Entertainment > Alcohol & Cannabis",
            38,
        ),
        (
            "BREWING",
            RuleMatchType::Contains,
            "Entertainment > Alcohol & Cannabis",
            34,
        ),
        (
            "TAPROOM",
            RuleMatchType::Contains,
            "Entertainment > Alcohol & Cannabis",
            34,
        ),
        (
            "BREWERY",
            RuleMatchType::Contains,
            "Entertainment > Alcohol & Cannabis",
            34,
        ),
        // Food > Restaurants
        ("EARLS", RuleMatchType::Contains, "Food > Restaurants", 36),
        (
            "CACTUS CLUB",
            RuleMatchType::Contains,
            "Food > Restaurants",
            36,
        ),
        (
            "WHITE SPOT",
            RuleMatchType::Contains,
            "Food > Restaurants",
            36,
        ),
        (
            "BOSTON PIZZA",
            RuleMatchType::Contains,
            "Food > Restaurants",
            36,
        ),
        ("NANDO", RuleMatchType::Contains, "Food > Restaurants", 36),
        ("NOODLE", RuleMatchType::Contains, "Food > Restaurants", 33),
        ("NOODE", RuleMatchType::Contains, "Food > Restaurants", 33),
        ("SUSHI", RuleMatchType::Contains, "Food > Restaurants", 33),
        ("RAMEN", RuleMatchType::Contains, "Food > Restaurants", 33),
        (
            r"(?i)\bPHO\b",
            RuleMatchType::Regex,
            "Food > Restaurants",
            33,
        ),
        ("PIZZA", RuleMatchType::Contains, "Food > Restaurants", 32),
        ("BISTRO", RuleMatchType::Contains, "Food > Restaurants", 33),
        (
            "TRATTORIA",
            RuleMatchType::Contains,
            "Food > Restaurants",
            33,
        ),
        ("OSTERIA", RuleMatchType::Contains, "Food > Restaurants", 33),
        (
            "STEAKHOUSE",
            RuleMatchType::Contains,
            "Food > Restaurants",
            33,
        ),
        (
            "STEAK HOUSE",
            RuleMatchType::Contains,
            "Food > Restaurants",
            33,
        ),
        ("IZAKAYA", RuleMatchType::Contains, "Food > Restaurants", 33),
        (
            "SHAWARMA",
            RuleMatchType::Contains,
            "Food > Restaurants",
            33,
        ),
        ("DONAIR", RuleMatchType::Contains, "Food > Restaurants", 33),
        (
            "TAQUERIA",
            RuleMatchType::Contains,
            "Food > Restaurants",
            33,
        ),
        ("TACOS", RuleMatchType::Contains, "Food > Restaurants", 33),
        ("DIM SUM", RuleMatchType::Contains, "Food > Restaurants", 33),
        (
            "DUMPLING",
            RuleMatchType::Contains,
            "Food > Restaurants",
            33,
        ),
        ("HOTPOT", RuleMatchType::Contains, "Food > Restaurants", 33),
        ("HOT POT", RuleMatchType::Contains, "Food > Restaurants", 33),
        ("CURRY", RuleMatchType::Contains, "Food > Restaurants", 33),
        (
            "RESTAURANT",
            RuleMatchType::Contains,
            "Food > Restaurants",
            33,
        ),
        ("EATERY", RuleMatchType::Contains, "Food > Restaurants", 33),
        ("DINER", RuleMatchType::Contains, "Food > Restaurants", 33),
        ("CANTINA", RuleMatchType::Contains, "Food > Restaurants", 33),
        (
            "BRASSERIE",
            RuleMatchType::Contains,
            "Food > Restaurants",
            33,
        ),
        (
            r"(?i)\bPOKE\b",
            RuleMatchType::Regex,
            "Food > Restaurants",
            33,
        ),
        // Food > Fast Food & Delivery
        (
            "SUBWAY",
            RuleMatchType::Contains,
            "Food > Fast Food & Delivery",
            38,
        ),
        (
            "A&W",
            RuleMatchType::Contains,
            "Food > Fast Food & Delivery",
            38,
        ),
        (
            "WENDY",
            RuleMatchType::Contains,
            "Food > Fast Food & Delivery",
            38,
        ),
        (
            "POPEYES",
            RuleMatchType::Contains,
            "Food > Fast Food & Delivery",
            38,
        ),
        (
            "KFC",
            RuleMatchType::Contains,
            "Food > Fast Food & Delivery",
            38,
        ),
        (
            "CHIPOTLE",
            RuleMatchType::Contains,
            "Food > Fast Food & Delivery",
            38,
        ),
        (
            "DOMINO",
            RuleMatchType::Contains,
            "Food > Fast Food & Delivery",
            38,
        ),
        (
            "PANAGO",
            RuleMatchType::Contains,
            "Food > Fast Food & Delivery",
            38,
        ),
        (
            "FIVE GUYS",
            RuleMatchType::Contains,
            "Food > Fast Food & Delivery",
            38,
        ),
        (
            "DAIRY QUEEN",
            RuleMatchType::Contains,
            "Food > Fast Food & Delivery",
            38,
        ),
        (
            "BURGER KING",
            RuleMatchType::Contains,
            "Food > Fast Food & Delivery",
            38,
        ),
        (
            "TACO BELL",
            RuleMatchType::Contains,
            "Food > Fast Food & Delivery",
            38,
        ),
        (
            "HARVEY'S",
            RuleMatchType::Contains,
            "Food > Fast Food & Delivery",
            38,
        ),
        (
            "MARY BROWN",
            RuleMatchType::Contains,
            "Food > Fast Food & Delivery",
            38,
        ),
        (
            "CHICK-FIL-A",
            RuleMatchType::Contains,
            "Food > Fast Food & Delivery",
            38,
        ),
        // Food > Coffee & Cafes
        (
            "SECOND CUP",
            RuleMatchType::Contains,
            "Food > Coffee & Cafes",
            36,
        ),
        (
            "BLENZ",
            RuleMatchType::Contains,
            "Food > Coffee & Cafes",
            36,
        ),
        (
            "WAVES COFFEE",
            RuleMatchType::Contains,
            "Food > Coffee & Cafes",
            36,
        ),
        (
            "CHATIME",
            RuleMatchType::Contains,
            "Food > Coffee & Cafes",
            36,
        ),
        (
            "GONG CHA",
            RuleMatchType::Contains,
            "Food > Coffee & Cafes",
            36,
        ),
        ("CAFE", RuleMatchType::Contains, "Food > Coffee & Cafes", 32),
        (
            "COFFEE",
            RuleMatchType::Contains,
            "Food > Coffee & Cafes",
            32,
        ),
        (
            "ESPRESSO",
            RuleMatchType::Contains,
            "Food > Coffee & Cafes",
            32,
        ),
        (
            "ROASTERY",
            RuleMatchType::Contains,
            "Food > Coffee & Cafes",
            32,
        ),
        (
            "ROASTERS",
            RuleMatchType::Contains,
            "Food > Coffee & Cafes",
            32,
        ),
        (
            "BAKERY",
            RuleMatchType::Contains,
            "Food > Coffee & Cafes",
            32,
        ),
        (
            "PATISSERIE",
            RuleMatchType::Contains,
            "Food > Coffee & Cafes",
            32,
        ),
        ("BOBA", RuleMatchType::Contains, "Food > Coffee & Cafes", 32),
        (
            "BUBBLE TEA",
            RuleMatchType::Contains,
            "Food > Coffee & Cafes",
            32,
        ),
        // Food > Groceries
        ("LOBLAWS", RuleMatchType::Contains, "Food > Groceries", 38),
        ("SOBEYS", RuleMatchType::Contains, "Food > Groceries", 38),
        (
            "METRO GROCERY",
            RuleMatchType::Contains,
            "Food > Groceries",
            38,
        ),
        (r"(?i)\bIGA\b", RuleMatchType::Regex, "Food > Groceries", 38),
        ("FARM BOY", RuleMatchType::Contains, "Food > Groceries", 38),
        ("FORTINOS", RuleMatchType::Contains, "Food > Groceries", 38),
        ("ZEHRS", RuleMatchType::Contains, "Food > Groceries", 38),
        ("LONGOS", RuleMatchType::Contains, "Food > Groceries", 38),
        (
            "URBAN FARE",
            RuleMatchType::Contains,
            "Food > Groceries",
            38,
        ),
        (
            "CHOICES MARKET",
            RuleMatchType::Contains,
            "Food > Groceries",
            38,
        ),
        ("NESTER'S", RuleMatchType::Contains, "Food > Groceries", 38),
        (
            "THRIFTY FOODS",
            RuleMatchType::Contains,
            "Food > Groceries",
            38,
        ),
        ("H-MART", RuleMatchType::Contains, "Food > Groceries", 38),
        ("H MART", RuleMatchType::Contains, "Food > Groceries", 38),
        ("PAT MART", RuleMatchType::Contains, "Food > Groceries", 38),
        (
            "KIM'S MART",
            RuleMatchType::Contains,
            "Food > Groceries",
            38,
        ),
        (
            "PRICE SMART",
            RuleMatchType::Contains,
            "Food > Groceries",
            38,
        ),
        (
            "SUPERMARKET",
            RuleMatchType::Contains,
            "Food > Groceries",
            33,
        ),
        ("GROCERY", RuleMatchType::Contains, "Food > Groceries", 33),
        // Housing > Rent & Mortgage, Insurance, Home Maintenance
        (
            "MORTGAGE",
            RuleMatchType::Contains,
            "Housing > Rent & Mortgage",
            38,
        ),
        (
            "APARTMENTS RENT",
            RuleMatchType::Contains,
            "Housing > Rent & Mortgage",
            38,
        ),
        (
            "RENT PAYMENT",
            RuleMatchType::Contains,
            "Housing > Rent & Mortgage",
            38,
        ),
        ("ICBC", RuleMatchType::Contains, "Housing > Insurance", 36),
        (
            "INSURANCE",
            RuleMatchType::Contains,
            "Housing > Insurance",
            36,
        ),
        (
            "HOME DEPOT",
            RuleMatchType::Contains,
            "Housing > Home Maintenance",
            35,
        ),
        (
            "RONA",
            RuleMatchType::Contains,
            "Housing > Home Maintenance",
            35,
        ),
        (
            "LOWES",
            RuleMatchType::Contains,
            "Housing > Home Maintenance",
            35,
        ),
        (
            "CANADIAN TIRE",
            RuleMatchType::Contains,
            "Housing > Home Maintenance",
            35,
        ),
        // Transportation > Transit, Gas & Parking, Auto Maintenance
        (
            "COMPASS CARD",
            RuleMatchType::Contains,
            "Transportation > Transit",
            38,
        ),
        (
            "COMPASS VENDING",
            RuleMatchType::Contains,
            "Transportation > Transit",
            38,
        ),
        (
            "COMPASS AUTOLOAD",
            RuleMatchType::Contains,
            "Transportation > Transit",
            38,
        ),
        (
            "BC FERRIES",
            RuleMatchType::Contains,
            "Transportation > Transit",
            38,
        ),
        (
            "GO TRANSIT",
            RuleMatchType::Contains,
            "Transportation > Transit",
            38,
        ),
        (
            r"(?i)\bSTM\b",
            RuleMatchType::Regex,
            "Transportation > Transit",
            38,
        ),
        (
            r"(?i)\bSHELL\b",
            RuleMatchType::Regex,
            "Transportation > Gas & Parking",
            36,
        ),
        (
            "ESSO",
            RuleMatchType::Contains,
            "Transportation > Gas & Parking",
            36,
        ),
        (
            "CHEVRON",
            RuleMatchType::Contains,
            "Transportation > Gas & Parking",
            36,
        ),
        (
            "PETRO-CANADA",
            RuleMatchType::Contains,
            "Transportation > Gas & Parking",
            36,
        ),
        (
            "PETRO CANADA",
            RuleMatchType::Contains,
            "Transportation > Gas & Parking",
            36,
        ),
        (
            "HUSKY",
            RuleMatchType::Contains,
            "Transportation > Gas & Parking",
            36,
        ),
        (
            "MOBIL",
            RuleMatchType::Contains,
            "Transportation > Gas & Parking",
            36,
        ),
        (
            "CO-OP GAS",
            RuleMatchType::Contains,
            "Transportation > Gas & Parking",
            36,
        ),
        (
            "ULTRAMAR",
            RuleMatchType::Contains,
            "Transportation > Gas & Parking",
            36,
        ),
        (
            "IMPARK",
            RuleMatchType::Contains,
            "Transportation > Gas & Parking",
            36,
        ),
        (
            "EASYPARK",
            RuleMatchType::Contains,
            "Transportation > Gas & Parking",
            36,
        ),
        (
            "INDIGO PARK",
            RuleMatchType::Contains,
            "Transportation > Gas & Parking",
            36,
        ),
        (
            "PAYBYPHONE",
            RuleMatchType::Contains,
            "Transportation > Gas & Parking",
            36,
        ),
        (
            "PARKING",
            RuleMatchType::Contains,
            "Transportation > Gas & Parking",
            33,
        ),
        (
            "PARKADE",
            RuleMatchType::Contains,
            "Transportation > Gas & Parking",
            33,
        ),
        (
            "KAL TIRE",
            RuleMatchType::Contains,
            "Transportation > Auto Maintenance",
            36,
        ),
        (
            "MR LUBE",
            RuleMatchType::Contains,
            "Transportation > Auto Maintenance",
            36,
        ),
        (
            "JIFFY LUBE",
            RuleMatchType::Contains,
            "Transportation > Auto Maintenance",
            36,
        ),
        (
            "AUTO REPAIR",
            RuleMatchType::Contains,
            "Transportation > Auto Maintenance",
            36,
        ),
        (
            "OIL CHANGE",
            RuleMatchType::Contains,
            "Transportation > Auto Maintenance",
            36,
        ),
        // Entertainment > Events & Recreation
        (
            "CINEPLEX",
            RuleMatchType::Contains,
            "Entertainment > Events & Recreation",
            36,
        ),
        (
            "LANDMARK CINEMA",
            RuleMatchType::Contains,
            "Entertainment > Events & Recreation",
            36,
        ),
        (
            "TICKETMASTER",
            RuleMatchType::Contains,
            "Entertainment > Events & Recreation",
            36,
        ),
        (
            "STUBHUB",
            RuleMatchType::Contains,
            "Entertainment > Events & Recreation",
            36,
        ),
        (
            "STEAMGAMES",
            RuleMatchType::Contains,
            "Entertainment > Events & Recreation",
            36,
        ),
        (
            "STEAM GAMES",
            RuleMatchType::Contains,
            "Entertainment > Events & Recreation",
            36,
        ),
        (
            "STEAMPOWERED",
            RuleMatchType::Contains,
            "Entertainment > Events & Recreation",
            36,
        ),
        (
            "STEAM PURCHASE",
            RuleMatchType::Contains,
            "Entertainment > Events & Recreation",
            36,
        ),
        (
            "PLAYSTATION",
            RuleMatchType::Contains,
            "Entertainment > Events & Recreation",
            36,
        ),
        (
            "XBOX",
            RuleMatchType::Contains,
            "Entertainment > Events & Recreation",
            36,
        ),
        (
            "NINTENDO",
            RuleMatchType::Contains,
            "Entertainment > Events & Recreation",
            36,
        ),
        (
            "CINEMA",
            RuleMatchType::Contains,
            "Entertainment > Events & Recreation",
            33,
        ),
        (
            "THEATRE",
            RuleMatchType::Contains,
            "Entertainment > Events & Recreation",
            33,
        ),
        (
            "BOWLING",
            RuleMatchType::Contains,
            "Entertainment > Events & Recreation",
            33,
        ),
        (
            "ARCADE",
            RuleMatchType::Contains,
            "Entertainment > Events & Recreation",
            33,
        ),
        (
            "ESCAPE ROOM",
            RuleMatchType::Contains,
            "Entertainment > Events & Recreation",
            33,
        ),
        (
            "MUSEUM",
            RuleMatchType::Contains,
            "Entertainment > Events & Recreation",
            33,
        ),
        // Health > Pharmacy & Medical
        (
            r"(?i)\bGNC\b",
            RuleMatchType::Regex,
            "Health > Pharmacy & Medical",
            35,
        ),
        (
            "PHYSIO",
            RuleMatchType::Contains,
            "Health > Pharmacy & Medical",
            35,
        ),
        (
            "DENTAL",
            RuleMatchType::Contains,
            "Health > Pharmacy & Medical",
            35,
        ),
        (
            "DENTIST",
            RuleMatchType::Contains,
            "Health > Pharmacy & Medical",
            35,
        ),
        (
            "OPTOMETR",
            RuleMatchType::Contains,
            "Health > Pharmacy & Medical",
            35,
        ),
        (
            "CLINIC",
            RuleMatchType::Contains,
            "Health > Pharmacy & Medical",
            35,
        ),
        (
            "CHIROPRACT",
            RuleMatchType::Contains,
            "Health > Pharmacy & Medical",
            35,
        ),
        // Health > Fitness & Wellness
        (
            "GOODLIFE",
            RuleMatchType::Contains,
            "Health > Fitness & Wellness",
            36,
        ),
        (
            "ANYTIME FITNESS",
            RuleMatchType::Contains,
            "Health > Fitness & Wellness",
            36,
        ),
        (
            "PLANET FITNESS",
            RuleMatchType::Contains,
            "Health > Fitness & Wellness",
            36,
        ),
        (
            "EQUINOX",
            RuleMatchType::Contains,
            "Health > Fitness & Wellness",
            36,
        ),
        (
            "YMCA",
            RuleMatchType::Contains,
            "Health > Fitness & Wellness",
            36,
        ),
        (
            "CLUB16",
            RuleMatchType::Contains,
            "Health > Fitness & Wellness",
            36,
        ),
        (
            "STEVE NASH",
            RuleMatchType::Contains,
            "Health > Fitness & Wellness",
            36,
        ),
        (
            "FITNESS WORLD",
            RuleMatchType::Contains,
            "Health > Fitness & Wellness",
            36,
        ),
        (
            "CROSSFIT",
            RuleMatchType::Contains,
            "Health > Fitness & Wellness",
            33,
        ),
        (
            "PILATES",
            RuleMatchType::Contains,
            "Health > Fitness & Wellness",
            33,
        ),
        (
            "YOGA",
            RuleMatchType::Contains,
            "Health > Fitness & Wellness",
            33,
        ),
        // Financial > Interest & Charges, Taxes & Gov
        (
            "PURCHASE INTEREST",
            RuleMatchType::Contains,
            "Financial > Interest & Charges",
            42,
        ),
        (
            "OVERDRAFT INTEREST",
            RuleMatchType::Contains,
            "Financial > Interest & Charges",
            42,
        ),
        (
            "INTEREST CHARGE",
            RuleMatchType::Contains,
            "Financial > Interest & Charges",
            42,
        ),
        (
            "INCOME TAX",
            RuleMatchType::Contains,
            "Financial > Taxes & Gov",
            38,
        ),
        (
            "PROPERTY TAX",
            RuleMatchType::Contains,
            "Financial > Taxes & Gov",
            38,
        ),
        (
            r"(?i)\bCRA\b",
            RuleMatchType::Regex,
            "Financial > Taxes & Gov",
            38,
        ),
        // Savings > Investments & Contributions
        (
            "WEALTHSIMPLE",
            RuleMatchType::Contains,
            "Savings > Investments & Contributions",
            38,
        ),
        (
            "QUESTRADE",
            RuleMatchType::Contains,
            "Savings > Investments & Contributions",
            38,
        ),
        (
            "TFSA CONTRIB",
            RuleMatchType::Contains,
            "Savings > Investments & Contributions",
            38,
        ),
        (
            "RRSP DEPOSIT",
            RuleMatchType::Contains,
            "Savings > Investments & Contributions",
            38,
        ),
        (
            "RRSP CONTRIB",
            RuleMatchType::Contains,
            "Savings > Investments & Contributions",
            38,
        ),
        // Travel > Flights & Hotels
        (
            "AIR CANADA",
            RuleMatchType::Contains,
            "Travel > Flights & Hotels",
            36,
        ),
        (
            "WESTJET",
            RuleMatchType::Contains,
            "Travel > Flights & Hotels",
            36,
        ),
        (
            "PORTER AIR",
            RuleMatchType::Contains,
            "Travel > Flights & Hotels",
            36,
        ),
        (
            "FLAIR AIR",
            RuleMatchType::Contains,
            "Travel > Flights & Hotels",
            36,
        ),
        (
            "DELTA AIR",
            RuleMatchType::Contains,
            "Travel > Flights & Hotels",
            36,
        ),
        (
            "UNITED AIR",
            RuleMatchType::Contains,
            "Travel > Flights & Hotels",
            36,
        ),
        (
            "AIRBNB",
            RuleMatchType::Contains,
            "Travel > Flights & Hotels",
            36,
        ),
        (
            "MARRIOTT",
            RuleMatchType::Contains,
            "Travel > Flights & Hotels",
            36,
        ),
        (
            "HILTON",
            RuleMatchType::Contains,
            "Travel > Flights & Hotels",
            36,
        ),
        (
            "HYATT",
            RuleMatchType::Contains,
            "Travel > Flights & Hotels",
            36,
        ),
        (
            "EXPEDIA",
            RuleMatchType::Contains,
            "Travel > Flights & Hotels",
            36,
        ),
        (
            "BOOKING.COM",
            RuleMatchType::Contains,
            "Travel > Flights & Hotels",
            36,
        ),
        (
            "HOTELS.COM",
            RuleMatchType::Contains,
            "Travel > Flights & Hotels",
            36,
        ),
        // Shopping > Electronics
        (
            "BEST BUY",
            RuleMatchType::Contains,
            "Shopping > Electronics",
            36,
        ),
        (
            "MEMORY EXPRESS",
            RuleMatchType::Contains,
            "Shopping > Electronics",
            36,
        ),
        (
            "CANADA COMPUTERS",
            RuleMatchType::Contains,
            "Shopping > Electronics",
            36,
        ),
        (
            "APPLE STORE",
            RuleMatchType::Contains,
            "Shopping > Electronics",
            36,
        ),
        (
            "MICROSOFT STORE",
            RuleMatchType::Contains,
            "Shopping > Electronics",
            36,
        ),
        // Shopping > Personal Care
        (
            "SEPHORA",
            RuleMatchType::Contains,
            "Shopping > Personal Care",
            36,
        ),
        (
            "BARBER",
            RuleMatchType::Contains,
            "Shopping > Personal Care",
            33,
        ),
        (
            "SALON",
            RuleMatchType::Contains,
            "Shopping > Personal Care",
            33,
        ),
        (
            "HAIRCUT",
            RuleMatchType::Contains,
            "Shopping > Personal Care",
            33,
        ),
        (
            r"(?i)\bSPA\b",
            RuleMatchType::Regex,
            "Shopping > Personal Care",
            33,
        ),
    ];

    let mut insert_stmt = conn.prepare(
        "INSERT INTO rules (pattern, match_type, category_id, priority, created_from, enabled)
         SELECT ?1, ?2, ?3, ?4, 'builtin', 1
         WHERE NOT EXISTS (
             SELECT 1 FROM rules
             WHERE lower(pattern) = lower(?1) AND match_type = ?2
         )
         AND NOT EXISTS (
             SELECT 1 FROM app_settings
             WHERE key = 'deleted_builtin_rule:' || ?2 || ':' || lower(?1)
         )",
    )?;

    for (pattern, match_type, cat_key, priority) in expanded_rules {
        if let Some(&cat_id) = cat_ids.get(*cat_key) {
            insert_stmt.execute(params![pattern, match_type.as_str(), cat_id, priority])?;
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Database;
    use std::collections::HashSet;

    #[test]
    fn all_default_leaf_categories_are_covered_and_legacy_traps_migrated() {
        let db = Database::open_in_memory().unwrap();
        let cats = db.list_categories().unwrap();
        let parent_ids: HashSet<i64> = cats.iter().filter_map(|c| c.parent_id).collect();
        let leaf_ids: HashSet<i64> = cats
            .iter()
            .filter(|c| !parent_ids.contains(&c.id))
            .map(|c| c.id)
            .collect();
        assert_eq!(leaf_ids.len(), 56);

        let rules = db.list_rules().unwrap();
        let covered_cats: HashSet<i64> = rules.iter().map(|r| r.category_id).collect();
        for leaf_id in &leaf_ids {
            assert!(
                covered_cats.contains(leaf_id),
                "Leaf category id {} has no built-in rule coverage",
                leaf_id
            );
        }

        // Verify medical rules are under Health > Pharmacy & Medical, not Fitness & Wellness.
        let med_cat = db
            .find_category_by_path("Health > Pharmacy & Medical")
            .unwrap()
            .unwrap();
        for pat in [
            "PHYSIO",
            "DENTAL",
            "DENTIST",
            "OPTOMETR",
            "CLINIC",
            "CHIROPRACT",
        ] {
            let r = rules
                .iter()
                .find(|r| r.pattern.eq_ignore_ascii_case(pat))
                .unwrap_or_else(|| panic!("Missing builtin rule '{}'", pat));
            assert_eq!(
                r.category_id, med_cat.id,
                "Rule '{}' should be in Pharmacy & Medical",
                pat
            );
        }

        // Verify legacy false-positive substring rules are absent.
        for bad in [
            "OCS", "STEAM", "SHELL", "GNC", "COMPASS", "PHO ", "POKE ", "IGA ", "SPA ",
        ] {
            assert!(
                !rules
                    .iter()
                    .any(|r| r.match_type == RuleMatchType::Contains && r.pattern == bad),
                "Legacy false-positive Contains rule '{}' must not exist",
                bad
            );
        }
    }

    #[test]
    fn post_migration_cleans_legacy_builtin_rules_and_preserves_user_rules() {
        let db = Database::open_in_memory().unwrap();
        let conn = db.conn();
        let fit_cat = db
            .find_category_by_path("Health > Fitness & Wellness")
            .unwrap()
            .unwrap();
        let med_cat = db
            .find_category_by_path("Health > Pharmacy & Medical")
            .unwrap()
            .unwrap();
        let ent_cat = db
            .find_category_by_path("Entertainment > Events & Recreation")
            .unwrap()
            .unwrap();

        // Simulate legacy DB state: DENTAL builtin pointing at Fitness, STEAM builtin Contains,
        // and a user-created STEAM Contains rule that must be preserved.
        conn.execute(
            "UPDATE rules SET category_id = ?1 WHERE created_from = 'builtin' AND pattern = 'DENTAL'",
            params![fit_cat.id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO rules (pattern, match_type, category_id, priority, created_from, enabled)
             VALUES ('STEAM', 'contains', ?1, 36, 'builtin', 1)",
            params![ent_cat.id],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO rules (pattern, match_type, category_id, priority, created_from, enabled)
             VALUES ('STEAM', 'contains', ?1, 120, 'user', 1)",
            params![ent_cat.id],
        )
        .unwrap();

        ensure_post_migration_rules(conn).unwrap();

        let dental_cat: i64 = conn
            .query_row(
                "SELECT category_id FROM rules WHERE created_from = 'builtin' AND pattern = 'DENTAL'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(dental_cat, med_cat.id);

        let builtin_steam_cnt: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM rules WHERE created_from = 'builtin' AND match_type = 'contains' AND pattern = 'STEAM'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(builtin_steam_cnt, 0);

        let user_steam_cnt: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM rules WHERE created_from = 'user' AND match_type = 'contains' AND pattern = 'STEAM'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(user_steam_cnt, 1);
    }
}
