use std::fs;
use std::path::Path;

use chrono::NaiveDate;
use ft_core::account::{AccountService, CreateAccountInput};
use ft_core::account_setup::{AccountSetupService, CreateBalanceAccountInput};
use ft_core::backup::{BackupController, BackupService, MANAGED_BACKUP_RETENTION};
use ft_core::book::BookService;
use ft_core::budget::BudgetService;
use ft_core::category::CategoryService;
use ft_core::controller::AppController;
use ft_core::database::Database;
use ft_core::forecast::ForecastService;
use ft_core::fx::FxService;
use ft_core::ledger::{EntryDraft, LedgerService, TransactionDraft};
use ft_core::loan::{CreateLoanInput, LoanService};
use ft_core::payee::PayeeService;
use ft_core::reconciliation::ReconciliationService;
use ft_core::reporting::ReportingService;
use ft_core::scheduled::{CreateScheduleInput, ScheduledTransactionService};
use ft_core::settings::{Settings, SettingsStore};
use ft_domain::FinanceError;
use tempfile::TempDir;

fn open_fresh_db() -> (TempDir, Database, i64) {
    let dir = TempDir::new().unwrap();
    let mut db = Database::new(dir.path().join("finance.db"));
    db.open().unwrap();
    db.migrate().unwrap();
    db.integrity_check().unwrap();
    let book = BookService::create_personal_book(&db, "User", "Book", "EUR").unwrap();
    (dir, db, book.id)
}

#[test]
fn test_schema_v10_and_future_version_rejected() {
    let (dir, mut db, _book_id) = open_fresh_db();
    assert_eq!(db.current_schema_version().unwrap(), 10);
    db.connection()
        .unwrap()
        .execute(
            "INSERT INTO schema_migrations(version, applied_at, description) VALUES (11, datetime('now'), 'future')",
            [],
        )
        .unwrap();
    db.close();
    let mut db2 = Database::new(dir.path().join("finance.db"));
    db2.open().unwrap();
    let err = db2.migrate().unwrap_err();
    assert!(matches!(err, FinanceError::DatabaseIntegrity(_)));
}

#[test]
fn test_python_20k_fixture_golden_parity_and_real_user_db_copy() {
    // 1. Verify exact numerical parity against Python M0 golden values on bench_20k.db
    let bench_src = Path::new(
        "/home/francesco/.t3/userdata/providers/antigravity/\
         ac0a3dfd6dddb20962cecff6ee5fe65e19d3923be20e52c5ab52ff877f7e4c32/\
         antigravity-acp/brain/fd2912d2-21ca-4b5b-a605-94e6a8f46f18/scratch/bench_20k.db",
    );
    if bench_src.is_file() {
        let tmp = TempDir::new().unwrap();
        let copy = tmp.path().join("bench_20k_copy.db");
        fs::copy(bench_src, &copy).unwrap();
        let mut db = Database::new(&copy);
        db.open().unwrap();
        db.migrate().unwrap();
        db.integrity_check().unwrap();
        let book = BookService::current_book(&db).unwrap().unwrap();
        let dash =
            ReportingService::dashboard(&db, book.id, "2025-01-01", "2025-12-31", "2025-12-31")
                .unwrap();
        assert_eq!(dash.overview.net_worth_minor, Some(175_737_500));
        assert_eq!(dash.overview.income_minor, Some(121_500_000));
        assert_eq!(dash.overview.expense_minor, Some(36_538_818));
        assert_eq!(dash.overview.saving_minor, Some(84_961_182));
        let fc = ForecastService::cash_flow_forecast(
            &db,
            book.id,
            "2026-01-01",
            "2026-12-31",
            "MONTH",
            true,
        )
        .unwrap();
        assert_eq!(fc.total_net_minor, Some(1_980_000));
    }

    // 2. Verify isolated copy of real user Python DB opens cleanly without destructive migration
    let real_db = Path::new("/home/francesco/.local/share/finance-tracker/finance.db");
    if real_db.is_file() {
        let tmp = TempDir::new().unwrap();
        let copy = tmp.path().join("real_copy.db");
        fs::copy(real_db, &copy).unwrap();
        let mut db = Database::new(&copy);
        db.open().unwrap();
        assert_eq!(db.current_schema_version().unwrap(), 10);
        db.migrate().unwrap();
        db.integrity_check().unwrap();
        let ctrl = AppController::new(db, Settings::default());
        let init = ctrl.initial_state().unwrap();
        assert!(!init.needs_setup);
        let snap = ctrl.snapshot().unwrap();
        assert!(!snap.book.name.is_empty());
    }
}

#[test]
fn test_ledger_invariants_reversals_and_fx_split_residual() {
    let (_dir, db, book_id) = open_fresh_db();
    let bank_usd = AccountSetupService::create_balance_account(
        &db,
        CreateBalanceAccountInput {
            book_id,
            account_type: "ASSET",
            name: "USD Bank",
            currency_code: "USD",
            tracking_start_date: "2026-01-01",
            tracking_start_time: None,
            placeholder: false,
            opening_balance_minor: Some(100_000),
            opening_balance_direction: Some("POSITIVE"),
        },
    )
    .unwrap();
    assert_eq!(
        AccountService::native_balance(&db, book_id, bank_usd.id).unwrap(),
        100_000
    );

    let food =
        CategoryService::create_category(&db, book_id, "EXPENSE", "Food", None, false).unwrap();
    let drink =
        CategoryService::create_category(&db, book_id, "EXPENSE", "Drink", None, false).unwrap();

    // Unbalanced transaction refused
    let err = LedgerService::create_transaction(
        &db,
        &TransactionDraft {
            book_id,
            kind: "EXPENSE".to_string(),
            transaction_date: "2026-01-10".to_string(),
            transaction_time: None,
            currency_code: "USD".to_string(),
            description: "Bad".to_string(),
            notes: String::new(),
            original_amount_minor: None,
            original_currency_code: None,
            reverses_transaction_id: None,
            created_by_user_id: None,
            entries: vec![
                EntryDraft {
                    account_id: bank_usd.id,
                    value_minor: -100,
                    quantity_minor: Some(-100),
                    memo: String::new(),
                },
                EntryDraft {
                    account_id: food.id,
                    value_minor: 99,
                    quantity_minor: None,
                    memo: String::new(),
                },
            ],
        },
    )
    .unwrap_err();
    assert!(matches!(err, FinanceError::UnbalancedTransaction(_)));

    // Before tracking boundary refused
    let err = LedgerService::create_expense_on(
        db.connection().unwrap(),
        book_id,
        bank_usd.id,
        food.id,
        100,
        "USD",
        "2025-12-31",
        None,
        "Early",
    )
    .unwrap_err();
    assert!(matches!(err, FinanceError::TrackingBoundary(_)));

    // Same date without time -> ambiguous
    let err = LedgerService::create_expense_on(
        db.connection().unwrap(),
        book_id,
        bank_usd.id,
        food.id,
        100,
        "USD",
        "2026-01-01",
        None,
        "Same day",
    )
    .unwrap_err();
    assert!(matches!(err, FinanceError::TrackingBoundaryAmbiguous(_)));

    // Split transaction with 2 USD entries where individual rounding differs from total rounding:
    // Rate 0.3333 -> 100 USD cents (1.00) -> 33 EUR cents, 200 USD cents (2.00) -> 67 EUR cents,
    // wait: use rate 0.505 -> 1 minor = 0.505 -> rounds to 1; 1 + 1 = 2; total 2 * 0.505 = 1.01 -> 1!
    // Residual = 1 - 2 = -1 assigned to entry with max abs(value_minor).
    FxService::set_rate(&db, book_id, "USD", "2026-01-05", "0.505").unwrap();
    let split = LedgerService::create_transaction(
        &db,
        &TransactionDraft {
            book_id,
            kind: "EXPENSE".to_string(),
            transaction_date: "2026-01-10".to_string(),
            transaction_time: None,
            currency_code: "USD".to_string(),
            description: "Split".to_string(),
            notes: String::new(),
            original_amount_minor: None,
            original_currency_code: None,
            reverses_transaction_id: None,
            created_by_user_id: None,
            entries: vec![
                EntryDraft {
                    account_id: bank_usd.id,
                    value_minor: -4,
                    quantity_minor: Some(-4),
                    memo: String::new(),
                },
                EntryDraft {
                    account_id: food.id,
                    value_minor: 3,
                    quantity_minor: None,
                    memo: String::new(),
                },
                EntryDraft {
                    account_id: drink.id,
                    value_minor: 1,
                    quantity_minor: None,
                    memo: String::new(),
                },
            ],
        },
    )
    .unwrap();
    // 4 * 0.505 = 2.02 -> 2; 3 * 0.505 = 1.515 -> 2; 1 * 0.505 = 0.505 -> 1; sum = 3; residual = -1 on food (3 > 1) => food=1, drink=1, total=2
    let cats = ReportingService::category_report(
        &db,
        book_id,
        "2026-01-01",
        "2026-01-31",
        "EXPENSE",
        None,
    )
    .unwrap();
    let cat_sum: i64 = cats.iter().filter_map(|c| c.amount_minor).sum();
    let ov =
        ReportingService::overview(&db, book_id, "2026-01-01", "2026-01-31", "2026-01-31").unwrap();
    assert_eq!(cat_sum, ov.expense_minor.unwrap());
    assert_eq!(cat_sum, 2);

    // Reversal uses ORIGINAL date FX rate even after FX rate changes, and pair is excluded from counts!
    FxService::set_rate(&db, book_id, "USD", "2026-01-15", "2.0").unwrap();
    let payee = PayeeService::create_payee(&db, book_id, "Cafe").unwrap();
    PayeeService::assign_transaction_on(
        db.connection().unwrap(),
        book_id,
        split.id,
        Some(payee.id),
    )
    .unwrap();
    let rev = LedgerService::create_reversal(&db, book_id, split.id, "2026-01-20", None).unwrap();
    assert_eq!(rev.reverses_transaction_id, Some(split.id));
    let ov_after =
        ReportingService::overview(&db, book_id, "2026-01-01", "2026-01-31", "2026-01-31").unwrap();
    assert_eq!(ov_after.expense_minor, Some(0));
    let merchants =
        ReportingService::merchant_report(&db, book_id, "2026-01-01", "2026-01-31", None).unwrap();
    assert!(merchants.is_empty());

    // Fail-closed on missing FX before 2026-01-05
    let ov_early =
        ReportingService::overview(&db, book_id, "2026-01-01", "2026-01-02", "2026-01-02").unwrap();
    assert!(!ov_early.net_worth_complete);
    assert_eq!(ov_early.net_worth_minor, None);
    assert!(!ov_early.missing_fx.is_empty());
}

#[test]
fn test_archive_guards_budgets_schedules_loans_and_forecast() {
    let (_dir, db, book_id) = open_fresh_db();
    let bank = AccountSetupService::create_balance_account(
        &db,
        CreateBalanceAccountInput {
            book_id,
            account_type: "ASSET",
            name: "Main Bank",
            currency_code: "EUR",
            tracking_start_date: "2025-01-01",
            tracking_start_time: None,
            placeholder: false,
            opening_balance_minor: Some(500_000),
            opening_balance_direction: Some("POSITIVE"),
        },
    )
    .unwrap();
    let loan_liab = AccountService::create_account(
        &db,
        CreateAccountInput {
            book_id,
            account_type: "LIABILITY",
            name: "Mortgage",
            parent_id: None,
            currency_code: Some("EUR"),
            tracking_start_date: Some("2025-01-01"),
            tracking_start_time: None,
            placeholder: false,
        },
    )
    .unwrap();
    let interest_cat =
        CategoryService::create_category(&db, book_id, "EXPENSE", "Interest", None, false).unwrap();
    let food_parent =
        CategoryService::create_category(&db, book_id, "EXPENSE", "Food", None, true).unwrap();
    let groceries = CategoryService::create_category(
        &db,
        book_id,
        "EXPENSE",
        "Groceries",
        Some(food_parent.id),
        false,
    )
    .unwrap();

    // Non-zero balance blocks archiving
    assert!(AccountService::set_archived(&db, book_id, bank.id, true).is_err());
    // Active child blocks archiving parent
    assert!(AccountService::set_archived(&db, book_id, food_parent.id, true).is_err());

    // Budget on parent rejects overlapping budget on descendant
    BudgetService::set_budget(&db, book_id, food_parent.id, "2026-05", 40_000).unwrap();
    assert!(BudgetService::set_budget(&db, book_id, groceries.id, "2026-05", 10_000).is_err());

    // Variable Italian loan + rate revision + custom payment
    let loan = LoanService::create_loan(
        &db,
        CreateLoanInput {
            book_id,
            name: "Var Italian",
            liability_account_id: loan_liab.id,
            payment_account_id: bank.id,
            interest_expense_account_id: interest_cat.id,
            annual_rate_bps: 400,
            term_months: 12,
            first_due_date: "2026-02-28",
            mode: "NEW_DISBURSEMENT",
            principal_minor: Some(120_000),
            funding_account_id: Some(bank.id),
            start_date: Some("2026-01-01"),
            rate_type: "VARIABLE",
            amortization_type: "ITALIAN",
            recast_strategy: "REDUCE_PAYMENT",
        },
    )
    .unwrap();
    LoanService::set_variable_rate(&db, book_id, loan.id, "2026-07-01", 600).unwrap();
    let pmt1 = LoanService::post_next_payment(&db, book_id, loan.id).unwrap();
    assert_eq!(pmt1.installment_number, 1);
    assert_eq!(pmt1.principal_minor, 10_000);
    // Cannot rewrite posted rate period
    assert!(LoanService::set_variable_rate(&db, book_id, loan.id, "2026-02-28", 500).is_err());
    // Custom payment below schedule rejected
    let st = LoanService::status(&db, book_id, loan.id).unwrap();
    assert!(
        LoanService::post_custom_payment(&db, book_id, loan.id, st.next_payment_minor - 1, None)
            .is_err()
    );
    // Loan transaction cannot be reversed
    assert!(
        LedgerService::create_reversal(&db, book_id, pmt1.transaction_id, "2026-02-28", None)
            .is_err()
    );

    // Scheduled transaction + forecast
    let sched = ScheduledTransactionService::create_schedule(
        &db,
        CreateScheduleInput {
            book_id,
            kind: "EXPENSE",
            source_account_id: bank.id,
            counter_account_id: groceries.id,
            amount_minor: 5_000,
            frequency: "MONTHLY",
            interval: 1,
            start_date: "2026-03-15",
            end_date: Some("2026-06-15"),
            description: "Monthly food",
            payee_id: None,
        },
    )
    .unwrap();
    // Future post_due rejected
    let today = NaiveDate::from_ymd_opt(2026, 3, 20).unwrap();
    assert!(
        ScheduledTransactionService::post_due(&db, book_id, "2026-04-01", None, 100, Some(today))
            .is_err()
    );
    let posted = ScheduledTransactionService::post_due(
        &db,
        book_id,
        "2026-03-20",
        Some(sched.id),
        100,
        Some(today),
    )
    .unwrap();
    assert_eq!(posted.len(), 1);
    // Forecast consumes remaining schedule + remaining loan installments (only interest in outflow!)
    let fc = ForecastService::cash_flow_forecast(
        &db,
        book_id,
        "2026-04-01",
        "2026-12-31",
        "MONTH",
        true,
    )
    .unwrap();
    assert!(fc.complete);
    assert!(fc.loan_installment_count > 0);
    assert!(fc.occurrence_count > fc.loan_installment_count);
}

#[test]
fn test_reconciliation_zero_trust_csv_and_encoding() {
    let (_dir, db, book_id) = open_fresh_db();
    let bank = AccountService::create_account(
        &db,
        CreateAccountInput {
            book_id,
            account_type: "ASSET",
            name: "Checking",
            parent_id: None,
            currency_code: Some("EUR"),
            tracking_start_date: Some("2026-01-01"),
            tracking_start_time: None,
            placeholder: false,
        },
    )
    .unwrap();
    let food =
        CategoryService::create_category(&db, book_id, "EXPENSE", "Food", None, false).unwrap();

    // Encoding checks
    assert!(ReconciliationService::decode_csv(b"\xff\xfea,b").is_err());
    assert!(ReconciliationService::decode_csv(b"a,b\x00c").is_err());
    // Damaged UTF-8: valid multibyte UTF-8 sequences + stray invalid byte
    let damaged = b"date,amount,description\n2026-01-10,-10,Citt\xc3\xa0 caf\xc3\xa8 \xff\n";
    assert!(ReconciliationService::decode_csv(damaged).is_err());
    // Valid Windows-1252 with euro sign / accented char
    let cp1252 = b"date;amount;description\n10/01/2026;-12,50;Caff\xe8 Roma\n";
    let dec = ReconciliationService::decode_csv(cp1252).unwrap();
    assert!(dec.contains("Caffè Roma"));

    // Row-counter IDs discarded on >= 2 rows
    let csv_counters =
        "id,date,amount,description\n1,10/01/2026,-15.00,Pizza\n2,11/01/2026,-20.00,Pasta\n";
    let res = ReconciliationService::import_csv(
        &db,
        book_id,
        bank.id,
        "MyBank",
        csv_counters,
        "ASSISTED_REVIEW",
    )
    .unwrap();
    let rows = ReconciliationService::batch_rows(&db, book_id, res.batch_id, 0, None).unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().all(|r| r.external_id.is_none()));
    assert!(rows.iter().all(|r| r.review_state == "UNMATCHED"));

    // 1-row file keeps its external_id "1"
    let csv_one = "id,date,amount,description\n1,12/01/2026,-5.00,Coffee\n";
    let res1 = ReconciliationService::import_csv(
        &db,
        book_id,
        bank.id,
        "OneRowBank",
        csv_one,
        "ASSISTED_REVIEW",
    )
    .unwrap();
    let rows1 = ReconciliationService::batch_rows(&db, book_id, res1.batch_id, 0, None).unwrap();
    assert_eq!(rows1[0].external_id.as_deref(), Some("1"));

    // Post row and re-import same external_id -> MATCHED via reconciliation_links!
    let posted =
        ReconciliationService::post_row(&db, book_id, rows1[0].id, "EXPENSE", food.id, None)
            .unwrap();
    assert_eq!(posted.state, "POSTED");
    let res2 = ReconciliationService::import_csv(
        &db,
        book_id,
        bank.id,
        "OneRowBank",
        csv_one,
        "FULL_REVIEW",
    )
    .unwrap();
    let rows2 = ReconciliationService::batch_rows(&db, book_id, res2.batch_id, 0, None).unwrap();
    assert_eq!(rows2[0].review_state, "MATCHED");
    assert_eq!(rows2[0].matched_transaction_id, posted.transaction_id);

    // 2-digit year rejected
    let csv_bad_date = "date,amount,description\n01/02/26,-5.00,Bad\n";
    assert!(
        ReconciliationService::import_csv(
            &db,
            book_id,
            bank.id,
            "MyBank",
            csv_bad_date,
            "FULL_REVIEW"
        )
        .is_err()
    );
}

#[test]
fn test_backup_restore_and_retention() {
    let (dir, mut db, book_id) = open_fresh_db();
    let backup_dir = dir.path().join("backups");
    let svc = BackupService::new(db.path(), &backup_dir);
    let ctrl = BackupController::new(svc);

    let bank = AccountService::create_account(
        &db,
        CreateAccountInput {
            book_id,
            account_type: "ASSET",
            name: "Before",
            parent_id: None,
            currency_code: Some("EUR"),
            tracking_start_date: Some("2026-01-01"),
            tracking_start_time: None,
            placeholder: false,
        },
    )
    .unwrap();
    let b1 = ctrl.create_backup().unwrap();
    assert_eq!(b1.schema_version, 10);

    // Mutate after backup
    AccountService::rename_account(&db, book_id, bank.id, "After").unwrap();
    assert_eq!(
        AccountService::get_account(&db, book_id, bank.id)
            .unwrap()
            .name,
        "After"
    );

    // Restore back to b1
    let plan = ctrl.prepare_managed_restore(&b1.name).unwrap();
    let restored = ctrl.finalize_restore(&mut db, &plan).unwrap();
    assert_eq!(restored.restored_from, b1.name);
    assert_eq!(
        AccountService::get_account(&db, book_id, bank.id)
            .unwrap()
            .name,
        "Before"
    );

    // Retention keeps at most 30 managed backups + never touches non-managed names
    let custom_export = backup_dir.join("finance-tracker-custom-keep.sqlite3");
    ctrl.export_backup(&custom_export).unwrap();
    for i in 0..35 {
        let fake = backup_dir.join(format!(
            "finance-tracker-202501{:02}T120000.000000Z.sqlite3",
            (i % 28) + 1
        ));
        if !fake.exists() {
            fs::copy(backup_dir.join(&b1.name), &fake).unwrap();
        }
    }
    ctrl.create_backup().unwrap();
    assert!(custom_export.is_file());
    let managed_count = fs::read_dir(&backup_dir)
        .unwrap()
        .flatten()
        .filter(|e| {
            let name = e.file_name().to_string_lossy().to_string();
            name.starts_with("finance-tracker-20") && name.ends_with("Z.sqlite3")
        })
        .count();
    assert!(managed_count <= MANAGED_BACKUP_RETENTION);

    // Settings compatibility
    let cfg_path = dir.path().join("settings.json");
    fs::write(&cfg_path, r#"{"book_currency":"usd","reconciliation_review_mode":"ASSISTED_REVIEW","legacy_key":123}"#).unwrap();
    let s = SettingsStore::new(&cfg_path).load();
    assert_eq!(s.book_currency, "USD");
    assert_eq!(s.reconciliation_review_mode, "ASSISTED_REVIEW");
    fs::write(&cfg_path, "not json").unwrap();
    assert_eq!(SettingsStore::new(&cfg_path).load(), Settings::default());
}

#[test]
fn test_loan_bullet_and_french_overpayment_and_recast_parity() {
    let (_dir, db, book_id) = open_fresh_db();
    let bank = AccountService::create_account(
        &db,
        CreateAccountInput {
            book_id,
            account_type: "ASSET",
            name: "Bank",
            parent_id: None,
            currency_code: Some("EUR"),
            tracking_start_date: Some("2025-12-31"),
            tracking_start_time: None,
            placeholder: false,
        },
    )
    .unwrap();
    let liab_bullet = AccountService::create_account(
        &db,
        CreateAccountInput {
            book_id,
            account_type: "LIABILITY",
            name: "Bullet Loan",
            parent_id: None,
            currency_code: Some("EUR"),
            tracking_start_date: Some("2025-12-31"),
            tracking_start_time: None,
            placeholder: false,
        },
    )
    .unwrap();
    let liab_french = AccountService::create_account(
        &db,
        CreateAccountInput {
            book_id,
            account_type: "LIABILITY",
            name: "French Loan",
            parent_id: None,
            currency_code: Some("EUR"),
            tracking_start_date: Some("2025-12-31"),
            tracking_start_time: None,
            placeholder: false,
        },
    )
    .unwrap();
    let interest =
        CategoryService::create_category(&db, book_id, "EXPENSE", "Interessi", None, false)
            .unwrap();

    // 3-month BULLET loan: first 2 installments interest-only (principal=0), last repays all principal
    let bullet = LoanService::create_loan(
        &db,
        CreateLoanInput {
            book_id,
            name: "Bullet 3M",
            liability_account_id: liab_bullet.id,
            payment_account_id: bank.id,
            interest_expense_account_id: interest.id,
            annual_rate_bps: 1200, // 1% monthly
            term_months: 3,
            first_due_date: "2026-02-01",
            mode: "NEW_DISBURSEMENT",
            principal_minor: Some(100_000),
            funding_account_id: Some(bank.id),
            start_date: Some("2026-01-01"),
            rate_type: "FIXED",
            amortization_type: "BULLET",
            recast_strategy: "REDUCE_PAYMENT",
        },
    )
    .unwrap();
    let p1 = LoanService::post_next_payment(&db, book_id, bullet.id).unwrap();
    assert_eq!(p1.principal_minor, 0);
    assert_eq!(p1.interest_minor, 1_000);
    let p2 = LoanService::post_next_payment(&db, book_id, bullet.id).unwrap();
    assert_eq!(p2.principal_minor, 0);
    let p3 = LoanService::post_next_payment(&db, book_id, bullet.id).unwrap();
    assert_eq!(p3.principal_minor, 100_000);
    assert_eq!(p3.interest_minor, 1_000);
    let st = LoanService::status(&db, book_id, bullet.id).unwrap();
    assert_eq!(st.outstanding_principal_minor, 0);
    assert!(st.closed);

    // FRENCH loan with KEEP_PAYMENT recast and overpayment
    let french = LoanService::create_loan(
        &db,
        CreateLoanInput {
            book_id,
            name: "French Keep",
            liability_account_id: liab_french.id,
            payment_account_id: bank.id,
            interest_expense_account_id: interest.id,
            annual_rate_bps: 600,
            term_months: 12,
            first_due_date: "2026-02-01",
            mode: "NEW_DISBURSEMENT",
            principal_minor: Some(120_000),
            funding_account_id: Some(bank.id),
            start_date: Some("2026-01-01"),
            rate_type: "FIXED",
            amortization_type: "FRENCH",
            recast_strategy: "REDUCE_TERM",
        },
    )
    .unwrap();
    let fp1 = LoanService::post_custom_payment(&db, book_id, french.id, 50_000, None).unwrap();
    assert!(fp1.principal_minor > 49_000);
    let plan = LoanService::amortization_plan(&db, book_id, french.id).unwrap();
    // REDUCE_TERM shrinks remaining term instead of keeping 11 installments
    assert!(plan.rows.len() < 11);
}

#[test]
fn test_budget_fail_closed_and_correction_boundary() {
    let (_dir, db, book_id) = open_fresh_db();
    let bank_eur = AccountService::create_account(
        &db,
        CreateAccountInput {
            book_id,
            account_type: "ASSET",
            name: "Bank EUR",
            parent_id: None,
            currency_code: Some("EUR"),
            tracking_start_date: Some("2026-02-01"),
            tracking_start_time: None,
            placeholder: false,
        },
    )
    .unwrap();
    let bank_usd = AccountService::create_account(
        &db,
        CreateAccountInput {
            book_id,
            account_type: "ASSET",
            name: "Bank USD",
            parent_id: None,
            currency_code: Some("USD"),
            tracking_start_date: Some("2026-02-01"),
            tracking_start_time: None,
            placeholder: false,
        },
    )
    .unwrap();
    let food =
        CategoryService::create_category(&db, book_id, "EXPENSE", "Food", None, false).unwrap();

    // Expense in USD with no FX rate -> budget evaluation must report missing_fx & fail closed
    let tx_eur = LedgerService::create_transaction(
        &db,
        &TransactionDraft {
            book_id,
            kind: "EXPENSE".to_string(),
            transaction_date: "2026-02-10".to_string(),
            transaction_time: None,
            currency_code: "EUR".to_string(),
            description: "Lunch EUR".to_string(),
            notes: String::new(),
            original_amount_minor: None,
            original_currency_code: None,
            reverses_transaction_id: None,
            created_by_user_id: None,
            entries: vec![
                EntryDraft {
                    account_id: bank_eur.id,
                    quantity_minor: Some(-5_000),
                    value_minor: -5_000,
                    memo: String::new(),
                },
                EntryDraft {
                    account_id: food.id,
                    quantity_minor: None,
                    value_minor: 5_000,
                    memo: String::new(),
                },
            ],
        },
    )
    .unwrap();
    LedgerService::create_transaction(
        &db,
        &TransactionDraft {
            book_id,
            kind: "EXPENSE".to_string(),
            transaction_date: "2026-02-11".to_string(),
            transaction_time: None,
            currency_code: "USD".to_string(),
            description: "Lunch USD".to_string(),
            notes: String::new(),
            original_amount_minor: None,
            original_currency_code: None,
            reverses_transaction_id: None,
            created_by_user_id: None,
            entries: vec![
                EntryDraft {
                    account_id: bank_usd.id,
                    quantity_minor: Some(-2_000),
                    value_minor: -2_000,
                    memo: String::new(),
                },
                EntryDraft {
                    account_id: food.id,
                    quantity_minor: None,
                    value_minor: 2_000,
                    memo: String::new(),
                },
            ],
        },
    )
    .unwrap();

    BudgetService::set_budget(&db, book_id, food.id, "2026-02", 10_000).unwrap();
    let eval = BudgetService::period_status(&db, book_id, "2026-02").unwrap();
    assert!(!eval.complete);
    assert!(!eval.missing_fx.is_empty());

    // Reversal before tracking_start_date must be rejected
    assert!(LedgerService::create_reversal(&db, book_id, tx_eur.id, "2026-01-15", None).is_err());
    // Reversal on valid custom date succeeds, and reversing a reversal is rejected
    let rev = LedgerService::create_reversal(&db, book_id, tx_eur.id, "2026-02-15", None).unwrap();
    assert!(LedgerService::create_reversal(&db, book_id, rev.id, "2026-02-16", None).is_err());
}

#[test]
fn test_database_freshness_token_tracks_local_and_external_writes() {
    let (dir, db, book_id) = open_fresh_db();
    let db_path = dir.path().join("finance.db");

    let t0 = db.freshness_token().unwrap();
    // Read-only queries keep the token stable.
    let _ = AccountService::list_accounts(&db, book_id, true).unwrap();
    assert_eq!(db.freshness_token().unwrap(), t0);

    // Local write advances `total_changes`.
    FxService::set_rate(&db, book_id, "USD", "2026-01-10", "0.91").unwrap();
    let t1 = db.freshness_token().unwrap();
    assert_ne!(t1, t0);

    // Write from an independent connection (like a background worker) advances `data_version`.
    let mut worker_db = Database::new(&db_path);
    worker_db.open().unwrap();
    FxService::set_rate(&worker_db, book_id, "USD", "2026-01-11", "0.92").unwrap();
    worker_db.close();

    let t2 = db.freshness_token().unwrap();
    assert_ne!(t2, t1);
}
