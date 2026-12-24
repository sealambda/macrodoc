// SPDX-License-Identifier: MPL-2.0

use macrodoc_engine::{RotationDeg, rotate_rgb8_to_display_rgba8};
use macrodoc_ml::{DocSegOutput, build_docseg_ycrcb_hp};

use super::docseg_quad::apply_docseg_to_telemetry;
use super::glare::compute_glare_clipped_ratio;
use super::telemetry::compute_preview_telemetry;
use super::{VF_H, VF_W, resolve_ort_runtime_config};

#[test]
fn frame_plane_resolves_models_root_ahead_of_env_and_wires_docseg_math() {
    let _guard = crate::MODELS_ROOT_TEST_MUTEX.lock().unwrap();
    let tmp = std::env::temp_dir().join(format!("macrodoc_frame_plane_cv_{}", std::process::id()));
    std::fs::remove_dir_all(&tmp).ok();
    let models_root = tmp.join("models");
    std::fs::create_dir_all(&models_root).unwrap();

    let prev = crate::current_models_root();
    crate::macrodoc_control_set_models_root(models_root.to_string_lossy().into_owned()).unwrap();
    let cfg = resolve_ort_runtime_config();
    assert_eq!(
        cfg.models_root,
        Some(std::fs::canonicalize(&models_root).unwrap())
    );

    let ds = DocSegOutput {
        p_doc: {
            let mut m = vec![0.0f32; 120 * 160];
            for y in 15..105 {
                for x in 20..140 {
                    m[y * 160 + x] = 0.92;
                }
            }
            m
        },
        d_edge: vec![0.0f32; 2 * 120 * 160],
        p_finger: vec![0.0f32; 120 * 160],
    };
    let mut conf = 0.2;
    let mut thumb = false;
    let mut margin_warn = false;
    let mut quad = [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]];
    apply_docseg_to_telemetry(&ds, &mut conf, &mut thumb, &mut margin_warn, &mut quad);
    assert!(conf > 0.5);
    assert!(!thumb);
    assert!(!margin_warn);
    assert!(quad[0][0] > 0.05 && quad[1][0] < 0.95);

    if let Some(p) = prev {
        crate::macrodoc_control_set_models_root(p.to_string_lossy().into_owned()).ok();
    } else {
        *crate::models_root_lock().write().unwrap() = None;
        crate::bump_models_epoch();
    }
    std::fs::remove_dir_all(&tmp).ok();
}

fn point_in_convex_quad(poly: [[f32; 2]; 4], px: f32, py: f32) -> bool {
    (0..4).all(|e| {
        let a = poly[e];
        let b = poly[(e + 1) % 4];
        (b[0] - a[0]) * (py - a[1]) - (b[1] - a[1]) * (px - a[0]) >= 0.0
    })
}

#[test]
fn projective_tilted_trapezoid_corners_match_ground_truth() {
    let trap_gt = [
        [30.0f32, 16.0f32],
        [130.0f32, 24.0f32],
        [12.0f32, 106.0f32],
        [148.0f32, 96.0f32],
    ];
    let poly = [trap_gt[0], trap_gt[1], trap_gt[3], trap_gt[2]];
    let mut trap_p = vec![0.0f32; 120 * 160];
    for y in 0..120usize {
        for x in 0..160usize {
            if point_in_convex_quad(poly, x as f32 + 0.5, y as f32 + 0.5) {
                trap_p[y * 160 + x] = 0.95;
            }
        }
    }
    let trap_ds = DocSegOutput {
        p_doc: trap_p,
        d_edge: vec![0.0f32; 2 * 120 * 160],
        p_finger: vec![0.0f32; 120 * 160],
    };
    let (mut trap_conf, mut trap_thumb, mut trap_margin) = (0.0f32, false, false);
    let mut trap_quad = [[0.0f32; 2]; 4];
    apply_docseg_to_telemetry(
        &trap_ds,
        &mut trap_conf,
        &mut trap_thumb,
        &mut trap_margin,
        &mut trap_quad,
    );
    assert!(trap_conf > 0.5);
    for (i, &gt_pt) in trap_gt.iter().enumerate() {
        let pred_px = [trap_quad[i][0] * 160.0, trap_quad[i][1] * 120.0];
        let err_px = (pred_px[0] - gt_pt[0]).hypot(pred_px[1] - gt_pt[1]);
        assert!(
            err_px < 1.5,
            "corner {i} projective error {err_px:.2}px too high: pred={pred_px:?} gt={gt_pt:?}"
        );
    }
}

#[test]
fn build_docseg_ycrcb_hp_matches_expected_channel_packing() {
    let (w, h) = (32u32, 24u32);
    let mut rgb = vec![0u8; (w * h * 3) as usize];
    for y in 0..h {
        for x in 0..w {
            let off = ((y * w + x) * 3) as usize;
            rgb[off] = ((x * 17 + y * 31) % 256) as u8;
            rgb[off + 1] = ((x * 53 + y * 11 + 40) % 256) as u8;
            rgb[off + 2] = ((x * 7 + y * 67 + 90) % 256) as u8;
        }
    }
    let packed = build_docseg_ycrcb_hp(&rgb, w, h);
    assert_eq!(packed.len(), (w * h * 4) as usize);

    for y in 0..h as usize {
        let y_next = (y + 1).min(h as usize - 1);
        for x in 0..w as usize {
            let s = (y * w as usize + x) * 3;
            let sn = (y_next * w as usize + x) * 3;
            let (r, g, b) = (rgb[s] as i32, rgb[s + 1] as i32, rgb[s + 2] as i32);
            let (rn, gn, bn) = (rgb[sn] as i32, rgb[sn + 1] as i32, rgb[sn + 2] as i32);

            let y0 = ((77 * r + 150 * g + 29 * b) >> 8).clamp(0, 255);
            let cb = (((-43 * r - 85 * g + 128 * b) >> 8) + 128).clamp(0, 255);
            let cr = (((128 * r - 107 * g - 21 * b) >> 8) + 128).clamp(0, 255);
            let yn = ((77 * rn + 150 * gn + 29 * bn) >> 8).clamp(0, 255);
            let hp = ((y0 - yn).abs() * 4).clamp(0, 255);

            let o = (y * w as usize + x) * 4;
            assert_eq!(
                [packed[o], packed[o + 1], packed[o + 2], packed[o + 3]],
                [y0 as u8, cb as u8, cr as u8, hp as u8],
                "mismatch at ({x}, {y})"
            );
        }
    }
}

#[test]
fn preview_telemetry_no_false_positive_on_warm_paper_wood_desk_or_room() {
    let (w, h) = (VF_W, VF_H);
    let (wu, hu) = (w as usize, h as usize);

    // 1. Warm tungsten-lit white paper (245, 210, 175) with black ink lines — zero hands.
    let mut warm_paper = vec![0u8; wu * hu * 3];
    for px in warm_paper.as_chunks_mut::<3>().0 {
        *px = [245, 210, 175];
    }
    for y in 60..180 {
        if (y % 12) < 4 {
            for x in 50..270 {
                let off = (y * wu + x) * 3;
                warm_paper[off..off + 3].copy_from_slice(&[24, 20, 18]);
            }
        }
    }
    let t_warm = compute_preview_telemetry(&warm_paper, w, h);
    assert!(
        !t_warm.thumb_touches_ink_moat,
        "warm tungsten-lit white paper must not trip finger-overlaps-text"
    );
    assert!(!t_warm.margin_thumb_warning);

    // 2. White paper with dark drop-shadow sitting on an oak wood desk — zero hands.
    let mut wood_desk = vec![0u8; wu * hu * 3];
    for px in wood_desk.as_chunks_mut::<3>().0 {
        *px = [180, 128, 86];
    }
    // Dark drop-shadow rim around the sheet
    for y in 26..218 {
        for x in 36..288 {
            let off = (y * wu + x) * 3;
            wood_desk[off..off + 3].copy_from_slice(&[35, 32, 30]);
        }
    }
    // Bright paper interior with text lines
    for y in 30..210 {
        for x in 40..280 {
            let off = (y * wu + x) * 3;
            wood_desk[off..off + 3].copy_from_slice(&[238, 236, 232]);
        }
    }
    for y in 70..170 {
        if (y % 14) < 3 {
            for x in 70..250 {
                let off = (y * wu + x) * 3;
                wood_desk[off..off + 3].copy_from_slice(&[22, 22, 22]);
            }
        }
    }
    let t_wood = compute_preview_telemetry(&wood_desk, w, h);
    assert!(
        !t_wood.thumb_touches_ink_moat,
        "wood desk framing white paper with drop shadow must not trip finger-overlaps-text"
    );
    assert!(!t_wood.margin_thumb_warning);

    // 3. Empty warm indoor room (dark monitor + warm beige wall + bright window, no document).
    let mut room = vec![0u8; wu * hu * 3];
    for y in 0..hu {
        for x in 0..wu {
            let off = (y * wu + x) * 3;
            if y < 50 && x < 120 {
                room[off..off + 3].copy_from_slice(&[245, 245, 240]); // window
            } else if (80..200).contains(&y) && (90..260).contains(&x) {
                room[off..off + 3].copy_from_slice(&[28, 28, 30]); // dark monitor
            } else {
                room[off..off + 3].copy_from_slice(&[198, 152, 114]); // warm wall/desk
            }
        }
    }
    let t_room = compute_preview_telemetry(&room, w, h);
    assert!(!t_room.thumb_touches_ink_moat);
    assert!(!t_room.margin_thumb_warning);

    // 4. Authoritative DocSeg with zero finger pixels clears pre-set heuristic flags.
    let ds_clean = DocSegOutput {
        p_doc: vec![0.95f32; 120 * 160],
        d_edge: vec![0.0f32; 2 * 120 * 160],
        p_finger: vec![0.0f32; 120 * 160],
    };
    let mut conf = 0.5;
    let mut thumb = true;
    let mut margin = true;
    let mut quad = [[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]];
    apply_docseg_to_telemetry(&ds_clean, &mut conf, &mut thumb, &mut margin, &mut quad);
    assert!(
        !thumb,
        "DocSeg with p_finger=0 must clear heuristic thumb flag"
    );
    assert!(
        !margin,
        "DocSeg with p_finger=0 must clear heuristic margin warning"
    );
}

#[test]
fn rotate_rgb8_to_display_90_cw_and_glare_ratio_work_cleanly() {
    let (src_w, src_h) = (64u32, 48u32);
    let mut sensor = vec![10u8; (src_w * src_h * 3) as usize];
    // Bottom-left in landscape sensor (x=0, y=47) maps to top-left (dx=0, dy=0) in 90-deg CW portrait.
    let off = (47 * src_w) as usize * 3;
    sensor[off..off + 3].copy_from_slice(&[250, 20, 30]);

    let (portrait, pw, ph) =
        rotate_rgb8_to_display_rgba8(&sensor, src_w, src_h, RotationDeg::Deg90);
    assert_eq!((pw, ph), (src_h, src_w));
    assert_eq!(&portrait[0..4], &[250, 20, 30, 255]);

    let bright = vec![255u8; (VF_W * VF_H * 3) as usize];
    assert!((compute_glare_clipped_ratio(&bright, VF_W, VF_H) - 1.0).abs() < 1e-6);
    let dim = vec![180u8; (VF_W * VF_H * 3) as usize];
    assert_eq!(compute_glare_clipped_ratio(&dim, VF_W, VF_H), 0.0);
}
