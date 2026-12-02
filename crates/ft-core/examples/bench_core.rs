//! Release benchmark matching `m0_baseline.py` on the exact same 20k-tx SQLite fixture.

use std::hint::black_box;
use std::path::PathBuf;
use std::time::Instant;

use ft_core::book::BookService;
use ft_core::database::Database;
use ft_core::forecast::ForecastService;
use ft_core::reporting::ReportingService;
use ft_domain::loan_policy::{AmortizationPolicy, AmortizationType, RecastStrategy};
use ft_domain::money::{CurrencySpec, parse_money_magnitude};

fn main() {
    let db_path = std::env::args()
        .nth(1)
        .map(PathBuf::from)
        .expect("usage: bench_core <path-to-bench_20k.db>");

    let mut db = Database::new(&db_path);
    db.open().expect("open bench db");
    let book = BookService::current_book(&db)
        .expect("read book")
        .expect("book exists");
    let book_id = book.id;

    // Warmup
    let dash = ReportingService::dashboard(&db, book_id, "2025-01-01", "2025-12-31", "2025-12-31")
        .expect("warmup dashboard");

    let iters: u32 = 5;

    let t0 = Instant::now();
    for _ in 0..iters {
        black_box(
            ReportingService::dashboard(&db, book_id, "2025-01-01", "2025-12-31", "2025-12-31")
                .expect("dashboard"),
        );
    }
    let dashboard_ms = t0.elapsed().as_secs_f64() * 1000.0 / f64::from(iters);

    let t0 = Instant::now();
    for _ in 0..iters {
        black_box(
            ReportingService::overview(&db, book_id, "2025-01-01", "2025-12-31", "2025-12-31")
                .expect("overview"),
        );
    }
    let overview_ms = t0.elapsed().as_secs_f64() * 1000.0 / f64::from(iters);

    let t0 = Instant::now();
    for _ in 0..iters {
        black_box(
            ReportingService::cash_flow(&db, book_id, "2025-01-01", "2025-12-31", "MONTH")
                .expect("cashflow"),
        );
    }
    let cashflow_ms = t0.elapsed().as_secs_f64() * 1000.0 / f64::from(iters);

    let mut fc_net = None;
    let t0 = Instant::now();
    for _ in 0..iters {
        let fc = ForecastService::cash_flow_forecast(
            &db,
            book_id,
            "2026-01-01",
            "2026-12-31",
            "MONTH",
            true,
        )
        .expect("forecast");
        fc_net = fc.total_net_minor;
        black_box(fc);
    }
    let forecast_ms = t0.elapsed().as_secs_f64() * 1000.0 / f64::from(iters);

    let eur = CurrencySpec::new("EUR", 2).expect("eur");
    let t0 = Instant::now();
    for _ in 0..10_000 {
        black_box(parse_money_magnitude(black_box("1.234,56"), &eur).expect("parse"));
    }
    let parse_10k_ms = t0.elapsed().as_secs_f64() * 1000.0;

    let t0 = Instant::now();
    for _ in 0..200 {
        let mut bal = black_box(25_000_000i64);
        let fixed = AmortizationPolicy::french_payment_minor(bal, 425, 240).expect("french");
        for k in 1..=240 {
            let terms = AmortizationPolicy::installment(
                AmortizationType::French,
                bal,
                425,
                241 - k,
                25_000_000,
                240,
                k,
                RecastStrategy::ReducePayment,
                Some(fixed),
            )
            .expect("installment");
            bal -= terms.principal_minor;
        }
        black_box(bal);
    }
    let loan_200_ms = t0.elapsed().as_secs_f64() * 1000.0;

    // Verify exact golden equality against Python M0 baseline
    assert_eq!(dash.overview.net_worth_minor, Some(175_737_500));
    assert_eq!(dash.overview.income_minor, Some(121_500_000));
    assert_eq!(dash.overview.expense_minor, Some(36_538_818));
    assert_eq!(dash.overview.saving_minor, Some(84_961_182));
    assert_eq!(fc_net, Some(1_980_000));

    let json = serde_json::json!({
        "dashboard_20k_ms": (dashboard_ms * 100.0).round() / 100.0,
        "overview_20k_ms": (overview_ms * 100.0).round() / 100.0,
        "cashflow_20k_ms": (cashflow_ms * 100.0).round() / 100.0,
        "forecast_365d_ms": (forecast_ms * 100.0).round() / 100.0,
        "parse_money_10k_ms": (parse_10k_ms * 100.0).round() / 100.0,
        "loan_french_240m_x200_ms": (loan_200_ms * 100.0).round() / 100.0,
        "golden_check": {
            "netWorthMinor": dash.overview.net_worth_minor,
            "incomeMinor": dash.overview.income_minor,
            "expenseMinor": dash.overview.expense_minor,
            "savingMinor": dash.overview.saving_minor,
            "forecastNetMinor": fc_net,
        }
    });
    println!("{}", serde_json::to_string_pretty(&json).expect("json"));
}
