// SPDX-License-Identifier: MPL-2.0

use macrodoc_imaging::ExtractionStatus;
use macrodoc_vault::curation::{DocumentQueryFilter, query_documents};
use macrodoc_vault::query_parser::{
    ParsedQuery, merge_query_filter, parse_natural_query, utc_today_iso,
};
use macrodoc_vault::{
    ArtifactKind, CasStore, DocumentOrigin, NewBarcodeRecord, NewDocumentRecord, NewExtractedField,
    NewPageRecord, StorageError, insert_document_aligned, open_vault_db, rusqlite,
};

const REF_WED: &str = "2026-12-16";

struct SeedReceipt<'a> {
    doc_id: &'a str,
    title: &'a str,
    doc_date: &'a str,
    ocr_text: &'a str,
    amount_minor: i64,
    currency: &'a str,
    origin: DocumentOrigin,
    tags: &'a [&'a str],
    needs_review: bool,
    has_barcode: bool,
}

fn seed_receipt(
    conn: &mut rusqlite::Connection,
    cas: &CasStore,
    k_cas: &[u8; 32],
    spec: &SeedReceipt<'_>,
) -> Result<(), StorageError> {
    let pdf = cas.commit_bytes(
        conn,
        k_cas,
        ArtifactKind::ArchivalPdf,
        spec.doc_id.as_bytes(),
        100,
    )?;
    let ocr = cas.commit_bytes(
        conn,
        k_cas,
        ArtifactKind::OcrTokensJson,
        spec.ocr_text.as_bytes(),
        100,
    )?;
    let mut fields = vec![NewExtractedField {
        field_kind: "total_amount".to_owned(),
        currency_code: Some(spec.currency.to_owned()),
        amount_minor_units: Some(spec.amount_minor),
        decimal_scale: Some(2),
        norm_date: Some(spec.doc_date.to_owned()),
        norm_code: None,
        page_num: 1,
        ocr_token_start: 0,
        ocr_token_end: 0,
        verbatim_ocr_span: format!("{}.{:02}", spec.amount_minor / 100, spec.amount_minor % 100),
        validator_passed: "ARITHMETIC_WITNESS".to_owned(),
        status: ExtractionStatus::Verified,
    }];
    if spec.needs_review {
        fields.push(NewExtractedField {
            field_kind: "glare_hazard".to_owned(),
            currency_code: None,
            amount_minor_units: None,
            decimal_scale: None,
            norm_date: None,
            norm_code: None,
            page_num: 1,
            ocr_token_start: -1,
            ocr_token_end: -1,
            verbatim_ocr_span: String::new(),
            validator_passed: "GLARE_OCCLUDED".to_owned(),
            status: ExtractionStatus::NeedsReview,
        });
    }
    let barcodes = if spec.has_barcode {
        vec![NewBarcodeRecord {
            page_num: 1,
            symbology: "QR_CODE".to_owned(),
            raw_payload: format!("RECEIPT:{}", spec.doc_id),
            norm_payload: format!("RECEIPT:{}", spec.doc_id),
            has_mandatory_checksum: true,
            parity_verified: true,
            raw_bytes: None,
        }]
    } else {
        Vec::new()
    };

    insert_document_aligned(
        conn,
        &NewDocumentRecord {
            doc_id: spec.doc_id.to_owned(),
            batch_uuid: Some(format!("batch-{}", spec.doc_id)),
            title: spec.title.to_owned(),
            slug: spec.doc_id.to_ascii_lowercase(),
            doc_date: spec.doc_date.to_owned(),
            correspondent_name: None,
            doc_type_name: Some("Receipt".to_owned()),
            tags: spec.tags.iter().map(|t| (*t).to_owned()).collect(),
            asn: None,
            pdf_sha256: pdf.sha256.to_hex(),
            origin: spec.origin,
            has_embedded_af: false,
            has_digital_sig: false,
            sync_filename_stem: None,
            pages: vec![NewPageRecord {
                page_num: 1,
                preview_sha256: None,
                ocr_json_sha256: ocr.sha256.to_hex(),
                ocr_plain_text: spec.ocr_text.to_owned(),
            }],
            fields,
            barcodes,
            now_ms: 1000,
        },
    )?;
    Ok(())
}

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

    // UI filter chips take precedence over parsed query tokens.
    let base = DocumentQueryFilter {
        query: "dinner last friday > 50€ tag:dining origin:scan".to_owned(),
        tag: Some("expenses".to_owned()),
        min_amount_minor: Some(7000),
        reference_date_iso: Some(REF_WED.to_owned()),
        ..Default::default()
    };
    let merged = merge_query_filter(&base);
    assert_eq!(merged.query, "dinner");
    assert_eq!(merged.tag.as_deref(), Some("expenses"));
    assert_eq!(merged.min_amount_minor, Some(7000));
    assert_eq!(merged.currency.as_deref(), Some("EUR"));
    assert_eq!(merged.origin, Some(DocumentOrigin::Scan));
    assert_eq!(merged.date_from.as_deref(), Some("2026-12-11"));
    assert_eq!(merged.date_to.as_deref(), Some("2026-12-11"));
}

fn sample_fixtures() -> [SeedReceipt<'static>; 5] {
    [
        SeedReceipt {
            doc_id: "01JQRY00000000000000000001",
            title: "Osteria Roma Dinner",
            doc_date: "2026-12-11",
            ocr_text: "Osteria Roma dinner pasta wine total 68.50 EUR",
            amount_minor: 6850,
            currency: "EUR",
            origin: DocumentOrigin::Scan,
            tags: &["dining"],
            needs_review: false,
            has_barcode: true,
        },
        SeedReceipt {
            doc_id: "01JQRY00000000000000000002",
            title: "Quick Dinner Kebab",
            doc_date: "2026-12-11",
            ocr_text: "Dinner wrap drink total 15.00 EUR",
            amount_minor: 1500,
            currency: "EUR",
            origin: DocumentOrigin::Scan,
            tags: &["dining"],
            needs_review: false,
            has_barcode: false,
        },
        SeedReceipt {
            doc_id: "01JQRY00000000000000000003",
            title: "Thursday Bistro Dinner",
            doc_date: "2026-12-10",
            ocr_text: "Bistro dinner steak total 75.00 EUR",
            amount_minor: 7500,
            currency: "EUR",
            origin: DocumentOrigin::ImportPdf,
            tags: &["dining"],
            needs_review: false,
            has_barcode: false,
        },
        SeedReceipt {
            doc_id: "01JQRY00000000000000000004",
            title: "Farmacia Central",
            doc_date: "2026-12-15",
            ocr_text: "Farmacia recetas ibuprofen total 62.00 EUR",
            amount_minor: 6200,
            currency: "EUR",
            origin: DocumentOrigin::Scan,
            tags: &["medical"],
            needs_review: true,
            has_barcode: false,
        },
        SeedReceipt {
            doc_id: "01JQRY00000000000000000005",
            title: "REWE Supermarkt",
            doc_date: "2026-11-18",
            ocr_text: "REWE Markt Berlin Lebensmittel 84.20 EUR",
            amount_minor: 8420,
            currency: "EUR",
            origin: DocumentOrigin::Scan,
            tags: &["groceries"],
            needs_review: false,
            has_barcode: true,
        },
    ]
}

#[test]
fn end_to_end_sqlcipher_natural_query_filtering() {
    let dir = std::env::temp_dir().join(format!("macrodoc_qparser_{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    let cas = CasStore::new(&dir).unwrap();
    let mut conn = open_vault_db(&dir.join("db/macrodoc.sqlite"), &[0x51u8; 32]).unwrap();
    let k_cas = [0x62u8; 32];

    for f in &sample_fixtures() {
        seed_receipt(&mut conn, &cas, &k_cas, f).unwrap();
    }

    // 1. "dinner last friday > 50€" matches ONLY Osteria Friday > €50.
    let res1 = query_documents(
        &conn,
        &DocumentQueryFilter {
            query: "dinner last friday > 50€".to_owned(),
            reference_date_iso: Some(REF_WED.to_owned()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(res1.items.len(), 1);
    assert_eq!(res1.items[0].doc_id, "01JQRY00000000000000000001");

    // 2. Empty residual after parsing ("yesterday > 50€") runs gallery predicates cleanly.
    let res2 = query_documents(
        &conn,
        &DocumentQueryFilter {
            query: "yesterday > 50€".to_owned(),
            reference_date_iso: Some(REF_WED.to_owned()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(res2.items.len(), 1);
    assert_eq!(res2.items[0].doc_id, "01JQRY00000000000000000004");

    // 3. Facets-only query ("tag:medical needs:review").
    let res3 = query_documents(
        &conn,
        &DocumentQueryFilter {
            query: "tag:medical needs:review".to_owned(),
            reference_date_iso: Some(REF_WED.to_owned()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(res3.items.len(), 1);
    assert_eq!(res3.items[0].doc_id, "01JQRY00000000000000000004");

    // 4. German relative month + merchant ("rewe letzten monat").
    let res4 = query_documents(
        &conn,
        &DocumentQueryFilter {
            query: "rewe letzten monat".to_owned(),
            reference_date_iso: Some(REF_WED.to_owned()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(res4.items.len(), 1);
    assert_eq!(res4.items[0].doc_id, "01JQRY00000000000000000005");

    // 5. Explicit UI chip overrides parsed amount ("dinner > 50€" with chip min=7000 -> Thursday €75).
    let res5 = query_documents(
        &conn,
        &DocumentQueryFilter {
            query: "dinner > 50€".to_owned(),
            min_amount_minor: Some(7000),
            reference_date_iso: Some(REF_WED.to_owned()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(res5.items.len(), 1);
    assert_eq!(res5.items[0].doc_id, "01JQRY00000000000000000003");

    // 6. Strict > vs inclusive >= boundary on exact 68.50 EUR and barcode+origin+date facets.
    let res_ge = query_documents(
        &conn,
        &DocumentQueryFilter {
            query: ">= 68.50€ last friday".to_owned(),
            reference_date_iso: Some(REF_WED.to_owned()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(res_ge.items.len(), 1);
    let res_gt = query_documents(
        &conn,
        &DocumentQueryFilter {
            query: "> 68.50€ last friday".to_owned(),
            reference_date_iso: Some(REF_WED.to_owned()),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(res_gt.items.is_empty());

    let res_bc = query_documents(
        &conn,
        &DocumentQueryFilter {
            query: "has:barcode origin:scan last friday".to_owned(),
            reference_date_iso: Some(REF_WED.to_owned()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(res_bc.items.len(), 1);
    assert_eq!(res_bc.items[0].doc_id, "01JQRY00000000000000000001");

    std::fs::remove_dir_all(&dir).ok();
}

#[test]
fn ranked_search_pages_every_match_once_and_filters_beyond_the_top_hits() {
    let dir = std::env::temp_dir().join(format!("macrodoc_ranked_pages_{}", std::process::id()));
    std::fs::remove_dir_all(&dir).ok();
    let cas = CasStore::new(&dir).unwrap();
    let mut conn = open_vault_db(&dir.join("db/macrodoc.sqlite"), &[0x53u8; 32]).unwrap();
    let k_cas = [0x64u8; 32];

    // 119 title matches rank above the only document over 90 EUR, which matches in its body.
    for i in 0..120 {
        let last = i == 0;
        seed_receipt(
            &mut conn,
            &cas,
            &k_cas,
            &SeedReceipt {
                doc_id: &format!("01JRNK{i:020}"),
                title: if last { "Hotel" } else { "Dinner" },
                doc_date: "2026-12-11",
                ocr_text: "dinner with a long list of other words on the bill",
                amount_minor: if last { 9900 } else { 1000 },
                currency: "EUR",
                origin: DocumentOrigin::Scan,
                tags: &[],
                needs_review: false,
                has_barcode: false,
            },
        )
        .unwrap();
    }

    let mut filter = DocumentQueryFilter {
        query: "dinner".to_owned(),
        limit: 50,
        ..Default::default()
    };
    let mut seen = std::collections::HashSet::new();
    loop {
        let page = query_documents(&conn, &filter).unwrap();
        for item in page.items {
            assert!(seen.insert(item.doc_id), "a page was repeated");
        }
        if !page.has_more {
            break;
        }
        filter.cursor_doc_rowid = page.next_cursor_doc_rowid;
    }
    assert_eq!(seen.len(), 120);

    filter.query = "dinner > 90€".to_owned();
    filter.cursor_doc_rowid = None;
    let rare = query_documents(&conn, &filter).unwrap();
    assert_eq!(rare.items.len(), 1);
    assert_eq!(rare.items[0].title, "Hotel");

    std::fs::remove_dir_all(&dir).ok();
}
