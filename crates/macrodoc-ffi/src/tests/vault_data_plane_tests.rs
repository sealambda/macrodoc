// SPDX-License-Identifier: MPL-2.0

use super::{
    TempTestDir, TestFrameEngine, TestHardwareSurface, copy_mapped_rgba, make_nv12_frame,
    synthesize_document_nv12,
};

#[test]
fn hold_to_compare_and_imported_rgba8_ingest_work_pixel_aligned() {
    let tmp = TempTestDir::new("macrodoc_ffi_compare_img");
    let (w, h) = (640u32, 480u32);
    let (y_plane, uv_plane) = synthesize_document_nv12(w, h);
    let surf = TestHardwareSurface::new_nv12(w, h, &y_plane, &uv_plane);
    let eng = TestFrameEngine::new(tmp.path());

    let frame = make_nv12_frame(surf.as_ptr(), w, h, 6_000_000);
    let (rc, page_id) = eng.submit_still(1, &frame);
    assert_eq!(rc, 0);

    let (rc_b, ptr_b, wb, hb) = eng.map_compare(page_id, true);
    assert_eq!(rc_b, 0);
    let before = copy_mapped_rgba(ptr_b, (wb * hb * 4) as usize);
    let (rc_a, ptr_a, wa, ha) = eng.map_compare(page_id, false);
    assert_eq!(rc_a, 0);
    assert_eq!((wb, hb), (wa, ha));
    let after = copy_mapped_rgba(ptr_a, (wa * ha * 4) as usize);
    assert_ne!(
        before, after,
        "Before (unnormalized) and After (enhanced) must differ"
    );
    assert_eq!(eng.release_compare(page_id), 0);

    // Imported EXIF-stripped RGBA8 image flows into batch review & Hold-to-Compare.
    let mut img = vec![235u8; 320 * 240 * 4];
    for row in 40..200 {
        for col in 60..260 {
            let off = (row * 320 + col) * 4;
            if (row % 20) < 6 {
                img[off] = 24;
                img[off + 1] = 24;
                img[off + 2] = 24;
            }
            img[off + 3] = 255;
        }
    }
    let (rc_imp, imp_page) = eng.ingest_imported_rgba8(2, &img, 320, 240);
    assert_eq!(rc_imp, 0);
    assert!(imp_page > page_id);
    let (rc_ib, _p, iw, ih) = eng.map_compare(imp_page, true);
    assert_eq!(rc_ib, 0);
    assert!(iw > 0 && ih > 0);
    assert_eq!(eng.release_compare(imp_page), 0);
}
