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
mod compare_import;
#[cfg(not(target_os = "ios"))]
mod docseg_quad;
mod export;
mod geometry;
mod surface;
mod telemetry;
#[cfg(test)]
mod tests;
mod vault_io;

use std::collections::HashMap;
use std::ffi::c_void;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::ptr;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Mutex, OnceLock};

use crate::lock_unpoisoned;

use macrodoc_engine::page_pipeline::PageSource;
use macrodoc_engine::{AutoShutterMachine, ImuRateSample, MemoryGovernor, RotationDeg};
use macrodoc_imaging::arap_solver::{
    ArapConfig, ArapInputMesh, ArapSolveResult, solve_piecewise_arap,
};
#[cfg(target_vendor = "apple")]
use macrodoc_imaging::tile_pipeline::register_worker_init_hook;
use macrodoc_imaging::tile_pool::OutputTilePoolScheduler;
use macrodoc_imaging::{BackwardDisplacementGrid, CaptureProfile, IlluminationGrid, PixelFormat};
use macrodoc_ml::{DecodedBarcode, OrtRuntimeConfig};
#[cfg(not(target_os = "ios"))]
use macrodoc_ml::{DocSegOutput, DocSegSession, OrtRuntimeError};
use macrodoc_vault::VolatileSpool;

use geometry::build_arap_mesh_from_quad as build_mesh_from_quad;

pub use c_abi::{
    macrodoc_engine_create, macrodoc_engine_destroy, macrodoc_frame_plane_analyze_viewfinder,
    macrodoc_frame_plane_clear_batch, macrodoc_frame_plane_export_active_batch_pdf_to_fd,
    macrodoc_frame_plane_get_page_flags, macrodoc_frame_plane_map_page_thumbnail_rgba8,
    macrodoc_frame_plane_notify_system_pressure, macrodoc_frame_plane_push_imu_sample,
    macrodoc_frame_plane_recommended_roi_scale, macrodoc_frame_plane_redewarp_page,
    macrodoc_frame_plane_release_page_thumbnail, macrodoc_frame_plane_reorder_pages,
    macrodoc_frame_plane_seal_import_fd_hpke, macrodoc_frame_plane_set_page_barcode_hint,
    macrodoc_frame_plane_submit_still_capture,
};
pub use compare_import::{
    macrodoc_frame_plane_get_page_quad_uv, macrodoc_frame_plane_ingest_imported_rgba8,
    macrodoc_frame_plane_map_page_compare_rgba8, macrodoc_frame_plane_map_page_source_proxy_rgba8,
    macrodoc_frame_plane_release_page_compare, macrodoc_frame_plane_release_page_source_proxy,
};
pub use vault_io::{
    MacrodocBytesSink, macrodoc_vault_read_page_preview_webp, macrodoc_vault_read_pdf_bytes,
    macrodoc_vault_store_page_preview_rgba8, macrodoc_vault_stream_pdf_to_fd,
};

pub(crate) use export::{clear_engine_active_batch, export_active_batch_pipeline_output};
#[cfg(test)]
pub(crate) use geometry::build_arap_mesh_from_quad;
#[cfg(target_os = "android")]
pub(crate) use surface::android_ahb;
#[cfg(test)]
pub(crate) use surface::yuv_to_rgb8;
#[cfg(test)]
pub(crate) use vault_io::read_while_unlocked;
#[cfg(target_os = "android")]
pub(crate) use vault_io::{read_unlocked_vault_pdf_bytes, read_unlocked_vault_preview_webp};

const MACRODOC_ERR_INVALID_ARG: i32 = -2;
pub(crate) const FRAME_FLAG_AF_SETTLED: u32 = 1 << 0;
pub(crate) const FRAME_FLAG_HAS_EXTERNAL_QUAD: u32 = 1 << 1;
pub(crate) const FRAME_FLAG_USE_15X_ROI: u32 = 1 << 2;
pub(crate) const FRAME_FLAG_CAPTURE_READY: u32 = 1 << 3;
pub(crate) const PAGE_FLAG_GLARE_OCCLUDED: u32 = 1 << 0;
pub(crate) const PAGE_FLAG_GEOMETRY_FALLBACK: u32 = 1 << 1;
pub(crate) const PAGE_FLAG_AUTO_FORENSIC: u32 = 1 << 2;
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
    /// Clockwise degrees to upright display orientation (`0`, `90`, `180`, or `270`).
    pub rotation_deg: u32,
    /// Bitmask of `FRAME_FLAG_*` (`AF_SETTLED`, `HAS_EXTERNAL_QUAD`, `USE_15X_ROI`, `CAPTURE_READY`).
    pub flags: u32,
    /// Display-upright `[TL, TR, BL, BR]` normalized quad in `[0, 1]^2` when `HAS_EXTERNAL_QUAD`.
    pub external_quad_uv: [f32; 8],
    /// Detector confidence `[0, 1]` when `HAS_EXTERNAL_QUAD` is set.
    pub external_doc_confidence: f32,
}

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct MacrodocHudTelemetry {
    pub doc_confidence: f32,
    pub glare_clipped_ratio: f32,
    pub rms_omega_rad_s: f32,
    pub dwell_progress: f32,
    pub guidance: u32,
    pub auto_shutter_green: bool,
    pub should_fire_shutter: bool,
    pub has_quad: bool,
    pub quad_display_uv: [f32; 8],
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

type ComparePair = (Arc<Vec<u8>>, Arc<Vec<u8>>);
type CompareCacheEntry = (Arc<Vec<u8>>, Arc<Vec<u8>>, u32, u32);

struct StoredPage {
    batch_session_id: u64,
    order_index: u64,
    src_w: u32,
    src_h: u32,
    doc_w: u32,
    doc_h: u32,
    focal_length_px: f32,
    rotation_deg: RotationDeg,
    quad_display_uv: [[f32; 2]; 4],
    geometry_fallback: bool,
    profile_auto_forensic: bool,
    source_barcode: Option<DecodedBarcode>,
    barcode_hint_bbox_norm: Option<[f32; 4]>,
    source: PageSource,
    proxy_rgb8: Vec<u8>,
    proxy_w: u32,
    proxy_h: u32,
    mesh: ArapInputMesh,
    grid: Arc<BackwardDisplacementGrid>,
    illum: Arc<IlluminationGrid>,
    min_det_j: f32,
    boundary_simple: bool,
    profile: CaptureProfile,
    glare_occluded: bool,
    thumbnail_rgba: Option<Arc<Vec<u8>>>,
    thumb_w: u32,
    thumb_h: u32,
    source_proxy_rgba: Option<(Arc<Vec<u8>>, u32, u32)>,
    compare_cache: Option<CompareCacheEntry>,
}

pub(crate) fn resolve_ort_runtime_config() -> OrtRuntimeConfig {
    let mut cfg = OrtRuntimeConfig::from_env();
    if let Some(root) = crate::current_models_root() {
        cfg.models_root = Some(root);
    }
    cfg
}

#[cfg(not(target_os = "ios"))]
#[derive(Default)]
struct CachedCvSessions {
    models_root: Option<PathBuf>,
    models_epoch: u64,
    docseg: Option<DocSegSession>,
    docseg_checked: bool,
}

#[cfg(not(target_os = "ios"))]
impl CachedCvSessions {
    fn sync_epoch(&mut self, cfg: &OrtRuntimeConfig, epoch: u64) {
        if self.models_root != cfg.models_root || self.models_epoch != epoch {
            self.models_root = cfg.models_root.clone();
            self.models_epoch = epoch;
            self.docseg = None;
            self.docseg_checked = false;
        }
    }
}

pub struct MacrodocEngineHandle {
    governor: Mutex<MemoryGovernor>,
    spool: VolatileSpool,
    imu_ring: Mutex<Vec<ImuRateSample>>,
    imu_seq: AtomicU64,
    auto_shutter: Mutex<AutoShutterMachine>,
    pages: Mutex<HashMap<u64, StoredPage>>,
    /// Keeps mapped thumbnail buffers pinned alive across concurrent `clear_batch`/`redewarp_page`
    /// calls until the caller explicitly invokes `macrodoc_frame_plane_release_page_thumbnail`.
    mapped_thumbnails: Mutex<HashMap<u64, Arc<Vec<u8>>>>,
    /// Keeps mapped upright source proxy buffers pinned alive until `release_page_source_proxy`.
    mapped_source_proxies: Mutex<HashMap<u64, Arc<Vec<u8>>>>,
    /// Keeps mapped Hold-to-Compare Before/After buffers pinned alive until `release_page_compare`.
    mapped_compare: Mutex<HashMap<u64, ComparePair>>,
    active_batch_session_id: Mutex<Option<u64>>,
    next_page_id: Mutex<u64>,
    tile_scheduler: Mutex<OutputTilePoolScheduler>,
    #[cfg(not(target_os = "ios"))]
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
            imu_ring: Mutex::new(Vec::with_capacity(128)),
            imu_seq: AtomicU64::new(0),
            auto_shutter: Mutex::new(AutoShutterMachine::new()),
            pages: Mutex::new(HashMap::new()),
            mapped_thumbnails: Mutex::new(HashMap::new()),
            mapped_source_proxies: Mutex::new(HashMap::new()),
            mapped_compare: Mutex::new(HashMap::new()),
            active_batch_session_id: Mutex::new(None),
            next_page_id: Mutex::new(1),
            tile_scheduler: Mutex::new(OutputTilePoolScheduler::new()),
            #[cfg(not(target_os = "ios"))]
            cv_sessions: Mutex::new(CachedCvSessions::default()),
            #[cfg(test)]
            pdf_timestamp_override: Mutex::new(None),
        })
    }

    #[cfg(test)]
    pub(crate) fn set_pdf_timestamp_override(&self, secs: Option<i64>) {
        *self.pdf_timestamp_override.lock().unwrap() = secs;
    }

    #[cfg(not(target_os = "ios"))]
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

    fn solve_planar_mesh_from_sensor_quad(
        &self,
        doc_hw: [u32; 2],
        src_hw: [u32; 2],
        sensor_quad_uv: [[f32; 2]; 4],
    ) -> Result<(ArapInputMesh, ArapSolveResult), i32> {
        let [doc_w, doc_h] = doc_hw;
        let [src_w, src_h] = src_hw;
        let mesh = build_mesh_from_quad(
            DEFAULT_ARAP_ROWS,
            DEFAULT_ARAP_COLS,
            doc_w,
            doc_h,
            src_w,
            src_h,
            sensor_quad_uv,
        );
        let solved = solve_piecewise_arap(&mesh, ArapConfig::default()).map_err(|_| -6)?;
        Ok((mesh, solved))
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
        lock_unpoisoned(&self.auto_shutter).rearm();
    }

    pub fn page_warp_stats(&self, page_handle: u64) -> Option<(f32, bool, CaptureProfile)> {
        lock_unpoisoned(&self.pages)
            .get(&page_handle)
            .map(|p| (p.min_det_j, p.boundary_simple, p.profile))
    }

    #[cfg(test)]
    pub fn page_has_barcode_hint(&self, page_handle: u64) -> Option<bool> {
        lock_unpoisoned(&self.pages)
            .get(&page_handle)
            .map(|p| p.barcode_hint_bbox_norm.is_some())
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
