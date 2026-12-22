// SPDX-License-Identifier: MPL-2.0

//! Neural `DocSeg`/`UVDoc` corner & mesh math, total-least-squares quad refinement,
//! camera-to-document ROI projection, and aspect-matched dewarped thumbnail rendering.

use super::THUMB_MAX_DIM;
use macrodoc_engine::page_pipeline::grid_in_proxy_space;
use macrodoc_imaging::arap_solver::{
    ArapInputMesh, sample_homography_grid, solve_4corner_homography,
};
use macrodoc_imaging::tile_pipeline::{RawImageView, TilePassAux, process_document_tile};
use macrodoc_imaging::{
    BackwardDisplacementGrid, CaptureProfile, EnhancementParams, IlluminationGrid, TileRect,
};

pub(crate) fn build_arap_mesh_from_quad(
    rows: usize,
    cols: usize,
    doc_w: u32,
    doc_h: u32,
    src_w: u32,
    src_h: u32,
    quad_uv: [[f32; 2]; 4],
) -> ArapInputMesh {
    let n = rows * cols;
    let mut world_3d = Vec::with_capacity(n);
    let [tl, tr, bl, br] = quad_uv;
    let sx_max = (src_w - 1) as f32;
    let sy_max = (src_h - 1) as f32;
    let dw_max = (doc_w - 1) as f32;
    let dh_max = (doc_h - 1) as f32;

    for r in 0..rows {
        let v = r as f32 / (rows - 1) as f32;
        for c in 0..cols {
            let u = c as f32 / (cols - 1) as f32;
            world_3d.push([u * dw_max, v * dh_max, 0.0]);
        }
    }

    let tl_px = [tl[0] * sx_max, tl[1] * sy_max];
    let tr_px = [tr[0] * sx_max, tr[1] * sy_max];
    let br_px = [br[0] * sx_max, br[1] * sy_max];
    let bl_px = [bl[0] * sx_max, bl[1] * sy_max];

    let cam_uv_init = if let Some(h) = solve_4corner_homography(tl_px, tr_px, br_px, bl_px) {
        sample_homography_grid(rows, cols, &h)
    } else {
        let mut fallback = Vec::with_capacity(n);
        for r in 0..rows {
            let v = r as f32 / (rows - 1) as f32;
            for c in 0..cols {
                let u = c as f32 / (cols - 1) as f32;
                let top_x = tl_px[0] * (1.0 - u) + tr_px[0] * u;
                let top_y = tl_px[1] * (1.0 - u) + tr_px[1] * u;
                let bot_x = bl_px[0] * (1.0 - u) + br_px[0] * u;
                let bot_y = bl_px[1] * (1.0 - u) + br_px[1] * u;
                fallback.push([top_x * (1.0 - v) + bot_x * v, top_y * (1.0 - v) + bot_y * v]);
            }
        }
        fallback
    };

    ArapInputMesh {
        rows,
        cols,
        world_3d,
        cam_uv_init,
        vertex_weights: vec![1.0; n],
        horiz_crease_prob: vec![0.0; (rows - 1) * cols],
        vert_crease_prob: vec![0.0; rows * (cols - 1)],
        textline_rows: vec![],
    }
}

pub(super) fn render_dewarped_thumbnail_rgba8(
    proxy_rgb8: &[u8],
    proxy_dims: [u32; 2],
    src_dims: [u32; 2],
    grid: &BackwardDisplacementGrid,
    illum: &IlluminationGrid,
    profile: CaptureProfile,
) -> (Vec<u8>, u32, u32) {
    let [proxy_w, proxy_h] = proxy_dims;
    let [src_w, src_h] = src_dims;
    let doc_w = grid.output_doc_width.max(2);
    let doc_h = grid.output_doc_height.max(2);
    let (tw, th) = if doc_w >= doc_h {
        let h = ((doc_h as u64 * THUMB_MAX_DIM as u64) / doc_w as u64).max(32) as u32;
        (THUMB_MAX_DIM, h)
    } else {
        let w = ((doc_w as u64 * THUMB_MAX_DIM as u64) / doc_h as u64).max(32) as u32;
        (w, THUMB_MAX_DIM)
    };

    // Map dense doc grid onto thumbnail dimensions so `process_document_tile` runs real gather + MRC!
    let thumb_grid = BackwardDisplacementGrid {
        output_doc_width: tw,
        output_doc_height: th,
        ..grid_in_proxy_space(grid, proxy_w, proxy_h, src_w, src_h)
    };
    let proxy_view = RawImageView {
        width: proxy_w,
        height: proxy_h,
        channels: 3,
        data: proxy_rgb8,
    };
    let params = EnhancementParams {
        profile,
        ..EnhancementParams::default()
    };
    let out = process_document_tile(
        proxy_view,
        &thumb_grid,
        illum,
        &params,
        TileRect {
            x: 0,
            y: 0,
            width: tw,
            height: th,
            halo_px: 0,
        },
        &TilePassAux::default(),
    );
    let mut rgba = Vec::with_capacity((tw * th * 4) as usize);
    for px in out.strip_rgb8.as_chunks::<3>().0 {
        rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
    }
    (rgba, tw, th)
}

pub(super) fn map_camera_roi_bbox_to_doc_norm(
    grid: &BackwardDisplacementGrid,
    src_w: u32,
    src_h: u32,
    cam_bbox_norm: [f32; 4],
) -> [f32; 4] {
    let x0 = cam_bbox_norm[0].min(cam_bbox_norm[2]).clamp(0.0, 1.0);
    let y0 = cam_bbox_norm[1].min(cam_bbox_norm[3]).clamp(0.0, 1.0);
    let x1 = cam_bbox_norm[0].max(cam_bbox_norm[2]).clamp(0.0, 1.0);
    let y1 = cam_bbox_norm[1].max(cam_bbox_norm[3]).clamp(0.0, 1.0);
    let cx0 = x0 * src_w.saturating_sub(1) as f32;
    let cy0 = y0 * src_h.saturating_sub(1) as f32;
    let cx1 = x1 * src_w.saturating_sub(1) as f32;
    let cy1 = y1 * src_h.saturating_sub(1) as f32;

    let gw = grid.width as usize;
    let gh = grid.height as usize;
    if gw < 2 || gh < 2 || grid.coords_xy.len() < gw * gh * 2 {
        return [x0, y0, x1, y1];
    }
    let mut min_u = 1.0f32;
    let mut min_v = 1.0f32;
    let mut max_u = 0.0f32;
    let mut max_v = 0.0f32;
    let mut hits = 0usize;
    let inv_w = 1.0 / (gw - 1) as f32;
    let inv_h = 1.0 / (gh - 1) as f32;

    for gy in (0..gh).step_by(2) {
        let v = gy as f32 * inv_h;
        for gx in (0..gw).step_by(2) {
            let off = (gy * gw + gx) * 2;
            let sx = grid.coords_xy[off];
            let sy = grid.coords_xy[off + 1];
            if sx >= cx0 && sx <= cx1 && sy >= cy0 && sy <= cy1 {
                let u = gx as f32 * inv_w;
                min_u = min_u.min(u);
                max_u = max_u.max(u);
                min_v = min_v.min(v);
                max_v = max_v.max(v);
                hits += 1;
            }
        }
    }
    if hits > 0 && max_u > min_u && max_v > min_v {
        [min_u, min_v, max_u, max_v]
    } else {
        [x0, y0, x1, y1]
    }
}
