// SPDX-License-Identifier: MPL-2.0

//! Zero-copy hardware frame & POSIX FD `extern "C"` ABI.
//!
//! Strict separation: pixels, displacement grids, and PDF streams NEVER cross UniFFI.
//! - Locks real `IOSurfaceRef` planes (`iOS`/`macOS`) and `AHardwareBuffer*` planes (`Android`).
//! - Samples ROI strips into encrypted `VolatileSpool` (`MDOCSTR2` `pwrite()`/`pread()`) without
//!   ever allocating full-frame `48-50 MP` `RGBA8`/`RGBA16F`/`RGBA32F` buffers.
//! - Enforces `MemoryGovernor` admission barrier (`<= 418 MiB` dirty RSS) and fixed
//!   4-slot `1088x1088` (`36.125 MiB`) output-space tile pool.
//! - Executes tiles through the single deterministic table-driven `macrodoc-imaging` CPU kernel
//!   on iOS, Android, and host.

mod c_abi;
mod capture;
mod export;
mod geometry;
mod surface;
mod telemetry;
#[cfg(test)]
mod tests;

use std::collections::HashMap;
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::AtomicBool;
use std::sync::{Arc, Mutex, OnceLock};

use crate::lock_unpoisoned;

use macrodoc_engine::MemoryGovernor;
use macrodoc_engine::page_pipeline::{PageSource, build_page_illumination};
use macrodoc_imaging::arap_solver::{
    ArapConfig, ArapInputMesh, ArapSolveResult, solve_piecewise_arap,
};
#[cfg(target_vendor = "apple")]
use macrodoc_imaging::tile_pipeline::register_worker_init_hook;
use macrodoc_imaging::tile_pool::OutputTilePoolScheduler;
use macrodoc_imaging::{BackwardDisplacementGrid, CaptureProfile, IlluminationGrid, PixelFormat};
use macrodoc_ml::{
    DecodedBarcode, DocSegOutput, DocSegSession, OrtRuntimeConfig, OrtRuntimeError,
    UVDOC_INPUT_SHAPE, UvDocOutput, UvDocSession, resize_rgb8_to_chw_f32,
};
use macrodoc_vault::VolatileSpool;

use geometry::{
    build_arap_mesh_from_quad as build_mesh_from_quad, rotate_rgb8_90_cw, uvdoc_output_to_arap_mesh,
};

pub use c_abi::{
    macrodoc_engine_create, macrodoc_engine_destroy, macrodoc_frame_plane_analyze_viewfinder,
    macrodoc_frame_plane_clear_batch, macrodoc_frame_plane_get_page_flags,
    macrodoc_frame_plane_map_page_thumbnail_rgba8, macrodoc_frame_plane_notify_system_pressure,
    macrodoc_frame_plane_push_imu_sample, macrodoc_frame_plane_redewarp_page,
    macrodoc_frame_plane_release_page_thumbnail, macrodoc_frame_plane_reorder_pages,
    macrodoc_frame_plane_seal_import_fd_hpke, macrodoc_frame_plane_set_page_barcode_hint,
    macrodoc_frame_plane_stream_decrypted_pdf_to_fd, macrodoc_frame_plane_submit_still_capture,
};

pub(crate) use export::{clear_engine_active_batch, export_active_batch_pipeline_output};
#[cfg(test)]
pub(crate) use geometry::build_arap_mesh_from_quad;
#[cfg(target_os = "android")]
pub(crate) use surface::android_ahb;
#[cfg(test)]
pub(crate) use surface::yuv_to_rgb8;

const MACRODOC_ERR_INVALID_ARG: i32 = -2;
const MACRODOC_ERR_INK_OVERLAP: i32 = -8;
/// Rotation rate that counts as moving to another page, well above handheld tremor.
const AUTO_SHUTTER_REARM_OMEGA_RAD_S: f32 = 0.5;
/// Angular acceleration is averaged over about one cycle of 8-12 Hz hand tremor; between adjacent
/// 5 ms samples, tremor and gyro noise alone exceed the 1.5 rad/s^2 gate.
const ANGULAR_ACCEL_WINDOW_NS: u64 = 100_000_000;
const THUMB_MAX_DIM: u32 = 240;
const VF_W: u32 = 320;
const VF_H: u32 = 240;
const DEFAULT_ARAP_ROWS: usize = 17;
const DEFAULT_ARAP_COLS: usize = 13;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(C)]
pub enum MacrodocPixelFormat {
    Nv12FullRange = 1,
}

impl MacrodocPixelFormat {
    /// Foreign callers (C, Swift, JNI `jint`) can send any integer, so the frame carries a raw
    /// `u32` and is validated here instead of being read as a Rust enum.
    pub fn try_from_raw(raw: u32) -> Option<Self> {
        match raw {
            1 => Some(MacrodocPixelFormat::Nv12FullRange),
            _ => None,
        }
    }

    fn to_domain(self) -> PixelFormat {
        match self {
            MacrodocPixelFormat::Nv12FullRange => PixelFormat::Nv12FullRange,
        }
    }
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct MacrodocExternalFrame {
    pub os_buffer_ptr: *const c_void,
    pub width: u32,
    pub height: u32,
    pub crop_x: u32,
    pub crop_y: u32,
    pub crop_w: u32,
    pub crop_h: u32,
    /// Raw `MacrodocPixelFormat` value; validate with `MacrodocPixelFormat::try_from_raw`.
    pub format: u32,
    pub timestamp_ns: u64,
    pub focal_length_px: f32,
    pub exposure_time_s: f32,
    pub working_distance_mm: f32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct MacrodocHudTelemetry {
    pub doc_confidence: f32,
    pub focus_mtf_center: f32,
    pub focus_mtf_corner_ratio: f32,
    pub glare_clipped_ratio: f32,
    pub shadow_range_ratio: f32,
    pub post_ois_omega_rad_s: f32,
    pub angular_accel_rad_s2: f32,
    pub tilt_deg: f32,
    pub auto_shutter_green: bool,
    pub two_page_book_detected: bool,
    pub thumb_touches_ink_moat: bool,
    pub margin_thumb_warning: bool,
    pub mesh_vertices_uv: [f32; 16 * 12 * 2],
}

/// Host-only test buffer descriptor used exclusively when compiling/testing on targets without
/// Darwin `IOSurface` or Android `AHardwareBuffer` (e.g. headless Linux CI).
#[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "android")))]
#[repr(C)]
pub struct HostTestPlaneBuffer {
    pub magic: u64,
    pub width: u32,
    pub height: u32,
    pub format: MacrodocPixelFormat,
    pub plane0: *const u8,
    pub plane0_stride: usize,
    pub plane1: *const u8,
    pub plane1_stride: usize,
    pub plane2: *const u8,
    pub plane2_stride: usize,
}

#[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "android")))]
pub const HOST_TEST_PLANE_MAGIC: u64 = 0x4D44_4F43_484F_5354; // "MDOCHOST"

// ============================================================================
// Engine State & Output Tile Pool
// ============================================================================

#[derive(Debug, Clone)]
struct ImuSample {
    timestamp_ns: u64,
    omega_xy: f32,
    gyro_xy: [f32; 2],
    tilt_deg: f32,
}

struct StoredPage {
    batch_session_id: u64,
    order_index: u64,
    src_w: u32,
    src_h: u32,
    doc_w: u32,
    doc_h: u32,
    focal_length_px: f32,
    source_barcode: Option<DecodedBarcode>,
    barcode_hint_bbox_norm: Option<[f32; 4]>,
    source: PageSource,
    proxy_rgb8: Arc<Vec<u8>>,
    proxy_w: u32,
    proxy_h: u32,
    mesh: ArapInputMesh,
    grid: Arc<BackwardDisplacementGrid>,
    min_det_j: f32,
    boundary_simple: bool,
    profile: CaptureProfile,
    glare_occluded: bool,
    margin_thumb_warning: bool,
    thumbnail_rgba: Option<Arc<Vec<u8>>>,
    thumb_w: u32,
    thumb_h: u32,
}

impl StoredPage {
    fn illumination(&self) -> IlluminationGrid {
        build_page_illumination(
            &self.proxy_rgb8,
            self.proxy_w,
            self.proxy_h,
            self.src_w,
            self.src_h,
            &self.grid,
        )
    }
}

/// `true` after a photo, until the phone moves on from the captured page.
#[cfg(any(target_os = "android", test))]
pub(crate) fn waiting_for_next_page(engine_handle: u64) -> bool {
    lock_unpoisoned(engine_registry())
        .get(&engine_handle)
        .is_some_and(|eng| {
            !eng.auto_shutter_armed
                .load(std::sync::atomic::Ordering::Relaxed)
        })
}

pub(crate) fn resolve_ort_runtime_config() -> OrtRuntimeConfig {
    let mut cfg = OrtRuntimeConfig::from_env();
    if let Some(root) = crate::current_models_root() {
        cfg.models_root = Some(root);
    }
    cfg
}

#[derive(Default)]
struct CachedCvSessions {
    models_root: Option<PathBuf>,
    models_epoch: u64,
    docseg: Option<DocSegSession>,
    docseg_checked: bool,
    uvdoc: Option<UvDocSession>,
    uvdoc_checked: bool,
}

impl CachedCvSessions {
    fn sync_epoch(&mut self, cfg: &OrtRuntimeConfig, epoch: u64) {
        if self.models_root != cfg.models_root || self.models_epoch != epoch {
            self.models_root = cfg.models_root.clone();
            self.models_epoch = epoch;
            self.docseg = None;
            self.docseg_checked = false;
            self.uvdoc = None;
            self.uvdoc_checked = false;
        }
    }
}

pub struct MacrodocEngineHandle {
    governor: Mutex<MemoryGovernor>,
    spool: VolatileSpool,
    imu_ring: Mutex<Vec<ImuSample>>,
    pages: Mutex<HashMap<u64, StoredPage>>,
    /// Keeps mapped thumbnail buffers pinned alive across concurrent `clear_batch`/`redewarp_page`
    /// calls until the caller explicitly invokes `macrodoc_frame_plane_release_page_thumbnail`.
    mapped_thumbnails: Mutex<HashMap<u64, Arc<Vec<u8>>>>,
    active_batch_session_id: Mutex<Option<u64>>,
    next_page_id: Mutex<u64>,
    tile_scheduler: Mutex<OutputTilePoolScheduler>,
    /// Cleared when a page is captured and set again once the camera clearly leaves the page (or a
    /// hand turns it), so hand tremor does not capture the same page over and over.
    auto_shutter_armed: AtomicBool,
    cv_sessions: Mutex<CachedCvSessions>,
    #[cfg(test)]
    pdf_timestamp_override: Mutex<Option<i64>>,
}

#[cfg(target_vendor = "apple")]
#[expect(
    unsafe_code,
    reason = "Elevates persistent Apple tile worker QoS via pthread_set_qos_class_self_np"
)]
fn elevate_apple_tile_worker_qos() {
    // `<sys/qos.h>`: `QOS_CLASS_USER_INITIATED = 0x19` prevents priority inversion when
    // `CameraSessionController.pipelineQueue` (.userInitiated) waits on persistent tile workers.
    const QOS_CLASS_USER_INITIATED: u32 = 0x19;
    unsafe extern "C" {
        fn pthread_set_qos_class_self_np(qos_class: u32, relative_priority: i32) -> i32;
    }
    // SAFETY: `pthread_set_qos_class_self_np` operates only on the calling thread.
    unsafe {
        let _ = pthread_set_qos_class_self_np(QOS_CLASS_USER_INITIATED, 0);
    }
}

impl MacrodocEngineHandle {
    pub fn new(spool_root: PathBuf) -> Result<Self, i32> {
        #[cfg(target_vendor = "apple")]
        register_worker_init_hook(elevate_apple_tile_worker_qos);
        let spool = VolatileSpool::new(spool_root, 128 * 1024 * 1024).map_err(|_| -10)?;
        Ok(Self {
            governor: Mutex::new(MemoryGovernor::default()),
            spool,
            imu_ring: Mutex::new(Vec::with_capacity(64)),
            pages: Mutex::new(HashMap::new()),
            mapped_thumbnails: Mutex::new(HashMap::new()),
            active_batch_session_id: Mutex::new(None),
            next_page_id: Mutex::new(1),
            tile_scheduler: Mutex::new(OutputTilePoolScheduler::new()),
            auto_shutter_armed: AtomicBool::new(true),
            cv_sessions: Mutex::new(CachedCvSessions::default()),
            #[cfg(test)]
            pdf_timestamp_override: Mutex::new(None),
        })
    }

    #[cfg(test)]
    pub(crate) fn set_pdf_timestamp_override(&self, secs: Option<i64>) {
        *self.pdf_timestamp_override.lock().unwrap() = secs;
    }

    fn run_cached_docseg(
        &self,
        frame_ycrcb_hp: &[u8],
    ) -> Result<Option<DocSegOutput>, OrtRuntimeError> {
        let cfg = resolve_ort_runtime_config();
        let epoch = crate::current_models_epoch();
        let mut cache = lock_unpoisoned(&self.cv_sessions);
        cache.sync_epoch(&cfg, epoch);
        if !cache.docseg_checked {
            match DocSegSession::load(&cfg, None) {
                Ok(s) => {
                    cache.docseg = Some(s);
                    cache.docseg_checked = true;
                }
                Err(OrtRuntimeError::ModelPackNotInstalled(_)) => {
                    cache.docseg = None;
                    cache.docseg_checked = true;
                }
                Err(other) => return Err(other),
            }
        }
        match cache.docseg.as_mut() {
            Some(sess) => Ok(Some(sess.run(frame_ycrcb_hp)?)),
            None => Ok(None),
        }
    }

    fn run_cached_uvdoc(
        &self,
        rgb_proxy_chw: &[f32],
    ) -> Result<Option<UvDocOutput>, OrtRuntimeError> {
        let cfg = resolve_ort_runtime_config();
        let epoch = crate::current_models_epoch();
        let mut cache = lock_unpoisoned(&self.cv_sessions);
        cache.sync_epoch(&cfg, epoch);
        if !cache.uvdoc_checked {
            match UvDocSession::load(&cfg, None) {
                Ok(s) => {
                    cache.uvdoc = Some(s);
                    cache.uvdoc_checked = true;
                }
                Err(OrtRuntimeError::ModelPackNotInstalled(_)) => {
                    cache.uvdoc = None;
                    cache.uvdoc_checked = true;
                }
                Err(other) => return Err(other),
            }
        }
        match cache.uvdoc.as_mut() {
            Some(sess) => Ok(Some(sess.run(rgb_proxy_chw)?)),
            None => Ok(None),
        }
    }

    fn solve_mesh_with_optional_uvdoc(
        &self,
        proxy_rgb8: &[u8],
        proxy_hw: [u32; 2],
        doc_hw: [u32; 2],
        src_hw: [u32; 2],
        fallback_quad_uv: [[f32; 2]; 4],
    ) -> Result<(ArapInputMesh, ArapSolveResult), i32> {
        let [proxy_w, proxy_h] = proxy_hw;
        let [doc_w, doc_h] = doc_hw;
        let [src_w, src_h] = src_hw;
        let rotated_cw = src_w > src_h;
        let rotated_storage;
        let (uvdoc_in_rgb, uvdoc_in_w, uvdoc_in_h) = if rotated_cw {
            rotated_storage = rotate_rgb8_90_cw(proxy_rgb8, proxy_w, proxy_h);
            (
                rotated_storage.0.as_slice(),
                rotated_storage.1,
                rotated_storage.2,
            )
        } else {
            (proxy_rgb8, proxy_w, proxy_h)
        };
        let uvdoc_chw = resize_rgb8_to_chw_f32(
            uvdoc_in_rgb,
            uvdoc_in_w,
            uvdoc_in_h,
            UVDOC_INPUT_SHAPE[3],
            UVDOC_INPUT_SHAPE[2],
        );
        let uvdoc_out = match self.run_cached_uvdoc(&uvdoc_chw) {
            Ok(opt) => opt,
            Err(_) => return Err(-7),
        };
        if let Some(uv) = uvdoc_out
            && let Some(uv_mesh) = uvdoc_output_to_arap_mesh(&uv, src_w, src_h, rotated_cw)
            && let Ok(solved) = solve_piecewise_arap(&uv_mesh, ArapConfig::default())
            && solved.boundary_simple
            && solved.min_det_j >= ArapConfig::default().min_det_j
        {
            return Ok((uv_mesh, solved));
        }
        let fallback_mesh = build_mesh_from_quad(
            DEFAULT_ARAP_ROWS,
            DEFAULT_ARAP_COLS,
            doc_w,
            doc_h,
            src_w,
            src_h,
            fallback_quad_uv,
        );
        let solved = solve_piecewise_arap(&fallback_mesh, ArapConfig::default()).map_err(|_| -6)?;
        Ok((fallback_mesh, solved))
    }

    fn alloc_page_id(&self) -> u64 {
        let mut g = lock_unpoisoned(&self.next_page_id);
        let id = *g;
        *g += 1;
        id
    }

    fn clear_batch_internal(&self, batch_session_id: u64) {
        let removed_pages: Vec<StoredPage> = {
            let mut map = lock_unpoisoned(&self.pages);
            let matching_ids: Vec<u64> = map
                .iter()
                .filter_map(|(&id, p)| (p.batch_session_id == batch_session_id).then_some(id))
                .collect();
            matching_ids
                .into_iter()
                .filter_map(|id| map.remove(&id))
                .collect()
        };
        for page in removed_pages {
            for h in page.source.spool_handles() {
                self.spool.remove(h).ok();
            }
        }
        let mut active = lock_unpoisoned(&self.active_batch_session_id);
        if *active == Some(batch_session_id) {
            *active = None;
        }
    }

    pub fn page_warp_stats(&self, page_handle: u64) -> Option<(f32, bool, CaptureProfile)> {
        lock_unpoisoned(&self.pages)
            .get(&page_handle)
            .map(|p| (p.min_det_j, p.boundary_simple, p.profile))
    }

    pub fn page_is_glare_occluded(&self, page_handle: u64) -> Option<bool> {
        lock_unpoisoned(&self.pages)
            .get(&page_handle)
            .map(|p| p.glare_occluded)
    }
}

fn catch_ffi_i32<F: FnOnce() -> i32>(f: F) -> i32 {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(-1)
}

fn catch_ffi_ptr<T, F: FnOnce() -> *mut T>(f: F) -> *mut T {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(ptr::null_mut())
}

fn catch_ffi_unit<F: FnOnce()>(f: F) {
    catch_unwind(AssertUnwindSafe(f)).ok();
}

static ENGINE_REGISTRY: OnceLock<Mutex<HashMap<u64, Arc<MacrodocEngineHandle>>>> = OnceLock::new();

fn engine_registry() -> &'static Mutex<HashMap<u64, Arc<MacrodocEngineHandle>>> {
    ENGINE_REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}
