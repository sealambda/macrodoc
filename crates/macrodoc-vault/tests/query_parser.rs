// SPDX-License-Identifier: MPL-2.0

use macrodoc_vault::DocumentOrigin;
use macrodoc_vault::query_parser::{ParsedQuery, parse_natural_query, utc_today_iso};

const REF_WED: &str = "2026-12-16";

#[test]
fn parses_multilingual_last_weekday_and_relative_dates() {
    let cases = [
        ("dinner last friday", "dinner", "2026-12-11", "2026-12-11"),
        ("cena el viernes pasado", "cena", "2026-12-11", "2026-12-11"),
        (
            "abendessen letzten freitag",
            "abendessen",
            "2026-12-11",
            "2026-12-11",
        ),
        (
            "dîner vendredi dernier",
            "dîner",
            "2026-12-11",
            "2026-12-11",
        ),
        ("last wednesday", "", "2026-12-09", "2026-12-09"),
        ("el lunes pasado", "", "2026-12-14", "2026-12-14"),
        ("today", "", "2026-12-16", "2026-12-16"),
        ("hoy", "", "2026-12-16", "2026-12-16"),
        ("heute", "", "2026-12-16", "2026-12-16"),
        ("aujourd'hui", "", "2026-12-16", "2026-12-16"),
        ("yesterday", "", "2026-12-15", "2026-12-15"),
        ("ayer", "", "2026-12-15", "2026-12-15"),
        ("gestern", "", "2026-12-15", "2026-12-15"),
        ("hier", "", "2026-12-15", "2026-12-15"),
        ("this week", "", "2026-12-14", "2026-12-20"),
        ("esta semana", "", "2026-12-14", "2026-12-20"),
        ("diese woche", "", "2026-12-14", "2026-12-20"),
        ("cette semaine", "", "2026-12-14", "2026-12-20"),
        ("last week", "", "2026-12-07", "2026-12-13"),
        ("la semana pasada", "", "2026-12-07", "2026-12-13"),
        ("letzte woche", "", "2026-12-07", "2026-12-13"),
        ("la semaine dernière", "", "2026-12-07", "2026-12-13"),
        ("this month", "", "2026-12-01", "2026-12-31"),
        ("este mes", "", "2026-12-01", "2026-12-31"),
        ("diesen monat", "", "2026-12-01", "2026-12-31"),
        ("ce mois", "", "2026-12-01", "2026-12-31"),
        ("last month", "", "2026-11-01", "2026-11-30"),
        ("el mes pasado", "", "2026-11-01", "2026-11-30"),
        ("rewe letzten monat", "rewe", "2026-11-01", "2026-11-30"),
        ("le mois dernier", "", "2026-11-01", "2026-11-30"),
        ("this year", "", "2026-01-01", "2026-12-31"),
        ("last year", "", "2025-01-01", "2025-12-31"),
        ("el año pasado", "", "2025-01-01", "2025-12-31"),
        ("letztes jahr", "", "2025-01-01", "2025-12-31"),
        ("l'année dernière", "", "2025-01-01", "2025-12-31"),
    ];

    for (raw, expected_res, expected_from, expected_to) in cases {
        let p = parse_natural_query(raw, REF_WED);
        assert_eq!(p.residual_query, expected_res, "residual for '{raw}'");
        assert_eq!(
            p.date_from.as_deref(),
            Some(expected_from),
            "date_from for '{raw}'"
        );
        assert_eq!(
            p.date_to.as_deref(),
            Some(expected_to),
            "date_to for '{raw}'"
        );
    }
}

#[test]
fn parses_iso_months_years_and_rollovers() {
    let p_ym = parse_natural_query("boulangerie 2026-11", REF_WED);
    assert_eq!(p_ym.residual_query, "boulangerie");
    assert_eq!(p_ym.date_from.as_deref(), Some("2026-11-01"));
    assert_eq!(p_ym.date_to.as_deref(), Some("2026-11-30"));

    let p_leap = parse_natural_query("2024-02", REF_WED);
    assert_eq!(p_leap.date_from.as_deref(), Some("2024-02-01"));
    assert_eq!(p_leap.date_to.as_deref(), Some("2024-02-29"));

    let p_exact = parse_natural_query("migros 2026-12-03", REF_WED);
    assert_eq!(p_exact.residual_query, "migros");
    assert_eq!(p_exact.date_from.as_deref(), Some("2026-12-03"));
    assert_eq!(p_exact.date_to.as_deref(), Some("2026-12-03"));

    let month_cases = [
        ("january 2026", "", "2026-01-01", "2026-01-31"),
        ("diciembre", "", "2026-12-01", "2026-12-31"),
        ("dezember 2025", "", "2025-12-01", "2025-12-31"),
        ("novembre 2026", "", "2026-11-01", "2026-11-30"),
        (
            "travel tickets in november",
            "travel tickets",
            "2026-11-01",
            "2026-11-30",
        ),
        ("receipts from 2025", "receipts", "2025-01-01", "2025-12-31"),
    ];
    for (raw, res, df, dt) in month_cases {
        let p = parse_natural_query(raw, REF_WED);
        assert_eq!(p.residual_query, res, "residual for '{raw}'");
        assert_eq!(p.date_from.as_deref(), Some(df), "from for '{raw}'");
        assert_eq!(p.date_to.as_deref(), Some(dt), "to for '{raw}'");
    }

    // Year rollover on Jan 1 and bare future month resolving to prior year.
    let jan1_yday = parse_natural_query("yesterday", "2026-01-01");
    assert_eq!(jan1_yday.date_from.as_deref(), Some("2025-12-31"));
    assert_eq!(jan1_yday.date_to.as_deref(), Some("2025-12-31"));

    let jan1_lm = parse_natural_query("last month", "2026-01-01");
    assert_eq!(jan1_lm.date_from.as_deref(), Some("2025-12-01"));
    assert_eq!(jan1_lm.date_to.as_deref(), Some("2025-12-31"));

    let feb_dec = parse_natural_query("diciembre", "2026-02-10");
    assert_eq!(feb_dec.date_from.as_deref(), Some("2025-12-01"));
    assert_eq!(feb_dec.date_to.as_deref(), Some("2025-12-31"));

    // Reference numbers must not be swallowed as years.
    let ref_num = parse_natural_query("invoice ref 2025", REF_WED);
    assert_eq!(ref_num.date_from, None);
    assert_eq!(ref_num.residual_query, "invoice ref 2025");

    // Invalid non-leap calendar date is ignored safely without panicking.
    let bad_leap = parse_natural_query("2026-02-29", REF_WED);
    assert_eq!(bad_leap.date_from, None);
    assert_eq!(bad_leap.residual_query, "2026-02-29");

    // UTC today ISO format sanity check.
    let today = utc_today_iso();
    assert_eq!(today.len(), 10);
    assert_eq!(&today[4..5], "-");
    assert_eq!(&today[7..8], "-");
}

struct AmountCase<'a> {
    raw: &'a str,
    residual: &'a str,
    min_minor: Option<i64>,
    max_minor: Option<i64>,
    currency: Option<&'a str>,
}

const fn amt<'a>(
    raw: &'a str,
    residual: &'a str,
    min_minor: Option<i64>,
    max_minor: Option<i64>,
    currency: Option<&'a str>,
) -> AmountCase<'a> {
    AmountCase {
        raw,
        residual,
        min_minor,
        max_minor,
        currency,
    }
}

#[test]
fn parses_currency_amounts_operators_and_ranges() {
    let cases = [
        amt("> 50€", "", Some(5001), None, Some("EUR")),
        amt(">50€", "", Some(5001), None, Some("EUR")),
        amt(">= €50", "", Some(5000), None, Some("EUR")),
        amt(">=€50", "", Some(5000), None, Some("EUR")),
        amt("≥ 50€", "", Some(5000), None, Some("EUR")),
        amt("< $20.50", "", None, Some(2049), Some("USD")),
        amt("<$20.50", "", None, Some(2049), Some("USD")),
        amt("<= 100 EUR", "", None, Some(10000), Some("EUR")),
        amt("> 20€ < 80€", "", Some(2001), Some(7999), Some("EUR")),
        amt("50€", "", Some(5000), Some(5000), Some("EUR")),
        amt("12.50 CHF", "", Some(1250), Some(1250), Some("CHF")),
        amt("50,50€", "", Some(5050), Some(5050), Some("EUR")),
        amt("1.250,00€", "", Some(125_000), Some(125_000), Some("EUR")),
        amt("over 100 EUR", "", Some(10001), None, Some("EUR")),
        amt("más de 40€", "", Some(4001), None, Some("EUR")),
        amt("über 30€", "", Some(3001), None, Some("EUR")),
        amt("plus de 60 euros", "", Some(6001), None, Some("EUR")),
        amt("under £25", "", None, Some(2499), Some("GBP")),
        amt("menos de 15€", "", None, Some(1499), Some("EUR")),
        amt("unter 50 CHF", "", None, Some(4999), Some("CHF")),
        amt("moins de 30€", "", None, Some(2999), Some("EUR")),
        amt("50-100€", "", Some(5000), Some(10000), Some("EUR")),
        amt("50..100 EUR", "", Some(5000), Some(10000), Some("EUR")),
        amt("€50-100", "", Some(5000), Some(10000), Some("EUR")),
        amt("$20-$50", "", Some(2000), Some(5000), Some("USD")),
        amt("CHF 10-30", "", Some(1000), Some(3000), Some("CHF")),
        amt("50-100 CHF", "", Some(5000), Some(10000), Some("CHF")),
        amt("order 42", "order 42", None, None, None),
    ];

    for c in &cases {
        let p = parse_natural_query(c.raw, REF_WED);
        assert_eq!(p.residual_query, c.residual, "residual for '{}'", c.raw);
        assert_eq!(p.min_amount_minor, c.min_minor, "min for '{}'", c.raw);
        assert_eq!(p.max_amount_minor, c.max_minor, "max for '{}'", c.raw);
        assert_eq!(
            p.currency.as_deref(),
            c.currency,
            "currency for '{}'",
            c.raw
        );
    }
}

#[test]
fn parses_facets_and_respects_explicit_filter_precedence() {
    let p = parse_natural_query(
        "tag:tax needs:review has:barcode origin:scan bakery",
        REF_WED,
    );
    assert_eq!(
        p,
        ParsedQuery {
            residual_query: "bakery".to_owned(),
            needs_review_only: true,
            has_barcode_only: true,
            tag: Some("tax".to_owned()),
            origin: Some(DocumentOrigin::Scan),
            ..Default::default()
        }
    );

    let quoted = parse_natural_query(
        "tag:\"home office\" is:review has:qr origin:pdf black jeans",
        REF_WED,
    );
    assert_eq!(quoted.tag.as_deref(), Some("home office"));
    assert!(quoted.needs_review_only);
    assert!(quoted.has_barcode_only);
    assert_eq!(quoted.origin, Some(DocumentOrigin::ImportPdf));
    assert_eq!(quoted.residual_query, "black jeans");
}
