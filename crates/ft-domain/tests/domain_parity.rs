use std::str::FromStr;

use chrono::NaiveDate;
use ft_domain::{
    AccountType, AmortizationPolicy, AmortizationType, CashFlowDirection, CurrencySpec,
    FinanceError, MAX_PERSISTED_MINOR, PostingKind, PostingPolicy, RateType, RecastStrategy,
    TrackingBoundaryPolicy, TrackingBoundaryStatus, decimal_to_minor, format_money,
    format_percent_bps, minor_to_decimal, normalize_decimal_text, parse_annual_rate_bps,
    parse_money, parse_money_magnitude, require_persistable_minor, shift_months,
};
use rust_decimal::Decimal;

fn eur() -> CurrencySpec {
    CurrencySpec::new("EUR", 2).unwrap()
}

fn jpy() -> CurrencySpec {
    CurrencySpec::new("JPY", 0).unwrap()
}

fn kwd() -> CurrencySpec {
    CurrencySpec::new("KWD", 3).unwrap()
}

#[test]
fn test_parse_eur_valid() {
    let cases = [
        ("12", 1200),
        ("12,3", 1230),
        ("12.30", 1230),
        ("12,30", 1230),
        ("1.500.000", 150_000_000),
        ("1,500,000", 150_000_000),
        ("1.500,00", 150_000),
        ("0,500", 50),
        ("1234,500", 123_450),
        ("1234,5000", 123_450),
        ("1 500", 150_000),
        ("12 345 678,90", 1_234_567_890),
        ("1.234,56", 123_456),
        ("1,234.56", 123_456),
        ("-42,73", -4_273),
        ("+42.73", 4_273),
    ];
    for (raw, expected) in cases {
        assert_eq!(parse_money(raw, &eur()).unwrap(), expected, "raw={raw}");
    }
}

#[test]
fn test_rejects_ambiguous_or_overprecise_eur() {
    let bad = [
        "12,345",
        "12.345",
        "12,3,0",
        "1,,234,56",
        "abc12,30",
        "",
        ",12",
        "12,,30",
        "12...30",
        "1.500",
        "1,500",
        "10.000",
        "-1.500",
        "1.50.0",
        "0.500.000",
        "12,3000",
        "1.500 000",
        "2.500000",
        "1 50",
        "12 3,45",
    ];
    for raw in bad {
        let err = parse_money(raw, &eur()).unwrap_err();
        assert!(
            matches!(
                err,
                FinanceError::MoneyParse(_) | FinanceError::CurrencyPrecision(_)
            ),
            "unexpected error for {raw:?}: {err:?}"
        );
    }
}

#[test]
fn test_currency_specific_precision() {
    assert_eq!(parse_money("1234", &jpy()).unwrap(), 1234);
    assert_eq!(parse_money("1234,0", &jpy()).unwrap(), 1234);
    assert!(matches!(
        parse_money("1234,5", &jpy()),
        Err(FinanceError::CurrencyPrecision(_))
    ));
    assert_eq!(parse_money("12,345", &kwd()).unwrap(), 12345);
    assert_eq!(parse_money("1.000.000", &jpy()).unwrap(), 1_000_000);
    let err = parse_money("1.000", &jpy()).unwrap_err();
    assert!(matches!(err, FinanceError::MoneyParse(_)));
    assert!(err.to_string().contains("ambiguo"));
}

#[test]
fn test_ambiguous_amount_messages() {
    let cases = [
        (
            "1.500",
            eur(),
            "per le migliaia scrivi 1500 (o 1.500,00), per i decimali scrivi 1,50",
        ),
        (
            "+1,500",
            eur(),
            "per le migliaia scrivi +1500 (o +1.500,00), per i decimali scrivi +1,50",
        ),
        (
            "-2.000",
            jpy(),
            "per le migliaia scrivi -2000, per i decimali scrivi -2",
        ),
    ];
    for (raw, ccy, expected) in cases {
        let err = parse_money(raw, &ccy).unwrap_err();
        assert!(err.to_string().contains(expected), "raw={raw} got={err}");
    }

    let err = parse_money("1.234", &eur()).unwrap_err();
    assert!(
        err.to_string()
            .contains("per le migliaia scrivi 1234 (o 1.234,00)")
    );
    assert!(!err.to_string().contains("decimali"));
}

#[test]
fn test_decimal_conversion_and_fx_normalization() {
    assert_eq!(
        decimal_to_minor(Decimal::from_str("12.345").unwrap(), &eur()).unwrap(),
        1235
    );
    assert_eq!(
        decimal_to_minor(Decimal::from_str("-12.345").unwrap(), &eur()).unwrap(),
        -1235
    );
    assert_eq!(
        minor_to_decimal(1235, &eur()),
        Decimal::from_str("12.35").unwrap()
    );
    assert_eq!(normalize_decimal_text("1.085", false).unwrap(), "1.085");
    assert!(normalize_decimal_text("1.450.000", false).is_err());
    assert_eq!(
        normalize_decimal_text("1.450.000", true).unwrap(),
        "1450000"
    );
}

#[test]
fn test_money_magnitude_invariants() {
    for raw in ["-45", "+45", " -45,00 ", " +45.00 "] {
        let err = parse_money_magnitude(raw, &eur()).unwrap_err();
        assert!(err.to_string().contains("must not include a sign"));
    }
    for raw in ["0", "0,00", "0.00"] {
        let err = parse_money_magnitude(raw, &eur()).unwrap_err();
        assert!(err.to_string().contains("greater than zero"));
    }
    assert_eq!(parse_money_magnitude("45,00", &eur()).unwrap(), 4_500);
    assert_eq!(parse_money("-45,00", &eur()).unwrap(), -4_500);
    assert_eq!(parse_money("+45,00", &eur()).unwrap(), 4_500);

    let big = 9_007_199_254_740_993i64;
    assert_eq!(
        parse_money_magnitude("90071992547409,93", &eur()).unwrap(),
        big
    );
    assert_eq!(
        parse_money_magnitude("92233720368547758,07", &eur()).unwrap(),
        MAX_PERSISTED_MINOR
    );
    let err = parse_money_magnitude("92233720368547758,08", &eur()).unwrap_err();
    assert!(matches!(err, FinanceError::MoneyRange(_)));
    assert!(err.to_string().contains("Importo troppo grande per EUR"));
    assert!(require_persistable_minor(i128::from(i64::MIN), None).is_err());
}

#[test]
fn test_formatting_exact() {
    assert_eq!(format_money(Some(123_456), "EUR", 2), "1.234,56 EUR");
    assert_eq!(format_money(Some(-5), "EUR", 2), "−0,05 EUR");
    assert_eq!(format_money(Some(0), "EUR", 2), "0,00 EUR");
    assert_eq!(format_money(Some(1_500), "JPY", 0), "1.500 JPY");
    assert_eq!(format_money(Some(1_234), "KWD", 3), "1,234 KWD");
    assert_eq!(
        format_money(Some(9_007_199_254_740_993), "EUR", 2),
        "90.071.992.547.409,93 EUR"
    );
    assert_eq!(
        format_money(Some(-9_223_372_036_854_775_807), "EUR", 2),
        "−92.233.720.368.547.758,07 EUR"
    );
    assert_eq!(format_money(None, "EUR", 2), "FX mancante");

    assert_eq!(format_percent_bps(Some(525)), "5,25%");
    assert_eq!(format_percent_bps(Some(-1)), "−0,01%");
    assert_eq!(format_percent_bps(Some(10_000)), "100,00%");
    assert_eq!(format_percent_bps(None), "—");
}

#[test]
fn test_parse_annual_rate_bps() {
    assert_eq!(parse_annual_rate_bps("0").unwrap(), 0);
    assert_eq!(parse_annual_rate_bps("5,25").unwrap(), 525);
    assert_eq!(parse_annual_rate_bps("5.25").unwrap(), 525);
    assert_eq!(parse_annual_rate_bps(" 12,00 ").unwrap(), 1200);
    for bad in ["+5", "-5", "5,251", "5,2.5", "nan", "inf", "1000.01", ""] {
        assert!(parse_annual_rate_bps(bad).is_err(), "bad={bad}");
    }
}

#[test]
fn test_shift_months_parity() {
    let d = |y, m, d| NaiveDate::from_ymd_opt(y, m, d).unwrap();
    assert_eq!(shift_months(d(2026, 1, 31), 1, 31), d(2026, 2, 28));
    assert_eq!(shift_months(d(2026, 2, 28), 1, 31), d(2026, 3, 31));
    assert_eq!(shift_months(d(2024, 1, 31), 1, 31), d(2024, 2, 29));
    assert_eq!(shift_months(d(2026, 11, 15), 3, 15), d(2027, 2, 15));
    assert_eq!(shift_months(d(2026, 1, 31), 0, 31), d(2026, 1, 31));
    assert_eq!(shift_months(d(2026, 3, 31), -1, 31), d(2026, 2, 28));
}

#[test]
fn test_tracking_boundary_policy() {
    assert_eq!(
        TrackingBoundaryPolicy::classify("2026-01-10", None, "2026-01-09", None, false)
            .unwrap()
            .status,
        TrackingBoundaryStatus::BeforeBoundary
    );
    assert_eq!(
        TrackingBoundaryPolicy::classify("2026-01-10", None, "2026-01-11", None, false)
            .unwrap()
            .status,
        TrackingBoundaryStatus::Valid
    );
    assert_eq!(
        TrackingBoundaryPolicy::classify("2026-01-10", None, "2026-01-10", None, false)
            .unwrap()
            .status,
        TrackingBoundaryStatus::Ambiguous
    );
    assert_eq!(
        TrackingBoundaryPolicy::classify("2026-01-10", None, "2026-01-10", None, true)
            .unwrap()
            .status,
        TrackingBoundaryStatus::Valid
    );
    assert_eq!(
        TrackingBoundaryPolicy::classify(
            "2026-01-10",
            Some("09:00:00"),
            "2026-01-10",
            Some("08:59:59"),
            false
        )
        .unwrap()
        .status,
        TrackingBoundaryStatus::BeforeBoundary
    );
    assert_eq!(
        TrackingBoundaryPolicy::classify(
            "2026-01-10",
            Some("09:00:00"),
            "2026-01-10",
            Some("09:00:00"),
            false
        )
        .unwrap()
        .status,
        TrackingBoundaryStatus::Valid
    );
}

#[test]
fn test_posting_policy() {
    assert_eq!(
        PostingPolicy::book_cash_flow_direction(PostingKind::Expense),
        CashFlowDirection::Outflow
    );
    assert_eq!(
        PostingPolicy::book_cash_flow_direction(PostingKind::Income),
        CashFlowDirection::Inflow
    );
    assert_eq!(
        PostingPolicy::book_cash_flow_direction(PostingKind::Refund),
        CashFlowDirection::Inflow
    );
    assert_eq!(
        PostingPolicy::book_cash_flow_direction(PostingKind::Transfer),
        CashFlowDirection::Transfer
    );
    assert_eq!(
        PostingPolicy::allowed_kinds_for_amount(-100),
        &[PostingKind::Expense, PostingKind::Transfer]
    );
    assert_eq!(
        PostingPolicy::allowed_kinds_for_amount(100),
        &[
            PostingKind::Income,
            PostingKind::Refund,
            PostingKind::Transfer
        ]
    );
    assert_eq!(PostingPolicy::allowed_kinds_for_amount(0), &[]);
    assert!(PostingPolicy::counter_is_eligible(
        PostingKind::Transfer,
        1,
        "EUR",
        2,
        AccountType::Asset,
        Some("EUR"),
        false,
        false
    ));
    assert!(!PostingPolicy::counter_is_eligible(
        PostingKind::Transfer,
        1,
        "EUR",
        2,
        AccountType::Asset,
        Some("USD"),
        false,
        false
    ));
    assert!(!PostingPolicy::counter_is_eligible(
        PostingKind::Transfer,
        1,
        "EUR",
        1,
        AccountType::Asset,
        Some("EUR"),
        false,
        false
    ));
}

#[test]
fn test_loan_amortization_policy_parity() {
    // 250,000 EUR at 4.25% for 240 months: exact French payment matches Python prec=50
    let pmt = AmortizationPolicy::french_payment_minor(25_000_000, 425, 240).unwrap();
    assert_eq!(pmt, 154_809);

    // 120,000 minor at 6.00% for 12 months
    let pmt12 = AmortizationPolicy::french_payment_minor(120_000, 600, 12).unwrap();
    assert_eq!(pmt12, 10_328);

    // Full schedule sum equals principal for FRENCH, ITALIAN, BULLET
    for amort in [
        AmortizationType::French,
        AmortizationType::Italian,
        AmortizationType::Bullet,
    ] {
        let mut bal = 120_000i64;
        let fixed = if amort == AmortizationType::French {
            Some(pmt12)
        } else {
            None
        };
        let mut sum_p = 0i64;
        for k in 1..=12u32 {
            let terms = AmortizationPolicy::installment(
                amort,
                bal,
                600,
                13 - k,
                120_000,
                12,
                k,
                RecastStrategy::ReducePayment,
                fixed,
            )
            .unwrap();
            assert_eq!(
                terms.payment_minor,
                terms.principal_minor + terms.interest_minor
            );
            sum_p += terms.principal_minor;
            bal -= terms.principal_minor;
        }
        assert_eq!(bal, 0);
        assert_eq!(sum_p, 120_000);
    }

    // Compatibility matrix
    assert!(
        AmortizationPolicy::validate_contract_policy(
            RateType::Variable,
            AmortizationType::French,
            RecastStrategy::ReduceTerm
        )
        .is_err()
    );
    assert!(
        AmortizationPolicy::validate_contract_policy(
            RateType::Variable,
            AmortizationType::Italian,
            RecastStrategy::ReduceTerm
        )
        .is_ok()
    );
}
