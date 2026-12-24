// SPDX-License-Identifier: MPL-2.0

//! Batch PDF/A-3u pipeline export, preview WebP generation, and active-batch cleanup.

use std::sync::Arc;

use crate::lock_unpoisoned;

use macrodoc_engine::page_pipeline::{
    BatchPipelineConfig, MlPipelineOptions, PipelineError, PipelineOutput, PipelineRuntime,
    PreparedPageJob, execute_prepared_pipeline,
};
use macrodoc_imaging::EnhancementParams;
use macrodoc_vault::encode_webp_preview_lossless;

use super::docseg_quad::render_dewarped_thumbnail_rgba8;
use super::{MacrodocEngineHandle, StoredPage, engine_registry, resolve_ort_runtime_config};

pub(super) fn export_engine_batch(
    eng: &MacrodocEngineHandle,
    title: &str,
    locale_currency: Option<[u8; 3]>,
    locale_hint_dmy: Option<bool>,
) -> Result<PipelineOutput, PipelineError> {
    let active_batch = *lock_unpoisoned(&eng.active_batch_session_id);
    let page_ids = {
        let pages_guard = lock_unpoisoned(&eng.pages);
        let target_batch =
            active_batch.filter(|b| pages_guard.values().any(|p| p.batch_session_id == *b));
        let mut ordered: Vec<(u64, u64)> = pages_guard
            .iter()
            .filter_map(|(&id, p)| match target_batch {
                Some(b) if p.batch_session_id == b => Some((p.order_index, id)),
                None => Some((p.order_index, id)),
                _ => None,
            })
            .collect();
        ordered.sort_unstable();
        ordered.into_iter().map(|(_, id)| id).collect::<Vec<u64>>()
    };

    if page_ids.is_empty() {
        return Err(PipelineError::EmptyPages);
    }

    let mut prepared_jobs: Vec<PreparedPageJob> = Vec::new();

    {
        let map = lock_unpoisoned(&eng.pages);
        for page_id in &page_ids {
            let Some(p) = map.get(page_id) else {
                continue;
            };
            prepared_jobs.push(PreparedPageJob {
                src_w: p.src_w,
                src_h: p.src_h,
                doc_w: p.doc_w,
                doc_h: p.doc_h,
                source: p.source.clone(),
                grid: Arc::clone(&p.grid),
                illum: Arc::clone(&p.illum),
                profile: p.profile,
                dpi: 400,
                enhancement: EnhancementParams {
                    profile: p.profile,
                    dpi: 400,
                    ..EnhancementParams::default()
                },
                min_det_j: p.min_det_j,
                boundary_simple: p.boundary_simple,
                extra_text_spans: Vec::new(),
                source_barcode: p.source_barcode.clone(),
                barcode_hint_bbox_norm: p.barcode_hint_bbox_norm,
                tag_id: *page_id,
                glare_occluded: p.glare_occluded,
            });
        }
    }

    if prepared_jobs.is_empty() {
        return Err(PipelineError::EmptyPages);
    }

    let timestamp_utc_secs = {
        #[cfg(test)]
        {
            *lock_unpoisoned(&eng.pdf_timestamp_override)
        }
        #[cfg(not(test))]
        {
            None
        }
    };
    let batch_cfg = BatchPipelineConfig {
        title: title.to_owned(),
        dpi: 400,
        timestamp_utc_secs,
        ..BatchPipelineConfig::default()
    };
    let mut ml_opts = MlPipelineOptions {
        ort: resolve_ort_runtime_config(),
        ..MlPipelineOptions::from_env()
    };
    if let Some(ccy) = locale_currency {
        ml_opts.currency = ccy;
        ml_opts.decimal_scale = if matches!(&ccy, b"JPY" | b"KRW") {
            0
        } else {
            2
        };
    }
    if let Some(dmy) = locale_hint_dmy {
        ml_opts.locale_hint_dmy = Some(dmy);
    }

    let mut governor = lock_unpoisoned(&eng.governor);
    let mut tile_scheduler = lock_unpoisoned(&eng.tile_scheduler);
    let mut rt = PipelineRuntime {
        spool: &eng.spool,
        governor: &mut governor,
        tile_scheduler: &mut tile_scheduler,
    };
    execute_prepared_pipeline(&mut rt, &batch_cfg, &ml_opts, &prepared_jobs)
}

pub(crate) fn export_active_batch_pipeline_output(
    engine_handle: u64,
    title: &str,
    locale_currency: Option<[u8; 3]>,
    locale_hint_dmy: Option<bool>,
) -> Result<(PipelineOutput, Vec<Vec<u8>>), macrodoc_engine::VaultOpError> {
    let eng = lock_unpoisoned(engine_registry())
        .get(&engine_handle)
        .cloned()
        .ok_or_else(|| {
            macrodoc_engine::VaultOpError::InvalidIdentifier("unknown engine handle".to_owned())
        })?;
    let active_batch = *lock_unpoisoned(&eng.active_batch_session_id);
    let previews_webp: Vec<Vec<u8>> = {
        let mut pages_guard = lock_unpoisoned(&eng.pages);
        let target_batch =
            active_batch.filter(|b| pages_guard.values().any(|p| p.batch_session_id == *b));
        let mut ordered: Vec<(u64, u64)> = pages_guard
            .iter()
            .filter_map(|(&id, p)| match target_batch {
                Some(b) if p.batch_session_id == b => Some((p.order_index, id)),
                None => Some((p.order_index, id)),
                _ => None,
            })
            .collect();
        ordered.sort_unstable();
        let mut out = Vec::with_capacity(ordered.len());
        for (_, id) in ordered {
            let Some(p) = pages_guard.get_mut(&id) else {
                continue;
            };
            if p.thumbnail_rgba.is_none() {
                let (thumb_rgba, thumb_w, thumb_h) = render_dewarped_thumbnail_rgba8(
                    &p.proxy_rgb8,
                    [p.proxy_w, p.proxy_h],
                    [p.src_w, p.src_h],
                    &p.grid,
                    &p.illum,
                    p.profile,
                );
                p.thumbnail_rgba = Some(Arc::new(thumb_rgba));
                p.thumb_w = thumb_w;
                p.thumb_h = thumb_h;
            }
            if let Some(rgba) = p.thumbnail_rgba.as_ref()
                && p.thumb_w > 0
                && p.thumb_h > 0
            {
                let mut rgb8 = Vec::with_capacity((p.thumb_w as usize) * (p.thumb_h as usize) * 3);
                for px in rgba.as_chunks::<4>().0 {
                    rgb8.push(px[0]);
                    rgb8.push(px[1]);
                    rgb8.push(px[2]);
                }
                let webp =
                    encode_webp_preview_lossless(&rgb8, p.thumb_w, p.thumb_h).map_err(|e| {
                        macrodoc_engine::VaultOpError::Unavailable(format!(
                            "page preview webp encode: {e}"
                        ))
                    })?;
                out.push(webp);
            }
        }
        out
    };
    let out =
        export_engine_batch(&eng, title, locale_currency, locale_hint_dmy).map_err(
            |e| match e {
                PipelineError::EmptyPages => macrodoc_engine::VaultOpError::InvalidConfig(
                    "no captured pages in active batch".to_owned(),
                ),
                other => macrodoc_engine::VaultOpError::Unavailable(format!(
                    "batch export failed: {other}"
                )),
            },
        )?;
    Ok((out, previews_webp))
}

pub(crate) fn clear_engine_active_batch(engine_handle: u64) {
    let Some(eng) = lock_unpoisoned(engine_registry())
        .get(&engine_handle)
        .cloned()
    else {
        return;
    };
    let active_batch = *lock_unpoisoned(&eng.active_batch_session_id);
    if let Some(b) = active_batch {
        eng.clear_batch_internal(b);
    }
    let remaining_ids: Vec<u64> = lock_unpoisoned(&eng.pages).keys().copied().collect();
    if active_batch.is_none() && !remaining_ids.is_empty() {
        let removed: Vec<StoredPage> = {
            let mut map = lock_unpoisoned(&eng.pages);
            remaining_ids
                .into_iter()
                .filter_map(|id| map.remove(&id))
                .collect()
        };
        for page in removed {
            for h in page.source.spool_handles() {
                eng.spool.remove(h).ok();
            }
        }
    }
}
