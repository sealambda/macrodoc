// SPDX-License-Identifier: MPL-2.0

//! Local `Paperless-ngx` taxonomy mirror (`/api/{tags,correspondents,document_types,storage_paths,custom_fields}/`),
//! offline matching algorithms `1..4` (`Any`, `All`, `Exact`, `Regex`), and explicit tag-creation guard
//! (`POST /api/tags/` forbidden unless `user_approved_create = true` or `macrodoc:ocr-review-needed`).

use std::collections::HashMap;

use regex::RegexBuilder;
use reqwest::Client;
use serde::{Deserialize, Serialize};

use crate::{OCR_PENDING_TAG, OCR_REVIEW_NEEDED_TAG};

use super::{PaperlessError, http_status_error};

/// `Paperless-ngx` matching algorithm codes (`1..=4` offline + `0`/`6` passthrough).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u8)]
pub enum MatchingAlgorithm {
    None = 0,
    Any = 1,
    All = 2,
    Exact = 3,
    Regex = 4,
    Auto = 6,
}

impl MatchingAlgorithm {
    pub fn from_u8(v: u8) -> Self {
        match v {
            1 => Self::Any,
            2 => Self::All,
            3 => Self::Exact,
            4 => Self::Regex,
            6 => Self::Auto,
            _ => Self::None,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct TaxonomyItem {
    pub id: i64,
    pub name: String,
    #[serde(default)]
    pub r#match: String,
    #[serde(default)]
    pub matching_algorithm: u8,
    #[serde(default = "default_true")]
    pub is_insensitive: bool,
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SelectOption {
    pub id: String,
    pub label: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct CustomFieldExtraData {
    #[serde(default)]
    pub select_options: Vec<SelectOption>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CustomFieldDef {
    pub id: i64,
    pub name: String,
    pub data_type: String,
    #[serde(default)]
    pub extra_data: Option<CustomFieldExtraData>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct TaxonomyMirror {
    pub tags: Vec<TaxonomyItem>,
    pub correspondents: Vec<TaxonomyItem>,
    pub document_types: Vec<TaxonomyItem>,
    pub storage_paths: Vec<TaxonomyItem>,
    pub custom_fields: Vec<CustomFieldDef>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OfflineTaxonomyMatch {
    pub tag_ids: Vec<i64>,
    pub correspondent_id: Option<i64>,
    pub document_type_id: Option<i64>,
    pub storage_path_id: Option<i64>,
    /// AI-suggested tags that do NOT exist in mirrored Paperless taxonomy;
    /// never auto-created unless user explicitly approves.
    pub unmatched_ai_suggestions: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct PaginatedResponse<T> {
    next: Option<String>,
    results: Vec<T>,
}

impl TaxonomyMirror {
    /// Evaluates Paperless matching rules `1..4` (`Any`, `All`, `Exact`, `Regex`) offline
    /// strictly against mirrored existing taxonomy.
    pub fn match_offline(
        &self,
        document_text: &str,
        ai_suggested_tags: &[String],
    ) -> OfflineTaxonomyMatch {
        let mut out = OfflineTaxonomyMatch::default();

        for tag in &self.tags {
            if item_matches_text(tag, document_text) {
                out.tag_ids.push(tag.id);
            }
        }

        for suggestion in ai_suggested_tags {
            if let Some(existing) = self
                .tags
                .iter()
                .find(|t| t.name.eq_ignore_ascii_case(suggestion.trim()))
            {
                if !out.tag_ids.contains(&existing.id) {
                    out.tag_ids.push(existing.id);
                }
            } else {
                out.unmatched_ai_suggestions.push(suggestion.clone());
            }
        }

        out.correspondent_id = self
            .correspondents
            .iter()
            .find(|c| item_matches_text(c, document_text))
            .map(|c| c.id);

        out.document_type_id = self
            .document_types
            .iter()
            .find(|d| item_matches_text(d, document_text))
            .map(|d| d.id);

        out.storage_path_id = self
            .storage_paths
            .iter()
            .find(|s| item_matches_text(s, document_text))
            .map(|s| s.id);

        out
    }

    /// Resolves a `select` custom field's option ID (`extra_data.select_options[].id`) for API `>= v7`.
    pub fn resolve_select_option_id(&self, field_id: i64, label_or_id: &str) -> Option<String> {
        let def = self.custom_fields.iter().find(|f| f.id == field_id)?;
        let opts = &def.extra_data.as_ref()?.select_options;
        opts.iter()
            .find(|o| o.id == label_or_id || o.label.eq_ignore_ascii_case(label_or_id))
            .map(|o| o.id.clone())
    }
}

/// Evaluates `Paperless-ngx` matching algorithms `1..4` (`Any`, `All`, `Exact`, `Regex`).
pub fn item_matches_text(item: &TaxonomyItem, text: &str) -> bool {
    let pattern = item.r#match.trim();
    if pattern.is_empty() {
        return false;
    }
    let alg = MatchingAlgorithm::from_u8(item.matching_algorithm);
    let hay = if item.is_insensitive {
        text.to_lowercase()
    } else {
        text.to_owned()
    };

    match alg {
        MatchingAlgorithm::Any => pattern.split_whitespace().any(|kw| {
            let needle = if item.is_insensitive {
                kw.to_lowercase()
            } else {
                kw.to_owned()
            };
            hay.contains(&needle)
        }),
        MatchingAlgorithm::All => pattern.split_whitespace().all(|kw| {
            let needle = if item.is_insensitive {
                kw.to_lowercase()
            } else {
                kw.to_owned()
            };
            hay.contains(&needle)
        }),
        MatchingAlgorithm::Exact => {
            let needle = if item.is_insensitive {
                pattern.to_lowercase()
            } else {
                pattern.to_owned()
            };
            // Exact phrase/word boundary check across EVERY occurrence (not just the first substring hit)
            hay.match_indices(&needle).any(|(pos, _)| {
                let before_ok = pos == 0
                    || !hay[..pos]
                        .chars()
                        .next_back()
                        .is_some_and(char::is_alphanumeric);
                let after = pos + needle.len();
                let after_ok = after == hay.len()
                    || !hay[after..]
                        .chars()
                        .next()
                        .is_some_and(char::is_alphanumeric);
                before_ok && after_ok
            })
        }
        MatchingAlgorithm::Regex => {
            let Ok(re) = RegexBuilder::new(pattern)
                .case_insensitive(item.is_insensitive)
                .size_limit(256 * 1024)
                .build()
            else {
                return false;
            };
            re.is_match(text)
        }
        MatchingAlgorithm::None | MatchingAlgorithm::Auto => false,
    }
}

/// Fetches all taxonomy tables from Paperless-ngx into `TaxonomyMirror`.
pub async fn fetch_taxonomy_mirror(
    client: &Client,
    base_url: &str,
    auth_token: &str,
    accept_header: &str,
    extra_headers: &HashMap<String, String>,
) -> Result<TaxonomyMirror, PaperlessError> {
    let base = base_url.trim_end_matches('/');
    let tags = fetch_paginated_list(
        client,
        &format!("{base}/api/tags/"),
        auth_token,
        accept_header,
        extra_headers,
    )
    .await?;
    let correspondents = fetch_paginated_list(
        client,
        &format!("{base}/api/correspondents/"),
        auth_token,
        accept_header,
        extra_headers,
    )
    .await?;
    let document_types = fetch_paginated_list(
        client,
        &format!("{base}/api/document_types/"),
        auth_token,
        accept_header,
        extra_headers,
    )
    .await?;
    let storage_paths = fetch_paginated_list(
        client,
        &format!("{base}/api/storage_paths/"),
        auth_token,
        accept_header,
        extra_headers,
    )
    .await?;
    let custom_fields = fetch_paginated_list(
        client,
        &format!("{base}/api/custom_fields/"),
        auth_token,
        accept_header,
        extra_headers,
    )
    .await?;

    Ok(TaxonomyMirror {
        tags,
        correspondents,
        document_types,
        storage_paths,
        custom_fields,
    })
}

const MAX_TAXONOMY_PAGES: usize = 500;

async fn fetch_paginated_list<T: for<'de> Deserialize<'de>>(
    client: &Client,
    first_url: &str,
    auth_token: &str,
    accept_header: &str,
    extra_headers: &HashMap<String, String>,
) -> Result<Vec<T>, PaperlessError> {
    let base_origin = reqwest::Url::parse(first_url)
        .map_err(|e| PaperlessError::Dependency(format!("invalid taxonomy URL: {e}")))?;
    let mut out = Vec::new();
    let mut next_url = Some(base_origin.clone());
    let mut pages_fetched = 0usize;
    while let Some(url) = next_url {
        pages_fetched += 1;
        if pages_fetched > MAX_TAXONOMY_PAGES {
            return Err(PaperlessError::Dependency(format!(
                "taxonomy pagination exceeded {MAX_TAXONOMY_PAGES}-page ceiling"
            )));
        }
        let mut req = client
            .get(url.as_str())
            .header("Authorization", format!("Token {auth_token}"))
            .header("Accept", accept_header);
        for (k, v) in extra_headers {
            req = req.header(k.as_str(), v.as_str());
        }
        let resp = req.send().await?;
        let status = resp.status();
        if !status.is_success() {
            return Err(http_status_error(resp).await);
        }
        let page: PaginatedResponse<T> = resp.json().await?;
        out.extend(page.results);
        next_url = match page.next {
            None => None,
            Some(raw_next) => {
                let parsed = base_origin.join(&raw_next).map_err(|e| {
                    PaperlessError::Dependency(format!("invalid pagination next URL: {e}"))
                })?;
                if parsed.scheme() != base_origin.scheme()
                    || parsed.host_str() != base_origin.host_str()
                    || parsed.port_or_known_default() != base_origin.port_or_known_default()
                {
                    return Err(PaperlessError::Dependency(format!(
                        "refusing cross-origin pagination URL '{}'",
                        parsed.origin().ascii_serialization()
                    )));
                }
                Some(parsed)
            }
        };
    }
    Ok(out)
}

/// Explicit tag-creation guard:
/// `POST /api/tags/` is FORBIDDEN unless `user_approved_create == true` OR `tag_name` is a
/// Macrodoc system status tag (`macrodoc:ocr-review-needed` or `macrodoc:ocr-pending`).
/// Falls back on HTTP `400` to `GET /api/tags/?name__iexact=...` if the tag already exists remotely.
pub async fn ensure_tag_with_guard(
    client: &Client,
    base_url: &str,
    auth_token: &str,
    accept_header: &str,
    extra_headers: &HashMap<String, String>,
    tag_name: &str,
    user_approved_create: bool,
) -> Result<TaxonomyItem, PaperlessError> {
    let trimmed = tag_name.trim();
    let is_system_tag = trimmed == OCR_REVIEW_NEEDED_TAG || trimmed == OCR_PENDING_TAG;
    if !user_approved_create && !is_system_tag {
        return Err(PaperlessError::TagCreationForbidden(trimmed.to_owned()));
    }

    let base = base_url.trim_end_matches('/');
    let mut req = client
        .post(format!("{base}/api/tags/"))
        .header("Authorization", format!("Token {auth_token}"))
        .header("Accept", accept_header)
        .json(&serde_json::json!({ "name": trimmed }));
    for (k, v) in extra_headers {
        req = req.header(k.as_str(), v.as_str());
    }
    let resp = req.send().await?;
    let status = resp.status();
    if status.is_success() {
        return Ok(resp.json().await?);
    }
    if status.as_u16() == 400 {
        let url = reqwest::Url::parse_with_params(
            &format!("{base}/api/tags/"),
            &[("name__iexact", trimmed)],
        )
        .map_err(|e| PaperlessError::Dependency(e.to_string()))?;
        let mut get_req = client
            .get(url)
            .header("Authorization", format!("Token {auth_token}"))
            .header("Accept", accept_header);
        for (k, v) in extra_headers {
            get_req = get_req.header(k.as_str(), v.as_str());
        }
        let get_resp = get_req.send().await?;
        if get_resp.status().is_success() {
            let page: PaginatedResponse<TaxonomyItem> = get_resp.json().await?;
            if let Some(found) = page
                .results
                .into_iter()
                .find(|t| t.name.eq_ignore_ascii_case(trimmed))
            {
                return Ok(found);
            }
        }
    }
    Err(http_status_error(resp).await)
}
