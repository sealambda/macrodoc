// SPDX-License-Identifier: MPL-2.0

//! Shared test fixtures for `macrodoc-ffi`: RAII temp directories, C ABI engine wrapper,
//! platform hardware surface fixtures (`IOSurface` on macOS, `HostTestPlaneBuffer` on Linux),
//! synthetic NV12 document/barcode generators, and test vault/outbox bootstrap.

mod control_vault_tests;
mod frame_plane_tests;
mod golden_pdf_tests;
mod model_pack_tests;
mod vault_data_plane_tests;

use std::ffi::{CString, c_char, c_void};
use std::io::{Read, Seek, SeekFrom};
use std::os::fd::AsRawFd;
use std::path::{Path, PathBuf};
use std::ptr::NonNull;
use std::sync::Arc;

use crate::frame_plane::{
    MacrodocBytesSink, MacrodocEngineHandle, MacrodocExternalFrame, MacrodocHudTelemetry,
    MacrodocPixelFormat, macrodoc_engine_create, macrodoc_engine_destroy,
    macrodoc_frame_plane_analyze_viewfinder, macrodoc_frame_plane_clear_batch,
    macrodoc_frame_plane_export_active_batch_pdf_to_fd, macrodoc_frame_plane_ingest_imported_rgba8,
    macrodoc_frame_plane_map_page_compare_rgba8, macrodoc_frame_plane_map_page_thumbnail_rgba8,
    macrodoc_frame_plane_notify_system_pressure, macrodoc_frame_plane_push_imu_sample,
    macrodoc_frame_plane_redewarp_page, macrodoc_frame_plane_release_page_compare,
    macrodoc_frame_plane_release_page_thumbnail, macrodoc_frame_plane_seal_import_fd_hpke,
    macrodoc_frame_plane_set_page_barcode_hint, macrodoc_frame_plane_submit_still_capture,
    macrodoc_vault_read_page_preview_webp, macrodoc_vault_read_pdf_bytes,
};

struct TempTestDir(PathBuf);

impl TempTestDir {
    fn new(prefix: &str) -> Self {
        let path = std::env::temp_dir().join(format!("{prefix}_{}", std::process::id()));
        std::fs::remove_dir_all(&path).ok();
        std::fs::create_dir_all(&path).unwrap();
        Self(path)
    }

    fn path(&self) -> &Path {
        &self.0
    }

    fn join(&self, rel: impl AsRef<Path>) -> PathBuf {
        self.0.join(rel)
    }
}

impl Drop for TempTestDir {
    fn drop(&mut self) {
        std::fs::remove_dir_all(&self.0).ok();
    }
}

/// Copies the stored PDF, or the preview of `preview_page`, out of the C ABI sink.
#[expect(
    unsafe_code,
    reason = "Test helper invokes the exported C ABI vault read functions"
)]
fn read_vault_bytes(
    vault_root: &str,
    doc_id: &str,
    preview_page: Option<u32>,
) -> Result<Vec<u8>, i32> {
    unsafe extern "C" fn copy_to_vec(context: *mut c_void, bytes: *const u8, len: usize) {
        // SAFETY: `context` is the live `Vec` below.
        let out = unsafe { &mut *context.cast::<Vec<u8>>() };
        // SAFETY: `bytes` holds `len` readable bytes during this call.
        out.extend_from_slice(unsafe { std::slice::from_raw_parts(bytes, len) });
    }
    let root_c = CString::new(vault_root).unwrap();
    let id_c = CString::new(doc_id).unwrap();
    let mut out = Vec::<u8>::new();
    let context = (&raw mut out).cast::<c_void>();
    let (root, id) = (root_c.as_ptr(), id_c.as_ptr());
    let sink = Some(copy_to_vec as MacrodocBytesSink);
    let rc = match preview_page {
        // SAFETY: The strings are NUL-terminated and `context` is the `Vec` that the sink expects.
        None => unsafe { macrodoc_vault_read_pdf_bytes(root, id, context, sink) },
        // SAFETY: The same holds here.
        Some(page) => unsafe {
            macrodoc_vault_read_page_preview_webp(root, id, page, context, sink)
        },
    };
    if rc == 0 { Ok(out) } else { Err(rc) }
}

struct TestFrameEngine(NonNull<MacrodocEngineHandle>);

#[expect(
    unsafe_code,
    reason = "Test wrapper invokes exported C ABI frame-plane functions"
)]
impl TestFrameEngine {
    fn new(spool_dir: &Path) -> Self {
        let spool_c = CString::new(spool_dir.to_string_lossy().as_ref()).unwrap();
        // SAFETY: `spool_c` is a valid NUL-terminated UTF-8 path string.
        let eng = unsafe { macrodoc_engine_create(spool_c.as_ptr()) };
        Self(NonNull::new(eng).expect("engine creation failed"))
    }

    fn raw_handle(&self) -> u64 {
        self.0.as_ptr() as usize as u64
    }

    fn push_imu(&self, ts_ns: u64, gyro: &[f32; 3], grav: &[f32; 3]) {
        // SAFETY: `self.0` is a live engine handle and both arrays hold 3 `f32` values.
        unsafe {
            macrodoc_frame_plane_push_imu_sample(
                self.0.as_ptr(),
                ts_ns,
                gyro.as_ptr(),
                grav.as_ptr(),
            );
        }
    }

    fn analyze_viewfinder(&self, frame: &MacrodocExternalFrame) -> (i32, MacrodocHudTelemetry) {
        // SAFETY: `MacrodocHudTelemetry` is a C POD struct whose all-zero state is valid.
        let mut hud = unsafe { std::mem::zeroed::<MacrodocHudTelemetry>() };
        // SAFETY: `self.0`, `frame`, and `hud` are valid non-null pointers for this call.
        let rc =
            unsafe { macrodoc_frame_plane_analyze_viewfinder(self.0.as_ptr(), frame, &mut hud) };
        (rc, hud)
    }

    fn submit_still(&self, batch: u64, frame: &MacrodocExternalFrame) -> (i32, u64) {
        let mut page_id = 0u64;
        // SAFETY: `self.0`, `frame`, and `page_id` are valid pointers for this call.
        let rc = unsafe {
            macrodoc_frame_plane_submit_still_capture(self.0.as_ptr(), batch, frame, &mut page_id)
        };
        (rc, page_id)
    }

    fn redewarp(&self, page_id: u64, quad: Option<&[f32; 8]>, profile: u32) -> i32 {
        let (ptr, count) = match quad {
            Some(q) => (q.as_ptr(), 4usize),
            None => (std::ptr::null(), 0usize),
        };
        // SAFETY: `self.0` is live and `ptr` is either null (`count == 0`) or 4 xy pairs.
        unsafe { macrodoc_frame_plane_redewarp_page(self.0.as_ptr(), page_id, ptr, count, profile) }
    }

    fn map_thumbnail(&self, page_id: u64) -> (i32, *const u8, u32, u32) {
        let mut rgba_ptr: *const u8 = std::ptr::null();
        let mut tw = 0u32;
        let mut th = 0u32;
        // SAFETY: `self.0` and all out-pointers are valid for the duration of this call.
        let rc = unsafe {
            macrodoc_frame_plane_map_page_thumbnail_rgba8(
                self.0.as_ptr(),
                page_id,
                &mut rgba_ptr,
                &mut tw,
                &mut th,
            )
        };
        (rc, rgba_ptr, tw, th)
    }

    fn release_thumbnail(&self, page_id: u64) -> i32 {
        // SAFETY: `self.0` is a live engine handle.
        unsafe { macrodoc_frame_plane_release_page_thumbnail(self.0.as_ptr(), page_id) }
    }

    fn map_compare(&self, page_id: u64, show_original: bool) -> (i32, *const u8, u32, u32) {
        let mut rgba_ptr: *const u8 = std::ptr::null();
        let mut cw = 0u32;
        let mut ch = 0u32;
        // SAFETY: `self.0` and all out-pointers are valid for the duration of this call.
        let rc = unsafe {
            macrodoc_frame_plane_map_page_compare_rgba8(
                self.0.as_ptr(),
                page_id,
                show_original,
                &mut rgba_ptr,
                &mut cw,
                &mut ch,
            )
        };
        (rc, rgba_ptr, cw, ch)
    }

    fn release_compare(&self, page_id: u64) -> i32 {
        // SAFETY: `self.0` is a live engine handle.
        unsafe { macrodoc_frame_plane_release_page_compare(self.0.as_ptr(), page_id) }
    }

    fn ingest_imported_rgba8(
        &self,
        batch: u64,
        rgba8: &[u8],
        width: u32,
        height: u32,
    ) -> (i32, u64) {
        let mut page_id = 0u64;
        // SAFETY: `self.0` is live, `rgba8` holds `width * height * 4` bytes, and `page_id` is valid.
        let rc = unsafe {
            macrodoc_frame_plane_ingest_imported_rgba8(
                self.0.as_ptr(),
                batch,
                rgba8.as_ptr(),
                width,
                height,
                std::ptr::null(),
                &mut page_id,
            )
        };
        (rc, page_id)
    }

    fn clear_batch(&self, batch: u64) -> i32 {
        // SAFETY: `self.0` is a live engine handle.
        unsafe { macrodoc_frame_plane_clear_batch(self.0.as_ptr(), batch) }
    }

    fn export_pdf_to_fd(&self, title: &str, fd: i32) -> i32 {
        let title_c = CString::new(title).unwrap();
        // SAFETY: `self.0` is live, `title_c` is NUL-terminated, and `fd` is open writable.
        unsafe {
            macrodoc_frame_plane_export_active_batch_pdf_to_fd(
                self.0.as_ptr(),
                title_c.as_ptr(),
                fd,
            )
        }
    }

    fn export_pdf_bytes(&self, out_path: &Path, title: &str) -> Vec<u8> {
        let mut pdf_f = std::fs::OpenOptions::new()
            .create(true)
            .truncate(true)
            .read(true)
            .write(true)
            .open(out_path)
            .unwrap();
        assert_eq!(self.export_pdf_to_fd(title, pdf_f.as_raw_fd()), 0);
        pdf_f.seek(SeekFrom::Start(0)).unwrap();
        let mut bytes = Vec::new();
        pdf_f.read_to_end(&mut bytes).unwrap();
        bytes
    }

    fn notify_pressure(&self, rss_bytes: u64, thermal_state: u32) {
        // SAFETY: `self.0` is a live engine handle.
        unsafe {
            macrodoc_frame_plane_notify_system_pressure(self.0.as_ptr(), rss_bytes, thermal_state)
        }
    }

    fn page_warp_stats(
        &self,
        page_id: u64,
    ) -> Option<(f32, bool, macrodoc_imaging::CaptureProfile)> {
        // SAFETY: `self.0` is uniquely owned by this test wrapper and valid until `Drop`.
        unsafe { self.0.as_ref() }.page_warp_stats(page_id)
    }

    fn set_barcode_hint(&self, page_id: u64, bbox_norm: &[f32; 4]) -> i32 {
        // SAFETY: `self.0` is live, the strings are NUL-terminated, and `bbox_norm` holds 4 floats.
        unsafe {
            macrodoc_frame_plane_set_page_barcode_hint(
                self.0.as_ptr(),
                page_id,
                c"EAN_13".as_ptr(),
                c"4006381333931".as_ptr(),
                true,
                bbox_norm.as_ptr(),
            )
        }
    }

    fn page_has_barcode_hint(&self, page_id: u64) -> Option<bool> {
        // SAFETY: `self.0` is uniquely owned by this test wrapper and valid until `Drop`.
        unsafe { self.0.as_ref() }.page_has_barcode_hint(page_id)
    }

    fn page_is_glare_occluded(&self, page_id: u64) -> Option<bool> {
        // SAFETY: `self.0` is uniquely owned by this test wrapper and valid until `Drop`.
        unsafe { self.0.as_ref() }.page_is_glare_occluded(page_id)
    }

    fn set_pdf_timestamp_override(&self, ts: Option<i64>) {
        // SAFETY: `self.0` is uniquely owned by this test wrapper and valid until `Drop`.
        unsafe { self.0.as_ref() }.set_pdf_timestamp_override(ts);
    }
}

#[expect(
    unsafe_code,
    reason = "Releases test engine handle via exported C ABI macrodoc_engine_destroy"
)]
impl Drop for TestFrameEngine {
    fn drop(&mut self) {
        // SAFETY: `self.0` was created by `macrodoc_engine_create` and is destroyed once here.
        unsafe { macrodoc_engine_destroy(self.0.as_ptr()) };
    }
}

#[expect(
    unsafe_code,
    reason = "Tests null/empty path validation on exported C ABI macrodoc_engine_create"
)]
fn create_engine_raw(path: *const c_char) -> *mut MacrodocEngineHandle {
    // SAFETY: `macrodoc_engine_create` accepts null or a NUL-terminated C string.
    unsafe { macrodoc_engine_create(path) }
}

#[expect(
    unsafe_code,
    reason = "Tests exported C ABI macrodoc_frame_plane_seal_import_fd_hpke"
)]
fn seal_import_fd_hpke(src_fd: i32, pk: &[u8; 32], dst_fd: i32) -> i32 {
    // SAFETY: `src_fd` and `dst_fd` are open POSIX descriptors and `pk` is 32 bytes.
    unsafe { macrodoc_frame_plane_seal_import_fd_hpke(src_fd, pk.as_ptr(), dst_fd) }
}

#[expect(
    unsafe_code,
    reason = "Copies pinned RGBA thumbnail bytes returned by macrodoc_frame_plane_map_page_thumbnail_rgba8"
)]
fn copy_mapped_rgba(ptr: *const u8, len: usize) -> Vec<u8> {
    // SAFETY: Caller verified `ptr` was mapped by `map_thumbnail` and remains pinned.
    unsafe { std::slice::from_raw_parts(ptr, len) }.to_vec()
}

fn make_nv12_frame(ptr: *const c_void, w: u32, h: u32, ts_ns: u64) -> MacrodocExternalFrame {
    MacrodocExternalFrame {
        os_buffer_ptr: ptr,
        width: w,
        height: h,
        crop_x: 0,
        crop_y: 0,
        crop_w: w,
        crop_h: h,
        format: MacrodocPixelFormat::Nv12FullRange as u32,
        timestamp_ns: ts_ns,
        focal_length_px: 3100.0,
        rotation_deg: 0,
        flags: crate::frame_plane::FRAME_FLAG_AF_SETTLED
            | crate::frame_plane::FRAME_FLAG_CAPTURE_READY
            | crate::frame_plane::FRAME_FLAG_HAS_EXTERNAL_QUAD,
        external_quad_uv: [0.10, 0.10, 0.90, 0.10, 0.10, 0.90, 0.90, 0.90],
        external_doc_confidence: 0.96,
    }
}

fn render_pdf_page_count(pdf_bytes: Vec<u8>) -> usize {
    let parsed = hayro_syntax::Pdf::new(Arc::new(pdf_bytes)).unwrap();
    hayro::render_pdf(
        &parsed,
        0.5,
        hayro::hayro_interpret::InterpreterSettings::default(),
        &hayro::RenderSettings::default(),
        None,
    )
    .unwrap()
    .len()
}

/// Synthesizes a realistic document image (bright paper, dark desk border, sharp text-like bars,
/// and a center spine valley for landscape spreads) in NV12 (`Y` + interleaved `UV`).
fn synthesize_document_nv12(w: u32, h: u32) -> (Vec<u8>, Vec<u8>) {
    let mut y = vec![30u8; (w * h) as usize];
    let uv = vec![128u8; ((w / 2) * (h / 2) * 2) as usize];

    let x0 = w / 10;
    let x1 = (w * 9) / 10;
    let y0 = h / 10;
    let y1 = (h * 9) / 10;

    for row in y0..y1 {
        let row_off = (row * w) as usize;
        for col in x0..x1 {
            let mut luma = 238u8;
            // Landscape spine valley at center
            if w > h && (col as i32 - (w as i32 / 2)).abs() < (w as i32 / 40) {
                luma = 180;
            }
            // Crisp horizontal text-line bars inside page interior
            if row > y0 + h / 12 && row < y1 - h / 12 && (row % 28) < 8 && ((col / 14) % 3) != 0 {
                luma = 22;
            }
            y[row_off + col as usize] = luma;
        }
    }
    (y, uv)
}

fn rgb_to_nv12(rgb: &[u8], w: u32, h: u32) -> (Vec<u8>, Vec<u8>) {
    let wu = w as usize;
    let hu = h as usize;
    let mut y_plane = vec![0u8; wu * hu];
    let mut uv_plane = vec![128u8; (wu / 2) * (hu / 2) * 2];
    for y in 0..hu {
        for x in 0..wu {
            let off = (y * wu + x) * 3;
            let (r, g, b) = (rgb[off] as f32, rgb[off + 1] as f32, rgb[off + 2] as f32);
            y_plane[y * wu + x] = (0.299 * r + 0.587 * g + 0.114 * b)
                .round()
                .clamp(0.0, 255.0) as u8;
            if y % 2 != 0 || x % 2 != 0 {
                continue;
            }
            let uv_off = (y / 2) * wu + x;
            uv_plane[uv_off] = (128.0 - 0.168736 * r - 0.331264 * g + 0.5 * b)
                .round()
                .clamp(0.0, 255.0) as u8;
            uv_plane[uv_off + 1] = (128.0 + 0.5 * r - 0.418688 * g - 0.081312 * b)
                .round()
                .clamp(0.0, 255.0) as u8;
        }
    }
    (y_plane, uv_plane)
}

fn fill_rgb_rect(
    rgb: &mut [u8],
    w: usize,
    xs: std::ops::Range<usize>,
    ys: std::ops::Range<usize>,
    color: [u8; 3],
) {
    for y in ys {
        for x in xs.clone() {
            let off = (y * w + x) * 3;
            rgb[off..off + 3].copy_from_slice(&color);
        }
    }
}

fn draw_text_bars_luma(y: &mut [u8], w: u32, band: u32) {
    let y0 = 160 + band * 100;
    for row in y0..y0 + 20 {
        let row_off = (row * w) as usize;
        for col in 140..(w - 140) {
            if (col / 18) % 5 != 0 {
                y[row_off + col as usize] = 16;
            }
        }
    }
}

fn synthesize_golden_barcode_nv12(w: u32, h: u32, ean13: &str) -> (Vec<u8>, Vec<u8>) {
    use rxing::Writer;

    let mut y = vec![240u8; (w * h) as usize];
    let uv = vec![128u8; ((w / 2) * (h / 2) * 2) as usize];

    for row in 0..h {
        let shade = 228u8.saturating_add(((row * 16) / h.max(1)) as u8);
        let row_off = (row * w) as usize;
        y[row_off..row_off + w as usize].fill(shade);
    }

    for band in 0..3u32 {
        draw_text_bars_luma(&mut y, w, band);
    }

    let matrix = rxing::MultiFormatWriter
        .encode(ean13, &rxing::BarcodeFormat::EAN_13, 640, 220)
        .expect("encode EAN-13 barcode");
    let (ox, oy) = (280u32, 560u32);
    let (mw, mh) = (matrix.width(), matrix.height());
    for row in oy.saturating_sub(32)..(oy + mh + 32).min(h) {
        let row_off = (row * w) as usize;
        for col in ox.saturating_sub(40)..(ox + mw + 40).min(w) {
            y[row_off + col as usize] = 248;
        }
    }
    for my in 0..mh {
        let row_off = ((oy + my) * w) as usize;
        for mx in 0..mw {
            if matrix.get(mx, my) {
                y[row_off + (ox + mx) as usize] = 12;
            }
        }
    }

    (y, uv)
}

#[cfg(target_os = "macos")]
#[expect(
    unsafe_code,
    reason = "Creates real macOS IOSurface NV12 test fixtures via CoreFoundation and IOSurface"
)]
mod mac_iosurface {
    use std::ffi::c_void;

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFTypeDictionaryKeyCallBacks: c_void;
        static kCFTypeDictionaryValueCallBacks: c_void;
        static kCFTypeArrayCallBacks: c_void;
        fn CFDictionaryCreate(
            allocator: *const c_void,
            keys: *const *const c_void,
            values: *const *const c_void,
            num_values: isize,
            key_callbacks: *const c_void,
            value_callbacks: *const c_void,
        ) -> *const c_void;
        fn CFArrayCreate(
            allocator: *const c_void,
            values: *const *const c_void,
            num_values: isize,
            callbacks: *const c_void,
        ) -> *const c_void;
        fn CFNumberCreate(
            allocator: *const c_void,
            the_type: isize,
            value_ptr: *const c_void,
        ) -> *const c_void;
        fn CFStringCreateWithCString(
            alloc: *const c_void,
            c_str: *const i8,
            encoding: u32,
        ) -> *const c_void;
        fn CFRelease(cf: *const c_void);
    }

    unsafe extern "C" {
        fn IOSurfaceCreate(properties: *const c_void) -> *mut c_void;
        fn IOSurfaceLock(buffer: *mut c_void, options: u32, seed: *mut u32) -> i32;
        fn IOSurfaceUnlock(buffer: *mut c_void, options: u32, seed: *mut u32) -> i32;
        fn IOSurfaceGetBytesPerRowOfPlane(buffer: *mut c_void, plane_index: usize) -> usize;
        fn IOSurfaceGetBaseAddressOfPlane(buffer: *mut c_void, plane_index: usize) -> *mut c_void;
    }

    const K_CF_NUMBER_SINT32_TYPE: isize = 3;
    const K_CF_STRING_ENCODING_UTF8: u32 = 0x0800_0100;

    fn cf_str(s: &std::ffi::CStr) -> *const c_void {
        // SAFETY: `s` is a valid UTF-8 C string literal and default allocator is null.
        unsafe {
            CFStringCreateWithCString(std::ptr::null(), s.as_ptr(), K_CF_STRING_ENCODING_UTF8)
        }
    }

    fn cf_i32(v: i32) -> *const c_void {
        // SAFETY: `v` points to a valid `i32` matching `K_CF_NUMBER_SINT32_TYPE`.
        unsafe {
            CFNumberCreate(
                std::ptr::null(),
                K_CF_NUMBER_SINT32_TYPE,
                (&raw const v).cast(),
            )
        }
    }

    fn cf_dict(keys: &[*const c_void], vals: &[*const c_void]) -> *const c_void {
        assert_eq!(keys.len(), vals.len());
        // SAFETY: Both slices have identical length and hold retained CoreFoundation objects.
        unsafe {
            CFDictionaryCreate(
                std::ptr::null(),
                keys.as_ptr(),
                vals.as_ptr(),
                keys.len() as isize,
                &raw const kCFTypeDictionaryKeyCallBacks,
                &raw const kCFTypeDictionaryValueCallBacks,
            )
        }
    }

    fn cf_array(vals: &[*const c_void]) -> *const c_void {
        // SAFETY: `vals` holds valid CoreFoundation object pointers for this call.
        unsafe {
            CFArrayCreate(
                std::ptr::null(),
                vals.as_ptr(),
                vals.len() as isize,
                &raw const kCFTypeArrayCallBacks,
            )
        }
    }

    fn cf_release(obj: *const c_void) {
        // SAFETY: Caller transfers ownership of a non-null CoreFoundation object created above.
        unsafe { CFRelease(obj) };
    }

    fn make_plane_dict(dims: [i32; 6], to_release: &mut Vec<*const c_void>) -> *const c_void {
        let keys = [
            cf_str(c"IOSurfacePlaneWidth"),
            cf_str(c"IOSurfacePlaneHeight"),
            cf_str(c"IOSurfacePlaneBytesPerElement"),
            cf_str(c"IOSurfacePlaneBytesPerRow"),
            cf_str(c"IOSurfacePlaneOffset"),
            cf_str(c"IOSurfacePlaneSize"),
        ];
        let vals = dims.map(cf_i32);
        to_release.extend_from_slice(&keys);
        to_release.extend_from_slice(&vals);
        let dict = cf_dict(&keys, &vals);
        to_release.push(dict);
        dict
    }

    fn copy_plane_rows(
        surface: *mut c_void,
        plane_index: usize,
        src: &[u8],
        row_bytes: usize,
        rows: usize,
    ) {
        // SAFETY: `surface` is locked by caller for plane writes.
        let dst = unsafe { IOSurfaceGetBaseAddressOfPlane(surface, plane_index) }.cast::<u8>();
        assert!(!dst.is_null(), "plane {plane_index} base null");
        // SAFETY: `surface` is a valid IOSurface handle and `plane_index` is in bounds.
        let stride = unsafe { IOSurfaceGetBytesPerRowOfPlane(surface, plane_index) };
        for r in 0..rows {
            let src_row = src.as_ptr().wrapping_add(r * row_bytes);
            let dst_row = dst.wrapping_add(r * stride);
            // SAFETY: `src_row` and `dst_row` are non-overlapping rows within plane bounds.
            unsafe { std::ptr::copy_nonoverlapping(src_row, dst_row, row_bytes) };
        }
    }

    pub(super) struct TestHardwareSurface {
        surface: *mut c_void,
    }

    impl TestHardwareSurface {
        pub(super) fn new_nv12(width: u32, height: u32, y_plane: &[u8], uv_plane: &[u8]) -> Self {
            let y_bpr = ((width as usize) + 63) & !63;
            let y_size = y_bpr * (height as usize);
            let uv_w = width / 2;
            let uv_h = height / 2;
            let uv_bpr = ((uv_w as usize * 2) + 63) & !63;
            let uv_size = uv_bpr * (uv_h as usize);
            let total_size = y_size + uv_size;

            let mut to_release: Vec<*const c_void> = Vec::new();
            let p0 = make_plane_dict(
                [
                    width as i32,
                    height as i32,
                    1,
                    y_bpr as i32,
                    0,
                    y_size as i32,
                ],
                &mut to_release,
            );
            let p1 = make_plane_dict(
                [
                    uv_w as i32,
                    uv_h as i32,
                    2,
                    uv_bpr as i32,
                    y_size as i32,
                    uv_size as i32,
                ],
                &mut to_release,
            );
            let cf_planes = cf_array(&[p0, p1]);
            to_release.push(cf_planes);

            let top_keys = [
                cf_str(c"IOSurfaceWidth"),
                cf_str(c"IOSurfaceHeight"),
                cf_str(c"IOSurfacePixelFormat"),
                cf_str(c"IOSurfaceAllocSize"),
                cf_str(c"IOSurfacePlaneInfo"),
            ];
            let top_vals = [
                cf_i32(width as i32),
                cf_i32(height as i32),
                cf_i32(u32::from_be_bytes(*b"420f") as i32),
                cf_i32(total_size as i32),
                cf_planes,
            ];
            to_release.extend_from_slice(&top_keys);
            to_release.extend_from_slice(&top_vals[..4]);

            let dict = cf_dict(&top_keys, &top_vals);
            // SAFETY: `dict` is a valid IOSurface properties CFDictionary.
            let surface = unsafe { IOSurfaceCreate(dict) };
            assert!(!surface.is_null(), "IOSurfaceCreate failed");
            cf_release(dict);
            for obj in to_release {
                cf_release(obj);
            }

            // SAFETY: `surface` is a newly created non-null IOSurface handle.
            let lock_rc = unsafe { IOSurfaceLock(surface, 0, std::ptr::null_mut()) };
            assert_eq!(lock_rc, 0);
            copy_plane_rows(surface, 0, y_plane, width as usize, height as usize);
            copy_plane_rows(surface, 1, uv_plane, width as usize, height as usize / 2);
            // SAFETY: Balances the matching `IOSurfaceLock` call above.
            let unlock_rc = unsafe { IOSurfaceUnlock(surface, 0, std::ptr::null_mut()) };
            assert_eq!(unlock_rc, 0);
            Self { surface }
        }

        pub(super) fn as_ptr(&self) -> *const c_void {
            self.surface.cast_const()
        }
    }

    impl Drop for TestHardwareSurface {
        fn drop(&mut self) {
            cf_release(self.surface.cast_const());
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "android")))]
mod host_surface {
    use std::ffi::c_void;

    use crate::frame_plane::{HOST_TEST_PLANE_MAGIC, HostTestPlaneBuffer, MacrodocPixelFormat};

    pub(super) struct TestHardwareSurface {
        _y: Vec<u8>,
        _uv: Vec<u8>,
        desc: Box<HostTestPlaneBuffer>,
    }

    impl TestHardwareSurface {
        pub(super) fn new_nv12(width: u32, height: u32, y_plane: &[u8], uv_plane: &[u8]) -> Self {
            let y = y_plane.to_vec();
            let uv = uv_plane.to_vec();
            let desc = Box::new(HostTestPlaneBuffer {
                magic: HOST_TEST_PLANE_MAGIC,
                width,
                height,
                format: MacrodocPixelFormat::Nv12FullRange,
                plane0: y.as_ptr(),
                plane0_stride: width as usize,
                plane1: uv.as_ptr(),
                plane1_stride: width as usize,
                plane2: std::ptr::null(),
                plane2_stride: 0,
            });
            Self {
                _y: y,
                _uv: uv,
                desc,
            }
        }

        pub(super) fn as_ptr(&self) -> *const c_void {
            (&*self.desc as *const HostTestPlaneBuffer).cast()
        }
    }
}

#[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "android")))]
use host_surface::TestHardwareSurface;
#[cfg(target_os = "macos")]
use mac_iosurface::TestHardwareSurface;

struct TestVaultEnv {
    vault_root: PathBuf,
    outbox_root: PathBuf,
    vault_root_str: String,
    outbox_root_str: String,
    k_db: [u8; 32],
    k_cas: [u8; 32],
}

fn init_test_vault_and_outbox(
    base: &Path,
    vault_uuid_hex: &str,
    k_vault_raw: [u8; 32],
    kek_outbox: [u8; 32],
) -> TestVaultEnv {
    use macrodoc_vault::{VaultSessionKeyring, open_vault_db};

    let vault_root = base.join("vault");
    let outbox_root = base.join("outbox_spool");
    let vault_uuid = crate::parse_uuid_16(vault_uuid_hex).unwrap();
    let ring = VaultSessionKeyring::unlock(vault_uuid, k_vault_raw.into());
    let k_db = *ring.k_db().unwrap();
    let k_cas = *ring.k_cas().unwrap();
    drop(ring);
    drop(open_vault_db(&vault_root.join("db/macrodoc.sqlite"), &k_db).unwrap());

    let vault_root_str = vault_root.to_string_lossy().into_owned();
    let outbox_root_str = outbox_root.to_string_lossy().into_owned();
    let st = crate::macrodoc_control_unlock_vault(
        vault_root_str.clone(),
        vault_uuid_hex.to_owned(),
        k_vault_raw.to_vec(),
    )
    .unwrap();
    assert!(st.unlocked);
    crate::macrodoc_control_open_outbox(outbox_root_str.clone(), kek_outbox.to_vec()).unwrap();

    TestVaultEnv {
        vault_root,
        outbox_root,
        vault_root_str,
        outbox_root_str,
        k_db,
        k_cas,
    }
}

fn capture_single_barcode_page(spool_dir: &Path) -> (TestFrameEngine, TestHardwareSurface) {
    std::fs::create_dir_all(spool_dir).unwrap();
    let (w, h) = (1280u32, 1280u32);
    let (y_plane, uv_plane) = synthesize_golden_barcode_nv12(w, h, "4006381333931");
    let surf = TestHardwareSurface::new_nv12(w, h, &y_plane, &uv_plane);
    let eng = TestFrameEngine::new(spool_dir);
    let frame = make_nv12_frame(surf.as_ptr(), w, h, 1_000_000);
    let (rc, _page_id) = eng.submit_still(1, &frame);
    assert_eq!(rc, 0);
    (eng, surf)
}
