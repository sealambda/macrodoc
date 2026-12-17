// SPDX-License-Identifier: MPL-2.0

//! Normalized amount and date values of extracted fields that a user edited.

use rusqlite::{Transaction, params};

use crate::db::StorageError;
use crate::query_parser::{CivilDate, parse_iso_ymd, parse_money_value};

/// Reads `YYYY-MM-DD` or day-first `DD.MM.YYYY` as a real ISO date.
fn parse_date_value(raw: &str) -> Option<String> {
    let mut parts = raw.trim().splitn(3, '.');
    let date = match (parts.next(), parts.next(), parts.next()) {
        (Some(day), Some(month), Some(year)) => {
            parse_iso_ymd(&format!("{year}-{month:0>2}-{day:0>2}"))
        }
        _ => parse_iso_ymd(raw),
    };
    date.map(CivilDate::to_iso)
}

/// Rewrites the normalized amount or date of an edited field, which the amount filter and the
/// displayed total read. A value that does not parse clears them, so no stale number stays.
pub(crate) fn normalize_edited_field(
    tx: &Transaction<'_>,
    field_id: i64,
    value: &str,
) -> Result<(), StorageError> {
    let (kind, has_amount, has_date): (String, bool, bool) = tx.query_row(
        "SELECT field_kind, amount_minor_units IS NOT NULL, norm_date IS NOT NULL
         FROM extracted_fields WHERE field_id = ?1",
        params![field_id],
        |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
    )?;
    if has_amount
        || kind.ends_with("_amount")
        || matches!(kind.as_str(), "declared_value" | "settlement_sum")
    {
        let parsed = parse_money_value(value);
        tx.execute(
            "UPDATE extracted_fields
             SET amount_minor_units = ?2, decimal_scale = ?3,
                 currency_code = COALESCE(?4, currency_code)
             WHERE field_id = ?1",
            params![
                field_id,
                parsed.map(|(minor, _)| minor),
                parsed.map(|_| 2),
                parsed.and_then(|(_, currency)| currency),
            ],
        )?;
    } else if has_date || kind.ends_with("_date") {
        tx.execute(
            "UPDATE extracted_fields SET norm_date = ?2 WHERE field_id = ?1",
            params![field_id, parse_date_value(value)],
        )?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn edited_values_read_as_whole_amounts_and_real_dates() {
        assert_eq!(parse_money_value("-4,50 €"), Some((-450, Some("EUR"))));
        assert_eq!(parse_money_value("12.50 or 13"), None);
        assert_eq!(parse_date_value("9.12.2026").as_deref(), Some("2026-12-09"));
        assert_eq!(parse_date_value("31.02.2026"), None);
    }
}
