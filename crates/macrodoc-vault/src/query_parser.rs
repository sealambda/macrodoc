// SPDX-License-Identifier: MPL-2.0

//! Pure-Rust table-driven Tier-0 multilingual (`EN` / `ES` / `DE` / `FR`) natural-language
//! query parser for `Macrodoc` vault search.
//!
//! Extracts explicit facets (`tag:`, `needs:review`, `has:barcode`, `origin:`), deterministic
//! relative/absolute calendar ranges, and currency/amount predicates (scale = 2 minor units)
//! using zero external dependencies, leaving only unconsumed lexical terms for `FTS5` + trigram
//! `RRF`.

#![forbid(unsafe_code)]

use std::time::{SystemTime, UNIX_EPOCH};

use serde::{Deserialize, Serialize};

use crate::curation::DocumentQueryFilter;
use crate::db::DocumentOrigin;

/// Structured filter predicates and residual lexical query extracted from a raw user search.
///
/// Strict inequality operators (`>`, `<`, `over`, `under`, etc.) adjust the inclusive SQL bounds
/// by `±1` minor unit (`> 50€` -> `min_amount_minor = Some(5001)`, `< $20.50` ->
/// `max_amount_minor = Some(2049)`) so `amount_minor_units >= min` and `<= max` remain exact.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ParsedQuery {
    pub residual_query: String,
    pub needs_review_only: bool,
    pub has_barcode_only: bool,
    pub tag: Option<String>,
    pub origin: Option<DocumentOrigin>,
    pub date_from: Option<String>,
    pub date_to: Option<String>,
    pub min_amount_minor: Option<i64>,
    pub max_amount_minor: Option<i64>,
    pub currency: Option<String>,
}

#[derive(Debug, Clone)]
struct Token {
    raw: String,
    folded: String,
    clean: String,
    consumed: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct CivilDate {
    year: i32,
    month: u32,
    day: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RelativePeriod {
    Today,
    Yesterday,
    ThisWeek,
    LastWeek,
    ThisMonth,
    LastMonth,
    ThisYear,
    LastYear,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CmpOp {
    Gt,
    Gte,
    Lt,
    Lte,
}

const WEEKDAY_PREFIX_MODS: &[&str] = &[
    "last",
    "past",
    "previous",
    "letzten",
    "letzter",
    "letztem",
    "vergangenen",
];
const WEEKDAY_SUFFIX_MODS: &[&str] =
    &["pasado", "pasada", "dernier", "derniere", "passe", "passee"];
const TEMPORAL_PREPOSITIONS: &[&str] = &[
    "in", "on", "from", "during", "en", "de", "del", "im", "am", "von", "aus", "du", "au",
];
const REFERENCE_NUM_PREFIXES: &[&str] = &[
    "no", "no.", "nr", "nr.", "num", "numero", "ref", "id", "code", "pin", "zip", "plz", "cp",
];

/// Returns the current UTC calendar date (`YYYY-MM-DD`) computed via Howard Hinnant's
/// `civil_from_days` algorithm with zero external dependencies.
#[must_use]
pub fn utc_today_iso() -> String {
    let secs = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0u64, |d| d.as_secs());
    civil_from_days((secs / 86_400) as i64).to_iso()
}

/// Parses a multilingual (`EN` / `ES` / `DE` / `FR`) natural-language query into structured
/// gallery/search predicates plus the remaining unconsumed lexical query.
#[must_use]
pub fn parse_natural_query(raw_query: &str, reference_date_iso: &str) -> ParsedQuery {
    let mut parsed = ParsedQuery::default();
    let trimmed = raw_query.trim();
    if trimmed.is_empty() {
        return parsed;
    }
    let ref_date = parse_iso_ymd(reference_date_iso)
        .or_else(|| parse_iso_ymd(&utc_today_iso()))
        .unwrap_or(CivilDate {
            year: 1970,
            month: 1,
            day: 1,
        });

    let mut tokens = tokenize_raw(trimmed);
    extract_facets(&mut tokens, &mut parsed);
    extract_amounts(&mut tokens, &mut parsed);
    extract_dates(&mut tokens, ref_date, &mut parsed);

    let residual: Vec<&str> = tokens
        .iter()
        .filter(|t| !t.consumed)
        .map(|t| t.raw.as_str())
        .collect();
    parsed.residual_query = residual.join(" ");
    parsed
}

/// Merges parsed natural-language predicates from `filter.query` into `filter`.
///
/// Explicit UI filter fields on `filter` always take precedence; parsed tokens fill only `None`
/// or `false` slots, and `effective.query` is replaced with the clean residual lexical query.
#[must_use]
pub fn merge_query_filter(filter: &DocumentQueryFilter) -> DocumentQueryFilter {
    let trimmed = filter.query.trim();
    if trimmed.is_empty() {
        let mut eff = filter.clone();
        eff.query.clear();
        return eff;
    }
    let ref_date = filter
        .reference_date_iso
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map_or_else(utc_today_iso, str::to_owned);
    let parsed = parse_natural_query(trimmed, &ref_date);

    let mut eff = filter.clone();
    eff.needs_review_only = filter.needs_review_only || parsed.needs_review_only;
    eff.has_barcode_only = filter.has_barcode_only || parsed.has_barcode_only;
    fill_blank_str(&mut eff.tag, parsed.tag);
    eff.origin = eff.origin.or(parsed.origin);
    fill_blank_str(&mut eff.date_from, parsed.date_from);
    fill_blank_str(&mut eff.date_to, parsed.date_to);
    eff.min_amount_minor = eff.min_amount_minor.or(parsed.min_amount_minor);
    eff.max_amount_minor = eff.max_amount_minor.or(parsed.max_amount_minor);
    fill_blank_str(&mut eff.currency, parsed.currency);
    eff.query = parsed.residual_query;
    eff
}

fn fill_blank_str(slot: &mut Option<String>, fallback: Option<String>) {
    if slot.as_deref().is_none_or(|s| s.trim().is_empty()) {
        *slot = fallback;
    }
}

// Calendar math (Howard Hinnant civil <-> days)

impl CivilDate {
    pub(crate) fn to_iso(self) -> String {
        format!("{:04}-{:02}-{:02}", self.year, self.month, self.day)
    }

    fn to_days(self) -> i64 {
        days_from_civil(self.year, self.month, self.day)
    }

    /// Returns weekday where Monday = 0 .. Sunday = 6.
    fn weekday_mon0(self) -> u8 {
        (self.to_days() + 3).rem_euclid(7) as u8
    }
}

fn is_leap_year(year: i32) -> bool {
    (year % 4 == 0 && year % 100 != 0) || (year % 400 == 0)
}

fn days_in_month(year: i32, month: u32) -> u32 {
    match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if is_leap_year(year) => 29,
        2 => 28,
        _ => 0,
    }
}

fn days_from_civil(year: i32, month: u32, day: u32) -> i64 {
    let y = i64::from(year) - i64::from(month <= 2);
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = (y - era * 400) as u64;
    let m_adj = u64::from(if month > 2 { month - 3 } else { month + 9 });
    let doy = (153 * m_adj + 2) / 5 + u64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146_097 + doe as i64 - 719_468
}

fn civil_from_days(z: i64) -> CivilDate {
    let z = z + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe as i64 + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let year = (y + i64::from(month <= 2)) as i32;
    CivilDate { year, month, day }
}

fn month_range(year: i32, month: u32) -> (String, String) {
    (
        format!("{year:04}-{month:02}-01"),
        format!("{year:04}-{month:02}-{:02}", days_in_month(year, month)),
    )
}

fn resolve_relative_period(ref_date: CivilDate, period: RelativePeriod) -> (String, String) {
    let ref_days = ref_date.to_days();
    let mon = ref_days - i64::from(ref_date.weekday_mon0());
    match period {
        RelativePeriod::Today => (ref_date.to_iso(), ref_date.to_iso()),
        RelativePeriod::Yesterday => {
            let yday = civil_from_days(ref_days - 1).to_iso();
            (yday.clone(), yday)
        }
        RelativePeriod::ThisWeek => (
            civil_from_days(mon).to_iso(),
            civil_from_days(mon + 6).to_iso(),
        ),
        RelativePeriod::LastWeek => (
            civil_from_days(mon - 7).to_iso(),
            civil_from_days(mon - 1).to_iso(),
        ),
        RelativePeriod::ThisMonth => month_range(ref_date.year, ref_date.month),
        RelativePeriod::LastMonth => {
            let (py, pm) = if ref_date.month == 1 {
                (ref_date.year - 1, 12)
            } else {
                (ref_date.year, ref_date.month - 1)
            };
            month_range(py, pm)
        }
        RelativePeriod::ThisYear => (
            format!("{:04}-01-01", ref_date.year),
            format!("{:04}-12-31", ref_date.year),
        ),
        RelativePeriod::LastYear => (
            format!("{:04}-01-01", ref_date.year - 1),
            format!("{:04}-12-31", ref_date.year - 1),
        ),
    }
}

fn resolve_last_weekday(ref_date: CivilDate, target_wd: u8) -> String {
    let raw_delta = (ref_date.weekday_mon0() + 7 - target_wd) % 7;
    let delta = if raw_delta == 0 { 7 } else { raw_delta };
    civil_from_days(ref_date.to_days() - i64::from(delta)).to_iso()
}

pub(crate) fn parse_iso_ymd(s: &str) -> Option<CivilDate> {
    let trimmed = s.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() != 10 || bytes.get(4) != Some(&b'-') || bytes.get(7) != Some(&b'-') {
        return None;
    }
    let year: i32 = trimmed.get(0..4)?.parse().ok()?;
    let month: u32 = trimmed.get(5..7)?.parse().ok()?;
    let day: u32 = trimmed.get(8..10)?.parse().ok()?;
    let max_d = days_in_month(year, month);
    if !(1900..=2199).contains(&year) || day < 1 || day > max_d {
        return None;
    }
    Some(CivilDate { year, month, day })
}

fn parse_iso_ym(s: &str) -> Option<(i32, u32)> {
    let trimmed = s.trim();
    let bytes = trimmed.as_bytes();
    if bytes.len() != 7 || bytes.get(4) != Some(&b'-') {
        return None;
    }
    let year: i32 = trimmed.get(0..4)?.parse().ok()?;
    let month: u32 = trimmed.get(5..7)?.parse().ok()?;
    ((1900..=2199).contains(&year) && (1..=12).contains(&month)).then_some((year, month))
}

fn parse_standalone_year(s: &str) -> Option<i32> {
    if s.len() != 4 || !s.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let year: i32 = s.parse().ok()?;
    (2000..=2099).contains(&year).then_some(year)
}

// Tokenization & diacritic folding

fn fold_char(c: char) -> char {
    match c {
        'á' | 'à' | 'â' | 'ä' | 'ã' | 'å' => 'a',
        'é' | 'è' | 'ê' | 'ë' => 'e',
        'í' | 'ì' | 'î' | 'ï' => 'i',
        'ó' | 'ò' | 'ô' | 'ö' | 'õ' => 'o',
        'ú' | 'ù' | 'û' | 'ü' => 'u',
        'ñ' => 'n',
        'ç' => 'c',
        'ý' | 'ÿ' => 'y',
        other => other,
    }
}

fn fold_latin_lower(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        match ch {
            '≥' => out.push_str(">="),
            '≤' => out.push_str("<="),
            '’' | '‘' => out.push('\''),
            '–' | '—' => out.push('-'),
            'ß' | 'ẞ' => out.push_str("ss"),
            _ => {
                for lc in ch.to_lowercase() {
                    out.push(fold_char(lc));
                }
            }
        }
    }
    out
}

fn strip_edge_punct(s: &str) -> &str {
    s.trim_matches(|c: char| matches!(c, ',' | ';' | '!' | '?' | '(' | ')' | '[' | ']'))
}

fn read_quoted_value(chars: &mut std::iter::Peekable<std::str::Chars<'_>>, buf: &mut String) {
    let Some(&q @ ('"' | '\'')) = chars.peek() else {
        return;
    };
    buf.push(q);
    chars.next();
    for inner in chars.by_ref() {
        buf.push(inner);
        if inner == q {
            break;
        }
    }
}

fn tokenize_raw(input: &str) -> Vec<Token> {
    let mut tokens = Vec::new();
    let mut chars = input.chars().peekable();
    while let Some(&ch) = chars.peek() {
        if ch.is_whitespace() {
            chars.next();
            continue;
        }
        let mut buf = String::new();
        while let Some(&c) = chars.peek() {
            if c.is_whitespace() {
                break;
            }
            buf.push(c);
            chars.next();
            if buf.eq_ignore_ascii_case("tag:") && matches!(chars.peek(), Some('"' | '\'')) {
                read_quoted_value(&mut chars, &mut buf);
                break;
            }
        }
        let folded = fold_latin_lower(&buf);
        let clean = strip_edge_punct(&folded).to_owned();
        tokens.push(Token {
            raw: buf,
            folded,
            clean,
            consumed: false,
        });
    }
    tokens
}

// Pass 1: Explicit facets

fn extract_facets(tokens: &mut [Token], parsed: &mut ParsedQuery) {
    for tok in tokens.iter_mut() {
        let lower = tok.clean.as_str();
        if matches!(lower, "needs:review" | "is:review" | "needs_review") {
            parsed.needs_review_only = true;
            tok.consumed = true;
            continue;
        }
        if matches!(lower, "has:barcode" | "has:qr") {
            parsed.has_barcode_only = true;
            tok.consumed = true;
            continue;
        }
        if let Some(origin_val) = lower.strip_prefix("origin:") {
            let mapped = match origin_val {
                "scan" => Some(DocumentOrigin::Scan),
                "pdf" | "import_pdf" => Some(DocumentOrigin::ImportPdf),
                "image" | "img" | "import_image" => Some(DocumentOrigin::ImportImage),
                _ => None,
            };
            if let Some(orig) = mapped {
                parsed.origin.get_or_insert(orig);
                tok.consumed = true;
            }
            continue;
        }
        if let Some(tag_val) = parse_tag_facet(&tok.raw) {
            parsed.tag.get_or_insert(tag_val);
            tok.consumed = true;
        }
    }
}

fn parse_tag_facet(raw: &str) -> Option<String> {
    let prefix = raw.get(0..4)?;
    if !prefix.eq_ignore_ascii_case("tag:") {
        return None;
    }
    let trimmed = strip_edge_punct(raw.get(4..)?.trim());
    let unquoted = trimmed
        .strip_prefix('"')
        .and_then(|s| s.strip_suffix('"'))
        .or_else(|| {
            trimmed
                .strip_prefix('\'')
                .and_then(|s| s.strip_suffix('\''))
        })
        .unwrap_or(trimmed)
        .trim();
    (!unquoted.is_empty()).then(|| unquoted.to_owned())
}

// Pass 2: Currency & amount comparisons / ranges

fn lookup_currency_token(s: &str) -> Option<&'static str> {
    match s {
        "€" | "eur" | "euro" | "euros" => Some("EUR"),
        "$" | "usd" | "dollar" | "dollars" => Some("USD"),
        "£" | "gbp" | "pound" | "pounds" => Some("GBP"),
        "chf" | "franken" | "francs" => Some("CHF"),
        _ => None,
    }
}

fn split_currency_edges(s: &str) -> (&str, Option<&'static str>) {
    for &(sym, code) in &[('€', "EUR"), ('$', "USD"), ('£', "GBP")] {
        if let Some(rest) = s.strip_prefix(sym) {
            return (rest, Some(code));
        }
        if let Some(rest) = s.strip_suffix(sym) {
            return (rest, Some(code));
        }
    }
    for &(suf, code) in &[
        ("eur", "EUR"),
        ("usd", "USD"),
        ("gbp", "GBP"),
        ("chf", "CHF"),
    ] {
        if let Some(rest) = s.strip_suffix(suf)
            && rest.as_bytes().last().is_some_and(u8::is_ascii_digit)
        {
            return (rest, Some(code));
        }
    }
    (s, None)
}

fn parse_money_minor(raw: &str) -> Option<i64> {
    if raw.is_empty()
        || !raw.as_bytes().first().is_some_and(u8::is_ascii_digit)
        || !raw.as_bytes().last().is_some_and(u8::is_ascii_digit)
        || !raw
            .bytes()
            .all(|b| b.is_ascii_digit() || b == b'.' || b == b',')
    {
        return None;
    }

    let (whole_str, frac_str, thousands_sep) = match (raw.rfind('.'), raw.rfind(',')) {
        (None, None) => (raw, "", None),
        (Some(d), Some(c)) => {
            let (dec_pos, thou) = if d > c { (d, b',') } else { (c, b'.') };
            (raw.get(..dec_pos)?, raw.get(dec_pos + 1..)?, Some(thou))
        }
        (Some(pos), None) | (None, Some(pos)) => {
            let sep = raw.as_bytes().get(pos).copied()?;
            let after = raw.get(pos + 1..)?;
            let count = raw.bytes().filter(|&b| b == sep).count();
            if count == 1 && (after.len() == 1 || after.len() == 2) {
                (raw.get(..pos)?, after, None)
            } else {
                (raw, "", Some(sep))
            }
        }
    };

    if frac_str.len() > 2 || !frac_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let whole_digits = parse_whole_with_thousands(whole_str, thousands_sep)?;
    let frac_val: i64 = match frac_str.len() {
        0 => 0,
        1 => frac_str.parse::<i64>().ok()?.checked_mul(10)?,
        2 => frac_str.parse::<i64>().ok()?,
        _ => return None,
    };
    whole_digits.checked_mul(100)?.checked_add(frac_val)
}

fn parse_whole_with_thousands(whole_str: &str, thousands_sep: Option<u8>) -> Option<i64> {
    if whole_str.is_empty() {
        return None;
    }
    let Some(sep) = thousands_sep else {
        return whole_str
            .bytes()
            .all(|b| b.is_ascii_digit())
            .then(|| whole_str.parse::<i64>().ok())
            .flatten();
    };
    let mut parts = whole_str.split(char::from(sep));
    let first = parts.next()?;
    if first.is_empty() || first.len() > 3 || !first.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut acc: i64 = first.parse().ok()?;
    for grp in parts {
        if grp.len() != 3 || !grp.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        acc = acc.checked_mul(1000)?.checked_add(grp.parse().ok()?)?;
    }
    Some(acc)
}

fn parse_range_token(tok: &str) -> Option<(i64, i64, Option<&'static str>)> {
    let (lhs_raw, rhs_raw) = tok.split_once("..").or_else(|| tok.split_once('-'))?;
    if lhs_raw.is_empty() || rhs_raw.is_empty() {
        return None;
    }
    let (lhs_num, lhs_cur) = split_currency_edges(lhs_raw);
    let (rhs_num, rhs_cur) = split_currency_edges(rhs_raw);
    if let (Some(c1), Some(c2)) = (lhs_cur, rhs_cur)
        && c1 != c2
    {
        return None;
    }
    let lo = parse_money_minor(lhs_num)?;
    let hi = parse_money_minor(rhs_num)?;
    (lo <= hi).then_some((lo, hi, lhs_cur.or(rhs_cur)))
}

fn parse_money_span(tokens: &[Token], start: usize) -> Option<(i64, Option<&'static str>, usize)> {
    let t0 = tokens.get(start)?;
    if t0.consumed {
        return None;
    }
    if let Some(cur) = lookup_currency_token(&t0.clean) {
        let t1 = tokens.get(start + 1).filter(|t| !t.consumed)?;
        return Some((parse_money_minor(&t1.clean)?, Some(cur), 2));
    }
    let (num_str, attached_cur) = split_currency_edges(&t0.clean);
    let minor = parse_money_minor(num_str)?;
    if attached_cur.is_some() {
        return Some((minor, attached_cur, 1));
    }
    if let Some(cur) = tokens
        .get(start + 1)
        .filter(|t| !t.consumed)
        .and_then(|t| lookup_currency_token(&t.clean))
    {
        return Some((minor, Some(cur), 2));
    }
    Some((minor, None, 1))
}

/// Reads a whole user-entered amount such as `-4,50 €` as minor units (scale 2) and a currency.
pub(crate) fn parse_money_value(raw: &str) -> Option<(i64, Option<&'static str>)> {
    let raw = raw.trim();
    let (magnitude, sign) = raw.strip_prefix('-').map_or((raw, 1), |rest| (rest, -1));
    let tokens = tokenize_raw(magnitude);
    let (minor, currency, span) = parse_money_span(&tokens, 0)?;
    (span == tokens.len()).then_some((sign * minor, currency))
}

fn detect_cmp_op(tokens: &[Token], idx: usize) -> Option<(CmpOp, usize, Option<&str>)> {
    let t0 = tokens.get(idx).filter(|t| !t.consumed)?;
    if let Some(t1) = tokens.get(idx + 1).filter(|t| !t.consumed) {
        let two = match (t0.clean.as_str(), t1.clean.as_str()) {
            ("mas" | "plus", "de") | ("more" | "greater", "than") | ("mehr", "als") => {
                Some(CmpOp::Gt)
            }
            ("menos" | "moins", "de") | ("less", "than") | ("weniger", "als") => Some(CmpOp::Lt),
            ("at", "least") | ("al", "menos") | ("au", "moins") => Some(CmpOp::Gte),
            ("at", "most") | ("au", "plus") => Some(CmpOp::Lte),
            _ => None,
        };
        if let Some(op) = two {
            return Some((op, 2, None));
        }
    }
    let one = match t0.clean.as_str() {
        ">=" | "mindestens" => Some(CmpOp::Gte),
        "<=" | "hochstens" => Some(CmpOp::Lte),
        ">" | "over" | "above" | "uber" => Some(CmpOp::Gt),
        "<" | "under" | "below" | "unter" => Some(CmpOp::Lt),
        _ => None,
    };
    if let Some(op) = one {
        return Some((op, 1, None));
    }
    for &(sym, op) in &[
        (">=", CmpOp::Gte),
        ("<=", CmpOp::Lte),
        (">", CmpOp::Gt),
        ("<", CmpOp::Lt),
    ] {
        if let Some(rest) = t0.clean.strip_prefix(sym)
            && !rest.is_empty()
        {
            return Some((op, 1, Some(rest)));
        }
    }
    None
}

fn apply_cmp_op(parsed: &mut ParsedQuery, op: CmpOp, minor: i64, cur: Option<&'static str>) {
    match op {
        CmpOp::Gt => {
            parsed
                .min_amount_minor
                .get_or_insert(minor.saturating_add(1));
        }
        CmpOp::Gte => {
            parsed.min_amount_minor.get_or_insert(minor);
        }
        CmpOp::Lt => {
            parsed
                .max_amount_minor
                .get_or_insert(minor.saturating_sub(1));
        }
        CmpOp::Lte => {
            parsed.max_amount_minor.get_or_insert(minor);
        }
    }
    if let Some(c) = cur {
        parsed.currency.get_or_insert_with(|| c.to_owned());
    }
}

fn apply_range(parsed: &mut ParsedQuery, lo: i64, hi: i64, cur: &str) {
    parsed.min_amount_minor.get_or_insert(lo);
    parsed.max_amount_minor.get_or_insert(hi);
    parsed.currency.get_or_insert_with(|| cur.to_owned());
}

fn try_consume_range(tokens: &mut [Token], i: usize, parsed: &mut ParsedQuery) -> Option<usize> {
    let t0 = tokens.get(i).filter(|t| !t.consumed)?;
    if let Some(lead_cur) = lookup_currency_token(&t0.clean)
        && let Some(t1) = tokens.get(i + 1).filter(|t| !t.consumed)
        && let Some((lo, hi, inner_cur)) = parse_range_token(&t1.clean)
        && inner_cur.is_none_or(|c| c == lead_cur)
    {
        apply_range(parsed, lo, hi, lead_cur);
        mark_consumed(tokens, i, 2);
        return Some(2);
    }
    let (lo, hi, inner_cur) = parse_range_token(&t0.clean)?;
    let trail_cur = tokens
        .get(i + 1)
        .filter(|t| !t.consumed)
        .and_then(|t| lookup_currency_token(&t.clean));
    if let Some(tc) = trail_cur
        && inner_cur.is_none_or(|c| c == tc)
    {
        apply_range(parsed, lo, hi, tc);
        mark_consumed(tokens, i, 2);
        return Some(2);
    }
    apply_range(parsed, lo, hi, inner_cur?);
    mark_consumed(tokens, i, 1);
    Some(1)
}

fn try_consume_cmp(tokens: &mut [Token], i: usize, parsed: &mut ParsedQuery) -> Option<usize> {
    let (op, op_len, glued_rest) = detect_cmp_op(tokens, i)?;
    if let Some(rest) = glued_rest {
        let (num_str, attached_cur) = split_currency_edges(rest);
        let minor = parse_money_minor(num_str)?;
        let mut span = op_len;
        let cur = if attached_cur.is_some() {
            attached_cur
        } else if let Some(c) = tokens
            .get(i + 1)
            .filter(|t| !t.consumed)
            .and_then(|t| lookup_currency_token(&t.clean))
        {
            span += 1;
            Some(c)
        } else {
            None
        };
        apply_cmp_op(parsed, op, minor, cur);
        mark_consumed(tokens, i, span);
        return Some(span);
    }
    let (minor, cur, val_len) = parse_money_span(tokens, i + op_len)?;
    let total = op_len + val_len;
    apply_cmp_op(parsed, op, minor, cur);
    mark_consumed(tokens, i, total);
    Some(total)
}

fn extract_amounts(tokens: &mut [Token], parsed: &mut ParsedQuery) {
    let mut i = 0;
    while i < tokens.len() {
        if tokens.get(i).is_none_or(|t| t.consumed) {
            i += 1;
            continue;
        }
        if let Some(step) =
            try_consume_range(tokens, i, parsed).or_else(|| try_consume_cmp(tokens, i, parsed))
        {
            i += step;
        } else if let Some((minor, Some(cur), span)) = parse_money_span(tokens, i) {
            apply_range(parsed, minor, minor, cur);
            mark_consumed(tokens, i, span);
            i += span;
        } else {
            i += 1;
        }
    }
}

// Pass 3: Relative & absolute dates

fn lookup_weekday(s: &str) -> Option<u8> {
    match s {
        "monday" | "mon" | "lunes" | "montag" | "lundi" => Some(0),
        "tuesday" | "tue" | "tues" | "martes" | "dienstag" | "mardi" => Some(1),
        "wednesday" | "wed" | "miercoles" | "mittwoch" | "mercredi" => Some(2),
        "thursday" | "thu" | "thur" | "thurs" | "jueves" | "donnerstag" | "jeudi" => Some(3),
        "friday" | "fri" | "viernes" | "freitag" | "vendredi" => Some(4),
        "saturday" | "sat" | "sabado" | "samstag" | "sonnabend" | "samedi" => Some(5),
        "sunday" | "sun" | "domingo" | "sonntag" | "dimanche" => Some(6),
        _ => None,
    }
}

fn lookup_month(s: &str) -> Option<u32> {
    match s {
        "january" | "jan" | "enero" | "ene" | "januar" | "janner" | "janvier" | "janv" => Some(1),
        "february" | "feb" | "febrero" | "februar" | "fevrier" | "fevr" => Some(2),
        "march" | "marzo" | "marz" | "mars" => Some(3),
        "april" | "apr" | "abril" | "abr" | "avril" | "avr" => Some(4),
        "may" | "mayo" | "mai" => Some(5),
        "june" | "jun" | "junio" | "juni" | "juin" => Some(6),
        "july" | "jul" | "julio" | "juli" | "juillet" | "juil" => Some(7),
        "august" | "aug" | "agosto" | "ago" | "aout" => Some(8),
        "september" | "sep" | "sept" | "septiembre" | "setiembre" | "septembre" => Some(9),
        "october" | "oct" | "octubre" | "oktober" | "okt" | "octobre" => Some(10),
        "november" | "nov" | "noviembre" | "novembre" => Some(11),
        "december" | "dec" | "diciembre" | "dic" | "dezember" | "dez" | "decembre" => Some(12),
        _ => None,
    }
}

fn match_relative_phrase(tokens: &[Token], i: usize) -> Option<(RelativePeriod, usize)> {
    let w0 = tokens.get(i).filter(|t| !t.consumed)?.clean.as_str();
    let w1 = tokens
        .get(i + 1)
        .filter(|t| !t.consumed)
        .map(|t| t.clean.as_str());
    let w2 = tokens
        .get(i + 2)
        .filter(|t| !t.consumed)
        .map(|t| t.clean.as_str());

    if let (Some(b), Some(c)) = (w1, w2) {
        let p3 = match (w0, b, c) {
            ("la", "semana", "pasada") | ("la", "semaine", "derniere" | "passee") => {
                Some(RelativePeriod::LastWeek)
            }
            ("el", "mes", "pasado") | ("le", "mois", "dernier" | "passe") => {
                Some(RelativePeriod::LastMonth)
            }
            ("el", "ano", "pasado") => Some(RelativePeriod::LastYear),
            _ => None,
        };
        if let Some(p) = p3 {
            return Some((p, 3));
        }
    }
    if let Some(b) = w1 {
        let p2 = match (w0, b) {
            ("last" | "past" | "previous", "week")
            | ("semana", "pasada")
            | ("letzte" | "vergangene" | "vorige", "woche")
            | ("semaine", "derniere" | "passee") => Some(RelativePeriod::LastWeek),
            ("this", "week")
            | ("esta", "semana")
            | ("diese" | "dieser", "woche")
            | ("cette", "semaine") => Some(RelativePeriod::ThisWeek),
            ("last" | "past" | "previous", "month")
            | ("mes", "pasado")
            | ("letzten" | "letzter" | "letztem" | "vergangenen", "monat")
            | ("mois", "dernier" | "passe") => Some(RelativePeriod::LastMonth),
            ("this", "month")
            | ("este", "mes")
            | ("diesen" | "dieser" | "diesem", "monat")
            | ("ce", "mois" | "mois-ci") => Some(RelativePeriod::ThisMonth),
            ("last" | "past" | "previous", "year")
            | ("ano", "pasado")
            | ("letztes" | "letzten" | "letztem", "jahr")
            | ("l'annee" | "annee", "derniere")
            | ("l'an" | "an", "dernier") => Some(RelativePeriod::LastYear),
            ("this", "year")
            | ("este", "ano")
            | ("dieses" | "diesem", "jahr")
            | ("cette", "annee") => Some(RelativePeriod::ThisYear),
            _ => None,
        };
        if let Some(p) = p2 {
            return Some((p, 2));
        }
    }
    match w0 {
        "today" | "hoy" | "heute" | "aujourd'hui" | "aujourdhui" => {
            Some((RelativePeriod::Today, 1))
        }
        "yesterday" | "ayer" | "gestern" | "hier" => Some((RelativePeriod::Yesterday, 1)),
        _ => None,
    }
}

fn match_last_weekday(tokens: &[Token], start: usize) -> Option<(u8, usize)> {
    let t0 = tokens.get(start).filter(|t| !t.consumed)?;
    if WEEKDAY_PREFIX_MODS.contains(&t0.clean.as_str())
        && let Some(t1) = tokens.get(start + 1).filter(|t| !t.consumed)
        && let Some(wd) = lookup_weekday(&t1.clean)
    {
        return Some((wd, 2));
    }
    if matches!(t0.clean.as_str(), "el" | "le")
        && let Some(t1) = tokens.get(start + 1).filter(|t| !t.consumed)
        && let Some(t2) = tokens.get(start + 2).filter(|t| !t.consumed)
        && let Some(wd) = lookup_weekday(&t1.clean)
        && WEEKDAY_SUFFIX_MODS.contains(&t2.clean.as_str())
    {
        return Some((wd, 3));
    }
    if let Some(wd) = lookup_weekday(&t0.clean)
        && let Some(t1) = tokens.get(start + 1).filter(|t| !t.consumed)
        && WEEKDAY_SUFFIX_MODS.contains(&t1.clean.as_str())
    {
        return Some((wd, 2));
    }
    None
}

fn match_month_expr(
    tokens: &[Token],
    start: usize,
    ref_date: CivilDate,
) -> Option<(i32, u32, usize)> {
    let t0 = tokens.get(start).filter(|t| !t.consumed)?;
    let month = lookup_month(&t0.clean)?;
    if let Some(t1) = tokens.get(start + 1).filter(|t| !t.consumed) {
        if let Some(year) = parse_standalone_year(&t1.clean) {
            return Some((year, month, 2));
        }
        if t1.clean == "de"
            && let Some(t2) = tokens.get(start + 2).filter(|t| !t.consumed)
            && let Some(year) = parse_standalone_year(&t2.clean)
        {
            return Some((year, month, 3));
        }
    }
    let year = if month <= ref_date.month {
        ref_date.year
    } else {
        ref_date.year - 1
    };
    Some((year, month, 1))
}

fn consume_leading_temporal_prep(tokens: &mut [Token], date_start: usize) {
    if date_start == 0 {
        return;
    }
    if let Some(prev) = tokens.get_mut(date_start - 1)
        && !prev.consumed
        && TEMPORAL_PREPOSITIONS.contains(&prev.clean.as_str())
    {
        prev.consumed = true;
    }
}

fn is_reference_number_context(tokens: &[Token], idx: usize) -> bool {
    if idx == 0 {
        return false;
    }
    tokens.get(idx - 1).is_some_and(|prev| {
        !prev.consumed
            && (REFERENCE_NUM_PREFIXES.contains(&prev.clean.as_str())
                || REFERENCE_NUM_PREFIXES.contains(&prev.folded.as_str()))
    })
}

fn match_absolute_date(
    tokens: &[Token],
    i: usize,
    ref_date: CivilDate,
) -> Option<(String, String, usize)> {
    let tok = tokens.get(i)?;
    if let Some(d) = parse_iso_ymd(&tok.clean) {
        let iso = d.to_iso();
        return Some((iso.clone(), iso, 1));
    }
    if let Some((y, m)) = parse_iso_ym(&tok.clean) {
        let (df, dt) = month_range(y, m);
        return Some((df, dt, 1));
    }
    if let Some((y, m, span)) = match_month_expr(tokens, i, ref_date) {
        let (df, dt) = month_range(y, m);
        return Some((df, dt, span));
    }
    if let Some(year) = parse_standalone_year(&tok.clean)
        && !is_reference_number_context(tokens, i)
    {
        return Some((format!("{year:04}-01-01"), format!("{year:04}-12-31"), 1));
    }
    None
}

fn match_date_at(
    tokens: &[Token],
    i: usize,
    ref_date: CivilDate,
) -> Option<(String, String, usize)> {
    if let Some((period, span)) = match_relative_phrase(tokens, i) {
        let (df, dt) = resolve_relative_period(ref_date, period);
        return Some((df, dt, span));
    }
    if let Some((wd, span)) = match_last_weekday(tokens, i) {
        let iso = resolve_last_weekday(ref_date, wd);
        return Some((iso.clone(), iso, span));
    }
    match_absolute_date(tokens, i, ref_date)
}

fn extract_dates(tokens: &mut [Token], ref_date: CivilDate, parsed: &mut ParsedQuery) {
    let mut i = 0;
    while i < tokens.len() && (parsed.date_from.is_none() || parsed.date_to.is_none()) {
        if tokens.get(i).is_none_or(|t| t.consumed) {
            i += 1;
            continue;
        }
        if let Some((df, dt, span)) = match_date_at(tokens, i, ref_date) {
            parsed.date_from.get_or_insert(df);
            parsed.date_to.get_or_insert(dt);
            mark_consumed(tokens, i, span);
            consume_leading_temporal_prep(tokens, i);
            i += span;
        } else {
            i += 1;
        }
    }
}

fn mark_consumed(tokens: &mut [Token], start: usize, len: usize) {
    for tok in tokens.iter_mut().skip(start).take(len) {
        tok.consumed = true;
    }
}
