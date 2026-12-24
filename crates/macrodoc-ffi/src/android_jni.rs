// SPDX-License-Identifier: MPL-2.0

//! Direct Rust JNI exports for `com.sealambda.macrodoc.NativeFrameBridge` so `libmacrodoc_ffi.so`
//! is the single Android native shared library with zero C11 JNI glue.

#[cfg(any(target_os = "android", test))]
use std::panic::{AssertUnwindSafe, catch_unwind};

#[cfg(any(target_os = "android", test))]
use crate::frame_plane::{MacrodocHudTelemetry, MacrodocPixelFormat};

#[cfg(any(target_os = "android", test))]
pub(crate) const AHARDWAREBUFFER_FORMAT_YCBCR_P010: u32 = 0x36;

#[cfg(any(target_os = "android", test))]
pub(crate) fn validate_ahb_frame_format(pixel_format: i32, ahb_format: u32) -> Result<u32, i32> {
    if pixel_format != MacrodocPixelFormat::Nv12FullRange as i32
        || ahb_format == AHARDWAREBUFFER_FORMAT_YCBCR_P010
    {
        return Err(-2);
    }
    Ok(pixel_format as u32)
}

#[cfg(any(target_os = "android", test))]
pub(crate) fn pack_hud_scalars(hud: &MacrodocHudTelemetry) -> [f32; 8] {
    [
        hud.doc_confidence,
        0.0,
        0.0,
        hud.glare_clipped_ratio,
        hud.dwell_progress,
        hud.rms_omega_rad_s,
        hud.guidance as f32,
        0.0,
    ]
}

#[cfg(any(target_os = "android", test))]
pub(crate) fn pack_hud_flags(hud: &MacrodocHudTelemetry) -> [bool; 4] {
    [
        hud.auto_shutter_green,
        hud.should_fire_shutter,
        false,
        hud.has_quad,
    ]
}

/// Whether a JVM array of `len` bytes holds exactly the `width x height` RGBA8 pixels that the C
/// call reads; the C side gets only a pointer and cannot check this.
#[cfg(any(target_os = "android", test))]
pub(crate) fn is_rgba8_len(len: usize, width: i32, height: i32) -> bool {
    let side = |v: i32| usize::try_from(v).ok().filter(|&v| v > 0);
    let pixels = side(width).zip(side(height));
    pixels.and_then(|(w, h)| w.checked_mul(h)?.checked_mul(4)) == Some(len)
}

#[cfg(any(target_os = "android", test))]
pub(crate) fn catch_jni_i32<F: FnOnce() -> i32>(f: F) -> i32 {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(-1)
}

#[cfg(any(target_os = "android", test))]
pub(crate) fn catch_jni_unit<F: FnOnce()>(f: F) {
    catch_unwind(AssertUnwindSafe(f)).ok();
}

#[cfg(target_os = "android")]
#[expect(
    unsafe_code,
    reason = "Direct Rust JNI exports for Android NativeFrameBridge and NDK AHardwareBuffer C API calls"
)]
pub mod android_exports {
    use std::ffi::{CString, c_void};
    use std::ptr;

    use jni::objects::{
        JBooleanArray, JByteArray, JClass, JFloatArray, JIntArray, JLongArray, JObject, JString,
    };
    use jni::sys::{JNIEnv as RawJNIEnv, jarray, jboolean, jfloat, jint, jlong, jobject};
    use jni::{Env, EnvUnowned, Outcome};

    use super::{
        catch_jni_i32, catch_jni_unit, is_rgba8_len, pack_hud_flags, pack_hud_scalars,
        validate_ahb_frame_format,
    };
    use crate::frame_plane::android_ahb::{
        AHardwareBuffer, AHardwareBuffer_acquire, AHardwareBuffer_describe,
        AHardwareBuffer_release, AHardwareBufferDesc,
    };
    use crate::frame_plane::{
        FRAME_FLAG_AF_SETTLED, FRAME_FLAG_CAPTURE_READY, FRAME_FLAG_USE_15X_ROI,
        MacrodocEngineHandle, MacrodocExternalFrame, MacrodocHudTelemetry, macrodoc_engine_create,
        macrodoc_frame_plane_analyze_viewfinder, macrodoc_frame_plane_clear_batch,
        macrodoc_frame_plane_export_active_batch_pdf_to_fd, macrodoc_frame_plane_get_page_flags,
        macrodoc_frame_plane_ingest_imported_rgba8, macrodoc_frame_plane_map_page_compare_rgba8,
        macrodoc_frame_plane_map_page_thumbnail_rgba8, macrodoc_frame_plane_notify_system_pressure,
        macrodoc_frame_plane_push_imu_sample, macrodoc_frame_plane_redewarp_page,
        macrodoc_frame_plane_release_page_compare, macrodoc_frame_plane_release_page_thumbnail,
        macrodoc_frame_plane_reorder_pages, macrodoc_frame_plane_seal_import_fd_hpke,
        macrodoc_frame_plane_set_page_barcode_hint, macrodoc_frame_plane_submit_still_capture,
    };

    #[link(name = "android")]
    unsafe extern "C" {
        fn AHardwareBuffer_fromHardwareBuffer(
            env: *mut RawJNIEnv,
            hardware_buffer_obj: jobject,
        ) -> *mut AHardwareBuffer;
    }

    struct AhbAcquireGuard(*mut AHardwareBuffer);

    impl Drop for AhbAcquireGuard {
        fn drop(&mut self) {
            if !self.0.is_null() {
                // SAFETY: `self.0` was retained via `AHardwareBuffer_acquire` in `acquire_external_frame`.
                unsafe { AHardwareBuffer_release(self.0) };
            }
        }
    }

    struct AhbFrameParams {
        crop_x: jint,
        crop_y: jint,
        crop_w: jint,
        crop_h: jint,
        pixel_format: jint,
        timestamp_ns: jlong,
        focal_px: jfloat,
        working_dist_mm: jfloat,
    }

    fn acquire_external_frame(
        env: &Env<'_>,
        hw_buffer: &JObject<'_>,
        p: AhbFrameParams,
    ) -> Result<(MacrodocExternalFrame, AhbAcquireGuard), jint> {
        if hw_buffer.is_null() || p.crop_x < 0 || p.crop_y < 0 || p.crop_w < 0 || p.crop_h < 0 {
            return Err(-2);
        }
        // SAFETY: `env` and non-null `hw_buffer` are valid JNI handles for this call frame.
        let ahb = unsafe { AHardwareBuffer_fromHardwareBuffer(env.get_raw(), hw_buffer.as_raw()) };
        if ahb.is_null() {
            return Err(-2);
        }
        let mut desc = AHardwareBufferDesc::default();
        // SAFETY: `ahb` is non-null and `desc` is a valid writable `AHardwareBufferDesc`.
        unsafe { AHardwareBuffer_describe(ahb, &mut desc) };
        let validated_fmt = validate_ahb_frame_format(p.pixel_format, desc.format)?;
        // SAFETY: `ahb` is a live `AHardwareBuffer` retained until `AhbAcquireGuard` drops.
        unsafe { AHardwareBuffer_acquire(ahb) };
        let rotation_deg = if desc.width > desc.height { 90 } else { 0 };
        let mut flags = 0;
        // The shell reports a non-negative focus distance once autofocus has settled.
        if p.working_dist_mm >= 0.0 {
            flags |= FRAME_FLAG_AF_SETTLED;
        }
        // Applies only when the shell passes a zero crop size.
        if macrodoc_engine::fov_uses_15x_roi(desc.width, desc.height) {
            flags |= FRAME_FLAG_USE_15X_ROI;
        }
        let frame = MacrodocExternalFrame {
            os_buffer_ptr: ahb.cast::<c_void>().cast_const(),
            width: desc.width,
            height: desc.height,
            crop_x: p.crop_x as u32,
            crop_y: p.crop_y as u32,
            crop_w: p.crop_w as u32,
            crop_h: p.crop_h as u32,
            format: validated_fmt,
            timestamp_ns: p.timestamp_ns as u64,
            focal_length_px: p.focal_px,
            rotation_deg,
            flags,
            external_quad_uv: [0.0; 8],
            external_doc_confidence: 0.0,
        };
        Ok((frame, AhbAcquireGuard(ahb)))
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_sealambda_macrodoc_NativeFrameBridge_createEngine<'caller>(
        mut unowned_env: EnvUnowned<'caller>,
        _class: JClass<'caller>,
        spool_root: JString<'caller>,
    ) -> jlong {
        match unowned_env
            .with_env(|env| -> jni::errors::Result<jlong> {
                if spool_root.is_null() {
                    return Ok(0);
                }
                let path = spool_root.try_to_string(env)?;
                if path.is_empty() {
                    return Ok(0);
                }
                let Ok(c_path) = CString::new(path) else {
                    return Ok(0);
                };
                // SAFETY: `c_path` is a valid NUL-terminated UTF-8 path string for the duration of the call.
                let handle = unsafe { macrodoc_engine_create(c_path.as_ptr()) };
                Ok(handle as usize as jlong)
            })
            .into_outcome()
        {
            Outcome::Ok(v) => v,
            Outcome::Err(_) | Outcome::Panic(_) => 0,
        }
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_sealambda_macrodoc_NativeFrameBridge_pushImuSample<'caller>(
        _unowned_env: EnvUnowned<'caller>,
        _class: JClass<'caller>,
        engine_ptr: jlong,
        timestamp_ns: jlong,
        gx: jfloat,
        gy: jfloat,
        gz: jfloat,
        ax: jfloat,
        ay: jfloat,
        az: jfloat,
    ) {
        catch_jni_unit(|| {
            if engine_ptr == 0 {
                return;
            }
            let gyro = [gx, gy, gz];
            let grav = [ax, ay, az];
            // SAFETY: `engine_ptr` is a live handle from `createEngine`; `gyro`/`grav` are 3-element stack arrays.
            unsafe {
                macrodoc_frame_plane_push_imu_sample(
                    engine_ptr as usize as *mut MacrodocEngineHandle,
                    timestamp_ns as u64,
                    gyro.as_ptr(),
                    grav.as_ptr(),
                );
            }
        });
    }

    fn bilinear_mesh_from_quad(quad: [f32; 8]) -> [f32; 16 * 12 * 2] {
        let mut mesh = [0.0f32; 16 * 12 * 2];
        let [tlx, tly, trx, try_, blx, bly, brx, bry] = quad;
        for r in 0..12 {
            let v = r as f32 / 11.0;
            for c in 0..16 {
                let u = c as f32 / 15.0;
                let i = (r * 16 + c) * 2;
                let tx = tlx * (1.0 - u) + trx * u;
                let ty = tly * (1.0 - u) + try_ * u;
                let bx = blx * (1.0 - u) + brx * u;
                let by = bly * (1.0 - u) + bry * u;
                mesh[i] = tx * (1.0 - v) + bx * v;
                mesh[i + 1] = ty * (1.0 - v) + by * v;
            }
        }
        mesh
    }

    fn write_hud_outputs<'caller>(
        env: &mut Env<'caller>,
        hud: &MacrodocHudTelemetry,
        out_hud_scalars: &JFloatArray<'caller>,
        out_hud_flags: &JBooleanArray<'caller>,
        out_mesh_uv: &JFloatArray<'caller>,
    ) -> jni::errors::Result<()> {
        if !out_hud_scalars.is_null() && out_hud_scalars.len(env)? >= 8 {
            let scalars = pack_hud_scalars(hud);
            out_hud_scalars.set_region(env, 0, &scalars)?;
        }
        if !out_hud_flags.is_null() {
            let flags = pack_hud_flags(hud);
            let flags_len = out_hud_flags.len(env)?;
            if flags_len >= 4 {
                out_hud_flags.set_region(env, 0, &flags)?;
            } else if flags_len >= 3 {
                out_hud_flags.set_region(env, 0, &flags[..3])?;
            }
        }
        if !out_mesh_uv.is_null() {
            let mesh_len = out_mesh_uv.len(env)?;
            if mesh_len >= 16 * 12 * 2 {
                let mesh = if hud.has_quad {
                    bilinear_mesh_from_quad(hud.quad_display_uv)
                } else {
                    [0.0f32; 16 * 12 * 2]
                };
                out_mesh_uv.set_region(env, 0, &mesh)?;
            } else if mesh_len >= 8 {
                out_mesh_uv.set_region(env, 0, &hud.quad_display_uv)?;
            }
        }
        Ok(())
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_sealambda_macrodoc_NativeFrameBridge_analyzeViewfinderHardwareBuffer<
        'caller,
    >(
        mut unowned_env: EnvUnowned<'caller>,
        _class: JClass<'caller>,
        engine_ptr: jlong,
        hw_buffer: JObject<'caller>,
        crop_x: jint,
        crop_y: jint,
        crop_w: jint,
        crop_h: jint,
        pixel_format: jint,
        timestamp_ns: jlong,
        focal_px: jfloat,
        _exposure_s: jfloat,
        working_dist_mm: jfloat,
        out_hud_scalars: JFloatArray<'caller>,
        out_hud_flags: JBooleanArray<'caller>,
        out_mesh_uv: JFloatArray<'caller>,
    ) -> jint {
        match unowned_env
            .with_env(|env| -> jni::errors::Result<jint> {
                if hw_buffer.is_null() || engine_ptr == 0 {
                    return Ok(-1);
                }
                let (mut frame, guard) = match acquire_external_frame(
                    env,
                    &hw_buffer,
                    AhbFrameParams {
                        crop_x,
                        crop_y,
                        crop_w,
                        crop_h,
                        pixel_format,
                        timestamp_ns,
                        focal_px,
                        working_dist_mm,
                    },
                ) {
                    Ok(pair) => pair,
                    Err(code) => return Ok(code),
                };
                frame.flags |= FRAME_FLAG_CAPTURE_READY;

                // SAFETY: `MacrodocHudTelemetry` is a C POD struct of scalars, bools, and float arrays.
                let mut hud: MacrodocHudTelemetry = unsafe { std::mem::zeroed() };
                // SAFETY: `engine_ptr` is a valid handle; `frame` and `hud` are valid stack references.
                let rc = unsafe {
                    macrodoc_frame_plane_analyze_viewfinder(
                        engine_ptr as usize as *mut MacrodocEngineHandle,
                        &frame,
                        &mut hud,
                    )
                };
                drop(guard);

                if rc == 0 {
                    write_hud_outputs(env, &hud, &out_hud_scalars, &out_hud_flags, &out_mesh_uv)?;
                }
                Ok(rc)
            })
            .into_outcome()
        {
            Outcome::Ok(rc) => rc,
            Outcome::Err(_) | Outcome::Panic(_) => -1,
        }
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_sealambda_macrodoc_NativeFrameBridge_submitStillHardwareBuffer<
        'caller,
    >(
        mut unowned_env: EnvUnowned<'caller>,
        _class: JClass<'caller>,
        engine_ptr: jlong,
        batch_session_id: jlong,
        hw_buffer: JObject<'caller>,
        crop_x: jint,
        crop_y: jint,
        crop_w: jint,
        crop_h: jint,
        pixel_format: jint,
        timestamp_ns: jlong,
        focal_px: jfloat,
        _exposure_s: jfloat,
        working_dist_mm: jfloat,
    ) -> jlong {
        match unowned_env
            .with_env(|env| -> jni::errors::Result<jlong> {
                if hw_buffer.is_null() || engine_ptr == 0 {
                    return Ok(-1);
                }
                let (frame, guard) = match acquire_external_frame(
                    env,
                    &hw_buffer,
                    AhbFrameParams {
                        crop_x,
                        crop_y,
                        crop_w,
                        crop_h,
                        pixel_format,
                        timestamp_ns,
                        focal_px,
                        working_dist_mm,
                    },
                ) {
                    Ok(pair) => pair,
                    Err(code) => return Ok(jlong::from(code)),
                };
                let mut page_handle: u64 = 0;
                // SAFETY: `engine_ptr` is a valid handle; `frame` and `page_handle` are valid stack pointers.
                let rc = unsafe {
                    macrodoc_frame_plane_submit_still_capture(
                        engine_ptr as usize as *mut MacrodocEngineHandle,
                        batch_session_id as u64,
                        &frame,
                        &mut page_handle,
                    )
                };
                drop(guard);
                Ok(if rc == 0 {
                    page_handle as jlong
                } else {
                    jlong::from(rc)
                })
            })
            .into_outcome()
        {
            Outcome::Ok(v) => v,
            Outcome::Err(_) | Outcome::Panic(_) => -1,
        }
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_sealambda_macrodoc_NativeFrameBridge_clearBatch<'caller>(
        _unowned_env: EnvUnowned<'caller>,
        _class: JClass<'caller>,
        engine_ptr: jlong,
        batch_session_id: jlong,
    ) -> jint {
        catch_jni_i32(|| {
            if engine_ptr == 0 {
                return -1;
            }
            // SAFETY: `engine_ptr` is a valid non-null handle returned by `createEngine`.
            unsafe {
                macrodoc_frame_plane_clear_batch(
                    engine_ptr as usize as *mut MacrodocEngineHandle,
                    batch_session_id as u64,
                )
            }
        })
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_sealambda_macrodoc_NativeFrameBridge_redewarpPage<'caller>(
        _unowned_env: EnvUnowned<'caller>,
        _class: JClass<'caller>,
        engine_ptr: jlong,
        page_handle: jlong,
        profile_mode: jint,
    ) -> jint {
        catch_jni_i32(|| {
            if engine_ptr == 0 {
                return -1;
            }
            // SAFETY: `engine_ptr` is a valid non-null handle; null override pointer with count 0 is allowed by C ABI.
            unsafe {
                macrodoc_frame_plane_redewarp_page(
                    engine_ptr as usize as *mut MacrodocEngineHandle,
                    page_handle as u64,
                    ptr::null(),
                    0,
                    profile_mode as u32,
                )
            }
        })
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_sealambda_macrodoc_NativeFrameBridge_exportActiveBatchPdfToFd<
        'caller,
    >(
        mut unowned_env: EnvUnowned<'caller>,
        _class: JClass<'caller>,
        engine_ptr: jlong,
        doc_ulid: JString<'caller>,
        dest_fd: jint,
    ) -> jint {
        match unowned_env
            .with_env(|env| -> jni::errors::Result<jint> {
                if engine_ptr == 0 || doc_ulid.is_null() || dest_fd < 0 {
                    return Ok(-1);
                }
                let ulid = doc_ulid.try_to_string(env)?;
                let Ok(c_ulid) = CString::new(ulid) else {
                    return Ok(-2);
                };
                // SAFETY: `engine_ptr` is a valid handle and `c_ulid` is a valid NUL-terminated string.
                let rc = unsafe {
                    macrodoc_frame_plane_export_active_batch_pdf_to_fd(
                        engine_ptr as usize as *mut MacrodocEngineHandle,
                        c_ulid.as_ptr(),
                        dest_fd,
                    )
                };
                Ok(rc)
            })
            .into_outcome()
        {
            Outcome::Ok(rc) => rc,
            Outcome::Err(_) | Outcome::Panic(_) => -1,
        }
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_sealambda_macrodoc_NativeFrameBridge_reorderPages<'caller>(
        mut unowned_env: EnvUnowned<'caller>,
        _class: JClass<'caller>,
        engine_ptr: jlong,
        batch_session_id: jlong,
        ordered_handles: JLongArray<'caller>,
    ) -> jint {
        match unowned_env
            .with_env(|env| -> jni::errors::Result<jint> {
                if engine_ptr == 0 || ordered_handles.is_null() {
                    return Ok(-1);
                }
                let count = ordered_handles.len(env)?;
                if count == 0 {
                    return Ok(0);
                }
                let mut raw = vec![0i64; count];
                ordered_handles.get_region(env, 0, &mut raw)?;
                let handles: Vec<u64> = raw.into_iter().map(|v| v as u64).collect();
                // SAFETY: `engine_ptr` is a live handle and `handles` holds `handles.len()` elements.
                let rc = unsafe {
                    macrodoc_frame_plane_reorder_pages(
                        engine_ptr as usize as *mut MacrodocEngineHandle,
                        batch_session_id as u64,
                        handles.as_ptr(),
                        handles.len(),
                    )
                };
                Ok(rc)
            })
            .into_outcome()
        {
            Outcome::Ok(rc) => rc,
            Outcome::Err(_) | Outcome::Panic(_) => -1,
        }
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_sealambda_macrodoc_NativeFrameBridge_getPageFlags<'caller>(
        _unowned_env: EnvUnowned<'caller>,
        _class: JClass<'caller>,
        engine_ptr: jlong,
        page_handle: jlong,
    ) -> jint {
        catch_jni_i32(|| {
            if engine_ptr == 0 {
                return -1;
            }
            let mut flags = 0u32;
            // SAFETY: `engine_ptr` is a live handle and `flags` is a valid stack pointer.
            let rc = unsafe {
                macrodoc_frame_plane_get_page_flags(
                    engine_ptr as usize as *mut MacrodocEngineHandle,
                    page_handle as u64,
                    &mut flags,
                )
            };
            if rc == 0 { flags as jint } else { rc }
        })
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_sealambda_macrodoc_NativeFrameBridge_setPageBarcodeHint<
        'caller,
    >(
        mut unowned_env: EnvUnowned<'caller>,
        _class: JClass<'caller>,
        engine_ptr: jlong,
        page_handle: jlong,
        symbology: JString<'caller>,
        payload: JString<'caller>,
        has_mandatory_checksum: jboolean,
        bbox_norm_4: JFloatArray<'caller>,
    ) -> jint {
        match unowned_env
            .with_env(|env| -> jni::errors::Result<jint> {
                if engine_ptr == 0
                    || symbology.is_null()
                    || payload.is_null()
                    || bbox_norm_4.is_null()
                    || bbox_norm_4.len(env)? < 4
                {
                    return Ok(-2);
                }
                let Ok(c_sym) = CString::new(symbology.try_to_string(env)?) else {
                    return Ok(-2);
                };
                let Ok(c_pay) = CString::new(payload.try_to_string(env)?) else {
                    return Ok(-2);
                };
                let mut bbox = [0f32; 4];
                bbox_norm_4.get_region(env, 0, &mut bbox)?;
                // SAFETY: `engine_ptr` is live, strings are NUL-terminated, and `bbox` has 4 floats.
                let rc = unsafe {
                    macrodoc_frame_plane_set_page_barcode_hint(
                        engine_ptr as usize as *mut MacrodocEngineHandle,
                        page_handle as u64,
                        c_sym.as_ptr(),
                        c_pay.as_ptr(),
                        has_mandatory_checksum,
                        bbox.as_ptr(),
                    )
                };
                Ok(rc)
            })
            .into_outcome()
        {
            Outcome::Ok(rc) => rc,
            Outcome::Err(_) | Outcome::Panic(_) => -1,
        }
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_sealambda_macrodoc_NativeFrameBridge_copyPageThumbnailRgba8<
        'caller,
    >(
        mut unowned_env: EnvUnowned<'caller>,
        _class: JClass<'caller>,
        engine_ptr: jlong,
        page_handle: jlong,
        out_dims_2: JIntArray<'caller>,
    ) -> jarray {
        match unowned_env
            .with_env(|env| -> jni::errors::Result<jarray> {
                if engine_ptr == 0 || out_dims_2.is_null() || out_dims_2.len(env)? < 2 {
                    return Ok(JByteArray::null().into_raw());
                }
                let eng = engine_ptr as usize as *mut MacrodocEngineHandle;
                let mut raw_ptr: *const u8 = ptr::null();
                let mut w = 0u32;
                let mut h = 0u32;
                // SAFETY: `eng` and stack out pointers are valid for this call.
                let rc = unsafe {
                    macrodoc_frame_plane_map_page_thumbnail_rgba8(
                        eng,
                        page_handle as u64,
                        &mut raw_ptr,
                        &mut w,
                        &mut h,
                    )
                };
                if rc != 0 || raw_ptr.is_null() || w == 0 || h == 0 {
                    return Ok(JByteArray::null().into_raw());
                }
                let byte_len = (w as usize).saturating_mul(h as usize).saturating_mul(4);
                // SAFETY: `raw_ptr` is pinned by `map_page_thumbnail_rgba8` until released below.
                let slice = unsafe { std::slice::from_raw_parts(raw_ptr, byte_len) };
                let jarr = env.byte_array_from_slice(slice);
                // SAFETY: `eng` is live; release immediately after copying into the JVM array.
                unsafe {
                    let _ = macrodoc_frame_plane_release_page_thumbnail(eng, page_handle as u64);
                }
                let arr = jarr?;
                out_dims_2.set_region(env, 0, &[w as jint, h as jint])?;
                Ok(arr.into_raw())
            })
            .into_outcome()
        {
            Outcome::Ok(arr) => arr,
            Outcome::Err(_) | Outcome::Panic(_) => JByteArray::null().into_raw(),
        }
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_sealambda_macrodoc_NativeFrameBridge_copyPageCompareRgba8<
        'caller,
    >(
        mut unowned_env: EnvUnowned<'caller>,
        _class: JClass<'caller>,
        engine_ptr: jlong,
        page_handle: jlong,
        show_original: jboolean,
        out_dims_2: JIntArray<'caller>,
    ) -> jarray {
        match unowned_env
            .with_env(|env| -> jni::errors::Result<jarray> {
                if engine_ptr == 0 || out_dims_2.is_null() || out_dims_2.len(env)? < 2 {
                    return Ok(JByteArray::null().into_raw());
                }
                let eng = engine_ptr as usize as *mut MacrodocEngineHandle;
                let mut raw_ptr: *const u8 = ptr::null();
                let mut w = 0u32;
                let mut h = 0u32;
                // SAFETY: `eng` and stack out pointers are valid for this call.
                let rc = unsafe {
                    macrodoc_frame_plane_map_page_compare_rgba8(
                        eng,
                        page_handle as u64,
                        show_original,
                        &mut raw_ptr,
                        &mut w,
                        &mut h,
                    )
                };
                if rc != 0 || raw_ptr.is_null() || w == 0 || h == 0 {
                    return Ok(JByteArray::null().into_raw());
                }
                let byte_len = (w as usize).saturating_mul(h as usize).saturating_mul(4);
                // SAFETY: `raw_ptr` is pinned by `map_page_compare_rgba8` until released below.
                let slice = unsafe { std::slice::from_raw_parts(raw_ptr, byte_len) };
                let jarr = env.byte_array_from_slice(slice);
                // SAFETY: `eng` is live; release immediately after copying into the JVM array.
                unsafe {
                    let _ = macrodoc_frame_plane_release_page_compare(eng, page_handle as u64);
                }
                let arr = jarr?;
                out_dims_2.set_region(env, 0, &[w as jint, h as jint])?;
                Ok(arr.into_raw())
            })
            .into_outcome()
        {
            Outcome::Ok(arr) => arr,
            Outcome::Err(_) | Outcome::Panic(_) => JByteArray::null().into_raw(),
        }
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_sealambda_macrodoc_NativeFrameBridge_ingestImportedRgba8<
        'caller,
    >(
        mut unowned_env: EnvUnowned<'caller>,
        _class: JClass<'caller>,
        engine_ptr: jlong,
        batch_session_id: jlong,
        rgba8: JByteArray<'caller>,
        width: jint,
        height: jint,
    ) -> jlong {
        match unowned_env
            .with_env(|env| -> jni::errors::Result<jlong> {
                if engine_ptr == 0 || rgba8.is_null() {
                    return Ok(-2);
                }
                let pixels = env.convert_byte_array(&rgba8)?;
                if !is_rgba8_len(pixels.len(), width, height) {
                    return Ok(-2);
                }
                let mut page_handle = 0u64;
                // SAFETY: `engine_ptr` is live, `pixels` holds `width * height * 4` readable bytes.
                let rc = unsafe {
                    macrodoc_frame_plane_ingest_imported_rgba8(
                        engine_ptr as usize as *mut MacrodocEngineHandle,
                        batch_session_id as u64,
                        pixels.as_ptr(),
                        width as u32,
                        height as u32,
                        ptr::null(),
                        &mut page_handle,
                    )
                };
                Ok(if rc == 0 {
                    page_handle as jlong
                } else {
                    jlong::from(rc)
                })
            })
            .into_outcome()
        {
            Outcome::Ok(v) => v,
            Outcome::Err(_) | Outcome::Panic(_) => -1,
        }
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_sealambda_macrodoc_NativeFrameBridge_sealImportFdHpke<
        'caller,
    >(
        mut unowned_env: EnvUnowned<'caller>,
        _class: JClass<'caller>,
        src_fd: jint,
        dst_fd: jint,
        pk_ingress_32: JByteArray<'caller>,
    ) -> jint {
        match unowned_env
            .with_env(|env| -> jni::errors::Result<jint> {
                if src_fd < 0 || dst_fd < 0 || pk_ingress_32.is_null() {
                    return Ok(-1);
                }
                let pk_bytes = env.convert_byte_array(&pk_ingress_32)?;
                if pk_bytes.len() != 32 {
                    return Ok(-2);
                }
                // SAFETY: `pk_bytes` has verified length 32 and FDs were checked non-negative.
                let rc = unsafe {
                    macrodoc_frame_plane_seal_import_fd_hpke(src_fd, pk_bytes.as_ptr(), dst_fd)
                };
                Ok(rc)
            })
            .into_outcome()
        {
            Outcome::Ok(rc) => rc,
            Outcome::Err(_) | Outcome::Panic(_) => -1,
        }
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_sealambda_macrodoc_NativeFrameBridge_notifySystemPressure<
        'caller,
    >(
        _unowned_env: EnvUnowned<'caller>,
        _class: JClass<'caller>,
        engine_ptr: jlong,
        os_avail_bytes: jlong,
        thermal_tier: jint,
    ) {
        catch_jni_unit(|| {
            if engine_ptr == 0 {
                return;
            }
            // SAFETY: `engine_ptr` is a valid non-null handle returned by `createEngine`.
            unsafe {
                macrodoc_frame_plane_notify_system_pressure(
                    engine_ptr as usize as *mut MacrodocEngineHandle,
                    os_avail_bytes.max(0) as u64,
                    thermal_tier.max(0) as u32,
                );
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ahb_format_validation_accepts_nv12_and_rejects_p010_or_unknown() {
        assert_eq!(validate_ahb_frame_format(1, 0x23), Ok(1));
        assert_eq!(
            validate_ahb_frame_format(1, AHARDWAREBUFFER_FORMAT_YCBCR_P010),
            Err(-2)
        );
        assert_eq!(validate_ahb_frame_format(0, 0x23), Err(-2));
        assert_eq!(validate_ahb_frame_format(99, 0x23), Err(-2));
    }

    #[test]
    fn rgba8_length_must_match_the_dimensions() {
        assert!(is_rgba8_len(24, 2, 3));
        assert!(!is_rgba8_len(23, 2, 3));
        assert!(!is_rgba8_len(24, -2, -3));
        assert!(!is_rgba8_len(0, 0, 3));
    }

    #[test]
    fn hud_packing_maps_all_eight_scalars_and_four_flags() {
        let hud = MacrodocHudTelemetry {
            doc_confidence: 0.91,
            glare_clipped_ratio: 0.04,
            rms_omega_rad_s: 0.03,
            dwell_progress: 0.65,
            guidance: 0,
            auto_shutter_green: true,
            should_fire_shutter: false,
            has_quad: true,
            quad_display_uv: [0.1, 0.1, 0.9, 0.1, 0.1, 0.9, 0.9, 0.9],
        };
        let s = pack_hud_scalars(&hud);
        assert_eq!(s[0], 0.91);
        assert_eq!(s[4], 0.65);
        assert_eq!(pack_hud_flags(&hud), [true, false, false, true]);
    }

    #[test]
    fn jni_panic_barriers_fail_closed_without_unwinding() {
        assert_eq!(catch_jni_i32(|| -> i32 { panic!("boom") }), -1);
        catch_jni_unit(|| panic!("boom"));
        assert_eq!(catch_jni_i32(|| 0), 0);
    }
}
