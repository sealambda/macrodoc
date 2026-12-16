// SPDX-License-Identifier: MPL-2.0

//! PNG / PPM P6 image decoding and multi-strip/multi-tile `rxing` barcode scanning.

use std::collections::BTreeMap;
use std::fs;
use std::path::Path;

use macrodoc_ml::{DecodedBarcode, decode_barcodes_with_consensus};

fn decode_png_rgb8(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let mut decoder = png::Decoder::new(std::io::Cursor::new(bytes));
    decoder.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut reader = decoder
        .read_info()
        .map_err(|e| format!("PNG header error: {e}"))?;
    let buf_size = reader
        .output_buffer_size()
        .ok_or_else(|| "PNG output buffer size overflow".to_owned())?;
    let mut buf = vec![0u8; buf_size];
    let info = reader
        .next_frame(&mut buf)
        .map_err(|e| format!("PNG decode error: {e}"))?;
    let width = info.width;
    let height = info.height;
    let src = &buf[..info.buffer_size()];
    let total_px = (width as usize) * (height as usize);
    let rgb8 = match info.color_type {
        png::ColorType::Rgb => src[..total_px * 3].to_vec(),
        png::ColorType::Rgba => {
            let mut out = Vec::with_capacity(total_px * 3);
            for px in src[..total_px * 4].as_chunks::<4>().0 {
                out.extend_from_slice(&px[..3]);
            }
            out
        }
        png::ColorType::Grayscale => {
            let mut out = Vec::with_capacity(total_px * 3);
            for &g in &src[..total_px] {
                out.extend_from_slice(&[g, g, g]);
            }
            out
        }
        png::ColorType::GrayscaleAlpha => {
            let mut out = Vec::with_capacity(total_px * 3);
            for px in src[..total_px * 2].as_chunks::<2>().0 {
                out.extend_from_slice(&[px[0], px[0], px[0]]);
            }
            out
        }
        other => return Err(format!("unsupported PNG color type {other:?}")),
    };
    Ok((width, height, rgb8))
}

fn skip_ppm_ws_and_comments(bytes: &[u8], mut i: usize) -> usize {
    while i < bytes.len() {
        if bytes[i] == b'#' {
            while i < bytes.len() && bytes[i] != b'\n' {
                i += 1;
            }
        } else if bytes[i].is_ascii_whitespace() {
            i += 1;
        } else {
            break;
        }
    }
    i
}

fn decode_ppm_p6_rgb8(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), String> {
    let mut i = 0usize;
    let mut tokens = Vec::with_capacity(4);
    while tokens.len() < 4 && i < bytes.len() {
        i = skip_ppm_ws_and_comments(bytes, i);
        let start = i;
        while i < bytes.len() && !bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if i > start {
            tokens.push(String::from_utf8_lossy(&bytes[start..i]).into_owned());
        }
    }
    if tokens.len() != 4 || tokens[0] != "P6" {
        return Err("invalid PPM header".to_owned());
    }
    let w: u32 = tokens[1].parse().map_err(|_| "invalid PPM width")?;
    let h: u32 = tokens[2].parse().map_err(|_| "invalid PPM height")?;
    let expected = (w as usize) * (h as usize) * 3;
    let data = &bytes[(i + 1).min(bytes.len())..];
    if data.len() < expected {
        return Err("truncated PPM pixel data".to_owned());
    }
    Ok((w, h, data[..expected].to_vec()))
}

pub(crate) fn decode_image_rgb8(path: &Path) -> Result<(u32, u32, Vec<u8>), String> {
    let bytes = fs::read(path).map_err(|e| format!("read {}: {e}", path.display()))?;
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return decode_png_rgb8(&bytes);
    }
    if bytes.starts_with(b"P6") {
        return decode_ppm_p6_rgb8(&bytes).map_err(|e| format!("{e} at {}", path.display()));
    }
    Err(format!("unsupported image format at {}", path.display()))
}

fn rgb8_to_luma(rgb8: &[u8], w: u32, h: u32) -> Vec<u8> {
    let n = (w as usize) * (h as usize);
    let mut luma = vec![0u8; n];
    for (dst, px) in luma.iter_mut().zip(rgb8.as_chunks::<3>().0.iter()) {
        *dst = ((px[0] as u32 * 54 + px[1] as u32 * 183 + px[2] as u32 * 19) >> 8) as u8;
    }
    luma
}

fn crop_luma_region(luma: &[u8], w: usize, x0: usize, y0: usize, cw: usize, ch: usize) -> Vec<u8> {
    let mut out = vec![0u8; cw * ch];
    for r in 0..ch {
        let src_off = (y0 + r) * w + x0;
        out[r * cw..(r + 1) * cw].copy_from_slice(&luma[src_off..src_off + cw]);
    }
    out
}

pub(crate) fn crop_rgb8_box(rgb8: &[u8], width_px: u32, [x0, y0, x1, y1]: [u32; 4]) -> Vec<u8> {
    let cw = (x1 - x0) as usize;
    let ch = (y1 - y0) as usize;
    let mut crop = vec![0u8; cw * ch * 3];
    for r in 0..ch {
        let src_off = ((y0 as usize + r) * (width_px as usize) + x0 as usize) * 3;
        crop[r * cw * 3..(r + 1) * cw * 3].copy_from_slice(&rgb8[src_off..src_off + cw * 3]);
    }
    crop
}

pub(crate) fn decode_all_barcodes_on_page(
    rgb8: &[u8],
    width: u32,
    height: u32,
) -> Vec<DecodedBarcode> {
    let w = width as usize;
    let h = height as usize;
    if w < 16 || h < 16 {
        return Vec::new();
    }
    let luma = rgb8_to_luma(rgb8, width, height);
    let mut best_by_key: BTreeMap<(String, String), DecodedBarcode> = BTreeMap::new();

    let mut record_hit = |bc: DecodedBarcode| {
        let key = (bc.symbology.clone(), bc.raw_payload.clone());
        match best_by_key.get_mut(&key) {
            Some(existing) => {
                if (bc.parity_verified && !existing.parity_verified)
                    || bc.scanline_agreement_count > existing.scanline_agreement_count
                {
                    *existing = bc;
                }
            }
            None => {
                best_by_key.insert(key, bc);
            }
        }
    };

    if let Some(bc) = decode_barcodes_with_consensus(&luma, w, h, None) {
        record_hit(bc);
    }

    // Horizontal overlapping strips (1D barcodes spanning page width).
    let band_h = (h / 3).max(64).min(h);
    let band_step = (band_h / 2).max(32);
    let mut y0 = 0usize;
    while y0 < h {
        let ch = band_h.min(h - y0);
        if ch >= 24 {
            let slice = &luma[y0 * w..(y0 + ch) * w];
            if let Some(bc) = decode_barcodes_with_consensus(slice, w, ch, None) {
                record_hit(bc);
            }
        }
        if y0 + ch >= h {
            break;
        }
        y0 += band_step;
    }

    // Spatial 3x4 overlapping tiles (multi-barcode C7 sheets containing both 1D and 2D codes).
    let tile_w = (w / 2).max(64).min(w);
    let tile_h = (h / 3).max(64).min(h);
    let step_x = (w / 4).max(32);
    let step_y = (h / 4).max(32);
    let mut ty = 0usize;
    while ty < h {
        let ch = tile_h.min(h - ty);
        let mut tx = 0usize;
        while tx < w {
            let cw = tile_w.min(w - tx);
            if cw >= 32 && ch >= 32 {
                let crop = crop_luma_region(&luma, w, tx, ty, cw, ch);
                if let Some(bc) = decode_barcodes_with_consensus(&crop, cw, ch, None) {
                    record_hit(bc);
                }
            }
            if tx + cw >= w {
                break;
            }
            tx += step_x;
        }
        if ty + ch >= h {
            break;
        }
        ty += step_y;
    }

    best_by_key.into_values().collect()
}
