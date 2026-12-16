// SPDX-License-Identifier: MPL-2.0

//! Hardware surface locking (`IOSurfaceRef` on Darwin, `AHardwareBuffer*` on Android,
//! `HostTestPlaneBuffer` on headless hosts) and crop-bounded `NV12`/`RGB8` strip extraction.

use std::ffi::c_void;
use std::ptr;

use macrodoc_imaging::tile_pipeline::yuv_bt601_to_srgb_u8;

use super::{FRAME_FLAG_USE_15X_ROI, MacrodocExternalFrame, MacrodocPixelFormat};
#[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "android")))]
use super::{HOST_TEST_PLANE_MAGIC, HostTestPlaneBuffer};

#[derive(Clone, Copy)]
pub(crate) enum LockedPixelLayout {
    #[cfg(not(target_os = "android"))]
    Nv12BiPlanar {
        y_ptr: *const u8,
        y_stride: usize,
        uv_ptr: *const u8,
        uv_stride: usize,
        video_range: bool,
    },
    #[cfg(target_os = "android")]
    Yuv420TriPlanar {
        y_ptr: *const u8,
        y_stride: usize,
        y_px_stride: usize,
        u_ptr: *const u8,
        u_stride: usize,
        u_px_stride: usize,
        v_ptr: *const u8,
        v_stride: usize,
        v_px_stride: usize,
    },
    #[cfg(any(target_os = "macos", target_os = "ios", target_os = "android"))]
    Rgba8 {
        ptr: *const u8,
        stride: usize,
        is_bgra: bool,
    },
}

#[cfg(any(target_os = "macos", target_os = "ios"))]
#[expect(
    unsafe_code,
    reason = "Locks Apple IOSurfaceRef hardware buffers via CoreVideo/IOSurface C API"
)]
mod darwin_iosurface {
    use super::{LockedPixelLayout, MacrodocPixelFormat, c_void, ptr};

    pub(super) type IOSurfaceRef = *mut c_void;
    const K_IO_SURFACE_LOCK_READ_ONLY: u32 = 0x0000_0001;

    unsafe extern "C" {
        fn IOSurfaceLock(buffer: IOSurfaceRef, options: u32, seed: *mut u32) -> i32;
        fn IOSurfaceUnlock(buffer: IOSurfaceRef, options: u32, seed: *mut u32) -> i32;
        fn IOSurfaceGetPlaneCount(buffer: IOSurfaceRef) -> usize;
        fn IOSurfaceGetWidth(buffer: IOSurfaceRef) -> usize;
        fn IOSurfaceGetHeight(buffer: IOSurfaceRef) -> usize;
        fn IOSurfaceGetBytesPerRow(buffer: IOSurfaceRef) -> usize;
        fn IOSurfaceGetBaseAddress(buffer: IOSurfaceRef) -> *mut c_void;
        fn IOSurfaceGetHeightOfPlane(buffer: IOSurfaceRef, plane_index: usize) -> usize;
        fn IOSurfaceGetBytesPerRowOfPlane(buffer: IOSurfaceRef, plane_index: usize) -> usize;
        fn IOSurfaceGetBaseAddressOfPlane(buffer: IOSurfaceRef, plane_index: usize) -> *mut c_void;
        fn IOSurfaceGetPixelFormat(buffer: IOSurfaceRef) -> u32;
    }

    pub(super) struct LockedIoSurface {
        surface: IOSurfaceRef,
        pub(super) width: u32,
        pub(super) height: u32,
        pub(super) layout: LockedPixelLayout,
    }

    impl Drop for LockedIoSurface {
        fn drop(&mut self) {
            if !self.surface.is_null() {
                // SAFETY: `self.surface` was locked read-only by `lock_surface` and is unlocked once here.
                unsafe {
                    let _ =
                        IOSurfaceUnlock(self.surface, K_IO_SURFACE_LOCK_READ_ONLY, ptr::null_mut());
                }
            }
        }
    }

    /// # Safety
    /// `surface_ptr` must be null or a valid live `IOSurfaceRef`.
    pub(super) unsafe fn lock_surface(
        surface_ptr: *const c_void,
        hint_fmt: MacrodocPixelFormat,
    ) -> Result<LockedIoSurface, i32> {
        if surface_ptr.is_null() {
            return Err(-2);
        }
        let surface = surface_ptr as IOSurfaceRef;
        // SAFETY: Caller guarantees `surface_ptr` is a valid live `IOSurfaceRef`.
        let rc = unsafe { IOSurfaceLock(surface, K_IO_SURFACE_LOCK_READ_ONLY, ptr::null_mut()) };
        if rc != 0 {
            return Err(-2);
        }

        // SAFETY: `surface` is locked read-only above.
        let w = unsafe { IOSurfaceGetWidth(surface) } as u32;
        // SAFETY: `surface` is locked read-only above.
        let h = unsafe { IOSurfaceGetHeight(surface) } as u32;
        // SAFETY: `surface` is locked read-only and `(w, h)` were queried from it.
        let Some(layout) = (unsafe { resolve_layout(surface, w, h, hint_fmt) }) else {
            // SAFETY: Unlock matches the successful `IOSurfaceLock` above on layout rejection.
            unsafe {
                let _ = IOSurfaceUnlock(surface, K_IO_SURFACE_LOCK_READ_ONLY, ptr::null_mut());
            }
            return Err(-2);
        };

        Ok(LockedIoSurface {
            surface,
            width: w,
            height: h,
            layout,
        })
    }

    /// Derives the plane layout from the surface's real pixel format and plane geometry. The
    /// caller's hint has to agree with it, so a wrong hint can never widen the bytes read per
    /// pixel, and a format this module does not know is rejected rather than guessed.
    unsafe fn resolve_layout(
        surface: IOSurfaceRef,
        w: u32,
        h: u32,
        hint_fmt: MacrodocPixelFormat,
    ) -> Option<LockedPixelLayout> {
        const FMT_420V: u32 = u32::from_be_bytes(*b"420v");
        const FMT_420F: u32 = u32::from_be_bytes(*b"420f");
        const FMT_BGRA: u32 = u32::from_be_bytes(*b"BGRA");
        const FMT_RGBA: u32 = u32::from_be_bytes(*b"RGBA");

        if w == 0 || h == 0 {
            return None;
        }
        let (wu, hu) = (w as usize, h as usize);
        // SAFETY: `surface` is locked read-only by `lock_surface`.
        let pix_fmt = unsafe { IOSurfaceGetPixelFormat(surface) };

        // SAFETY: `surface` is locked read-only by `lock_surface`.
        match unsafe { IOSurfaceGetPlaneCount(surface) } {
            2 => {
                // SAFETY: Plane 0 exists when `IOSurfaceGetPlaneCount == 2` and surface is locked.
                let y_ptr = unsafe { IOSurfaceGetBaseAddressOfPlane(surface, 0) } as *const u8;
                // SAFETY: Plane 0 exists when `IOSurfaceGetPlaneCount == 2`.
                let y_stride = unsafe { IOSurfaceGetBytesPerRowOfPlane(surface, 0) };
                // SAFETY: Plane 1 exists when `IOSurfaceGetPlaneCount == 2` and surface is locked.
                let uv_ptr = unsafe { IOSurfaceGetBaseAddressOfPlane(surface, 1) } as *const u8;
                // SAFETY: Plane 1 exists when `IOSurfaceGetPlaneCount == 2`.
                let uv_stride = unsafe { IOSurfaceGetBytesPerRowOfPlane(surface, 1) };
                // SAFETY: Plane 0 exists when `IOSurfaceGetPlaneCount == 2`.
                let h0 = unsafe { IOSurfaceGetHeightOfPlane(surface, 0) };
                // SAFETY: Plane 1 exists when `IOSurfaceGetPlaneCount == 2`.
                let h1 = unsafe { IOSurfaceGetHeightOfPlane(surface, 1) };
                let rows_ok = h0 >= hu && h1 >= hu.div_ceil(2);
                if y_ptr.is_null() || uv_ptr.is_null() || !rows_ok {
                    return None;
                }
                // A chroma row holds `ceil(w / 2)` interleaved Cb/Cr pairs.
                let chroma_samples = wu.div_ceil(2) * 2;
                match (pix_fmt, hint_fmt) {
                    (FMT_420V | FMT_420F, MacrodocPixelFormat::Nv12FullRange)
                        if y_stride >= wu && uv_stride >= chroma_samples =>
                    {
                        Some(LockedPixelLayout::Nv12BiPlanar {
                            y_ptr,
                            y_stride,
                            uv_ptr,
                            uv_stride,
                            video_range: pix_fmt == FMT_420V,
                        })
                    }
                    _ => None,
                }
            }
            0 | 1 => {
                // SAFETY: Single-plane surface is locked read-only by `lock_surface`.
                let ptr = unsafe { IOSurfaceGetBaseAddress(surface) } as *const u8;
                // SAFETY: Single-plane surface is locked read-only by `lock_surface`.
                let stride = unsafe { IOSurfaceGetBytesPerRow(surface) };
                if ptr.is_null() {
                    return None;
                }
                match pix_fmt {
                    FMT_BGRA | FMT_RGBA if stride >= wu * 4 => Some(LockedPixelLayout::Rgba8 {
                        ptr,
                        stride,
                        is_bgra: pix_fmt == FMT_BGRA,
                    }),
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

#[cfg(target_os = "android")]
#[expect(
    unsafe_code,
    reason = "Locks Android NDK AHardwareBuffer planes via libandroid C API"
)]
pub(crate) mod android_ahb {
    use super::{LockedPixelLayout, MacrodocPixelFormat, c_void, ptr};

    #[repr(C)]
    pub(crate) struct AHardwareBuffer {
        _unused: [u8; 0],
    }

    #[repr(C)]
    #[derive(Default)]
    pub(crate) struct AHardwareBufferDesc {
        pub(crate) width: u32,
        pub(crate) height: u32,
        pub(crate) layers: u32,
        pub(crate) format: u32,
        pub(crate) usage: u64,
        pub(crate) stride: u32,
        pub(crate) rfu0: u32,
        pub(crate) rfu1: u64,
    }

    #[repr(C)]
    #[derive(Clone, Copy)]
    pub(super) struct AHardwareBufferPlane {
        pub(super) data: *mut c_void,
        pub(super) pixel_stride: u32,
        pub(super) row_stride: u32,
    }

    #[repr(C)]
    pub(super) struct AHardwareBufferPlanes {
        pub(super) plane_count: u32,
        pub(super) planes: [AHardwareBufferPlane; 4],
    }

    const AHARDWAREBUFFER_USAGE_CPU_READ_OFTEN: u64 = 3;
    const FMT_R8G8B8A8: u32 = 1;
    const FMT_R8G8B8X8: u32 = 2;
    pub(crate) const FMT_YCBCR_P010: u32 = 0x36;

    #[link(name = "android")]
    unsafe extern "C" {
        pub(crate) fn AHardwareBuffer_acquire(buffer: *mut AHardwareBuffer);
        pub(crate) fn AHardwareBuffer_release(buffer: *mut AHardwareBuffer);
        pub(crate) fn AHardwareBuffer_describe(
            buffer: *const AHardwareBuffer,
            out_desc: *mut AHardwareBufferDesc,
        );
        pub(super) fn AHardwareBuffer_lockPlanes(
            buffer: *mut AHardwareBuffer,
            usage: u64,
            fence: i32,
            rect: *const c_void,
            out_planes: *mut AHardwareBufferPlanes,
        ) -> i32;
        pub(super) fn AHardwareBuffer_unlock(buffer: *mut AHardwareBuffer, fence: *mut i32) -> i32;
    }

    pub(super) struct LockedAhb {
        buffer: *mut AHardwareBuffer,
        pub(super) width: u32,
        pub(super) height: u32,
        pub(super) layout: LockedPixelLayout,
    }

    impl Drop for LockedAhb {
        fn drop(&mut self) {
            if !self.buffer.is_null() {
                // SAFETY: `self.buffer` was locked by `lock_ahb` and is unlocked once on drop.
                unsafe {
                    let _ = AHardwareBuffer_unlock(self.buffer, ptr::null_mut());
                }
            }
        }
    }

    /// # Safety
    /// `ptr_raw` must be null or a valid retained `AHardwareBuffer*`.
    pub(super) unsafe fn lock_ahb(
        ptr_raw: *const c_void,
        hint_fmt: MacrodocPixelFormat,
    ) -> Result<LockedAhb, i32> {
        if ptr_raw.is_null() {
            return Err(-2);
        }
        let buffer = ptr_raw as *mut AHardwareBuffer;
        let mut desc = AHardwareBufferDesc::default();
        // SAFETY: `buffer` is a valid non-null `AHardwareBuffer*` and `desc` is writable.
        unsafe { AHardwareBuffer_describe(buffer, &mut desc) };
        if desc.width == 0 || desc.height == 0 {
            return Err(-2);
        }

        let mut planes = AHardwareBufferPlanes {
            plane_count: 0,
            planes: [AHardwareBufferPlane {
                data: ptr::null_mut(),
                pixel_stride: 0,
                row_stride: 0,
            }; 4],
        };
        // SAFETY: `buffer` is valid and `planes` is a writable output descriptor.
        let rc = unsafe {
            AHardwareBuffer_lockPlanes(
                buffer,
                AHARDWAREBUFFER_USAGE_CPU_READ_OFTEN,
                -1,
                ptr::null(),
                &mut planes,
            )
        };
        if rc != 0 {
            return Err(-2);
        }
        let Some(layout) = resolve_layout(&desc, &planes, hint_fmt) else {
            // SAFETY: Unlock matches the successful `AHardwareBuffer_lockPlanes` above.
            unsafe {
                let _ = AHardwareBuffer_unlock(buffer, ptr::null_mut());
            }
            return Err(-2);
        };

        Ok(LockedAhb {
            buffer,
            width: desc.width,
            height: desc.height,
            layout,
        })
    }

    /// Derives the plane layout from the buffer's real format and locked plane geometry. The
    /// caller's hint has to agree with it, so a wrong hint can never widen the bytes read per
    /// pixel, and a format this module does not know is rejected rather than guessed.
    fn resolve_layout(
        desc: &AHardwareBufferDesc,
        planes: &AHardwareBufferPlanes,
        hint_fmt: MacrodocPixelFormat,
    ) -> Option<LockedPixelLayout> {
        let width = desc.width as usize;
        match planes.plane_count {
            3 => {
                let [p0, p1, p2, _] = planes.planes;
                if p0.data.is_null() || p1.data.is_null() || p2.data.is_null() {
                    return None;
                }
                // Camera `YUV_420_888` buffers may report a vendor format, so 8-bit 4:2:0 is
                // identified by its 1-byte luma step; reject `P010`.
                let sample_bytes: u32 = match hint_fmt {
                    MacrodocPixelFormat::Nv12FullRange if desc.format != FMT_YCBCR_P010 => 1,
                    _ => return None,
                };
                let chroma_ok = |p: AHardwareBufferPlane| {
                    let last_sample = (width.div_ceil(2) - 1) * p.pixel_stride as usize;
                    p.pixel_stride >= sample_bytes
                        && p.row_stride as usize >= last_sample + sample_bytes as usize
                };
                if p0.pixel_stride != sample_bytes
                    || (p0.row_stride as usize) < width * sample_bytes as usize
                    || !chroma_ok(p1)
                    || !chroma_ok(p2)
                {
                    return None;
                }
                let (y_ptr, u_ptr, v_ptr) = (
                    p0.data as *const u8,
                    p1.data as *const u8,
                    p2.data as *const u8,
                );
                let (y_stride, u_stride, v_stride) = (
                    p0.row_stride as usize,
                    p1.row_stride as usize,
                    p2.row_stride as usize,
                );
                let (y_px_stride, u_px_stride, v_px_stride) = (
                    p0.pixel_stride as usize,
                    p1.pixel_stride as usize,
                    p2.pixel_stride as usize,
                );
                Some(LockedPixelLayout::Yuv420TriPlanar {
                    y_ptr,
                    y_stride,
                    y_px_stride,
                    u_ptr,
                    u_stride,
                    u_px_stride,
                    v_ptr,
                    v_stride,
                    v_px_stride,
                })
            }
            1 => {
                let p0 = planes.planes[0];
                let (ptr, stride) = (p0.data as *const u8, p0.row_stride as usize);
                if ptr.is_null() {
                    return None;
                }
                match desc.format {
                    FMT_R8G8B8A8 | FMT_R8G8B8X8 if stride >= width * 4 => {
                        Some(LockedPixelLayout::Rgba8 {
                            ptr,
                            stride,
                            is_bgra: false,
                        })
                    }
                    _ => None,
                }
            }
            _ => None,
        }
    }
}

pub(super) struct LockedHardwareFrame {
    #[cfg(any(target_os = "macos", target_os = "ios"))]
    _guard: darwin_iosurface::LockedIoSurface,
    #[cfg(target_os = "android")]
    _guard: android_ahb::LockedAhb,
    width: u32,
    height: u32,
    layout: LockedPixelLayout,
}

#[cfg(not(target_os = "android"))]
#[expect(
    unsafe_code,
    reason = "Reads unaligned chroma pairs from a locked bi-planar NV12 hardware surface"
)]
unsafe fn copy_nv12_chroma_unaligned(
    uv_ptr: *const u8,
    uv_stride: usize,
    surf_dims: (usize, usize),
    roi: (usize, usize, usize),
    uv_dims: (usize, usize),
    out_uv: &mut [u8],
) {
    let (surf_w, surf_h) = surf_dims;
    let (cx, y0, cwu) = roi;
    let (uv_w, uv_h) = uv_dims;
    let pairs = cwu.div_ceil(2);
    for ur in 0..uv_h {
        let sy = (y0 + ur * 2).min(surf_h - 1);
        let uv_row = uv_ptr.wrapping_add((sy >> 1) * uv_stride);
        let dst = &mut out_uv[ur * uv_w..(ur + 1) * uv_w];
        for p in 0..pairs {
            let sx = (cx + p * 2).min(surf_w - 1);
            let off = (sx >> 1) << 1;
            let pair_ptr = uv_row.wrapping_add(off);
            // SAFETY: `off + 1 < uv_stride` and `(sy >> 1)` is within the locked chroma plane height.
            let pair = unsafe { std::slice::from_raw_parts(pair_ptr, 2) };
            dst[p * 2] = pair[0];
            dst[p * 2 + 1] = pair[1];
        }
    }
}

#[cfg(target_os = "android")]
#[expect(
    unsafe_code,
    reason = "Copies strided YUV_420_888 plane rows from a locked Android AHardwareBuffer"
)]
unsafe fn copy_triplanar_luma_row(
    y_ptr: *const u8,
    row_base: usize,
    cx: usize,
    y_px_stride: usize,
    dst: &mut [u8],
) {
    for (col, slot) in dst.iter_mut().enumerate() {
        let src = y_ptr.wrapping_add(row_base + (cx + col) * y_px_stride);
        // SAFETY: `cx + col < width` and `row_base` is within the locked AHB luma plane.
        *slot = unsafe { *src };
    }
}

impl LockedHardwareFrame {
    /// # Safety
    /// `frame.os_buffer_ptr` must be null or a valid live platform hardware buffer handle.
    #[expect(
        unsafe_code,
        reason = "Locks OS hardware pixel buffer (IOSurfaceRef/AHardwareBuffer/HostTestPlaneBuffer)"
    )]
    pub(super) unsafe fn lock(
        frame: &MacrodocExternalFrame,
        format: MacrodocPixelFormat,
    ) -> Result<Self, i32> {
        if frame.os_buffer_ptr.is_null() || frame.width == 0 || frame.height == 0 {
            return Err(-2);
        }

        #[cfg(any(target_os = "macos", target_os = "ios"))]
        {
            // SAFETY: Caller guarantees `frame.os_buffer_ptr` is a valid `IOSurfaceRef`.
            let locked = unsafe { darwin_iosurface::lock_surface(frame.os_buffer_ptr, format)? };
            let width = locked.width;
            let height = locked.height;
            let layout = locked.layout;
            Ok(Self {
                _guard: locked,
                width,
                height,
                layout,
            })
        }

        #[cfg(target_os = "android")]
        {
            // SAFETY: Caller guarantees `frame.os_buffer_ptr` is a valid `AHardwareBuffer*`.
            let locked = unsafe { android_ahb::lock_ahb(frame.os_buffer_ptr, format)? };
            let width = locked.width;
            let height = locked.height;
            let layout = locked.layout;
            Ok(Self {
                _guard: locked,
                width,
                height,
                layout,
            })
        }

        #[cfg(not(any(target_os = "macos", target_os = "ios", target_os = "android")))]
        {
            // SAFETY: On non-mobile hosts, test callers pass a valid `HostTestPlaneBuffer*`.
            let buf = unsafe {
                frame
                    .os_buffer_ptr
                    .cast::<HostTestPlaneBuffer>()
                    .as_ref()
                    .ok_or(-2)?
            };
            if buf.magic != HOST_TEST_PLANE_MAGIC
                || buf.width == 0
                || buf.height == 0
                || buf.plane0.is_null()
                || buf.format != format
            {
                return Err(-2);
            }
            let layout = match buf.format {
                MacrodocPixelFormat::Nv12FullRange => {
                    if buf.plane1.is_null() || buf.plane0_stride == 0 || buf.plane1_stride == 0 {
                        return Err(-2);
                    }
                    LockedPixelLayout::Nv12BiPlanar {
                        y_ptr: buf.plane0,
                        y_stride: buf.plane0_stride,
                        uv_ptr: buf.plane1,
                        uv_stride: buf.plane1_stride,
                        video_range: false,
                    }
                }
            };
            Ok(Self {
                width: buf.width,
                height: buf.height,
                layout,
            })
        }
    }

    pub(super) fn resolve_roi(
        &self,
        frame: &MacrodocExternalFrame,
    ) -> Result<(u32, u32, u32, u32), i32> {
        let (crop_x, crop_y, crop_w, crop_h) = if frame.crop_w == 0 || frame.crop_h == 0 {
            let use_15x = (frame.flags & FRAME_FLAG_USE_15X_ROI) != 0;
            macrodoc_engine::resolve_center_roi(self.width, self.height, use_15x)
        } else {
            let cx = frame.crop_x.min(self.width.saturating_sub(1));
            let cy = frame.crop_y.min(self.height.saturating_sub(1));
            let cw = frame.crop_w.min(self.width.saturating_sub(cx));
            let ch = frame.crop_h.min(self.height.saturating_sub(cy));
            (cx, cy, cw, ch)
        };
        if crop_w < 8 || crop_h < 8 {
            return Err(-2);
        }
        Ok((crop_x, crop_y, crop_w, crop_h))
    }

    #[inline]
    #[expect(
        unsafe_code,
        reason = "Reads a bounds-clamped pixel from the locked hardware plane pointers"
    )]
    unsafe fn sample_rgb8(&self, x: u32, y: u32) -> [u8; 3] {
        let x = x.min(self.width - 1) as usize;
        let y = y.min(self.height - 1) as usize;
        match self.layout {
            #[cfg(not(target_os = "android"))]
            LockedPixelLayout::Nv12BiPlanar {
                y_ptr,
                y_stride,
                uv_ptr,
                uv_stride,
                video_range,
            } => {
                let y_addr = y_ptr.wrapping_add(y * y_stride + x);
                // SAFETY: `(x, y)` is clamped to `(width - 1, height - 1)` within validated locked luma plane.
                let y_val = unsafe { *y_addr };
                let uv_addr = uv_ptr.wrapping_add((y / 2) * uv_stride + (x / 2) * 2);
                // SAFETY: `(x / 2, y / 2)` is within validated locked interleaved chroma plane.
                let uv = unsafe { std::slice::from_raw_parts(uv_addr, 2) };
                yuv_to_rgb8(y_val, uv[0], uv[1], video_range)
            }
            #[cfg(target_os = "android")]
            LockedPixelLayout::Yuv420TriPlanar {
                y_ptr,
                y_stride,
                y_px_stride,
                u_ptr,
                u_stride,
                u_px_stride,
                v_ptr,
                v_stride,
                v_px_stride,
            } => {
                let y_addr = y_ptr.wrapping_add(y * y_stride + x * y_px_stride);
                // SAFETY: `(x, y)` is clamped inside validated AHB luma plane strides.
                let y_val = unsafe { *y_addr };
                let u_addr = u_ptr.wrapping_add((y / 2) * u_stride + (x / 2) * u_px_stride);
                // SAFETY: `(x / 2, y / 2)` is inside validated AHB U plane strides.
                let u_val = unsafe { *u_addr };
                let v_addr = v_ptr.wrapping_add((y / 2) * v_stride + (x / 2) * v_px_stride);
                // SAFETY: `(x / 2, y / 2)` is inside validated AHB V plane strides.
                let v_val = unsafe { *v_addr };
                yuv_to_rgb8(y_val, u_val, v_val, false)
            }
            #[cfg(any(target_os = "macos", target_os = "ios", target_os = "android"))]
            LockedPixelLayout::Rgba8 {
                ptr,
                stride,
                is_bgra,
            } => {
                let p = ptr.wrapping_add(y * stride + x * 4);
                // SAFETY: `(x, y)` is clamped inside validated 4-byte-per-pixel locked plane.
                let px = unsafe { std::slice::from_raw_parts(p, 4) };
                if is_bgra {
                    [px[2], px[1], px[0]]
                } else {
                    [px[0], px[1], px[2]]
                }
            }
        }
    }

    #[expect(
        unsafe_code,
        reason = "Area-averages clamped ROI pixels from the active locked hardware surface"
    )]
    fn sample_cell_avg_rgb8(
        &self,
        x0: u32,
        y0: u32,
        span_x: u32,
        span_y: u32,
        taps_x: u32,
        taps_y: u32,
    ) -> [u8; 3] {
        let tap_count = taps_x * taps_y;
        let half = tap_count / 2;
        let (mut r_sum, mut g_sum, mut b_sum) = (0u32, 0u32, 0u32);
        for ty in 0..taps_y {
            let sy = y0 + ((ty * span_y + span_y / 2) / taps_y).min(span_y - 1);
            for tx in 0..taps_x {
                let sx = x0 + ((tx * span_x + span_x / 2) / taps_x).min(span_x - 1);
                // SAFETY: `self` holds the active hardware lock and `sample_rgb8` clamps `(sx, sy)`.
                let rgb = unsafe { self.sample_rgb8(sx, sy) };
                r_sum += rgb[0] as u32;
                g_sum += rgb[1] as u32;
                b_sum += rgb[2] as u32;
            }
        }
        [
            ((r_sum + half) / tap_count) as u8,
            ((g_sum + half) / tap_count) as u8,
            ((b_sum + half) / tap_count) as u8,
        ]
    }

    pub(super) fn downsample_roi_rgb8(
        &self,
        roi: (u32, u32, u32, u32),
        dst_w: u32,
        dst_h: u32,
    ) -> Vec<u8> {
        let (cx, cy, cw, ch) = roi;
        let mut out = vec![0u8; (dst_w * dst_h * 3) as usize];
        if dst_w == 0 || dst_h == 0 || cw == 0 || ch == 0 {
            return out;
        }
        // Sample up to a 3x3 grid inside each source cell to eliminate nearest-neighbor aliasing
        // shimmer while staying well under 1 ms on 20 Hz viewfinder frames.
        let taps_x = (cw / dst_w).clamp(1, 3);
        let taps_y = (ch / dst_h).clamp(1, 3);
        for dy in 0..dst_h {
            let y0 = cy + ((dy as u64 * ch as u64) / dst_h as u64) as u32;
            let y1 = (cy + (((dy as u64 + 1) * ch as u64) / dst_h as u64) as u32).max(y0 + 1);
            let span_y = y1 - y0;
            for dx in 0..dst_w {
                let x0 = cx + ((dx as u64 * cw as u64) / dst_w as u64) as u32;
                let x1 = (cx + (((dx as u64 + 1) * cw as u64) / dst_w as u64) as u32).max(x0 + 1);
                let span_x = x1 - x0;
                let rgb = self.sample_cell_avg_rgb8(x0, y0, span_x, span_y, taps_x, taps_y);
                let off = ((dy * dst_w + dx) * 3) as usize;
                out[off..off + 3].copy_from_slice(&rgb);
            }
        }
        out
    }

    #[expect(
        unsafe_code,
        reason = "Copies clamped ROI strip pixels from the active locked hardware surface"
    )]
    pub(super) fn copy_roi_strip_rgb8(
        &self,
        roi: (u32, u32, u32, u32),
        y_offset: u32,
        strip_rows: u32,
        out_rgb8: &mut [u8],
    ) {
        let (cx, cy, cw, _ch) = roi;
        for row in 0..strip_rows {
            let sy = cy + y_offset + row;
            let row_base = (row as usize) * (cw as usize) * 3;
            for col in 0..cw {
                // SAFETY: `self` holds the active hardware lock and `sample_rgb8` clamps coordinates.
                let rgb = unsafe { self.sample_rgb8(cx + col, sy) };
                let off = row_base + (col as usize) * 3;
                out_rgb8[off..off + 3].copy_from_slice(&rgb);
            }
        }
    }

    pub(super) fn is_nv12_compatible(&self) -> Option<bool> {
        match self.layout {
            #[cfg(not(target_os = "android"))]
            LockedPixelLayout::Nv12BiPlanar { video_range, .. } => Some(video_range),
            #[cfg(target_os = "android")]
            LockedPixelLayout::Yuv420TriPlanar { .. } => Some(false),
            #[cfg(any(target_os = "macos", target_os = "ios", target_os = "android"))]
            LockedPixelLayout::Rgba8 { .. } => None,
        }
    }

    /// Copies `[y_offset..y_offset+strip_rows]` of `roi` into compact bi-planar NV12 buffers
    /// (`out_y`: `cw * strip_rows`, `out_uv`: `ceil(cw/2)*2 * ceil(strip_rows/2)`).
    #[expect(
        unsafe_code,
        reason = "Bulk row copies from validated locked hardware Y/UV plane pointers"
    )]
    pub(super) fn copy_roi_strip_nv12(
        &self,
        roi: (u32, u32, u32, u32),
        y_offset: u32,
        strip_rows: u32,
        out_y: &mut [u8],
        out_uv: &mut [u8],
    ) {
        let (cx, cy, cw, _ch) = roi;
        let cwu = cw as usize;
        let rows_u = strip_rows as usize;
        let uv_w = cwu.div_ceil(2) * 2;
        let uv_h = rows_u.div_ceil(2);
        match self.layout {
            #[cfg(not(target_os = "android"))]
            LockedPixelLayout::Nv12BiPlanar {
                y_ptr,
                y_stride,
                uv_ptr,
                uv_stride,
                ..
            } => {
                for r in 0..rows_u {
                    let sy = (cy + y_offset) as usize + r;
                    let src = y_ptr.wrapping_add(sy * y_stride + cx as usize);
                    let dst = out_y.as_mut_ptr().wrapping_add(r * cwu);
                    // SAFETY: ROI was clamped to `(width, height)` and `out_y` has `rows_u * cwu` bytes.
                    unsafe { ptr::copy_nonoverlapping(src, dst, cwu) };
                }
                if (cx & 1) == 0 && ((cy + y_offset) & 1) == 0 {
                    let uv_y0 = ((cy + y_offset) as usize) >> 1;
                    let uv_x0 = (cx as usize) & !1;
                    for ur in 0..uv_h {
                        let src = uv_ptr.wrapping_add((uv_y0 + ur) * uv_stride + uv_x0);
                        let dst = out_uv.as_mut_ptr().wrapping_add(ur * uv_w);
                        // SAFETY: Even-aligned ROI fits inside validated chroma plane and `out_uv`.
                        unsafe { ptr::copy_nonoverlapping(src, dst, uv_w) };
                    }
                } else {
                    // SAFETY: `uv_ptr` is valid for the locked chroma plane dimensions.
                    unsafe {
                        copy_nv12_chroma_unaligned(
                            uv_ptr,
                            uv_stride,
                            (self.width as usize, self.height as usize),
                            (cx as usize, (cy + y_offset) as usize, cwu),
                            (uv_w, uv_h),
                            out_uv,
                        );
                    }
                }
            }
            #[cfg(target_os = "android")]
            LockedPixelLayout::Yuv420TriPlanar {
                y_ptr,
                y_stride,
                y_px_stride,
                u_ptr,
                u_stride,
                u_px_stride,
                v_ptr,
                v_stride,
                v_px_stride,
            } => {
                for r in 0..rows_u {
                    let sy = (cy + y_offset) as usize + r;
                    if y_px_stride == 1 {
                        let src = y_ptr.wrapping_add(sy * y_stride + cx as usize);
                        let dst = out_y.as_mut_ptr().wrapping_add(r * cwu);
                        // SAFETY: Contiguous luma row fits inside validated AHB plane and `out_y`.
                        unsafe { ptr::copy_nonoverlapping(src, dst, cwu) };
                    } else {
                        let dst = &mut out_y[r * cwu..(r + 1) * cwu];
                        // SAFETY: `sy < height` and `cx + cwu <= width` inside locked AHB plane.
                        unsafe {
                            copy_triplanar_luma_row(
                                y_ptr,
                                sy * y_stride,
                                cx as usize,
                                y_px_stride,
                                dst,
                            );
                        }
                    }
                }
                let pairs = cwu.div_ceil(2);
                for ur in 0..uv_h {
                    let sy = ((cy + y_offset) as usize + ur * 2).min(self.height as usize - 1);
                    let chy = sy >> 1;
                    let dst = &mut out_uv[ur * uv_w..(ur + 1) * uv_w];
                    for p in 0..pairs {
                        let sx = (cx as usize + p * 2).min(self.width as usize - 1);
                        let chx = sx >> 1;
                        let u_addr = u_ptr.wrapping_add(chy * u_stride + chx * u_px_stride);
                        let v_addr = v_ptr.wrapping_add(chy * v_stride + chx * v_px_stride);
                        // SAFETY: `(chx, chy)` is clamped inside validated AHB U plane.
                        dst[p * 2] = unsafe { *u_addr };
                        // SAFETY: `(chx, chy)` is clamped inside validated AHB V plane.
                        dst[p * 2 + 1] = unsafe { *v_addr };
                    }
                }
            }
            #[cfg(any(target_os = "macos", target_os = "ios", target_os = "android"))]
            LockedPixelLayout::Rgba8 { .. } => {}
        }
    }
}

#[inline]
pub(crate) fn yuv_to_rgb8(y_in: u8, u_in: u8, v_in: u8, video_range: bool) -> [u8; 3] {
    yuv_bt601_to_srgb_u8(y_in, u_in, v_in, video_range)
}
