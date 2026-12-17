// SPDX-License-Identifier: MPL-2.0
// Two-plane Zero-Copy Hardware Frame, Vault Data-Plane & POSIX FD ABI
// Strict separation: zero pixels, neural tensors, grids, or PDFs ever cross UniFFI RustBuffer.

#ifndef MACRODOC_FRAME_FFI_H
#define MACRODOC_FRAME_FFI_H

#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

typedef struct MacrodocEngineHandle MacrodocEngineHandle;

typedef enum {
    MDOC_PIXFMT_NV12_FULLRANGE =
        1, // 8-bit 4:2:0 bi-planar (IOSurface / YUV_420_888 AHardwareBuffer)
} MacrodocPixelFormat;

// Bitflags for MacrodocExternalFrame.flags
enum {
    MDOC_FRAME_FLAG_AF_SETTLED = 1u << 0,
    MDOC_FRAME_FLAG_HAS_EXTERNAL_QUAD = 1u << 1,
    MDOC_FRAME_FLAG_USE_15X_ROI = 1u << 2,
    // Auto-shutter is on and no capture is in flight: the app captures when should_fire_shutter is
    // set. Without this flag the shutter never fires and stays armed.
    MDOC_FRAME_FLAG_CAPTURE_READY = 1u << 3,
};

// Guidance codes emitted in MacrodocHudTelemetry.guidance
typedef enum {
    MDOC_GUIDANCE_READY = 0,
    MDOC_GUIDANCE_ALIGN_DOCUMENT = 1,
    MDOC_GUIDANCE_MOVE_CLOSER = 2,
    MDOC_GUIDANCE_FOCUSING = 3,
    MDOC_GUIDANCE_HOLD_STEADY = 4,
    MDOC_GUIDANCE_GLARE_DETECTED = 5,
    MDOC_GUIDANCE_CAPTURED_MOVE_NEXT = 6,
} MacrodocShutterGuidance;

// Bitflags returned by macrodoc_frame_plane_get_page_flags
enum {
    MDOC_PAGE_FLAG_GLARE_OCCLUDED = 1u << 0,
    MDOC_PAGE_FLAG_GEOMETRY_FALLBACK = 1u << 1,
    MDOC_PAGE_FLAG_AUTO_FORENSIC = 1u << 2,
};

typedef struct {
    const void* os_buffer_ptr; // IOSurfaceRef (iOS) or AHardwareBuffer* (Android, acquired)
    uint32_t width;
    uint32_t height;
    uint32_t crop_x; // 0 = let Rust apply single-owner center ROI per MDOC_FRAME_FLAG_USE_15X_ROI
    uint32_t crop_y;
    uint32_t crop_w;
    uint32_t crop_h;
    MacrodocPixelFormat format; // read as uint32_t; unknown values and surface mismatches return -2
    uint64_t timestamp_ns;
    float focal_length_px;
    uint32_t rotation_deg; // Clockwise degrees to upright display space: 0, 90, 180, or 270
    uint32_t flags;        // Bitmask of MDOC_FRAME_FLAG_*
    float
        external_quad_uv[8]; // Display-upright [TL, TR, BL, BR] in [0, 1]^2 when HAS_EXTERNAL_QUAD
    float external_doc_confidence; // [0, 1] when HAS_EXTERNAL_QUAD is set
} MacrodocExternalFrame;

typedef struct {
    float doc_confidence;
    float glare_clipped_ratio;
    float rms_omega_rad_s;
    float dwell_progress; // [0, 1] auto-shutter dwell fill
    uint32_t guidance;    // MacrodocShutterGuidance
    bool auto_shutter_green;
    bool should_fire_shutter; // One-shot trigger edge (disarmed immediately at emission)
    bool has_quad;
    float quad_display_uv[8]; // Display-upright [TL, TR, BL, BR] in [0, 1]^2 when has_quad
} MacrodocHudTelemetry;

// Lifecycle helpers (used by native shells)
MacrodocEngineHandle* macrodoc_engine_create(const char* spool_root_cstr);
void macrodoc_engine_destroy(MacrodocEngineHandle* engine);

// Single-owner sensor-aware FOV policy: returns 1.5 for 48-50 MP sensors, 1.0 for 12 MP sensors.
float macrodoc_frame_plane_recommended_roi_scale(uint32_t max_still_w, uint32_t max_still_h);

// 200-400 Hz Lock-Free IMU Ring & Zero-Copy Viewfinder Gating
void macrodoc_frame_plane_push_imu_sample(MacrodocEngineHandle* engine, uint64_t timestamp_ns,
                                          const float gyro_xyz_rad_s[3],
                                          const float gravity_xyz[3]);

int32_t macrodoc_frame_plane_analyze_viewfinder(MacrodocEngineHandle* engine,
                                                const MacrodocExternalFrame* preview_frame,
                                                MacrodocHudTelemetry* out_hud);

// Zero-Copy 48-50MP Single-Pose NV12 Still Capture Ingestion & Batch Reset
int32_t macrodoc_frame_plane_submit_still_capture(MacrodocEngineHandle* engine,
                                                  uint64_t batch_session_id,
                                                  const MacrodocExternalFrame* fullres_frame,
                                                  uint64_t* out_page_handle);

int32_t macrodoc_frame_plane_clear_batch(MacrodocEngineHandle* engine, uint64_t batch_session_id);

// Reorder buffered pages for `batch_session_id` to match `ordered_page_handles[0..count]`.
int32_t macrodoc_frame_plane_reorder_pages(MacrodocEngineHandle* engine, uint64_t batch_session_id,
                                           const uint64_t* ordered_page_handles, size_t count);

// Query still-capture quality flags for `page_handle` (bitmask of MDOC_PAGE_FLAG_*).
int32_t macrodoc_frame_plane_get_page_flags(MacrodocEngineHandle* engine, uint64_t page_handle,
                                            uint32_t* out_flags);

// Query current display-upright 4-corner quad [TL, TR, BL, BR] for interactive crop editor.
int32_t macrodoc_frame_plane_get_page_quad_uv(MacrodocEngineHandle* engine, uint64_t page_handle,
                                              float out_quad_display_uv_8[8], bool* out_is_cropped);

// Attach an OS-detected barcode ROI hint (normalized top-left [x0, y0, x1, y1] in camera ROI space)
// so output-raster barcode verification crops that ROI instead of scanning the full page.
int32_t macrodoc_frame_plane_set_page_barcode_hint(MacrodocEngineHandle* engine,
                                                   uint64_t page_handle, const char* symbology_cstr,
                                                   const char* payload_cstr,
                                                   bool has_mandatory_checksum,
                                                   const float bbox_norm_4[4]);

// Non-Destructive Profile Toggle (vertex_count == 0) & 4-Corner Display-UV Re-Crop (vertex_count == 4)
int32_t macrodoc_frame_plane_redewarp_page(MacrodocEngineHandle* engine, uint64_t page_handle,
                                           const float* user_control_override_uv,
                                           size_t vertex_count, uint32_t profile_mode);

int32_t macrodoc_frame_plane_map_page_thumbnail_rgba8(MacrodocEngineHandle* engine,
                                                      uint64_t page_handle,
                                                      const uint8_t** out_rgba_ptr, uint32_t* out_w,
                                                      uint32_t* out_h);

int32_t macrodoc_frame_plane_release_page_thumbnail(MacrodocEngineHandle* engine,
                                                    uint64_t page_handle);

// Upright uncropped source proxy RGBA8 for interactive 4-corner Batch Review crop editor
int32_t macrodoc_frame_plane_map_page_source_proxy_rgba8(MacrodocEngineHandle* engine,
                                                         uint64_t page_handle,
                                                         const uint8_t** out_rgba_ptr,
                                                         uint32_t* out_w, uint32_t* out_h);

int32_t macrodoc_frame_plane_release_page_source_proxy(MacrodocEngineHandle* engine,
                                                       uint64_t page_handle);

// Pre-Save Pixel-Aligned Hold-to-Compare (Before/After sampled through the page's grid)
int32_t macrodoc_frame_plane_map_page_compare_rgba8(MacrodocEngineHandle* engine,
                                                    uint64_t page_handle, bool show_original,
                                                    const uint8_t** out_rgba_ptr, uint32_t* out_w,
                                                    uint32_t* out_h);

int32_t macrodoc_frame_plane_release_page_compare(MacrodocEngineHandle* engine,
                                                  uint64_t page_handle);

// In-App Image Import (EXIF-stripped OS-decoded RGBA8 -> active capture batch for review/dewarp).
// `external_quad_display_uv_8` may be NULL if no detector quad is supplied.
int32_t macrodoc_frame_plane_ingest_imported_rgba8(MacrodocEngineHandle* engine,
                                                   uint64_t batch_session_id,
                                                   const uint8_t* rgba8_ptr, uint32_t width,
                                                   uint32_t height,
                                                   const float* external_quad_display_uv_8,
                                                   uint64_t* out_page_handle);

// Zero-Copy POSIX FD Import / Active-Batch Export (HPKE Ingress & Active Batch PDF/A-3u Export)
int32_t macrodoc_frame_plane_seal_import_fd_hpke(int32_t source_fd, const uint8_t pk_ingress_32[32],
                                                 int32_t dest_hpke_fd);

int32_t macrodoc_frame_plane_export_active_batch_pdf_to_fd(MacrodocEngineHandle* engine,
                                                           const char* doc_ulid_cstr,
                                                           int32_t dest_fd);

// Vault Data-Plane: RAM-First Viewing, Lossless 3u->2u Clean Share & WebP Previews
// Returns 0, -2 (invalid argument), -3 (not found or not cached), -4 (I/O or crypto), -5 (locked).
//
// The read calls decrypt into memory, call `sink` at most once on the same thread, and wipe the
// bytes before they return. `bytes` is valid only during the call, so `sink` must copy them.
typedef void (*MacrodocBytesSink)(void* context, const uint8_t* bytes, size_t len);

int32_t macrodoc_vault_read_pdf_bytes(const char* vault_root_cstr, const char* doc_id_cstr,
                                      void* context, MacrodocBytesSink sink);

int32_t macrodoc_vault_read_page_preview_webp(const char* vault_root_cstr, const char* doc_id_cstr,
                                              uint32_t page_num, void* context,
                                              MacrodocBytesSink sink);

// `scrub_mode`: 0 = OriginalVerbatim, 1 = CleanShare2u (Macrodoc scans scrubbed; imported PDFs verbatim).
int32_t macrodoc_vault_stream_pdf_to_fd(const char* vault_root_cstr, const char* doc_id_cstr,
                                        int32_t dest_fd, uint32_t scrub_mode);

int32_t macrodoc_vault_store_page_preview_rgba8(const char* vault_root_cstr,
                                                const char* doc_id_cstr, uint32_t page_num,
                                                const uint8_t* rgba8_ptr, uint32_t width,
                                                uint32_t height);

// OS Memory/Thermal Pressure
void macrodoc_frame_plane_notify_system_pressure(MacrodocEngineHandle* engine,
                                                 uint64_t os_avail_bytes, uint32_t thermal_tier);

#ifdef __cplusplus
}
#endif

#endif // MACRODOC_FRAME_FFI_H
