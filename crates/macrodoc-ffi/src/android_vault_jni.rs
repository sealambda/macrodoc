// SPDX-License-Identifier: MPL-2.0

//! Direct Rust Android JNI exports for the vault data plane (`D1` sealed-`memfd` PDF viewing,
//! `D2` FD clean-share streaming, and encrypted WebP preview reads/stores).

#[cfg(target_os = "android")]
#[expect(
    unsafe_code,
    reason = "Direct Rust JNI exports and Linux memfd_create/fcntl syscalls for Android vault data plane"
)]
pub mod android_vault_exports {
    use std::ffi::CString;
    use std::fs::File;
    use std::io::{Seek, SeekFrom, Write};
    use std::os::fd::{AsRawFd, FromRawFd, IntoRawFd};

    use jni::objects::{JByteArray, JClass, JString};
    use jni::sys::{jarray, jint};
    use jni::{EnvUnowned, Outcome};
    use macrodoc_engine::pdf_scrub::PdfScrubMode;

    use crate::android_jni::is_rgba8_len;
    use crate::frame_plane::{
        macrodoc_vault_store_page_preview_rgba8, macrodoc_vault_stream_pdf_to_fd,
        read_unlocked_vault_pdf_bytes, read_unlocked_vault_preview_webp,
    };

    /// Creates an anonymous sealed `memfd` containing the decrypted vault PDF (`D1` zero-flash
    /// viewing via Android `ParcelFileDescriptor.adoptFd(fd)` -> `PdfRenderer`).
    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_sealambda_macrodoc_NativeFrameBridge_openVaultPdfMemfd<
        'caller,
    >(
        mut unowned_env: EnvUnowned<'caller>,
        _class: JClass<'caller>,
        vault_root: JString<'caller>,
        doc_id: JString<'caller>,
    ) -> jint {
        match unowned_env
            .with_env(|env| -> jni::errors::Result<jint> {
                if vault_root.is_null() || doc_id.is_null() {
                    return Ok(-2);
                }
                let root = vault_root.try_to_string(env)?;
                let id = doc_id.try_to_string(env)?;
                let mode = PdfScrubMode::OriginalVerbatim;
                let bytes = match read_unlocked_vault_pdf_bytes(&root, &id, mode) {
                    Ok(bytes) => bytes,
                    Err(code) => return Ok(code),
                };
                // SAFETY: Linux `memfd_create` syscall takes a NUL-terminated name and flags.
                let raw_fd = unsafe {
                    libc::syscall(
                        libc::SYS_memfd_create,
                        c"mdoc_pdf".as_ptr(),
                        libc::MFD_CLOEXEC | libc::MFD_ALLOW_SEALING,
                    )
                } as i32;
                if raw_fd < 0 {
                    return Ok(-4);
                }
                // SAFETY: `raw_fd` is a freshly created owned file descriptor.
                let mut mem_file = unsafe { File::from_raw_fd(raw_fd) };
                if mem_file.write_all(&bytes).is_err() || mem_file.seek(SeekFrom::Start(0)).is_err()
                {
                    return Ok(-4);
                }
                let seals = libc::F_SEAL_WRITE
                    | libc::F_SEAL_SHRINK
                    | libc::F_SEAL_GROW
                    | libc::F_SEAL_SEAL;
                // SAFETY: `mem_file` owns a valid memfd created with `MFD_ALLOW_SEALING`.
                let sealed = unsafe { libc::fcntl(mem_file.as_raw_fd(), libc::F_ADD_SEALS, seals) };
                if sealed != 0 {
                    return Ok(-4);
                }
                Ok(mem_file.into_raw_fd())
            })
            .into_outcome()
        {
            Outcome::Ok(fd) => fd,
            Outcome::Err(_) | Outcome::Panic(_) => -1,
        }
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_sealambda_macrodoc_NativeFrameBridge_streamVaultPdfToFd<
        'caller,
    >(
        mut unowned_env: EnvUnowned<'caller>,
        _class: JClass<'caller>,
        vault_root: JString<'caller>,
        doc_id: JString<'caller>,
        dest_fd: jint,
        scrub_mode: jint,
    ) -> jint {
        match unowned_env
            .with_env(|env| -> jni::errors::Result<jint> {
                if vault_root.is_null() || doc_id.is_null() || dest_fd < 0 || scrub_mode < 0 {
                    return Ok(-2);
                }
                let Ok(c_root) = CString::new(vault_root.try_to_string(env)?) else {
                    return Ok(-2);
                };
                let Ok(c_id) = CString::new(doc_id.try_to_string(env)?) else {
                    return Ok(-2);
                };
                // SAFETY: Strings are NUL-terminated UTF-8 and `dest_fd` is non-negative.
                let rc = unsafe {
                    macrodoc_vault_stream_pdf_to_fd(
                        c_root.as_ptr(),
                        c_id.as_ptr(),
                        dest_fd,
                        scrub_mode as u32,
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
    pub extern "system" fn Java_com_sealambda_macrodoc_NativeFrameBridge_readVaultPagePreviewWebp<
        'caller,
    >(
        mut unowned_env: EnvUnowned<'caller>,
        _class: JClass<'caller>,
        vault_root: JString<'caller>,
        doc_id: JString<'caller>,
        page_num: jint,
    ) -> jarray {
        match unowned_env
            .with_env(|env| -> jni::errors::Result<jarray> {
                if vault_root.is_null() || doc_id.is_null() || page_num <= 0 {
                    return Ok(JByteArray::null().into_raw());
                }
                let root = vault_root.try_to_string(env)?;
                let id = doc_id.try_to_string(env)?;
                let Ok(webp) = read_unlocked_vault_preview_webp(&root, &id, page_num as u32) else {
                    return Ok(JByteArray::null().into_raw());
                };
                let arr = env.byte_array_from_slice(&webp)?;
                Ok(arr.into_raw())
            })
            .into_outcome()
        {
            Outcome::Ok(arr) => arr,
            Outcome::Err(_) | Outcome::Panic(_) => JByteArray::null().into_raw(),
        }
    }

    #[unsafe(no_mangle)]
    pub extern "system" fn Java_com_sealambda_macrodoc_NativeFrameBridge_storeVaultPagePreviewRgba8<
        'caller,
    >(
        mut unowned_env: EnvUnowned<'caller>,
        _class: JClass<'caller>,
        vault_root: JString<'caller>,
        doc_id: JString<'caller>,
        page_num: jint,
        rgba8: JByteArray<'caller>,
        width: jint,
        height: jint,
    ) -> jint {
        match unowned_env
            .with_env(|env| -> jni::errors::Result<jint> {
                if vault_root.is_null() || doc_id.is_null() || rgba8.is_null() || page_num <= 0 {
                    return Ok(-2);
                }
                let Ok(c_root) = CString::new(vault_root.try_to_string(env)?) else {
                    return Ok(-2);
                };
                let Ok(c_id) = CString::new(doc_id.try_to_string(env)?) else {
                    return Ok(-2);
                };
                let pixels = env.convert_byte_array(&rgba8)?;
                if !is_rgba8_len(pixels.len(), width, height) {
                    return Ok(-2);
                }
                // SAFETY: Strings are NUL-terminated and `pixels` holds `width * height * 4` bytes.
                let rc = unsafe {
                    macrodoc_vault_store_page_preview_rgba8(
                        c_root.as_ptr(),
                        c_id.as_ptr(),
                        page_num as u32,
                        pixels.as_ptr(),
                        width as u32,
                        height as u32,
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
}
