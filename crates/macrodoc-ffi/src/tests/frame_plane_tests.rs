// SPDX-License-Identifier: MPL-2.0

use std::io::{Read, Seek, SeekFrom};
use std::os::fd::AsRawFd;

use crate::frame_plane::{MacrodocExternalFrame, waiting_for_next_page};

use super::{
    TempTestDir, TestFrameEngine, TestHardwareSurface, copy_mapped_rgba, create_engine_raw,
    fill_rgb_rect, make_nv12_frame, render_pdf_page_count, rgb_to_nv12, seal_import_fd_hpke,
    synthesize_document_nv12,
};

fn exercise_redewarp_and_thumbnails(eng: &TestFrameEngine, page_id: u64) {
    let (rc, ptr_a, tw, th) = eng.map_thumbnail(page_id);
    assert_eq!(rc, 0);
    assert!(!ptr_a.is_null() && tw == 180 && th == 240);
    let thumb_a = copy_mapped_rgba(ptr_a, (tw * th * 4) as usize);
    assert!(
        thumb_a
            .as_chunks::<4>()
            .0
            .iter()
            .any(|px| px[0] != thumb_a[0])
    );
    assert_eq!(eng.release_thumbnail(page_id), 0);

    let override_quad = [0.08f32, 0.08, 0.92, 0.08, 0.08, 0.92, 0.92, 0.92];
    assert_eq!(eng.redewarp(page_id, Some(&override_quad), 1), 0);
    let (min_det_j, simple, prof) = eng.page_warp_stats(page_id).unwrap();
    assert!(min_det_j >= 0.15);
    assert!(simple);
    assert_eq!(prof, macrodoc_imaging::CaptureProfile::ProfileBForensic);

    let (rc_b, ptr_b, tw_b, th_b) = eng.map_thumbnail(page_id);
    assert_eq!(rc_b, 0);
    let thumb_b = copy_mapped_rgba(ptr_b, (tw_b * th_b * 4) as usize);
    assert_ne!(
        thumb_a, thumb_b,
        "Profile B redewarp should update thumbnail"
    );
    assert_eq!(eng.release_thumbnail(page_id), 0);
    assert_eq!(eng.redewarp(page_id, None, 0), 0);
}

fn exercise_share_hpke_fd_roundtrip(tmp: &TempTestDir) {
    let kp = macrodoc_vault::HpkeKeypair::generate();
    let pk = kp.public_key_bytes();
    let src_path = tmp.join("share_in.bin");
    let dst_hpke_path = tmp.join("share_out.hpke");
    std::fs::write(&src_path, b"%PDF-1.7-test-payload").unwrap();
    let src_f = std::fs::File::open(&src_path).unwrap();
    let mut dst_hpke_f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .read(true)
        .write(true)
        .open(&dst_hpke_path)
        .unwrap();
    assert_eq!(
        seal_import_fd_hpke(src_f.as_raw_fd(), &pk, dst_hpke_f.as_raw_fd()),
        0
    );
    dst_hpke_f.seek(SeekFrom::Start(0)).unwrap();
    let mut hpke_blob = Vec::new();
    dst_hpke_f.read_to_end(&mut hpke_blob).unwrap();
    assert_eq!(
        kp.open_stream(&hpke_blob).unwrap(),
        b"%PDF-1.7-test-payload"
    );
}

#[test]
fn exercises_c_abi_frame_plane_redewarp_and_hpke_fd() {
    let tmp = TempTestDir::new("macrodoc_ffi_test");
    let (w, h) = (1280u32, 960u32);
    let (y_plane, uv_plane) = synthesize_document_nv12(w, h);
    let surf = TestHardwareSurface::new_nv12(w, h, &y_plane, &uv_plane);
    let eng = TestFrameEngine::new(tmp.path());

    let gyro = [0.01f32, 0.01, 0.0];
    let grav = [0.0f32, 0.0, 9.81];
    eng.push_imu(1_000_000, &gyro, &grav);
    eng.push_imu(6_000_000, &gyro, &grav);

    let null_frame = make_nv12_frame(std::ptr::null(), w, h, 6_000_000);
    // Null hardware buffer pointer MUST fail closed (-2), never pass through synthetically
    assert_eq!(eng.analyze_viewfinder(&null_frame).0, -2);

    let frame = make_nv12_frame(surf.as_ptr(), w, h, 6_000_000);
    let (rc, hud) = eng.analyze_viewfinder(&frame);
    assert_eq!(rc, 0);
    assert!(hud.doc_confidence > 0.45);
    assert!(hud.focus_mtf_center > 0.05);
    assert!(hud.shadow_range_ratio > 0.5);
    assert!(hud.auto_shutter_green);
    assert!(hud.two_page_book_detected);

    let (rc1, page_id) = eng.submit_still(10, &frame);
    assert_eq!(rc1, 0);
    assert!(page_id >= 1);
    let (rc2, page_id2) = eng.submit_still(10, &frame);
    assert_eq!(rc2, 0);
    assert!(page_id2 > page_id);

    let oversize_nv12 = MacrodocExternalFrame {
        width: 18000,
        height: 16000,
        crop_w: 18000,
        crop_h: 16000,
        ..frame
    };
    assert_eq!(eng.submit_still(10, &oversize_nv12).0, -3);

    exercise_redewarp_and_thumbnails(&eng, page_id);
    exercise_share_hpke_fd_roundtrip(&tmp);

    let pdf_bytes = eng.export_pdf_bytes(&tmp.join("export.pdf"), "FFI Export Doc");
    assert_eq!(render_pdf_page_count(pdf_bytes), 2);
    eng.notify_pressure(1_536 * 1024 * 1024, 1);
}

#[test]
fn frame_format_hint_is_validated_and_auto_shutter_latches_after_capture() {
    let tmp = TempTestDir::new("macrodoc_ffi_format_hint");
    let (w, h) = (1280u32, 960u32);
    let (y, uv) = synthesize_document_nv12(w, h);
    let surf = TestHardwareSurface::new_nv12(w, h, &y, &uv);
    let frame = make_nv12_frame(surf.as_ptr(), w, h, 6_000_000);

    assert!(create_engine_raw(std::ptr::null()).is_null());
    assert!(create_engine_raw(c"".as_ptr()).is_null());
    let eng = TestFrameEngine::new(tmp.path());

    // Unknown format values (including retired 2=P010, 3=RAW16, 99) are rejected.
    for invalid_fmt in [2u32, 3u32, 99u32] {
        let unknown = MacrodocExternalFrame {
            format: invalid_fmt,
            ..frame
        };
        assert_eq!(eng.analyze_viewfinder(&unknown).0, -2);
        assert_eq!(eng.submit_still(1, &unknown).0, -2);
    }

    let steady = [0.01f32, 0.01, 0.0];
    let tremor = [0.12f32, 0.12, 0.0];
    let moving = [0.9f32, 0.9, 0.0];
    let grav = [0.0f32, 0.0, 9.81];
    eng.push_imu(1_000_000, &steady, &grav);
    eng.push_imu(6_000_000, &steady, &grav);
    let (rc, hud) = eng.analyze_viewfinder(&frame);
    assert_eq!(rc, 0);
    assert!(hud.auto_shutter_green);

    assert_eq!(eng.submit_still(1, &frame).0, 0);
    // The same page is still steady in view: the gate must not fire a second capture.
    let (rc, hud) = eng.analyze_viewfinder(&frame);
    assert_eq!(rc, 0);
    assert!(!hud.auto_shutter_green);
    assert!(waiting_for_next_page(eng.raw_handle()));

    // Hand tremor closes the gate but must not re-arm it for the same page.
    eng.push_imu(7_000_000, &tremor, &grav);
    assert!(!eng.analyze_viewfinder(&frame).1.auto_shutter_green);
    eng.push_imu(8_000_000, &steady, &grav);
    eng.push_imu(9_000_000, &steady, &grav);
    let (rc, hud) = eng.analyze_viewfinder(&frame);
    assert_eq!(rc, 0);
    assert!(!hud.auto_shutter_green);

    // Moving away re-arms the gate, and the next steady framing fires again.
    eng.push_imu(11_000_000, &moving, &grav);
    let (rc, hud) = eng.analyze_viewfinder(&frame);
    assert_eq!(rc, 0);
    assert!(!hud.auto_shutter_green);
    assert!(!waiting_for_next_page(eng.raw_handle()));
    eng.push_imu(16_000_000, &steady, &grav);
    eng.push_imu(21_000_000, &steady, &grav);
    let (rc, hud) = eng.analyze_viewfinder(&frame);
    assert_eq!(rc, 0);
    assert!(hud.auto_shutter_green);
}

#[test]
fn landscape_sensor_frame_becomes_an_upright_portrait_page() {
    let tmp = TempTestDir::new("macrodoc_ffi_upright");
    let (w, h) = (1280u32, 960u32);
    let mut y = vec![225u8; (w * h) as usize];
    // Dark block near the sensor's top-left corner: the top-right of a portrait-held page.
    for row in 140..300 {
        y[row * w as usize + 180..][..200].fill(20);
    }
    let uv = vec![128u8; (w * h / 2) as usize];
    let surf = TestHardwareSurface::new_nv12(w, h, &y, &uv);
    let eng = TestFrameEngine::new(tmp.path());
    let (rc, page) = eng.submit_still(1, &make_nv12_frame(surf.as_ptr(), w, h, 6_000_000));
    assert_eq!(rc, 0);
    let (rc, ptr, tw, th) = eng.map_thumbnail(page);
    assert_eq!(rc, 0);
    assert!(th > tw, "page must be portrait, got {tw}x{th}");
    let rgba = copy_mapped_rgba(ptr, (tw * th * 4) as usize);
    assert_eq!(eng.release_thumbnail(page), 0);
    let mut dark = [0u32; 4]; // top-left, top-right, bottom-left, bottom-right
    for (i, px) in rgba.as_chunks::<4>().0.iter().enumerate() {
        let (x, y) = (i as u32 % tw, i as u32 / tw);
        dark[((y >= th / 2) as usize) * 2 + (x >= tw / 2) as usize] += u32::from(px[0] < 128);
    }
    let [tl, tr, bl, br] = dark;
    assert!(
        tr > 0 && tr > 4 * tl.max(bl).max(br),
        "dark counts {dark:?}"
    );
}

#[test]
fn dark_noisy_frame_does_not_open_the_shutter_gate() {
    let tmp = TempTestDir::new("macrodoc_ffi_dark_frame");
    let (w, h) = (1280u32, 960u32);
    let y: Vec<u8> = (0..w * h).map(|i| 20 + (i * 7919 % 31) as u8).collect();
    let uv = vec![128u8; (w * h / 2) as usize];
    let surf = TestHardwareSurface::new_nv12(w, h, &y, &uv);
    let frame = make_nv12_frame(surf.as_ptr(), w, h, 6_000_000);
    let (rc, hud) = TestFrameEngine::new(tmp.path()).analyze_viewfinder(&frame);
    assert_eq!(rc, 0);
    assert!(!hud.auto_shutter_green);
}

#[test]
fn shutter_gate_tolerates_hand_tremor_but_not_settling_motion() {
    let tmp = TempTestDir::new("macrodoc_ffi_tremor_gate");
    let (w, h) = (1280u32, 960u32);
    let (y, uv) = synthesize_document_nv12(w, h);
    let surf = TestHardwareSurface::new_nv12(w, h, &y, &uv);
    let frame = make_nv12_frame(surf.as_ptr(), w, h, 6_000_000);
    let grav = [0.0f32, 0.0, 9.81];
    let step_ns = 5_000_000u64;

    // 9 Hz tremor of 0.04 rad/s peaks at 2.3 rad/s^2 between adjacent 200 Hz samples.
    let eng = TestFrameEngine::new(tmp.path());
    for i in 1..=120u64 {
        let t_s = i as f32 * 0.005;
        let gyro = [0.04 * (std::f32::consts::TAU * 9.0 * t_s).sin(), 0.0, 0.0];
        eng.push_imu(i * step_ns, &gyro, &grav);
        if i > 20 && i % 7 == 0 {
            assert!(eng.analyze_viewfinder(&frame).1.auto_shutter_green, "i={i}");
        }
    }

    // Slowing from 0.35 to 0.05 rad/s in 100 ms passes the rate limit but is still settling.
    let eng = TestFrameEngine::new(tmp.path());
    for i in 0..=20u64 {
        let gyro = [0.35 - 0.015 * i as f32, 0.0, 0.0];
        eng.push_imu((i + 1) * step_ns, &gyro, &grav);
    }
    let (rc, hud) = eng.analyze_viewfinder(&frame);
    assert_eq!(rc, 0);
    assert!(hud.post_ois_omega_rad_s < 0.08);
    assert!(!hud.auto_shutter_green);
}

#[test]
fn mapped_thumbnail_pointer_stays_valid_across_concurrent_clear_batch_until_released() {
    let tmp = TempTestDir::new("macrodoc_ffi_thumb_pin");
    let (w, h) = (640u32, 480u32);
    let (y, uv) = synthesize_document_nv12(w, h);
    let surf = TestHardwareSurface::new_nv12(w, h, &y, &uv);
    let eng = TestFrameEngine::new(tmp.path());

    let frame = make_nv12_frame(surf.as_ptr(), w, h, 6_000_000);
    let (rc, page_id) = eng.submit_still(1, &frame);
    assert_eq!(rc, 0);
    assert!(page_id > 0);

    let (rc, rgba_ptr, tw, th) = eng.map_thumbnail(page_id);
    assert_eq!(rc, 0);
    assert!(!rgba_ptr.is_null() && tw > 0 && th > 0);
    let len = (tw as usize) * (th as usize) * 4;
    let before = copy_mapped_rgba(rgba_ptr, len);

    // Clearing the batch while the thumbnail is mapped must NOT free the backing buffer.
    assert_eq!(eng.clear_batch(1), 0);
    let after = copy_mapped_rgba(rgba_ptr, len);
    assert_eq!(after, before);

    // Releasing the pinned thumbnail succeeds cleanly once, then reports -2 on double release.
    assert_eq!(eng.release_thumbnail(page_id), 0);
    assert_eq!(eng.release_thumbnail(page_id), -2);
}

#[test]
fn batch_isolation_and_clear_batch_prevents_cross_batch_leakage() {
    let tmp = TempTestDir::new("macrodoc_ffi_batch_iso");
    let (w, h) = (640u32, 480u32);
    let (y, uv) = synthesize_document_nv12(w, h);
    let surf = TestHardwareSurface::new_nv12(w, h, &y, &uv);
    let eng = TestFrameEngine::new(tmp.path());
    let frame = make_nv12_frame(surf.as_ptr(), w, h, 6_000_000);

    assert_eq!(eng.submit_still(101, &frame).0, 0);
    let _b1 = eng.export_pdf_bytes(&tmp.join("b1.pdf"), "Batch 1");

    // Batch 102 must contain ONLY 1 page (not Batch 101!)
    assert_eq!(eng.submit_still(102, &frame).0, 0);
    let b2 = eng.export_pdf_bytes(&tmp.join("b2.pdf"), "Batch 2");
    assert_eq!(
        render_pdf_page_count(b2),
        1,
        "Batch 2 must NOT include Batch 1 pages"
    );

    // Un-exported Batch 201 followed by Batch 202 -> Batch 202 exports only 1 page.
    assert_eq!(eng.submit_still(201, &frame).0, 0);
    assert_eq!(eng.submit_still(202, &frame).0, 0);
    let pdf3_path = tmp.join("b202.pdf");
    let b3 = eng.export_pdf_bytes(&pdf3_path, "Batch 202");
    assert_eq!(
        render_pdf_page_count(b3),
        1,
        "Active batch 202 must isolate from 201"
    );
    assert_eq!(eng.clear_batch(201), 0);

    // Export must not drop the batch: a failed vault commit re-exports without recapture.
    let pdf3_f = std::fs::OpenOptions::new()
        .create(true)
        .truncate(true)
        .read(true)
        .write(true)
        .open(&pdf3_path)
        .unwrap();
    assert_eq!(eng.export_pdf_to_fd("Batch 202", pdf3_f.as_raw_fd()), 0);
    for batch in [101, 102, 202] {
        assert_eq!(eng.clear_batch(batch), 0);
    }
    assert_eq!(eng.export_pdf_to_fd("Batch 202", pdf3_f.as_raw_fd()), -2);
}

#[test]
fn ink_overlap_hard_refuses_while_margin_thumb_and_glare_override_succeed() {
    let tmp = TempTestDir::new("macrodoc_ffi_sc04");
    let (w, h) = (640u32, 480u32);
    let (wu, hu) = (w as usize, h as usize);

    // Case 1: Thumb touching dark ink on bright white paper -> HUD flags ink overlap & capture returns -8.
    let mut rgb_ink_thumb = vec![240u8; wu * hu * 3];
    fill_rgb_rect(&mut rgb_ink_thumb, wu, 200..440, 160..220, [18, 18, 18]);
    fill_rgb_rect(&mut rgb_ink_thumb, wu, 240..360, 195..320, [215, 140, 100]);
    let (y_ink, uv_ink) = rgb_to_nv12(&rgb_ink_thumb, w, h);
    let surf_ink = TestHardwareSurface::new_nv12(w, h, &y_ink, &uv_ink);

    // Case 2: Margin-only warm-skin thumb far from ink -> warning flag set, capture succeeds (0).
    let mut rgb_margin_thumb = vec![240u8; wu * hu * 3];
    fill_rgb_rect(&mut rgb_margin_thumb, wu, 200..440, 200..260, [18, 18, 18]);
    fill_rgb_rect(&mut rgb_margin_thumb, wu, 0..32, 0..hu, [215, 140, 100]);
    let (y_margin, uv_margin) = rgb_to_nv12(&rgb_margin_thumb, w, h);
    let surf_margin = TestHardwareSurface::new_nv12(w, h, &y_margin, &uv_margin);

    // Case 3: Heavy specular glare (> 10%) -> capture override succeeds (0) & marks page glare_occluded.
    let mut rgb_glare = vec![200u8; wu * hu * 3];
    fill_rgb_rect(&mut rgb_glare, wu, 140..500, 120..360, [255, 255, 255]);
    let (y_glare, uv_glare) = rgb_to_nv12(&rgb_glare, w, h);
    let surf_glare = TestHardwareSurface::new_nv12(w, h, &y_glare, &uv_glare);

    let eng = TestFrameEngine::new(tmp.path());

    let f_ink = make_nv12_frame(surf_ink.as_ptr(), w, h, 6_000_000);
    let (rc, hud) = eng.analyze_viewfinder(&f_ink);
    assert_eq!(rc, 0);
    assert!(hud.thumb_touches_ink_moat);
    assert!(!hud.auto_shutter_green);
    assert_eq!(eng.submit_still(1, &f_ink), (-8, 0));

    let f_margin = make_nv12_frame(surf_margin.as_ptr(), w, h, 6_000_000);
    let (rc, hud) = eng.analyze_viewfinder(&f_margin);
    assert_eq!(rc, 0);
    assert!(!hud.thumb_touches_ink_moat);
    assert!(hud.margin_thumb_warning);
    let (rc_m, p_margin) = eng.submit_still(2, &f_margin);
    assert_eq!(rc_m, 0);
    assert!(p_margin >= 1);

    let f_glare = make_nv12_frame(surf_glare.as_ptr(), w, h, 6_000_000);
    let (rc, hud) = eng.analyze_viewfinder(&f_glare);
    assert_eq!(rc, 0);
    assert!(hud.glare_clipped_ratio > 0.10);
    let (rc_g, p_glare) = eng.submit_still(3, &f_glare);
    assert_eq!(rc_g, 0);
    assert!(eng.page_is_glare_occluded(p_glare).unwrap());
}
