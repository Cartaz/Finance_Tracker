//! Exact 10-version SQLite schema migrations, bit-for-bit identical to `core/migrations.py`.

use ft_domain::{FinanceError, Result};
use rusqlite::{Connection, params};

use crate::currency::DEFAULT_CURRENCIES;

struct Migration {
    version: i64,
    description: &'static str,
    script: &'static str,
    seed_currencies: bool,
}

const SCHEMA_V1: &str = r#"
CREATE TABLE IF NOT EXISTS schema_migrations (
    version INTEGER PRIMARY KEY,
    applied_at TEXT NOT NULL,
    description TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS currencies (
    code TEXT PRIMARY KEY,
    name TEXT NOT NULL,
    symbol TEXT,
    minor_unit_digits INTEGER NOT NULL CHECK (minor_unit_digits >= 0),
    active INTEGER NOT NULL DEFAULT 1 CHECK (active IN (0, 1))
);
CREATE TABLE IF NOT EXISTS users (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    archived INTEGER NOT NULL DEFAULT 0 CHECK (archived IN (0, 1)),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL
);
CREATE TABLE IF NOT EXISTS books (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL,
    base_currency_code TEXT NOT NULL,
    archived INTEGER NOT NULL DEFAULT 0 CHECK (archived IN (0, 1)),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    FOREIGN KEY (base_currency_code) REFERENCES currencies(code) ON DELETE RESTRICT
);
CREATE TABLE IF NOT EXISTS book_members (
    book_id INTEGER NOT NULL,
    user_id INTEGER NOT NULL,
    role TEXT NOT NULL CHECK (role IN ('OWNER', 'EDITOR', 'VIEWER')),
    PRIMARY KEY (book_id, user_id),
    FOREIGN KEY (book_id) REFERENCES books(id) ON DELETE RESTRICT,
    FOREIGN KEY (user_id) REFERENCES users(id) ON DELETE RESTRICT
);
CREATE INDEX IF NOT EXISTS idx_books_currency ON books(base_currency_code);
CREATE INDEX IF NOT EXISTS idx_book_members_user ON book_members(user_id);
"#;

const SCHEMA_V2: &str = r#"
CREATE TABLE IF NOT EXISTS accounts (
    id INTEGER PRIMARY KEY,
    book_id INTEGER NOT NULL,
    parent_id INTEGER,
    type TEXT NOT NULL CHECK (type IN ('ASSET', 'LIABILITY', 'INCOME', 'EXPENSE', 'EQUITY')),
    name TEXT NOT NULL,
    currency_code TEXT,
    tracking_start_date TEXT,
    tracking_start_time TEXT,
    placeholder INTEGER NOT NULL DEFAULT 0 CHECK (placeholder IN (0, 1)),
    archived INTEGER NOT NULL DEFAULT 0 CHECK (archived IN (0, 1)),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (id, book_id),
    FOREIGN KEY (book_id) REFERENCES books(id) ON DELETE RESTRICT,
    FOREIGN KEY (currency_code) REFERENCES currencies(code) ON DELETE RESTRICT,
    FOREIGN KEY (parent_id, book_id) REFERENCES accounts(id, book_id) ON DELETE RESTRICT,
    CHECK (
        (type IN ('ASSET', 'LIABILITY') AND currency_code IS NOT NULL AND tracking_start_date IS NOT NULL)
        OR
        (type IN ('INCOME', 'EXPENSE', 'EQUITY') AND currency_code IS NULL AND tracking_start_date IS NULL AND tracking_start_time IS NULL)
    )
);
CREATE TABLE IF NOT EXISTS transactions (
    id INTEGER PRIMARY KEY,
    book_id INTEGER NOT NULL,
    kind TEXT NOT NULL CHECK (
        kind IN ('EXPENSE', 'INCOME', 'TRANSFER', 'OPENING_BALANCE', 'ADJUSTMENT', 'REFUND', 'REVERSAL')
    ),
    transaction_date TEXT NOT NULL,
    transaction_time TEXT,
    currency_code TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    notes TEXT NOT NULL DEFAULT '',
    original_amount_minor INTEGER,
    original_currency_code TEXT,
    reverses_transaction_id INTEGER,
    created_by_user_id INTEGER,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (id, book_id),
    FOREIGN KEY (book_id) REFERENCES books(id) ON DELETE RESTRICT,
    FOREIGN KEY (currency_code) REFERENCES currencies(code) ON DELETE RESTRICT,
    FOREIGN KEY (original_currency_code) REFERENCES currencies(code) ON DELETE RESTRICT,
    FOREIGN KEY (reverses_transaction_id, book_id) REFERENCES transactions(id, book_id) ON DELETE RESTRICT,
    FOREIGN KEY (created_by_user_id) REFERENCES users(id) ON DELETE RESTRICT,
    CHECK (
        (original_amount_minor IS NULL AND original_currency_code IS NULL)
        OR
        (original_amount_minor IS NOT NULL AND original_currency_code IS NOT NULL)
    )
);
CREATE TABLE IF NOT EXISTS entries (
    id INTEGER PRIMARY KEY,
    transaction_id INTEGER NOT NULL,
    book_id INTEGER NOT NULL,
    account_id INTEGER NOT NULL,
    quantity_minor INTEGER,
    value_minor INTEGER NOT NULL CHECK (value_minor <> 0),
    posted_date TEXT,
    posted_time TEXT,
    memo TEXT NOT NULL DEFAULT '',
    FOREIGN KEY (transaction_id, book_id) REFERENCES transactions(id, book_id) ON DELETE RESTRICT,
    FOREIGN KEY (account_id, book_id) REFERENCES accounts(id, book_id) ON DELETE RESTRICT
);
CREATE INDEX IF NOT EXISTS idx_accounts_book_parent ON accounts(book_id, parent_id);
CREATE INDEX IF NOT EXISTS idx_accounts_book_type ON accounts(book_id, type);
CREATE INDEX IF NOT EXISTS idx_transactions_book_date ON transactions(book_id, transaction_date);
CREATE INDEX IF NOT EXISTS idx_entries_transaction ON entries(transaction_id);
CREATE INDEX IF NOT EXISTS idx_entries_account ON entries(book_id, account_id);
CREATE UNIQUE INDEX IF NOT EXISTS idx_transactions_single_reversal
    ON transactions(reverses_transaction_id)
    WHERE reverses_transaction_id IS NOT NULL;
"#;

const SCHEMA_V3: &str = r#"
CREATE TABLE IF NOT EXISTS payees (
    id INTEGER PRIMARY KEY,
    book_id INTEGER NOT NULL,
    name TEXT NOT NULL,
    normalized_name TEXT NOT NULL,
    archived INTEGER NOT NULL DEFAULT 0 CHECK (archived IN (0, 1)),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (id, book_id),
    UNIQUE (book_id, normalized_name),
    FOREIGN KEY (book_id) REFERENCES books(id) ON DELETE RESTRICT
);
CREATE TABLE IF NOT EXISTS payee_aliases (
    id INTEGER PRIMARY KEY,
    payee_id INTEGER NOT NULL,
    book_id INTEGER NOT NULL,
    alias TEXT NOT NULL,
    normalized_alias TEXT NOT NULL,
    match_type TEXT NOT NULL CHECK (match_type IN ('EXACT', 'PREFIX')),
    created_at TEXT NOT NULL,
    UNIQUE (book_id, normalized_alias),
    FOREIGN KEY (payee_id, book_id) REFERENCES payees(id, book_id) ON DELETE RESTRICT
);
ALTER TABLE transactions ADD COLUMN payee_id INTEGER;
CREATE INDEX IF NOT EXISTS idx_payees_book_name ON payees(book_id, normalized_name);
CREATE INDEX IF NOT EXISTS idx_payee_aliases_book_alias ON payee_aliases(book_id, normalized_alias);
CREATE INDEX IF NOT EXISTS idx_transactions_book_payee ON transactions(book_id, payee_id);
CREATE TRIGGER IF NOT EXISTS trg_transactions_payee_insert
BEFORE INSERT ON transactions
WHEN NEW.payee_id IS NOT NULL
BEGIN
    SELECT CASE WHEN NOT EXISTS (
        SELECT 1 FROM payees p WHERE p.id = NEW.payee_id AND p.book_id = NEW.book_id
    ) THEN RAISE(ABORT, 'invalid transaction payee for book') END;
END;
CREATE TRIGGER IF NOT EXISTS trg_transactions_payee_update
BEFORE UPDATE OF payee_id, book_id ON transactions
WHEN NEW.payee_id IS NOT NULL
BEGIN
    SELECT CASE WHEN NOT EXISTS (
        SELECT 1 FROM payees p WHERE p.id = NEW.payee_id AND p.book_id = NEW.book_id
    ) THEN RAISE(ABORT, 'invalid transaction payee for book') END;
END;
CREATE TRIGGER IF NOT EXISTS trg_payees_delete_restrict
BEFORE DELETE ON payees
WHEN EXISTS (SELECT 1 FROM transactions t WHERE t.payee_id = OLD.id AND t.book_id = OLD.book_id)
BEGIN
    SELECT RAISE(ABORT, 'payee is referenced by transactions');
END;
"#;

const SCHEMA_V4: &str = r#"
CREATE TABLE IF NOT EXISTS fx_rates (
    book_id INTEGER NOT NULL,
    currency_code TEXT NOT NULL,
    rate_date TEXT NOT NULL,
    rate_text TEXT NOT NULL CHECK (length(rate_text) > 0),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (book_id, currency_code, rate_date),
    FOREIGN KEY (book_id) REFERENCES books(id) ON DELETE RESTRICT,
    FOREIGN KEY (currency_code) REFERENCES currencies(code) ON DELETE RESTRICT
);
CREATE INDEX IF NOT EXISTS idx_fx_rates_lookup
    ON fx_rates(book_id, currency_code, rate_date DESC);
"#;

const SCHEMA_V5: &str = r#"
CREATE TABLE IF NOT EXISTS import_batches (
    id INTEGER PRIMARY KEY,
    book_id INTEGER NOT NULL,
    account_id INTEGER NOT NULL,
    source_name TEXT NOT NULL,
    review_mode TEXT NOT NULL CHECK (review_mode IN ('FULL_REVIEW', 'ASSISTED_REVIEW')),
    imported_at TEXT NOT NULL,
    row_count INTEGER NOT NULL CHECK (row_count >= 0),
    UNIQUE (id, book_id),
    FOREIGN KEY (book_id) REFERENCES books(id) ON DELETE RESTRICT,
    FOREIGN KEY (account_id, book_id) REFERENCES accounts(id, book_id) ON DELETE RESTRICT
);
CREATE TABLE IF NOT EXISTS import_rows (
    id INTEGER PRIMARY KEY,
    batch_id INTEGER NOT NULL,
    book_id INTEGER NOT NULL,
    row_number INTEGER NOT NULL,
    transaction_date TEXT NOT NULL,
    amount_minor INTEGER NOT NULL CHECK (amount_minor <> 0),
    currency_code TEXT NOT NULL,
    description TEXT NOT NULL DEFAULT '',
    external_id TEXT,
    fingerprint TEXT NOT NULL,
    review_state TEXT NOT NULL CHECK (review_state IN (
        'MATCHED', 'REVIEW_REQUIRED', 'SUGGESTED', 'AMBIGUOUS', 'UNMATCHED',
        'DUPLICATE_REVIEW', 'OUTSIDE_TRACKING', 'TRACKING_AMBIGUOUS', 'POSTED', 'IGNORED'
    )),
    matched_transaction_id INTEGER,
    created_at TEXT NOT NULL,
    UNIQUE (batch_id, row_number),
    FOREIGN KEY (batch_id, book_id) REFERENCES import_batches(id, book_id) ON DELETE RESTRICT,
    FOREIGN KEY (book_id) REFERENCES books(id) ON DELETE RESTRICT,
    FOREIGN KEY (currency_code) REFERENCES currencies(code) ON DELETE RESTRICT,
    FOREIGN KEY (matched_transaction_id, book_id) REFERENCES transactions(id, book_id) ON DELETE RESTRICT
);
CREATE TABLE IF NOT EXISTS reconciliation_links (
    id INTEGER PRIMARY KEY,
    book_id INTEGER NOT NULL,
    account_id INTEGER NOT NULL,
    source_name TEXT NOT NULL,
    external_id TEXT NOT NULL,
    transaction_id INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    UNIQUE (book_id, account_id, source_name, external_id),
    UNIQUE (book_id, account_id, transaction_id),
    FOREIGN KEY (book_id) REFERENCES books(id) ON DELETE RESTRICT,
    FOREIGN KEY (account_id, book_id) REFERENCES accounts(id, book_id) ON DELETE RESTRICT,
    FOREIGN KEY (transaction_id, book_id) REFERENCES transactions(id, book_id) ON DELETE RESTRICT
);
CREATE INDEX IF NOT EXISTS idx_import_batches_book_account ON import_batches(book_id, account_id, id DESC);
CREATE INDEX IF NOT EXISTS idx_import_rows_batch_state ON import_rows(batch_id, review_state, row_number);
CREATE INDEX IF NOT EXISTS idx_import_rows_external ON import_rows(book_id, external_id) WHERE external_id IS NOT NULL;
CREATE UNIQUE INDEX IF NOT EXISTS idx_import_rows_batch_external_unique
    ON import_rows(batch_id, external_id) WHERE external_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_import_rows_fingerprint ON import_rows(book_id, fingerprint);
CREATE INDEX IF NOT EXISTS idx_reconciliation_links_external
    ON reconciliation_links(book_id, account_id, source_name, external_id);
"#;

const SCHEMA_V6: &str = r#"
CREATE TABLE IF NOT EXISTS scheduled_transactions (
    id INTEGER PRIMARY KEY,
    book_id INTEGER NOT NULL,
    kind TEXT NOT NULL CHECK (kind IN ('EXPENSE', 'INCOME', 'REFUND', 'TRANSFER')),
    source_account_id INTEGER NOT NULL,
    counter_account_id INTEGER NOT NULL,
    amount_minor INTEGER NOT NULL CHECK (amount_minor > 0),
    currency_code TEXT NOT NULL,
    frequency TEXT NOT NULL CHECK (frequency IN ('DAILY', 'WEEKLY', 'MONTHLY', 'YEARLY')),
    interval_count INTEGER NOT NULL CHECK (interval_count BETWEEN 1 AND 365),
    start_date TEXT NOT NULL,
    next_due_date TEXT NOT NULL,
    end_date TEXT,
    description TEXT NOT NULL DEFAULT '',
    payee_id INTEGER,
    active INTEGER NOT NULL DEFAULT 1 CHECK (active IN (0, 1)),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (id, book_id),
    FOREIGN KEY (book_id) REFERENCES books(id) ON DELETE RESTRICT,
    FOREIGN KEY (source_account_id, book_id) REFERENCES accounts(id, book_id) ON DELETE RESTRICT,
    FOREIGN KEY (counter_account_id, book_id) REFERENCES accounts(id, book_id) ON DELETE RESTRICT,
    FOREIGN KEY (currency_code) REFERENCES currencies(code) ON DELETE RESTRICT,
    FOREIGN KEY (payee_id, book_id) REFERENCES payees(id, book_id) ON DELETE RESTRICT,
    CHECK (end_date IS NULL OR end_date >= start_date),
    CHECK (next_due_date >= start_date)
);
CREATE TABLE IF NOT EXISTS scheduled_occurrences (
    schedule_id INTEGER NOT NULL,
    book_id INTEGER NOT NULL,
    due_date TEXT NOT NULL,
    transaction_id INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (schedule_id, due_date),
    FOREIGN KEY (schedule_id, book_id) REFERENCES scheduled_transactions(id, book_id) ON DELETE RESTRICT,
    FOREIGN KEY (transaction_id, book_id) REFERENCES transactions(id, book_id) ON DELETE RESTRICT
);
CREATE INDEX IF NOT EXISTS idx_scheduled_due
    ON scheduled_transactions(book_id, active, next_due_date);
CREATE INDEX IF NOT EXISTS idx_scheduled_occurrence_transaction
    ON scheduled_occurrences(book_id, transaction_id);
"#;

const SCHEMA_V7: &str = r#"
CREATE TABLE IF NOT EXISTS budgets (
    id INTEGER PRIMARY KEY,
    book_id INTEGER NOT NULL,
    category_account_id INTEGER NOT NULL,
    period TEXT NOT NULL CHECK (
        length(period) = 7 AND substr(period, 5, 1) = '-'
        AND CAST(substr(period, 6, 2) AS INTEGER) BETWEEN 1 AND 12
    ),
    amount_minor INTEGER NOT NULL CHECK (amount_minor > 0),
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (id, book_id),
    UNIQUE (book_id, category_account_id, period),
    FOREIGN KEY (book_id) REFERENCES books(id) ON DELETE RESTRICT,
    FOREIGN KEY (category_account_id, book_id) REFERENCES accounts(id, book_id) ON DELETE RESTRICT
);
CREATE INDEX IF NOT EXISTS idx_budgets_book_period
    ON budgets(book_id, period, category_account_id);
CREATE TRIGGER IF NOT EXISTS trg_budgets_expense_category_insert
BEFORE INSERT ON budgets
BEGIN
    SELECT CASE WHEN NOT EXISTS (
        SELECT 1 FROM accounts a
        WHERE a.id = NEW.category_account_id AND a.book_id = NEW.book_id
          AND a.type = 'EXPENSE'
    ) THEN RAISE(ABORT, 'budget category must be an expense account') END;
END;
CREATE TRIGGER IF NOT EXISTS trg_budgets_expense_category_update
BEFORE UPDATE OF category_account_id, book_id ON budgets
BEGIN
    SELECT CASE WHEN NOT EXISTS (
        SELECT 1 FROM accounts a
        WHERE a.id = NEW.category_account_id AND a.book_id = NEW.book_id
          AND a.type = 'EXPENSE'
    ) THEN RAISE(ABORT, 'budget category must be an expense account') END;
END;
"#;

const SCHEMA_V8: &str = r#"
CREATE TABLE IF NOT EXISTS loans (
    id INTEGER PRIMARY KEY,
    book_id INTEGER NOT NULL,
    name TEXT NOT NULL CHECK (length(trim(name)) > 0),
    liability_account_id INTEGER NOT NULL,
    payment_account_id INTEGER NOT NULL,
    interest_expense_account_id INTEGER NOT NULL,
    currency_code TEXT NOT NULL,
    original_principal_minor INTEGER NOT NULL CHECK (original_principal_minor > 0),
    annual_rate_bps INTEGER NOT NULL CHECK (annual_rate_bps BETWEEN 0 AND 100000),
    term_months INTEGER NOT NULL CHECK (term_months BETWEEN 1 AND 600),
    first_due_date TEXT NOT NULL,
    origination_transaction_id INTEGER,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    UNIQUE (id, book_id),
    UNIQUE (book_id, liability_account_id),
    FOREIGN KEY (book_id) REFERENCES books(id) ON DELETE RESTRICT,
    FOREIGN KEY (liability_account_id, book_id) REFERENCES accounts(id, book_id) ON DELETE RESTRICT,
    FOREIGN KEY (payment_account_id, book_id) REFERENCES accounts(id, book_id) ON DELETE RESTRICT,
    FOREIGN KEY (interest_expense_account_id, book_id) REFERENCES accounts(id, book_id) ON DELETE RESTRICT,
    FOREIGN KEY (currency_code) REFERENCES currencies(code) ON DELETE RESTRICT,
    FOREIGN KEY (origination_transaction_id, book_id) REFERENCES transactions(id, book_id) ON DELETE RESTRICT
);
CREATE TABLE IF NOT EXISTS loan_payments (
    loan_id INTEGER NOT NULL,
    book_id INTEGER NOT NULL,
    installment_number INTEGER NOT NULL CHECK (installment_number >= 1),
    due_date TEXT NOT NULL,
    principal_minor INTEGER NOT NULL CHECK (principal_minor > 0),
    interest_minor INTEGER NOT NULL CHECK (interest_minor >= 0),
    payment_minor INTEGER NOT NULL CHECK (payment_minor > 0),
    transaction_id INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (loan_id, installment_number),
    UNIQUE (book_id, transaction_id),
    FOREIGN KEY (loan_id, book_id) REFERENCES loans(id, book_id) ON DELETE RESTRICT,
    FOREIGN KEY (transaction_id, book_id) REFERENCES transactions(id, book_id) ON DELETE RESTRICT,
    CHECK (payment_minor = principal_minor + interest_minor)
);
CREATE INDEX IF NOT EXISTS idx_loans_book_name
    ON loans(book_id, name COLLATE NOCASE, id);
CREATE INDEX IF NOT EXISTS idx_loan_payments_book_loan
    ON loan_payments(book_id, loan_id, installment_number);
CREATE TRIGGER IF NOT EXISTS trg_loans_account_types_insert
BEFORE INSERT ON loans
BEGIN
    SELECT CASE WHEN NOT EXISTS (
        SELECT 1 FROM accounts a
        WHERE a.id = NEW.liability_account_id AND a.book_id = NEW.book_id
          AND a.type = 'LIABILITY' AND a.currency_code = NEW.currency_code
    ) THEN RAISE(ABORT, 'loan liability must match book and currency') END;
    SELECT CASE WHEN NOT EXISTS (
        SELECT 1 FROM accounts a
        WHERE a.id = NEW.payment_account_id AND a.book_id = NEW.book_id
          AND a.type = 'ASSET' AND a.currency_code = NEW.currency_code
    ) THEN RAISE(ABORT, 'loan payment account must match book and currency') END;
    SELECT CASE WHEN NOT EXISTS (
        SELECT 1 FROM accounts a
        WHERE a.id = NEW.interest_expense_account_id AND a.book_id = NEW.book_id
          AND a.type = 'EXPENSE'
    ) THEN RAISE(ABORT, 'loan interest account must be an expense account') END;
END;
CREATE TRIGGER IF NOT EXISTS trg_loans_account_types_update
BEFORE UPDATE OF book_id, liability_account_id, payment_account_id,
                 interest_expense_account_id, currency_code ON loans
BEGIN
    SELECT CASE WHEN NOT EXISTS (
        SELECT 1 FROM accounts a
        WHERE a.id = NEW.liability_account_id AND a.book_id = NEW.book_id
          AND a.type = 'LIABILITY' AND a.currency_code = NEW.currency_code
    ) THEN RAISE(ABORT, 'loan liability must match book and currency') END;
    SELECT CASE WHEN NOT EXISTS (
        SELECT 1 FROM accounts a
        WHERE a.id = NEW.payment_account_id AND a.book_id = NEW.book_id
          AND a.type = 'ASSET' AND a.currency_code = NEW.currency_code
    ) THEN RAISE(ABORT, 'loan payment account must match book and currency') END;
    SELECT CASE WHEN NOT EXISTS (
        SELECT 1 FROM accounts a
        WHERE a.id = NEW.interest_expense_account_id AND a.book_id = NEW.book_id
          AND a.type = 'EXPENSE'
    ) THEN RAISE(ABORT, 'loan interest account must be an expense account') END;
END;
"#;

const SCHEMA_V9: &str = r#"
ALTER TABLE loans ADD COLUMN rate_type TEXT NOT NULL DEFAULT 'FIXED'
    CHECK (rate_type IN ('FIXED','VARIABLE'));
ALTER TABLE loans ADD COLUMN amortization_type TEXT NOT NULL DEFAULT 'FRENCH'
    CHECK (amortization_type IN ('FRENCH','ITALIAN','BULLET'));
ALTER TABLE loans ADD COLUMN recast_strategy TEXT NOT NULL DEFAULT 'REDUCE_PAYMENT'
    CHECK (recast_strategy IN ('REDUCE_PAYMENT','REDUCE_TERM'));

CREATE TABLE loan_payments_v9 (
    loan_id INTEGER NOT NULL,
    book_id INTEGER NOT NULL,
    installment_number INTEGER NOT NULL CHECK (installment_number >= 1),
    due_date TEXT NOT NULL,
    principal_minor INTEGER NOT NULL CHECK (principal_minor >= 0),
    interest_minor INTEGER NOT NULL CHECK (interest_minor >= 0),
    payment_minor INTEGER NOT NULL CHECK (payment_minor > 0),
    annual_rate_bps INTEGER NOT NULL CHECK (annual_rate_bps BETWEEN 0 AND 100000),
    payment_kind TEXT NOT NULL DEFAULT 'REGULAR'
        CHECK (payment_kind IN ('REGULAR','CUSTOM')),
    recast_strategy TEXT
        CHECK (recast_strategy IS NULL OR recast_strategy IN ('REDUCE_PAYMENT','REDUCE_TERM')),
    transaction_id INTEGER NOT NULL,
    created_at TEXT NOT NULL,
    PRIMARY KEY (loan_id, installment_number),
    UNIQUE (book_id, transaction_id),
    FOREIGN KEY (loan_id, book_id) REFERENCES loans(id, book_id) ON DELETE RESTRICT,
    FOREIGN KEY (transaction_id, book_id) REFERENCES transactions(id, book_id) ON DELETE RESTRICT,
    CHECK (payment_minor = principal_minor + interest_minor)
);
INSERT INTO loan_payments_v9(
    loan_id,book_id,installment_number,due_date,principal_minor,interest_minor,
    payment_minor,annual_rate_bps,payment_kind,recast_strategy,transaction_id,created_at
)
SELECT p.loan_id,p.book_id,p.installment_number,p.due_date,p.principal_minor,p.interest_minor,
       p.payment_minor,l.annual_rate_bps,'REGULAR',NULL,p.transaction_id,p.created_at
FROM loan_payments p JOIN loans l ON l.id=p.loan_id AND l.book_id=p.book_id;
DROP TABLE loan_payments;
ALTER TABLE loan_payments_v9 RENAME TO loan_payments;
CREATE INDEX idx_loan_payments_book_loan
    ON loan_payments(book_id, loan_id, installment_number);

CREATE TABLE loan_rate_revisions (
    loan_id INTEGER NOT NULL,
    book_id INTEGER NOT NULL,
    effective_date TEXT NOT NULL,
    annual_rate_bps INTEGER NOT NULL CHECK (annual_rate_bps BETWEEN 0 AND 100000),
    created_at TEXT NOT NULL,
    PRIMARY KEY (loan_id, effective_date),
    FOREIGN KEY (loan_id, book_id) REFERENCES loans(id, book_id) ON DELETE RESTRICT
);
CREATE INDEX idx_loan_rate_revisions_lookup
    ON loan_rate_revisions(book_id, loan_id, effective_date);
"#;

const SCHEMA_V10: &str = r#"
CREATE INDEX IF NOT EXISTS idx_import_rows_matched_transaction
    ON import_rows(book_id, matched_transaction_id) WHERE matched_transaction_id IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_reconciliation_links_transaction
    ON reconciliation_links(book_id, transaction_id);
"#;

const MIGRATIONS: &[Migration] = &[
    Migration {
        version: 1,
        description: "Initial foundation schema",
        script: SCHEMA_V1,
        seed_currencies: true,
    },
    Migration {
        version: 2,
        description: "Ledger core schema",
        script: SCHEMA_V2,
        seed_currencies: false,
    },
    Migration {
        version: 3,
        description: "Payees, aliases and transaction payee metadata",
        script: SCHEMA_V3,
        seed_currencies: false,
    },
    Migration {
        version: 4,
        description: "Book-scoped historical FX rates for reporting",
        script: SCHEMA_V4,
        seed_currencies: false,
    },
    Migration {
        version: 5,
        description: "CSV import staging and zero-trust reconciliation",
        script: SCHEMA_V5,
        seed_currencies: false,
    },
    Migration {
        version: 6,
        description: "Scheduled transaction templates and posted occurrences",
        script: SCHEMA_V6,
        seed_currencies: false,
    },
    Migration {
        version: 7,
        description: "Monthly category budgets",
        script: SCHEMA_V7,
        seed_currencies: false,
    },
    Migration {
        version: 8,
        description: "Fixed-rate loan contracts and ledger-linked payments",
        script: SCHEMA_V8,
        seed_currencies: false,
    },
    Migration {
        version: 9,
        description: "Generalized loan policies, variable rates and custom payments",
        script: SCHEMA_V9,
        seed_currencies: false,
    },
    Migration {
        version: 10,
        description: "Indexes for transaction ownership lookups",
        script: SCHEMA_V10,
        seed_currencies: false,
    },
];

pub fn apply_migrations(
    conn: &Connection,
    current_version: i64,
    target_version: i64,
) -> Result<()> {
    for migration in MIGRATIONS {
        if !(current_version < migration.version && migration.version <= target_version) {
            continue;
        }
        conn.execute_batch(migration.script).map_err(|e| {
            FinanceError::DatabaseIntegrity(format!("migration v{} failed: {e}", migration.version))
        })?;
        if migration.seed_currencies {
            let mut stmt = conn
                .prepare(
                    "INSERT OR IGNORE INTO currencies(code, name, symbol, minor_unit_digits) VALUES (?1, ?2, ?3, ?4)",
                )
                .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            for &(code, name, symbol, digits) in DEFAULT_CURRENCIES {
                stmt.execute(params![code, name, symbol, i64::from(digits)])
                    .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
            }
        }
        conn.execute(
            "INSERT INTO schema_migrations(version, applied_at, description) VALUES (?1, datetime('now'), ?2)",
            params![migration.version, migration.description],
        )
        .map_err(|e| FinanceError::DatabaseIntegrity(e.to_string()))?;
    }
    Ok(())
}
