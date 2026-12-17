// SPDX-License-Identifier: MPL-2.0

//! `PP-OCRv5_mobile_det` text detector (`[1, 3, 960, 960]` `f32`) and DBNet connected-component
//! reading-order box extraction.

use macrodoc_imaging::Sha256Digest;
use ort::session::{RunOptions, Session};
use ort::value::Tensor;

use crate::model_registry::OnnxModelKind;
use crate::ort_runtime::{
    DEFAULT_ARENA_SHRINKAGE_SPEC, OrtRuntimeConfig, load_verified_onnx_session_from_root,
    make_arena_shrinkage_run_options,
};

use super::{OCR_DET_INPUT_HW, OcrPipelineError, map_ort_err};

/// Real `ort::Session` runner for `PP-OCRv5_mobile_det` (`[1, 3, 960, 960]` `f32`).
pub struct OcrDetSession {
    session: Session,
    run_options: RunOptions,
}

impl OcrDetSession {
    pub fn load(
        cfg: &OrtRuntimeConfig,
        expected_sha256: Option<&Sha256Digest>,
    ) -> Result<Self, OcrPipelineError> {
        let session = load_verified_onnx_session_from_root(
            cfg,
            OnnxModelKind::PpOcrV5MobileDet,
            None,
            expected_sha256,
        )
        .map_err(map_ort_err)?;
        let run_options =
            make_arena_shrinkage_run_options(DEFAULT_ARENA_SHRINKAGE_SPEC).map_err(map_ort_err)?;
        Ok(Self {
            session,
            run_options,
        })
    }

    /// Runs `PP-OCRv5_mobile_det` on `[1, 3, 960, 960]` `[0, 1]` RGB CHW `f32`, applying
    /// `inference.yml` BGR reordering and ImageNet normalization, and returns `[x0, y0, x1, y1]`
    /// unclipped text bounding boxes in `[0..page_w, 0..page_h]` reading order.
    pub fn detect_boxes_from_chw_960(
        &mut self,
        rgb_chw_960: &[f32],
        page_w: u32,
        page_h: u32,
        prob_threshold: f32,
    ) -> Result<Vec<[u32; 4]>, OcrPipelineError> {
        let (h, w) = OCR_DET_INPUT_HW;
        let plane = h * w;
        let expected_len = 3 * plane;
        if rgb_chw_960.len() != expected_len {
            return Err(OcrPipelineError::OrtConfig(format!(
                "PP-OCRv5_mobile_det expected {expected_len} floats, got {}",
                rgb_chw_960.len()
            )));
        }

        // Convert [0,1] RGB CHW -> ImageNet-normalized BGR CHW (`PaddleOCR DetResize + NormalizeImage`).
        // `PP-OCRv5_mobile_det` inference.yml defines mean=[0.485, 0.456, 0.406], std=[0.229, 0.224, 0.225]
        // on BGR channels (b=c0, g=c1, r=c2).
        let mut det_bgr = vec![0.0f32; expected_len];
        let means = [0.485f32, 0.456f32, 0.406f32];
        let stds = [0.229f32, 0.224f32, 0.225f32];
        for i in 0..plane {
            let r = rgb_chw_960[i];
            let g = rgb_chw_960[plane + i];
            let b = rgb_chw_960[2 * plane + i];
            det_bgr[i] = (b - means[0]) / stds[0];
            det_bgr[plane + i] = (g - means[1]) / stds[1];
            det_bgr[2 * plane + i] = (r - means[2]) / stds[2];
        }

        let input_tensor = Tensor::<f32>::from_array(([1usize, 3, h, w], det_bgr))
            .map_err(|e| OcrPipelineError::OrtConfig(format!("{e}")))?;
        let outputs = self
            .session
            .run_with_options(ort::inputs![input_tensor], &self.run_options)
            .map_err(|e| OcrPipelineError::OrtConfig(format!("{e}")))?;
        if outputs.len() == 0 {
            return Ok(Vec::new());
        }

        let (shape, probs) = outputs[0]
            .try_extract_tensor::<f32>()
            .map_err(|e| OcrPipelineError::OrtConfig(format!("{e}")))?;
        let map_h = shape
            .get(shape.len().saturating_sub(2))
            .copied()
            .unwrap_or(h as i64) as usize;
        let map_w = shape.last().copied().unwrap_or(w as i64) as usize;
        if map_h == 0 || map_w == 0 || probs.len() < map_h * map_w {
            return Ok(Vec::new());
        }

        Ok(extract_connected_text_boxes(
            &probs[..map_h * map_w],
            map_w,
            map_h,
            page_w,
            page_h,
            prob_threshold,
        ))
    }
}

pub(super) fn extract_connected_text_boxes(
    prob_map: &[f32],
    map_w: usize,
    map_h: usize,
    page_w: u32,
    page_h: u32,
    thresh: f32,
) -> Vec<[u32; 4]> {
    let mut visited = vec![false; map_w * map_h];
    let mut boxes = Vec::new();
    let mut stack = Vec::new();
    let sx = (page_w as f32) / (map_w as f32);
    let sy = (page_h as f32) / (map_h as f32);

    for y in 0..map_h {
        for x in 0..map_w {
            let start = y * map_w + x;
            if visited[start] || prob_map[start] < thresh {
                continue;
            }
            visited[start] = true;
            stack.push((x, y));
            let (area, min_x, min_y, max_x, max_y) =
                flood_fill_text_component(prob_map, map_w, map_h, thresh, &mut visited, &mut stack);

            if area >= 6 {
                // Canonical DBNet (`DBPostProcess`, `unclip_ratio = 1.5`): expand the shrunk
                // probability component by `area * unclip_ratio / perimeter` in map space before
                // scaling to document pixels so ascenders, caps, and serifs are never clipped.
                let comp_w = (max_x - min_x + 1) as f32;
                let comp_h = (max_y - min_y + 1) as f32;
                let unclip = (comp_w * comp_h * 1.5) / (2.0 * (comp_w + comp_h));
                let raw_x0 = (min_x as f32 * sx).floor() as u32;
                let raw_y0 = (min_y as f32 * sy).floor() as u32;
                let raw_x1 = ((max_x as f32 + 1.0) * sx).ceil().min(page_w as f32) as u32;
                let raw_y1 = ((max_y as f32 + 1.0) * sy).ceil().min(page_h as f32) as u32;
                if raw_x1 > raw_x0 + 4 && raw_y1 > raw_y0 + 4 {
                    let pad_x = (unclip * sx).round().max(6.0) as u32;
                    let pad_y = (unclip * sy).round().max(4.0) as u32;
                    let x0 = raw_x0.saturating_sub(pad_x);
                    let y0 = raw_y0.saturating_sub(pad_y);
                    let x1 = (raw_x1 + pad_x).min(page_w);
                    let y1 = (raw_y1 + pad_y).min(page_h);
                    boxes.push([x0, y0, x1, y1]);
                }
            }
        }
    }

    // Reading order: top-to-bottom bands (quantized by 16 px), then left-to-right.
    boxes.sort_by_key(|b| (b[1] / 16, b[0]));
    boxes
}

fn flood_fill_text_component(
    prob_map: &[f32],
    map_w: usize,
    map_h: usize,
    thresh: f32,
    visited: &mut [bool],
    stack: &mut Vec<(usize, usize)>,
) -> (usize, usize, usize, usize, usize) {
    let mut min_x = usize::MAX;
    let mut min_y = usize::MAX;
    let mut max_x = 0usize;
    let mut max_y = 0usize;
    let mut area = 0usize;
    while let Some((cx, cy)) = stack.pop() {
        area += 1;
        min_x = min_x.min(cx);
        min_y = min_y.min(cy);
        max_x = max_x.max(cx);
        max_y = max_y.max(cy);
        for (nx, ny) in [
            (cx.wrapping_sub(1), cy),
            (cx + 1, cy),
            (cx, cy.wrapping_sub(1)),
            (cx, cy + 1),
        ] {
            if nx >= map_w || ny >= map_h {
                continue;
            }
            let nidx = ny * map_w + nx;
            if !visited[nidx] && prob_map[nidx] >= thresh {
                visited[nidx] = true;
                stack.push((nx, ny));
            }
        }
    }
    (area, min_x, min_y, max_x, max_y)
}
