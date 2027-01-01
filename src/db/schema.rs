use rusqlite_migration::{Migrations, M};

pub fn migrations() -> Migrations<'static> {
    Migrations::new(vec![
        M::up(
            r#"
        PRAGMA foreign_keys = ON;

        CREATE TABLE IF NOT EXISTS accounts (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            institution TEXT NOT NULL,
            type TEXT NOT NULL CHECK (type IN ('chequing', 'savings', 'credit_card', 'charge_card')),
            last4 TEXT NOT NULL,
            nickname TEXT NOT NULL,
            currency TEXT NOT NULL DEFAULT 'CAD',
            is_asset INTEGER NOT NULL DEFAULT 1,
            UNIQUE(institution, type, last4)
        );

        CREATE TABLE IF NOT EXISTS statements (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
            file_sha256 TEXT NOT NULL UNIQUE,
            period_start TEXT NOT NULL,
            period_end TEXT NOT NULL,
            opening_cents INTEGER,
            closing_cents INTEGER,
            reconciled INTEGER NOT NULL DEFAULT 0,
            parser_version TEXT NOT NULL,
            original_filename TEXT NOT NULL,
            archived_path TEXT,
            imported_at TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS categories (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            parent_id INTEGER REFERENCES categories(id) ON DELETE SET NULL,
            name TEXT NOT NULL,
            kind TEXT NOT NULL CHECK (kind IN ('essential', 'discretionary', 'income', 'transfer', 'savings')),
            UNIQUE(parent_id, name)
        );

        CREATE TABLE IF NOT EXISTS merchants (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            canonical_name TEXT NOT NULL UNIQUE,
            aliases TEXT NOT NULL DEFAULT '[]',
            default_category_id INTEGER REFERENCES categories(id) ON DELETE SET NULL,
            embedding BLOB
        );

        CREATE TABLE IF NOT EXISTS transactions (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
            statement_id INTEGER REFERENCES statements(id) ON DELETE SET NULL,
            txn_date TEXT NOT NULL,
            post_date TEXT,
            amount_cents INTEGER NOT NULL,
            raw_description TEXT NOT NULL,
            clean_description TEXT NOT NULL,
            merchant_id INTEGER REFERENCES merchants(id) ON DELETE SET NULL,
            category_id INTEGER REFERENCES categories(id) ON DELETE SET NULL,
            category_source TEXT NOT NULL DEFAULT 'uncategorized',
            confidence REAL NOT NULL DEFAULT 0.0,
            transfer_group_id TEXT,
            fingerprint TEXT NOT NULL UNIQUE,
            reference TEXT,
            fx_amount REAL,
            fx_currency TEXT,
            source_page INTEGER,
            source_line INTEGER,
            is_one_off INTEGER NOT NULL DEFAULT 0,
            needs_review INTEGER NOT NULL DEFAULT 0,
            review_reason TEXT,
            merchant_city TEXT,
            merchant_province TEXT,
            merchant_country TEXT,
            notes TEXT
        );

        CREATE INDEX IF NOT EXISTS idx_transactions_date ON transactions(txn_date);
        CREATE INDEX IF NOT EXISTS idx_transactions_account ON transactions(account_id);
        CREATE INDEX IF NOT EXISTS idx_transactions_category ON transactions(category_id);
        CREATE INDEX IF NOT EXISTS idx_transactions_merchant ON transactions(merchant_id);
        CREATE INDEX IF NOT EXISTS idx_transactions_transfer ON transactions(transfer_group_id);
        CREATE INDEX IF NOT EXISTS idx_transactions_review ON transactions(needs_review);

        CREATE TABLE IF NOT EXISTS transaction_splits (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            transaction_id INTEGER NOT NULL REFERENCES transactions(id) ON DELETE CASCADE,
            category_id INTEGER NOT NULL REFERENCES categories(id) ON DELETE RESTRICT,
            amount_cents INTEGER NOT NULL,
            notes TEXT
        );

        CREATE INDEX IF NOT EXISTS idx_splits_txn ON transaction_splits(transaction_id);

        CREATE TABLE IF NOT EXISTS rules (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            pattern TEXT NOT NULL,
            match_type TEXT NOT NULL CHECK (match_type IN ('contains', 'regex', 'merchant')),
            account_filter INTEGER REFERENCES accounts(id) ON DELETE SET NULL,
            amount_min_cents INTEGER,
            amount_max_cents INTEGER,
            category_id INTEGER NOT NULL REFERENCES categories(id) ON DELETE CASCADE,
            priority INTEGER NOT NULL DEFAULT 50,
            created_from TEXT NOT NULL DEFAULT 'system',
            enabled INTEGER NOT NULL DEFAULT 1
        );

        CREATE TABLE IF NOT EXISTS manual_assets (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            name TEXT NOT NULL UNIQUE,
            kind TEXT NOT NULL CHECK (kind IN ('investment', 'property', 'vehicle', 'loan', 'other')),
            is_liability INTEGER NOT NULL DEFAULT 0,
            currency TEXT NOT NULL DEFAULT 'CAD',
            notes TEXT
        );

        CREATE TABLE IF NOT EXISTS balance_snapshots (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            account_id INTEGER REFERENCES accounts(id) ON DELETE CASCADE,
            manual_asset_id INTEGER REFERENCES manual_assets(id) ON DELETE CASCADE,
            date TEXT NOT NULL,
            balance_cents INTEGER NOT NULL,
            source TEXT NOT NULL CHECK (source IN ('statement', 'manual')),
            contribution_cents INTEGER,
            market_change_cents INTEGER,
            CHECK (
                (account_id IS NOT NULL AND manual_asset_id IS NULL) OR
                (account_id IS NULL AND manual_asset_id IS NOT NULL)
            )
        );

        CREATE INDEX IF NOT EXISTS idx_snapshots_date ON balance_snapshots(date);
        CREATE INDEX IF NOT EXISTS idx_snapshots_account ON balance_snapshots(account_id, date);
        CREATE INDEX IF NOT EXISTS idx_snapshots_manual ON balance_snapshots(manual_asset_id, date);

        CREATE TABLE IF NOT EXISTS goals (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            name TEXT NOT NULL,
            target_cents INTEGER NOT NULL,
            target_date TEXT NOT NULL,
            monthly_contribution_cents INTEGER NOT NULL DEFAULT 0,
            assumptions TEXT NOT NULL
        );

        CREATE TABLE IF NOT EXISTS budgets (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            category_id INTEGER NOT NULL REFERENCES categories(id) ON DELETE CASCADE,
            month TEXT NOT NULL,
            limit_cents INTEGER NOT NULL,
            UNIQUE(category_id, month)
        );

        CREATE TABLE IF NOT EXISTS recommendations (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            goal_id INTEGER REFERENCES goals(id) ON DELETE SET NULL,
            created_at TEXT NOT NULL,
            model TEXT NOT NULL,
            prompt_hash TEXT NOT NULL,
            text TEXT NOT NULL,
            inputs TEXT NOT NULL,
            status TEXT NOT NULL DEFAULT 'verified'
        );

        CREATE TABLE IF NOT EXISTS audit_log (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            at TEXT NOT NULL,
            action TEXT NOT NULL,
            entity TEXT NOT NULL,
            before TEXT,
            after TEXT
        );

        CREATE TABLE IF NOT EXISTS app_settings (
            key TEXT PRIMARY KEY,
            value TEXT NOT NULL
        );

        -- Effective transaction lines: expands splits so analytics & views honor splits seamlessly.
        CREATE VIEW IF NOT EXISTS v_effective_transactions AS
        SELECT
            t.id AS transaction_id,
            t.account_id,
            t.txn_date,
            substr(t.txn_date, 1, 7) AS month,
            s.category_id AS category_id,
            s.amount_cents AS amount_cents,
            t.merchant_id,
            t.transfer_group_id,
            t.is_one_off
        FROM transactions t
        INNER JOIN transaction_splits s ON s.transaction_id = t.id
        UNION ALL
        SELECT
            t.id AS transaction_id,
            t.account_id,
            t.txn_date,
            substr(t.txn_date, 1, 7) AS month,
            t.category_id AS category_id,
            t.amount_cents AS amount_cents,
            t.merchant_id,
            t.transfer_group_id,
            t.is_one_off
        FROM transactions t
        WHERE NOT EXISTS (
            SELECT 1 FROM transaction_splits s WHERE s.transaction_id = t.id
        );

        -- Monthly totals by category (transfers excluded).
        CREATE VIEW IF NOT EXISTS v_monthly_category_totals AS
        SELECT
            e.month,
            e.category_id,
            COALESCE(c.name, 'Uncategorized') AS category_name,
            COALESCE(c.kind, 'discretionary') AS category_kind,
            COUNT(*) AS txn_count,
            SUM(e.amount_cents) AS net_cents,
            SUM(CASE WHEN e.amount_cents < 0 THEN -e.amount_cents ELSE 0 END) AS spend_cents,
            SUM(CASE WHEN e.amount_cents > 0 THEN e.amount_cents ELSE 0 END) AS inflow_cents
        FROM v_effective_transactions e
        LEFT JOIN categories c ON c.id = e.category_id
        WHERE e.transfer_group_id IS NULL
          AND COALESCE(c.kind, 'discretionary') != 'transfer'
        GROUP BY e.month, e.category_id;

        -- Monthly totals by account.
        CREATE VIEW IF NOT EXISTS v_monthly_account_totals AS
        SELECT
            substr(t.txn_date, 1, 7) AS month,
            t.account_id,
            a.nickname AS account_name,
            a.type AS account_type,
            COUNT(*) AS txn_count,
            SUM(t.amount_cents) AS net_cents,
            SUM(CASE WHEN t.amount_cents < 0 THEN -t.amount_cents ELSE 0 END) AS outflow_cents,
            SUM(CASE WHEN t.amount_cents > 0 THEN t.amount_cents ELSE 0 END) AS inflow_cents
        FROM transactions t
        INNER JOIN accounts a ON a.id = t.account_id
        GROUP BY substr(t.txn_date, 1, 7), t.account_id;

        -- Monthly cash flow summary (transfers excluded).
        CREATE VIEW IF NOT EXISTS v_monthly_cash_flow AS
        SELECT
            e.month,
            SUM(CASE
                WHEN e.amount_cents > 0 AND COALESCE(c.kind, 'income') IN ('income', 'discretionary', 'essential')
                THEN e.amount_cents ELSE 0 END) AS income_cents,
            SUM(CASE
                WHEN e.amount_cents < 0 AND COALESCE(c.kind, 'discretionary') IN ('essential', 'discretionary')
                THEN -e.amount_cents ELSE 0 END) AS spending_cents,
            SUM(CASE
                WHEN e.amount_cents < 0 AND COALESCE(c.kind, 'discretionary') = 'essential'
                THEN -e.amount_cents ELSE 0 END) AS essential_spending_cents,
            SUM(CASE
                WHEN e.amount_cents < 0 AND COALESCE(c.kind, 'discretionary') = 'savings'
                THEN -e.amount_cents ELSE 0 END) AS savings_contrib_cents
        FROM v_effective_transactions e
        LEFT JOIN categories c ON c.id = e.category_id
        WHERE e.transfer_group_id IS NULL
          AND COALESCE(c.kind, 'discretionary') != 'transfer'
        GROUP BY e.month
        ORDER BY e.month ASC;
        "#,
        ),
        M::up(
            r#"
        CREATE TABLE IF NOT EXISTS llm_learning_examples (
            id INTEGER PRIMARY KEY AUTOINCREMENT,
            merchant_name TEXT NOT NULL,
            raw_description TEXT NOT NULL,
            clean_description TEXT NOT NULL,
            amount_cents INTEGER NOT NULL DEFAULT 0,
            predicted_category_id INTEGER REFERENCES categories(id) ON DELETE SET NULL,
            corrected_category_id INTEGER NOT NULL REFERENCES categories(id) ON DELETE CASCADE,
            source TEXT NOT NULL DEFAULT 'user',
            created_at TEXT NOT NULL,
            updated_at TEXT NOT NULL
        );

        CREATE INDEX IF NOT EXISTS idx_llm_learning_merchant ON llm_learning_examples(lower(merchant_name));
        CREATE INDEX IF NOT EXISTS idx_llm_learning_cat ON llm_learning_examples(corrected_category_id);

        -- Ensure Entertainment > Alcohol & Cannabis exists under Entertainment parent (safe no-op on fresh DB).
        INSERT OR IGNORE INTO categories (parent_id, name, kind)
        SELECT id, 'Alcohol & Cannabis', 'discretionary'
        FROM categories
        WHERE parent_id IS NULL AND name = 'Entertainment';

        -- Migrate built-in liquor rules from Food > Alcohol to Entertainment > Alcohol & Cannabis (leave user rules untouched).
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

        -- Idempotently insert expanded built-in rules (only when target category exists and no matching pattern+match_type exists).
        WITH expanded(pattern, match_type, parent_name, child_name, priority) AS (
            VALUES
                -- Entertainment > Alcohol & Cannabis
                ('BC LIQUOR', 'contains', 'Entertainment', 'Alcohol & Cannabis', 40),
                ('BCLDB', 'contains', 'Entertainment', 'Alcohol & Cannabis', 40),
                ('LIQUOR STORE', 'contains', 'Entertainment', 'Alcohol & Cannabis', 38),
                ('LIQUOR DEPOT', 'contains', 'Entertainment', 'Alcohol & Cannabis', 38),
                ('LIQUOR BARN', 'contains', 'Entertainment', 'Alcohol & Cannabis', 38),
                ('EVERYTHING WINE', 'contains', 'Entertainment', 'Alcohol & Cannabis', 38),
                ('WINE & BEYOND', 'contains', 'Entertainment', 'Alcohol & Cannabis', 38),
                ('LCBO', 'contains', 'Entertainment', 'Alcohol & Cannabis', 40),
                ('THE BEER STORE', 'contains', 'Entertainment', 'Alcohol & Cannabis', 38),
                ('SAQ', 'contains', 'Entertainment', 'Alcohol & Cannabis', 38),
                ('NSLC', 'contains', 'Entertainment', 'Alcohol & Cannabis', 38),
                ('CANNABIS', 'contains', 'Entertainment', 'Alcohol & Cannabis', 39),
                ('BC CANNABIS', 'contains', 'Entertainment', 'Alcohol & Cannabis', 40),
                ('OCS', 'contains', 'Entertainment', 'Alcohol & Cannabis', 38),
                ('SQDC', 'contains', 'Entertainment', 'Alcohol & Cannabis', 38),
                ('CANNA CABANA', 'contains', 'Entertainment', 'Alcohol & Cannabis', 38),
                ('VALUE BUDS', 'contains', 'Entertainment', 'Alcohol & Cannabis', 38),
                ('TOKYO SMOKE', 'contains', 'Entertainment', 'Alcohol & Cannabis', 38),
                ('SPIRITLEAF', 'contains', 'Entertainment', 'Alcohol & Cannabis', 38),
                ('FIRE & FLOWER', 'contains', 'Entertainment', 'Alcohol & Cannabis', 38),
                ('DISPENSARY', 'contains', 'Entertainment', 'Alcohol & Cannabis', 38),
                -- Food > Restaurants
                ('EARLS', 'contains', 'Food', 'Restaurants', 36),
                ('CACTUS CLUB', 'contains', 'Food', 'Restaurants', 36),
                ('WHITE SPOT', 'contains', 'Food', 'Restaurants', 36),
                ('BOSTON PIZZA', 'contains', 'Food', 'Restaurants', 36),
                ('NANDO', 'contains', 'Food', 'Restaurants', 36),
                ('NOODLE', 'contains', 'Food', 'Restaurants', 33),
                ('NOODE', 'contains', 'Food', 'Restaurants', 33),
                ('SUSHI', 'contains', 'Food', 'Restaurants', 33),
                ('RAMEN', 'contains', 'Food', 'Restaurants', 33),
                ('PHO ', 'contains', 'Food', 'Restaurants', 33),
                ('PIZZA', 'contains', 'Food', 'Restaurants', 32),
                ('BISTRO', 'contains', 'Food', 'Restaurants', 33),
                ('TRATTORIA', 'contains', 'Food', 'Restaurants', 33),
                ('OSTERIA', 'contains', 'Food', 'Restaurants', 33),
                ('STEAKHOUSE', 'contains', 'Food', 'Restaurants', 33),
                ('STEAK HOUSE', 'contains', 'Food', 'Restaurants', 33),
                ('IZAKAYA', 'contains', 'Food', 'Restaurants', 33),
                ('SHAWARMA', 'contains', 'Food', 'Restaurants', 33),
                ('DONAIR', 'contains', 'Food', 'Restaurants', 33),
                ('TAQUERIA', 'contains', 'Food', 'Restaurants', 33),
                ('TACOS', 'contains', 'Food', 'Restaurants', 33),
                ('DIM SUM', 'contains', 'Food', 'Restaurants', 33),
                ('DUMPLING', 'contains', 'Food', 'Restaurants', 33),
                ('HOTPOT', 'contains', 'Food', 'Restaurants', 33),
                ('HOT POT', 'contains', 'Food', 'Restaurants', 33),
                ('CURRY', 'contains', 'Food', 'Restaurants', 33),
                ('RESTAURANT', 'contains', 'Food', 'Restaurants', 33),
                ('EATERY', 'contains', 'Food', 'Restaurants', 33),
                ('DINER', 'contains', 'Food', 'Restaurants', 33),
                ('CANTINA', 'contains', 'Food', 'Restaurants', 33),
                ('BRASSERIE', 'contains', 'Food', 'Restaurants', 33),
                ('POKE ', 'contains', 'Food', 'Restaurants', 33),
                -- Food > Fast Food & Delivery
                ('SUBWAY', 'contains', 'Food', 'Fast Food & Delivery', 38),
                ('A&W', 'contains', 'Food', 'Fast Food & Delivery', 38),
                ('WENDY', 'contains', 'Food', 'Fast Food & Delivery', 38),
                ('POPEYES', 'contains', 'Food', 'Fast Food & Delivery', 38),
                ('KFC', 'contains', 'Food', 'Fast Food & Delivery', 38),
                ('CHIPOTLE', 'contains', 'Food', 'Fast Food & Delivery', 38),
                ('DOMINO', 'contains', 'Food', 'Fast Food & Delivery', 38),
                ('PANAGO', 'contains', 'Food', 'Fast Food & Delivery', 38),
                ('FIVE GUYS', 'contains', 'Food', 'Fast Food & Delivery', 38),
                ('DAIRY QUEEN', 'contains', 'Food', 'Fast Food & Delivery', 38),
                ('BURGER KING', 'contains', 'Food', 'Fast Food & Delivery', 38),
                ('TACO BELL', 'contains', 'Food', 'Fast Food & Delivery', 38),
                ('HARVEY''S', 'contains', 'Food', 'Fast Food & Delivery', 38),
                ('MARY BROWN', 'contains', 'Food', 'Fast Food & Delivery', 38),
                ('CHICK-FIL-A', 'contains', 'Food', 'Fast Food & Delivery', 38),
                -- Food > Coffee & Cafes
                ('SECOND CUP', 'contains', 'Food', 'Coffee & Cafes', 36),
                ('BLENZ', 'contains', 'Food', 'Coffee & Cafes', 36),
                ('WAVES COFFEE', 'contains', 'Food', 'Coffee & Cafes', 36),
                ('CHATIME', 'contains', 'Food', 'Coffee & Cafes', 36),
                ('GONG CHA', 'contains', 'Food', 'Coffee & Cafes', 36),
                ('CAFE', 'contains', 'Food', 'Coffee & Cafes', 32),
                ('COFFEE', 'contains', 'Food', 'Coffee & Cafes', 32),
                ('ESPRESSO', 'contains', 'Food', 'Coffee & Cafes', 32),
                ('ROASTERY', 'contains', 'Food', 'Coffee & Cafes', 32),
                ('ROASTERS', 'contains', 'Food', 'Coffee & Cafes', 32),
                ('BAKERY', 'contains', 'Food', 'Coffee & Cafes', 32),
                ('PATISSERIE', 'contains', 'Food', 'Coffee & Cafes', 32),
                ('BOBA', 'contains', 'Food', 'Coffee & Cafes', 32),
                ('BUBBLE TEA', 'contains', 'Food', 'Coffee & Cafes', 32),
                -- Food > Groceries
                ('LOBLAWS', 'contains', 'Food', 'Groceries', 38),
                ('SOBEYS', 'contains', 'Food', 'Groceries', 38),
                ('METRO GROCERY', 'contains', 'Food', 'Groceries', 38),
                ('IGA ', 'contains', 'Food', 'Groceries', 38),
                ('FARM BOY', 'contains', 'Food', 'Groceries', 38),
                ('FORTINOS', 'contains', 'Food', 'Groceries', 38),
                ('ZEHRS', 'contains', 'Food', 'Groceries', 38),
                ('LONGOS', 'contains', 'Food', 'Groceries', 38),
                ('URBAN FARE', 'contains', 'Food', 'Groceries', 38),
                ('CHOICES MARKET', 'contains', 'Food', 'Groceries', 38),
                ('NESTER''S', 'contains', 'Food', 'Groceries', 38),
                ('THRIFTY FOODS', 'contains', 'Food', 'Groceries', 38),
                ('H-MART', 'contains', 'Food', 'Groceries', 38),
                ('H MART', 'contains', 'Food', 'Groceries', 38),
                ('PAT MART', 'contains', 'Food', 'Groceries', 38),
                ('KIM''S MART', 'contains', 'Food', 'Groceries', 38),
                ('PRICE SMART', 'contains', 'Food', 'Groceries', 38),
                ('SUPERMARKET', 'contains', 'Food', 'Groceries', 33),
                ('GROCERY', 'contains', 'Food', 'Groceries', 33),
                -- Transportation > Gas & Parking
                ('SHELL', 'contains', 'Transportation', 'Gas & Parking', 36),
                ('ESSO', 'contains', 'Transportation', 'Gas & Parking', 36),
                ('CHEVRON', 'contains', 'Transportation', 'Gas & Parking', 36),
                ('PETRO-CANADA', 'contains', 'Transportation', 'Gas & Parking', 36),
                ('PETRO CANADA', 'contains', 'Transportation', 'Gas & Parking', 36),
                ('HUSKY', 'contains', 'Transportation', 'Gas & Parking', 36),
                ('MOBIL', 'contains', 'Transportation', 'Gas & Parking', 36),
                ('CO-OP GAS', 'contains', 'Transportation', 'Gas & Parking', 36),
                ('ULTRAMAR', 'contains', 'Transportation', 'Gas & Parking', 36),
                ('IMPARK', 'contains', 'Transportation', 'Gas & Parking', 36),
                ('EASYPARK', 'contains', 'Transportation', 'Gas & Parking', 36),
                ('INDIGO PARK', 'contains', 'Transportation', 'Gas & Parking', 36),
                ('PAYBYPHONE', 'contains', 'Transportation', 'Gas & Parking', 36),
                ('PARKING', 'contains', 'Transportation', 'Gas & Parking', 33),
                ('PARKADE', 'contains', 'Transportation', 'Gas & Parking', 33),
                -- Entertainment > Events & Recreation
                ('CINEPLEX', 'contains', 'Entertainment', 'Events & Recreation', 36),
                ('LANDMARK CINEMA', 'contains', 'Entertainment', 'Events & Recreation', 36),
                ('TICKETMASTER', 'contains', 'Entertainment', 'Events & Recreation', 36),
                ('STUBHUB', 'contains', 'Entertainment', 'Events & Recreation', 36),
                ('STEAM', 'contains', 'Entertainment', 'Events & Recreation', 36),
                ('PLAYSTATION', 'contains', 'Entertainment', 'Events & Recreation', 36),
                ('XBOX', 'contains', 'Entertainment', 'Events & Recreation', 36),
                ('NINTENDO', 'contains', 'Entertainment', 'Events & Recreation', 36),
                ('CINEMA', 'contains', 'Entertainment', 'Events & Recreation', 33),
                ('THEATRE', 'contains', 'Entertainment', 'Events & Recreation', 33),
                ('BOWLING', 'contains', 'Entertainment', 'Events & Recreation', 33),
                ('ARCADE', 'contains', 'Entertainment', 'Events & Recreation', 33),
                ('ESCAPE ROOM', 'contains', 'Entertainment', 'Events & Recreation', 33),
                ('MUSEUM', 'contains', 'Entertainment', 'Events & Recreation', 33),
                -- Health > Fitness & Wellness
                ('GOODLIFE', 'contains', 'Health', 'Fitness & Wellness', 36),
                ('ANYTIME FITNESS', 'contains', 'Health', 'Fitness & Wellness', 36),
                ('PLANET FITNESS', 'contains', 'Health', 'Fitness & Wellness', 36),
                ('EQUINOX', 'contains', 'Health', 'Fitness & Wellness', 36),
                ('YMCA', 'contains', 'Health', 'Fitness & Wellness', 36),
                ('CLUB16', 'contains', 'Health', 'Fitness & Wellness', 36),
                ('STEVE NASH', 'contains', 'Health', 'Fitness & Wellness', 36),
                ('FITNESS WORLD', 'contains', 'Health', 'Fitness & Wellness', 36),
                ('CROSSFIT', 'contains', 'Health', 'Fitness & Wellness', 33),
                ('PILATES', 'contains', 'Health', 'Fitness & Wellness', 33),
                ('YOGA', 'contains', 'Health', 'Fitness & Wellness', 33),
                ('PHYSIO', 'contains', 'Health', 'Fitness & Wellness', 33),
                ('DENTAL', 'contains', 'Health', 'Fitness & Wellness', 33),
                ('DENTIST', 'contains', 'Health', 'Fitness & Wellness', 33),
                ('OPTOMETR', 'contains', 'Health', 'Fitness & Wellness', 33),
                ('CLINIC', 'contains', 'Health', 'Fitness & Wellness', 33),
                ('CHIROPRACT', 'contains', 'Health', 'Fitness & Wellness', 33),
                -- Travel > Flights & Hotels
                ('AIR CANADA', 'contains', 'Travel', 'Flights & Hotels', 36),
                ('WESTJET', 'contains', 'Travel', 'Flights & Hotels', 36),
                ('PORTER AIR', 'contains', 'Travel', 'Flights & Hotels', 36),
                ('FLAIR AIR', 'contains', 'Travel', 'Flights & Hotels', 36),
                ('DELTA AIR', 'contains', 'Travel', 'Flights & Hotels', 36),
                ('UNITED AIR', 'contains', 'Travel', 'Flights & Hotels', 36),
                ('AIRBNB', 'contains', 'Travel', 'Flights & Hotels', 36),
                ('MARRIOTT', 'contains', 'Travel', 'Flights & Hotels', 36),
                ('HILTON', 'contains', 'Travel', 'Flights & Hotels', 36),
                ('HYATT', 'contains', 'Travel', 'Flights & Hotels', 36),
                ('EXPEDIA', 'contains', 'Travel', 'Flights & Hotels', 36),
                ('BOOKING.COM', 'contains', 'Travel', 'Flights & Hotels', 36),
                ('HOTELS.COM', 'contains', 'Travel', 'Flights & Hotels', 36),
                -- Shopping > Electronics
                ('BEST BUY', 'contains', 'Shopping', 'Electronics', 36),
                ('MEMORY EXPRESS', 'contains', 'Shopping', 'Electronics', 36),
                ('CANADA COMPUTERS', 'contains', 'Shopping', 'Electronics', 36),
                ('APPLE STORE', 'contains', 'Shopping', 'Electronics', 36),
                ('MICROSOFT STORE', 'contains', 'Shopping', 'Electronics', 36),
                -- Shopping > Personal Care
                ('SEPHORA', 'contains', 'Shopping', 'Personal Care', 36),
                ('BARBER', 'contains', 'Shopping', 'Personal Care', 33),
                ('SALON', 'contains', 'Shopping', 'Personal Care', 33),
                ('HAIRCUT', 'contains', 'Shopping', 'Personal Care', 33),
                ('SPA ', 'contains', 'Shopping', 'Personal Care', 33)
        )
        INSERT INTO rules (pattern, match_type, category_id, priority, created_from, enabled)
        SELECT e.pattern, e.match_type, c.id, e.priority, 'builtin', 1
        FROM expanded e
        INNER JOIN categories p ON p.parent_id IS NULL AND p.name = e.parent_name
        INNER JOIN categories c ON c.parent_id = p.id AND c.name = e.child_name
        WHERE NOT EXISTS (
            SELECT 1 FROM rules r
            WHERE lower(r.pattern) = lower(e.pattern) AND r.match_type = e.match_type
        );
        "#,
        ),
        M::up(
            r#"
        -- Rebuild `budgets` as one monthly budget per category. The legacy shape
        -- (category_id, month, limit_cents) carries over via each category's
        -- most recent month's limit.
        CREATE TABLE IF NOT EXISTS budgets_new (
            id INTEGER PRIMARY KEY,
            category_id INTEGER NOT NULL UNIQUE REFERENCES categories(id) ON DELETE CASCADE,
            monthly_cents INTEGER NOT NULL CHECK (monthly_cents > 0),
            created_at TEXT NOT NULL DEFAULT CURRENT_TIMESTAMP
        );

        INSERT OR IGNORE INTO budgets_new (category_id, monthly_cents)
        SELECT b.category_id, b.limit_cents
        FROM budgets b
        WHERE b.limit_cents > 0
          AND b.month = (
              SELECT MAX(b2.month) FROM budgets b2 WHERE b2.category_id = b.category_id
          );

        DROP TABLE IF EXISTS budgets;
        ALTER TABLE budgets_new RENAME TO budgets;
        "#,
        ),
        M::up(
            r#"
        DROP VIEW IF EXISTS v_monthly_cash_flow;
        CREATE VIEW v_monthly_cash_flow AS
        SELECT
            e.month,
            SUM(CASE
                WHEN c.kind = 'income' OR (c.id IS NULL AND e.amount_cents > 0 AND a.is_asset = 1)
                THEN e.amount_cents ELSE 0 END) AS income_cents,
            SUM(CASE
                WHEN e.amount_cents < 0 AND COALESCE(c.kind, 'discretionary') IN ('essential', 'discretionary')
                THEN -e.amount_cents ELSE 0 END) AS spending_cents,
            SUM(CASE
                WHEN e.amount_cents < 0 AND c.kind = 'essential'
                THEN -e.amount_cents ELSE 0 END) AS essential_spending_cents,
            SUM(CASE
                WHEN e.amount_cents < 0 AND c.kind = 'savings'
                THEN -e.amount_cents ELSE 0 END) AS savings_contrib_cents
        FROM v_effective_transactions e
        INNER JOIN accounts a ON a.id = e.account_id
        LEFT JOIN categories c ON c.id = e.category_id
        WHERE e.transfer_group_id IS NULL
          AND COALESCE(c.kind, 'discretionary') != 'transfer'
        GROUP BY e.month
        ORDER BY e.month ASC;

        WITH expanded(pattern, child_name, priority) AS (
            VALUES
                ('MB-CREDIT CARD', 'Credit Card Payment', 45),
                ('CREDIT CARD PAYMENT', 'Credit Card Payment', 45),
                ('BILL PAYMENT', 'Credit Card Payment', 35),
                ('VISA PAYMENT', 'Credit Card Payment', 45),
                ('MASTERCARD PAYMENT', 'Credit Card Payment', 45),
                ('AUTOPAY', 'Credit Card Payment', 40),
                ('AUTOMATIC PAYMENT', 'Credit Card Payment', 40),
                ('MB-TRANSFER', 'Account Transfer', 45),
                ('WWW TRANSFER', 'Account Transfer', 45),
                ('TRANSFER TO', 'Account Transfer', 35),
                ('TRANSFER FROM', 'Account Transfer', 35),
                ('TFR-TO', 'Account Transfer', 40),
                ('TFR-FR', 'Account Transfer', 40),
                ('E-TFR', 'e-Transfer', 35),
                ('INTERAC E-TFR', 'e-Transfer', 40),
                ('LOC PAY', 'Account Transfer', 40)
        )
        INSERT INTO rules (pattern, match_type, category_id, priority, created_from, enabled)
        SELECT e.pattern, 'contains', c.id, e.priority, 'builtin', 1
        FROM expanded e
        INNER JOIN categories p ON p.parent_id IS NULL AND p.name = 'Transfers'
        INNER JOIN categories c ON c.parent_id = p.id AND c.name = e.child_name
        WHERE NOT EXISTS (
            SELECT 1 FROM rules r
            WHERE lower(r.pattern) = lower(e.pattern) AND r.match_type = 'contains'
        );
        "#,
        ),
        M::up(super::seed::EXPANDED_CATEGORY_DEFAULTS),
        M::up(
            "CREATE TABLE purchase_reviews (
                transaction_id INTEGER PRIMARY KEY REFERENCES transactions(id) ON DELETE CASCADE,
                reason TEXT,
                impulse INTEGER NOT NULL CHECK (impulse IN (0, 1)),
                CHECK ((impulse = 1 AND reason IS NULL) OR
                       (impulse = 0 AND reason IS NOT NULL AND length(trim(reason)) > 0))
            );",
        ),
        M::up(
            "CREATE TABLE statement_transactions (
                statement_id INTEGER NOT NULL REFERENCES statements(id) ON DELETE CASCADE,
                transaction_id INTEGER NOT NULL REFERENCES transactions(id) ON DELETE CASCADE,
                PRIMARY KEY (statement_id, transaction_id)
            ) WITHOUT ROWID;
            CREATE INDEX idx_statement_transactions_transaction
                ON statement_transactions(transaction_id, statement_id);
            INSERT INTO statement_transactions (statement_id, transaction_id)
                SELECT statement_id, id FROM transactions WHERE statement_id IS NOT NULL;",
        ),
    ])
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::seed::seed_defaults;
    use rusqlite::Connection;

    #[test]
    fn statement_membership_migration_backfills_only_assigned_transactions() {
        let mut conn = Connection::open_in_memory().unwrap();
        let migrations = migrations();
        migrations.to_version(&mut conn, 6).unwrap();
        conn.execute_batch(
            "INSERT INTO accounts (id, institution, type, last4, nickname)
             VALUES (1, 'Amex', 'charge_card', '1008', 'Synthetic card');
             INSERT INTO statements (id, account_id, file_sha256, period_start, period_end,
                                     parser_version, original_filename, imported_at)
             VALUES (1, 1, 'synthetic-file', '2025-01-01', '2025-01-31', 'test', 'synthetic.csv', '2025-02-01');
             INSERT INTO transactions (id, account_id, statement_id, txn_date, amount_cents,
                                       raw_description, clean_description, fingerprint)
             VALUES (1, 1, 1, '2025-01-10', -100, 'Assigned', 'Assigned', 'assigned'),
                    (2, 1, NULL, '2025-01-10', -200, 'Unassigned', 'Unassigned', 'unassigned');",
        ).unwrap();
        migrations.to_latest(&mut conn).unwrap();
        let mut stmt = conn
            .prepare("SELECT statement_id, transaction_id FROM statement_transactions")
            .unwrap();
        let rows = stmt
            .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?)))
            .unwrap()
            .collect::<rusqlite::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(rows, [(1, 1)]);
    }

    #[test]
    fn category_expansion_backfills_existing_ledgers_idempotently() {
        let mut conn = Connection::open_in_memory().unwrap();
        let migrations = migrations();
        migrations.to_version(&mut conn, 4).unwrap();
        conn.execute_batch(
            "INSERT INTO categories (id, name, kind)
             VALUES (1, 'Shopping', 'discretionary'), (2, 'Pets', 'discretionary');",
        )
        .unwrap();
        conn.execute(
            "INSERT INTO rules (pattern, match_type, category_id, priority, created_from, enabled)
             VALUES (?1, 'regex', 1, 120, 'user', 0)",
            [r"(?i)\bEMERGENCY FUND\b"],
        )
        .unwrap();
        conn.execute(
            "INSERT INTO categories (id, name, kind) VALUES (3, 'Savings', 'savings')",
            [],
        )
        .unwrap();

        migrations.to_latest(&mut conn).unwrap();
        conn.execute_batch(super::super::seed::EXPANDED_CATEGORY_DEFAULTS)
            .unwrap();

        let count = |sql| conn.query_row(sql, [], |r| r.get::<_, i64>(0)).unwrap();
        assert_eq!(
            count("SELECT COUNT(*) FROM categories WHERE parent_id IS NULL AND name = 'Pets' AND kind = 'discretionary'"),
            1
        );
        assert_eq!(
            count("SELECT COUNT(*) FROM categories WHERE parent_id = 2 AND name = 'Pet Food & Supplies' AND kind = 'essential'"),
            1
        );
        assert_eq!(
            count("SELECT COUNT(*) FROM rules r JOIN categories c ON c.id = r.category_id WHERE c.name = 'Software & AI Tools' AND r.created_from = 'builtin' AND r.enabled = 1"),
            1
        );
        assert_eq!(
            count("SELECT COUNT(*) FROM rules WHERE pattern LIKE '%EMERGENCY FUND%'"),
            1
        );
        assert_eq!(
            count("SELECT COUNT(*) FROM rules WHERE pattern LIKE '%EMERGENCY FUND%' AND category_id = 1 AND priority = 120 AND created_from = 'user' AND enabled = 0"),
            1
        );
    }

    #[test]
    fn category_expansion_leaves_empty_schema_ready_for_first_launch_seeding() {
        let mut conn = Connection::open_in_memory().unwrap();
        migrations().to_latest(&mut conn).unwrap();
        let count: i64 = conn
            .query_row("SELECT COUNT(*) FROM categories", [], |r| r.get(0))
            .unwrap();
        assert_eq!(count, 0);
    }

    #[test]
    fn transfer_rule_migration_backfills_missing_rules_without_replacing_user_rules() {
        let mut conn = Connection::open_in_memory().unwrap();
        let migrations = migrations();
        migrations.to_version(&mut conn, 3).unwrap();
        seed_defaults(&conn).unwrap();
        conn.execute_batch(
            "DELETE FROM rules WHERE pattern = 'MB-CREDIT CARD';
             UPDATE rules SET pattern = 'loc pay', priority = 120, created_from = 'user'
             WHERE pattern = 'LOC PAY';",
        )
        .unwrap();

        migrations.to_latest(&mut conn).unwrap();

        let rule = |pattern: &str| {
            conn.query_row(
                "SELECT c.name, r.priority, r.created_from, COUNT(*) OVER ()
                 FROM rules r JOIN categories c ON c.id = r.category_id
                 WHERE LOWER(r.pattern) = LOWER(?1) AND r.match_type = 'contains'",
                [pattern],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i32>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, i64>(3)?,
                    ))
                },
            )
            .unwrap()
        };
        assert_eq!(
            rule("MB-CREDIT CARD"),
            ("Credit Card Payment".into(), 45, "builtin".into(), 1)
        );
        assert_eq!(
            rule("LOC PAY"),
            ("Account Transfer".into(), 120, "user".into(), 1)
        );
    }
}
