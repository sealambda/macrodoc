// SPDX-License-Identifier: MPL-2.0

use std::path::PathBuf;

use crate::CaptureProfile;

use super::pdf_stream::{resolve_pdf_timestamp_secs, unix_seconds_to_utc_ymdhms};
use super::{
    PdfAttachment, PdfAttachmentRelationship, PdfPageInput, PdfTextSpan, StreamingPdfA3uBuilder,
    StreamingPdfPageMeta, build_pdfa_3u_document, build_pdfa_3u_document_with_attachments,
    is_mask_only_page,
};

fn write_artifact(name: &str, bytes: &[u8]) {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
        .parent()
        .unwrap()
        .parent()
        .unwrap()
        .join("target/test-artifacts/pdfa");
    std::fs::create_dir_all(&root).unwrap();
    std::fs::write(root.join(name), bytes).unwrap();
}

fn assert_streaming_jbig2_xor_flag(p_mono: &PdfPageInput) {
    let run = |title: &str, fault: Option<usize>| -> bool {
        let mut builder = StreamingPdfA3uBuilder::new(title);
        let meta = StreamingPdfPageMeta {
            width: p_mono.width,
            height: p_mono.height,
            dpi: 300,
            profile: CaptureProfile::ProfileAMrc,
            max_bg_residual: p_mono.max_bg_residual,
            achromatic_fraction: p_mono.achromatic_fraction,
            colored_text_present: p_mono.colored_text_present,
            text_spans: p_mono.text_spans.clone(),
            fault_flip_jbig2_byte: fault,
        };
        builder
            .add_page_from_bands(meta, |y_start, band_h, out_rgb, out_mask| {
                let len = (band_h as usize) * (p_mono.width as usize);
                let start = (y_start as usize) * (p_mono.width as usize);
                out_rgb.copy_from_slice(&p_mono.rgb8[start * 3..(start + len) * 3]);
                out_mask.copy_from_slice(&p_mono.mrc_mask[start..start + len]);
                Ok(())
            })
            .unwrap();
        builder.all_jbig2_xor_zero()
    };
    assert!(run("Clean JBIG2 Check", None));
    assert!(!run("Fallback G4 Check", Some(40)));
}

fn render_hayro_first_page(name: &str, bytes: Vec<u8>) -> hayro::vello_cpu::Pixmap {
    let parsed = hayro_syntax::Pdf::new(std::sync::Arc::new(bytes))
        .unwrap_or_else(|e| panic!("hayro parse failed on {name}: {e:?}"));
    let pixmaps = hayro::render_pdf(
        &parsed,
        300.0 / 72.0,
        hayro::hayro_interpret::InterpreterSettings::default(),
        &hayro::RenderSettings::default(),
        None,
    )
    .unwrap_or_else(|| panic!("hayro returned None for {name}"));
    assert!(!pixmaps.is_empty(), "hayro rendered zero pages for {name}");
    assert!(pixmaps[0].width() > 0 && pixmaps[0].height() > 0);
    pixmaps.into_iter().next().unwrap()
}

#[test]
fn generates_profile_a_multiscript_mono_colored_and_profile_b_rendered_by_hayro() {
    let w = 256u32;
    let h = 256u32;
    let mut rgb = vec![245u8; (w * h * 3) as usize];
    let mut mask = vec![0u8; (w * h) as usize];
    for y in 40..90 {
        for x in 40..210 {
            if (x + y) % 4 < 2 {
                mask[(y * w + x) as usize] = 1;
                let off = ((y * w + x) * 3) as usize;
                rgb[off..off + 3].copy_from_slice(&[15, 20, 180]);
            }
        }
    }
    let multiscript_spans = vec![PdfTextSpan {
        text: "Total $1,430.50 - 請求書 العربية 📄".to_owned(),
        bbox_norm: [0.1, 0.15, 0.85, 0.25],
    }];

    let p_color = PdfPageInput {
        width: w,
        height: h,
        dpi: 300,
        profile: CaptureProfile::ProfileAMrc,
        rgb8: rgb.clone(),
        mrc_mask: mask.clone(),
        max_bg_residual: 0.08,
        achromatic_fraction: 0.70,
        colored_text_present: true,
        text_spans: multiscript_spans.clone(),
        fault_flip_jbig2_byte: None,
    };
    let pdf_color = build_pdfa_3u_document("Macrodoc Profile A Color", &[p_color]).unwrap();
    write_artifact("profile_a_color_multiscript.pdf", &pdf_color);

    let mut mask_mono = vec![0u8; (w * h) as usize];
    let mut rgb_mono = vec![250u8; (w * h * 3) as usize];
    for y in 60..110 {
        for x in 50..190 {
            if (x % 5) < 2 {
                mask_mono[(y * w + x) as usize] = 1;
                let off = ((y * w + x) * 3) as usize;
                rgb_mono[off..off + 3].copy_from_slice(&[12, 12, 12]);
            }
        }
    }
    let p_mono = PdfPageInput {
        width: w,
        height: h,
        dpi: 300,
        profile: CaptureProfile::ProfileAMrc,
        rgb8: rgb_mono,
        mrc_mask: mask_mono,
        max_bg_residual: 0.01,
        achromatic_fraction: 0.999,
        colored_text_present: false,
        text_spans: multiscript_spans.clone(),
        fault_flip_jbig2_byte: None,
    };
    let pdf_mono =
        build_pdfa_3u_document("Macrodoc Profile A Mono", std::slice::from_ref(&p_mono)).unwrap();
    write_artifact("profile_a_mono_short_circuit.pdf", &pdf_mono);

    let mut p_fb = p_mono.clone();
    p_fb.fault_flip_jbig2_byte = Some(40);
    let pdf_fb = build_pdfa_3u_document("Macrodoc Flate 1-Bit Fallback", &[p_fb]).unwrap();
    write_artifact("profile_a_flate_1bit_fallback.pdf", &pdf_fb);
    assert_streaming_jbig2_xor_flag(&p_mono);

    let p_forensic = PdfPageInput {
        width: w,
        height: h,
        dpi: 300,
        profile: CaptureProfile::ProfileBForensic,
        rgb8: rgb,
        mrc_mask: mask,
        max_bg_residual: 0.15,
        achromatic_fraction: 0.70,
        colored_text_present: true,
        text_spans: multiscript_spans,
        fault_flip_jbig2_byte: None,
    };
    let pdf_forensic =
        build_pdfa_3u_document("Macrodoc Profile B Forensic", &[p_forensic]).unwrap();
    write_artifact("profile_b_forensic.pdf", &pdf_forensic);

    let color_px = render_hayro_first_page("color", pdf_color);
    let mono_px = render_hayro_first_page("mono", pdf_mono);
    let fb_px = render_hayro_first_page("flate_fb", pdf_fb);
    let _forensic_px = render_hayro_first_page("forensic", pdf_forensic);

    assert_eq!(mono_px.width(), fb_px.width());
    assert_eq!(mono_px.height(), fb_px.height());
    assert_eq!(
        mono_px.data_as_u8_slice(),
        fb_px.data_as_u8_slice(),
        "JBIG2 and Flate 1-bit fallback masks diverged in rendered polarity/pixels"
    );
    let mono_rgba = mono_px.data_as_u8_slice();
    assert!(mono_rgba[0] > 240 && mono_rgba[1] > 240 && mono_rgba[2] > 240);
    let dark_count = mono_rgba
        .as_chunks::<4>()
        .0
        .iter()
        .filter(|px| px[0] < 64 && px[1] < 64 && px[2] < 64)
        .count();
    let total_px = mono_rgba.len() / 4;
    assert!(dark_count > 0 && dark_count < total_px / 4);
    let color_rgba = color_px.data_as_u8_slice();
    assert!(color_rgba[0] > 220 && color_rgba[1] > 220 && color_rgba[2] > 220);
}

fn fill_streaming_test_band(
    w: u32,
    h: u32,
    y_start: u32,
    band_h: u32,
    rgb: &mut [u8],
    mask: &mut [u8],
) {
    for ly in 0..band_h {
        let gy = y_start + ly;
        let paper = (180 + (gy * 60 / h)) as u8;
        for x in 0..w {
            let idx = (ly * w + x) as usize;
            let is_ink = (100..260).contains(&gy) && (120..380).contains(&x) && (x % 7) < 2;
            mask[idx] = u8::from(is_ink);
            let pixel = if is_ink {
                [20, 25, 160]
            } else {
                [paper, paper, paper.saturating_sub(4)]
            };
            rgb[idx * 3..idx * 3 + 3].copy_from_slice(&pixel);
        }
    }
}

#[test]
fn streaming_builder_256_row_bands_pull_push_and_source_date_epoch() {
    let w = 512u32;
    let h = 640u32;
    let mut builder = StreamingPdfA3uBuilder::new("Macrodoc Streaming Test");
    let meta = StreamingPdfPageMeta {
        width: w,
        height: h,
        dpi: 400,
        profile: CaptureProfile::ProfileAMrc,
        max_bg_residual: 0.08,
        achromatic_fraction: 0.72,
        colored_text_present: true,
        text_spans: vec![PdfTextSpan {
            text: "BANDED-400DPI".to_owned(),
            bbox_norm: [0.1, 0.1, 0.6, 0.2],
        }],
        fault_flip_jbig2_byte: None,
    };

    let mut bands_seen: Vec<(u32, u32)> = Vec::new();
    builder
        .add_page_from_bands(meta, |y_start, band_h, rgb, mask| {
            bands_seen.push((y_start, band_h));
            assert_eq!(rgb.len(), (w * band_h * 3) as usize);
            assert_eq!(mask.len(), (w * band_h) as usize);
            fill_streaming_test_band(w, h, y_start, band_h, rgb, mask);
            Ok(())
        })
        .unwrap();

    assert_eq!(bands_seen, vec![(0, 256), (256, 256), (512, 128)]);
    let pdf_bytes = builder.finish().unwrap();

    // Verify SOURCE_DATE_EPOCH conversion and matching PDF/XMP timestamps
    assert_eq!(
        unix_seconds_to_utc_ymdhms(1_765_411_200),
        (2025, 12, 11, 0, 0, 0)
    );
    let (yr, mo, dy, hr, mn, sc) = unix_seconds_to_utc_ymdhms(resolve_pdf_timestamp_secs());
    let expected_xmp = format!(
        "<xmp:CreateDate>{yr:04}-{mo:02}-{dy:02}T{hr:02}:{mn:02}:{sc:02}Z</xmp:CreateDate>"
    );
    let pdf_str = String::from_utf8_lossy(&pdf_bytes);
    assert!(
        pdf_str.contains(&expected_xmp),
        "missing XMP timestamp {expected_xmp}"
    );
    assert!(pdf_str.contains("<pdfaid:part>3</pdfaid:part>"));
    assert!(pdf_str.contains("<pdfaid:conformance>U</pdfaid:conformance>"));

    // Render via hayro to confirm valid PDF/A-3u structure
    let parsed = hayro_syntax::Pdf::new(std::sync::Arc::new(pdf_bytes)).unwrap();
    let pixmaps = hayro::render_pdf(
        &parsed,
        1.0,
        hayro::hayro_interpret::InterpreterSettings::default(),
        &hayro::RenderSettings::default(),
        None,
    )
    .unwrap();
    assert_eq!(pixmaps.len(), 1);
}

#[test]
fn pdfa3u_zero_span_omits_font_and_hashes_images_into_id() {
    let w = 128u32;
    let h = 128u32;
    let rgb = vec![248u8; (w * h * 3) as usize];
    let mut mask = vec![0u8; (w * h) as usize];
    for y in 20..50 {
        for x in 20..100 {
            if (x % 4) < 2 {
                mask[(y * w + x) as usize] = 1;
            }
        }
    }

    let p_zero = PdfPageInput {
        width: w,
        height: h,
        dpi: 300,
        profile: CaptureProfile::ProfileAMrc,
        rgb8: rgb.clone(),
        mrc_mask: mask.clone(),
        max_bg_residual: 0.01,
        achromatic_fraction: 1.0,
        colored_text_present: false,
        text_spans: vec![],
        fault_flip_jbig2_byte: None,
    };
    let pdf_zero =
        build_pdfa_3u_document("Zero Span OCR Pending", std::slice::from_ref(&p_zero)).unwrap();
    write_artifact("profile_a_zero_span_ocr_pending.pdf", &pdf_zero);
    let zero_str = String::from_utf8_lossy(&pdf_zero);
    assert!(
        !zero_str.contains("GlyphLessFont"),
        "0-span PDF must omit GlyphLessFont"
    );
    assert!(
        !zero_str.contains("/F0 "),
        "0-span PDF must omit /F0 resource"
    );

    let mut mask2 = mask.clone();
    mask2[(30 * w + 30) as usize] ^= 1;
    let mut b1 = StreamingPdfA3uBuilder::new("Same Title").with_timestamp_utc_secs(1_765_411_200);
    let mut b2 = StreamingPdfA3uBuilder::new("Same Title").with_timestamp_utc_secs(1_765_411_200);
    for (b, m) in [(&mut b1, &mask), (&mut b2, &mask2)] {
        b.add_page_from_bands(
            StreamingPdfPageMeta {
                width: w,
                height: h,
                dpi: 300,
                profile: CaptureProfile::ProfileAMrc,
                max_bg_residual: 0.01,
                achromatic_fraction: 1.0,
                colored_text_present: false,
                text_spans: vec![],
                fault_flip_jbig2_byte: None,
            },
            |y_start, band_h, out_rgb, out_mask| {
                let s = (y_start as usize) * (w as usize);
                let n = (band_h as usize) * (w as usize);
                out_rgb.copy_from_slice(&rgb[s * 3..(s + n) * 3]);
                out_mask.copy_from_slice(&m[s..s + n]);
                Ok(())
            },
        )
        .unwrap();
    }
    assert_ne!(b1.finish().unwrap(), b2.finish().unwrap());
}

#[test]
fn pdfa3u_adversarial_tounicode_and_af_roundtrip() {
    let w = 128u32;
    let h = 128u32;
    let rgb = vec![248u8; (w * h * 3) as usize];
    let mut mask = vec![0u8; (w * h) as usize];
    for y in 20..50 {
        for x in 20..100 {
            if (x % 4) < 2 {
                mask[(y * w + x) as usize] = 1;
            }
        }
    }

    // 3. Adversarial /ToUnicode characters + XML control title + /AF macrodoc.json attachment
    let payload =
        br#"{"schema":"macrodoc.record.v1","capture":{"ocr_status":"completed"}}"#.to_vec();
    let att = PdfAttachment {
        filename: "macrodoc.json".to_owned(),
        mime_type: "application/json".to_owned(),
        description: "Macrodoc grounded capture metadata v1".to_owned(),
        relationship: PdfAttachmentRelationship::Supplement,
        bytes: payload,
    };
    let p_adv = PdfPageInput {
        width: w,
        height: h,
        dpi: 300,
        profile: CaptureProfile::ProfileAMrc,
        rgb8: rgb,
        mrc_mask: mask,
        max_bg_residual: 0.01,
        achromatic_fraction: 1.0,
        colored_text_present: false,
        text_spans: vec![PdfTextSpan {
            text: "A\u{0000}B\u{FEFF}C\u{FFFE}D\u{FFFF}E\u{0007}\t請求書 📄".to_owned(),
            bbox_norm: [0.1, 0.1, 0.9, 0.2],
        }],
        fault_flip_jbig2_byte: None,
    };
    let title = "Receipt <1> & \"Test\"\u{0007}";
    let pdf_af_1 = build_pdfa_3u_document_with_attachments(
        title,
        std::slice::from_ref(&p_adv),
        std::slice::from_ref(&att),
    )
    .unwrap();
    write_artifact("profile_a_adversarial_tounicode_af.pdf", &pdf_af_1);
    let af_str = String::from_utf8_lossy(&pdf_af_1);
    assert!(
        af_str.contains("/Subtype /application#2Fjson"),
        "pdf-writer must single-escape MIME slash to /application#2Fjson"
    );
    assert!(
        !af_str.contains("#232F"),
        "MIME type must not double-escape #"
    );
    assert!(af_str.contains("/AFRelationship /Supplement"));
    assert!(af_str.contains("/EmbeddedFiles"));
    assert!(af_str.contains("/AF ["));
    assert!(af_str.contains("Receipt &lt;1&gt; &amp; &quot;Test&quot;"));

    // 4. Deterministic two-run byte-for-byte equality under fixed timestamp
    let build_fixed = || {
        let mut b = StreamingPdfA3uBuilder::new(title).with_timestamp_utc_secs(1_765_411_200);
        b.add_attachment(att.clone()).unwrap();
        b.add_page_from_bands(
            StreamingPdfPageMeta {
                width: w,
                height: h,
                dpi: 300,
                profile: CaptureProfile::ProfileAMrc,
                max_bg_residual: 0.01,
                achromatic_fraction: 1.0,
                colored_text_present: false,
                text_spans: p_adv.text_spans.clone(),
                fault_flip_jbig2_byte: None,
            },
            |y_start, band_h, out_rgb, out_mask| {
                let s = (y_start as usize) * (w as usize);
                let n = (band_h as usize) * (w as usize);
                out_rgb.copy_from_slice(&p_adv.rgb8[s * 3..(s + n) * 3]);
                out_mask.copy_from_slice(&p_adv.mrc_mask[s..s + n]);
                Ok(())
            },
        )
        .unwrap();
        b.finish().unwrap()
    };
    let run_a = build_fixed();
    let run_b = build_fixed();
    assert_eq!(run_a, run_b, "PDF/A-3u with /AF must be byte-deterministic");
}

#[test]
fn profile_b_forensic_streams_multi_band_strips_without_full_frame_alloc() {
    let w = 512u32;
    let h = 640u32;
    let mut builder = StreamingPdfA3uBuilder::new("Macrodoc Forensic Banded");
    let meta = StreamingPdfPageMeta {
        width: w,
        height: h,
        dpi: 400,
        profile: CaptureProfile::ProfileBForensic,
        max_bg_residual: 0.15,
        achromatic_fraction: 0.65,
        colored_text_present: true,
        text_spans: vec![PdfTextSpan {
            text: "FORENSIC-BANDED".to_owned(),
            bbox_norm: [0.1, 0.1, 0.7, 0.2],
        }],
        fault_flip_jbig2_byte: None,
    };

    let mut bands_seen = Vec::new();
    builder
        .add_page_from_bands(meta, |y_start, band_h, rgb, mask| {
            bands_seen.push((y_start, band_h));
            assert_eq!(rgb.len(), (w * band_h * 3) as usize);
            assert_eq!(mask.len(), (w * band_h) as usize);
            for ly in 0..band_h {
                let gy = y_start + ly;
                let tone = (160 + (gy * 80 / h)) as u8;
                for x in 0..w {
                    let idx = (ly * w + x) as usize;
                    rgb[idx * 3] = tone;
                    rgb[idx * 3 + 1] = tone.saturating_sub(10);
                    rgb[idx * 3 + 2] = tone.saturating_sub(20);
                }
            }
            Ok(())
        })
        .unwrap();

    assert_eq!(bands_seen, vec![(0, 256), (256, 256), (512, 128)]);
    let pdf_bytes = builder.finish().unwrap();
    write_artifact("profile_b_forensic_multi_band.pdf", &pdf_bytes);

    let pdf_str = String::from_utf8_lossy(&pdf_bytes);
    assert!(pdf_str.contains("/ImForensicStrip0"));
    assert!(pdf_str.contains("/ImForensicStrip1"));
    assert!(pdf_str.contains("/ImForensicStrip2"));

    let parsed = hayro_syntax::Pdf::new(std::sync::Arc::new(pdf_bytes)).unwrap();
    let pixmaps = hayro::render_pdf(
        &parsed,
        1.0,
        hayro::hayro_interpret::InterpreterSettings::default(),
        &hayro::RenderSettings::default(),
        None,
    )
    .unwrap();
    assert_eq!(pixmaps.len(), 1);
}

#[test]
fn pale_highlight_or_colored_text_keeps_the_background_layer() {
    assert!(is_mask_only_page(0.9995, 0.01, false));
    assert!(
        !is_mask_only_page(0.99, 0.01, false),
        "1% of the page has color"
    );
    assert!(!is_mask_only_page(0.9995, 0.01, true));
}
