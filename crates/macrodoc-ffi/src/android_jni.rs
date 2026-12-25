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
        hud.focus_mtf_center,
        hud.focus_mtf_corner_ratio,
        hud.glare_clipped_ratio,
        hud.shadow_range_ratio,
        hud.post_ois_omega_rad_s,
        hud.angular_accel_rad_s2,
        hud.tilt_deg,
    ]
}

#[cfg(any(target_os = "android", test))]
pub(crate) fn pack_hud_flags(hud: &MacrodocHudTelemetry, waiting_for_next_page: bool) -> [bool; 5] {
    [
        hud.auto_shutter_green,
        hud.two_page_book_detected,
        hud.thumb_touches_ink_moat,
        hud.margin_thumb_warning,
        waiting_for_next_page,
    ]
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

    use jni::objects::{JBooleanArray, JByteArray, JClass, JFloatArray, JObject, JString};
    use jni::sys::{JNIEnv as RawJNIEnv, jfloat, jint, jlong, jobject};
    use jni::{Env, EnvUnowned, Outcome};

    use super::{
        catch_jni_i32, catch_jni_unit, pack_hud_flags, pack_hud_scalars, validate_ahb_frame_format,
    };
    use crate::frame_plane::android_ahb::{
        AHardwareBuffer, AHardwareBuffer_acquire, AHardwareBuffer_describe,
        AHardwareBuffer_release, AHardwareBufferDesc,
    };
    use crate::frame_plane::waiting_for_next_page;
    use crate::frame_plane::{
        MacrodocEngineHandle, MacrodocExternalFrame, MacrodocHudTelemetry, macrodoc_engine_create,
        macrodoc_frame_plane_analyze_viewfinder, macrodoc_frame_plane_clear_batch,
        macrodoc_frame_plane_notify_system_pressure, macrodoc_frame_plane_push_imu_sample,
        macrodoc_frame_plane_redewarp_page, macrodoc_frame_plane_seal_import_fd_hpke,
        macrodoc_frame_plane_stream_decrypted_pdf_to_fd, macrodoc_frame_plane_submit_still_capture,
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
        exposure_s: jfloat,
        working_dist_mm: jfloat,
    }

    fn acquire_external_frame(
        env: &Env<'_>,
        hw_buffer: &JObject<'_>,
        p: AhbFrameParams,
    ) -> Result<(MacrodocExternalFrame, AhbAcquireGuard), jint> {
        if hw_buffer.is_null() || p.crop_x < 0 || p.crop_y < 0 || p.crop_w <= 0 || p.crop_h <= 0 {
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
            exposure_time_s: p.exposure_s,
            working_distance_mm: p.working_dist_mm,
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

    fn write_hud_outputs<'caller>(
        env: &mut Env<'caller>,
        hud: &MacrodocHudTelemetry,
        waiting_for_next_page: bool,
        out_hud_scalars: &JFloatArray<'caller>,
        out_hud_flags: &JBooleanArray<'caller>,
        out_mesh_uv: &JFloatArray<'caller>,
    ) -> jni::errors::Result<()> {
        if !out_hud_scalars.is_null() && out_hud_scalars.len(env)? >= 8 {
            let scalars = pack_hud_scalars(hud);
            out_hud_scalars.set_region(env, 0, &scalars)?;
        }
        if !out_hud_flags.is_null() && out_hud_flags.len(env)? >= 5 {
            let flags = pack_hud_flags(hud, waiting_for_next_page);
            out_hud_flags.set_region(env, 0, &flags)?;
        }
        if !out_mesh_uv.is_null() && out_mesh_uv.len(env)? >= hud.mesh_vertices_uv.len() {
            out_mesh_uv.set_region(env, 0, &hud.mesh_vertices_uv)?;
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
        exposure_s: jfloat,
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
                        exposure_s,
                        working_dist_mm,
                    },
                ) {
                    Ok(pair) => pair,
                    Err(code) => return Ok(code),
                };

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
                    write_hud_outputs(
                        env,
                        &hud,
                        waiting_for_next_page(engine_ptr as u64),
                        &out_hud_scalars,
                        &out_hud_flags,
                        &out_mesh_uv,
                    )?;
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
        exposure_s: jfloat,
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
                        exposure_s,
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
    pub extern "system" fn Java_com_sealambda_macrodoc_NativeFrameBridge_streamDecryptedPdfToFd<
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
                    macrodoc_frame_plane_stream_decrypted_pdf_to_fd(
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
    fn hud_packing_maps_all_eight_scalars_and_five_flags() {
        let hud = MacrodocHudTelemetry {
            doc_confidence: 0.91,
            focus_mtf_center: 0.85,
            focus_mtf_corner_ratio: 0.77,
            glare_clipped_ratio: 0.04,
            shadow_range_ratio: 0.12,
            post_ois_omega_rad_s: 0.03,
            angular_accel_rad_s2: 0.4,
            tilt_deg: 1.5,
            auto_shutter_green: true,
            two_page_book_detected: false,
            thumb_touches_ink_moat: false,
            margin_thumb_warning: true,
            mesh_vertices_uv: [0.0; 16 * 12 * 2],
        };
        let s = pack_hud_scalars(&hud);
        assert_eq!(s[0], 0.91);
        assert_eq!(s[7], 1.5);
        assert_eq!(pack_hud_flags(&hud, true), [true, false, false, true, true]);
    }

    #[test]
    fn jni_panic_barriers_fail_closed_without_unwinding() {
        assert_eq!(catch_jni_i32(|| -> i32 { panic!("boom") }), -1);
        catch_jni_unit(|| panic!("boom"));
        assert_eq!(catch_jni_i32(|| 0), 0);
    }
}
