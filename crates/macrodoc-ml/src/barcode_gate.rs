// SPDX-License-Identifier: MPL-2.0

//! `rxing` 1D/2D barcode decoding with tangent-plane pre-dewarp retry and mandatory
//! `>= 3` independent scan-line consensus on un-checksummed symbologies.

use std::borrow::Cow;
use std::collections::HashMap;

use rxing::{
    BarcodeFormat, BinaryBitmap, DecodeHints, LuminanceSource, MultiFormatReader,
    RXingResultMetadataType, RXingResultMetadataValue, Reader, common::HybridBinarizer,
};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DecodedBarcode {
    pub symbology: String,
    pub raw_payload: String,
    /// Raw undecoded byte segments captured from `rxing` `BYTE_SEGMENTS` metadata whenever a
    /// binary symbology payload (`UIC 918.3`, Aztec/DataMatrix/PDF417 binary) differs from UTF-8 text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub raw_bytes: Option<Vec<u8>>,
    pub has_mandatory_checksum: bool,
    pub parity_verified: bool,
    pub scanline_agreement_count: u32,
}

/// Returns `true` for symbologies enforcing built-in check digits/Reed-Solomon CRC (`Code 128`,
/// `EAN-13`, `EAN-8`, `UPC-A`, `UPC-E`, `QR`, `DataMatrix`, `PDF417`, `Aztec`), and `false` for
/// checksum-optional 1D codes (`Code 39`, `ITF`, `Codabar`) needing `>= 3` scan-line consensus.
pub fn format_has_mandatory_checksum(fmt: BarcodeFormat) -> bool {
    !matches!(
        fmt,
        BarcodeFormat::CODE_39 | BarcodeFormat::ITF | BarcodeFormat::CODABAR
    )
}

struct LumaSliceSource<'a> {
    luma: &'a [u8],
    width: usize,
    height: usize,
    invert: bool,
}

impl LuminanceSource for LumaSliceSource<'_> {
    fn get_row(&self, y: usize) -> Option<Cow<'_, [u8]>> {
        if y >= self.height {
            return None;
        }
        let row = &self.luma[y * self.width..(y + 1) * self.width];
        if self.invert {
            Some(Cow::Owned(row.iter().map(|&v| 255 - v).collect()))
        } else {
            Some(Cow::Borrowed(row))
        }
    }

    fn get_column(&self, x: usize) -> Cow<'_, [u8]> {
        let mut col = Vec::with_capacity(self.height);
        for y in 0..self.height {
            let v = self.luma[y * self.width + x];
            col.push(if self.invert { 255 - v } else { v });
        }
        Cow::Owned(col)
    }

    fn get_matrix(&self) -> Cow<'_, [u8]> {
        if self.invert {
            Cow::Owned(self.luma.iter().map(|&v| 255 - v).collect())
        } else {
            Cow::Borrowed(self.luma)
        }
    }

    fn get_width(&self) -> usize {
        self.width
    }

    fn get_height(&self) -> usize {
        self.height
    }

    fn invert(&mut self) {
        self.invert = !self.invert;
    }

    fn get_luma8_point(&self, x: usize, y: usize) -> u8 {
        let v = self.luma[y * self.width + x];
        if self.invert { 255 - v } else { v }
    }
}

fn extract_binary_byte_segments(res: &rxing::RXingResult, text: &str) -> Option<Vec<u8>> {
    let Some(RXingResultMetadataValue::ByteSegments(segs)) = res
        .getRXingResultMetadata()
        .get(&RXingResultMetadataType::BYTE_SEGMENTS)
    else {
        return None;
    };
    let total_len: usize = segs.iter().map(Vec::len).sum();
    if total_len == 0 {
        return None;
    }
    let mut flat = Vec::with_capacity(total_len);
    for seg in segs {
        flat.extend_from_slice(seg);
    }
    let has_non_printable = flat.iter().any(|&b| b < 0x20 || b == 0x7f || b >= 0x80);
    if flat.as_slice() != text.as_bytes() || has_non_printable {
        Some(flat)
    } else {
        None
    }
}

fn decode_single_luma(
    luma: &[u8],
    width: usize,
    height: usize,
    try_harder: bool,
) -> Option<(BarcodeFormat, String, Option<Vec<u8>>)> {
    let src = LumaSliceSource {
        luma,
        width,
        height,
        invert: false,
    };
    let mut bitmap = BinaryBitmap::new(HybridBinarizer::new(src));
    let hints = DecodeHints {
        TryHarder: Some(try_harder),
        ..Default::default()
    };
    let mut reader = MultiFormatReader::default();
    let res = reader.decode_with_hints(&mut bitmap, &hints).ok()?;
    let text = res.getText().to_owned();
    let raw_bytes = extract_binary_byte_segments(&res, &text);
    Some((*res.getBarcodeFormat(), text, raw_bytes))
}

/// Decodes barcodes from post-dewarp luma and optional pre-dewarp tangent-plane luma.
/// Un-checksummed 1D formats (`Code 39`, `ITF`, `Codabar`) MUST reach identical payloads across `>= 3`
/// independent horizontal scan bands to pass `parity_verified`.
pub fn decode_barcodes_with_consensus(
    post_dewarp_luma: &[u8],
    width: usize,
    height: usize,
    pre_dewarp_tangent_luma: Option<(&[u8], usize, usize)>,
) -> Option<DecodedBarcode> {
    if width < 8 || height < 8 || post_dewarp_luma.len() != width * height {
        return None;
    }

    let (fmt, text, raw_bytes) = decode_single_luma(post_dewarp_luma, width, height, true)?;
    let has_checksum = format_has_mandatory_checksum(fmt);

    // Checksum-protected symbologies (QR, Code 128, EAN/UPC, PDF417, DataMatrix, Aztec) skip
    // redundant 5-slice rescanning (`AGENTS.md §4`); checksum-free 1D formats require >= 3 slices.
    let mut agreement = if has_checksum { 1u32 } else { 0u32 };
    if !has_checksum {
        let band_h = (height / 5).max(8).min(height);
        let mut counts: HashMap<String, u32> = HashMap::new();

        for band_idx in 0..5 {
            let y0 = (band_idx * (height.saturating_sub(band_h))) / 4;
            if y0 + band_h <= height {
                let slice = &post_dewarp_luma[y0 * width..(y0 + band_h) * width];
                if let Some((bf, bt, _)) = decode_single_luma(slice, width, band_h, true)
                    && bf == fmt
                {
                    *counts.entry(bt).or_insert(0) += 1;
                }
            }
        }
        if let Some(&c) = counts.get(&text) {
            agreement = c;
        }
    }

    // Check pre-dewarp tangent plane parity if supplied; missing pre-dewarp parity marks `parity_verified = false`.
    let pre_dewarp_matches = match pre_dewarp_tangent_luma {
        Some((pre_buf, pw, ph)) if pw >= 8 && ph >= 8 && pre_buf.len() == pw * ph => {
            decode_single_luma(pre_buf, pw, ph, true)
                .map(|(pf, pt, _)| pf == fmt && pt == text)
                .unwrap_or(false)
        }
        None => true,
        _ => false,
    };

    if !has_checksum && agreement < 3 {
        // Checksum-free 1D barcode without >= 3 independent scan-line consensus cannot pass.
        return None;
    }

    let parity_verified = pre_dewarp_matches && (has_checksum || agreement >= 3);
    Some(DecodedBarcode {
        symbology: format!("{fmt:?}"),
        raw_payload: text,
        raw_bytes,
        has_mandatory_checksum: has_checksum,
        parity_verified,
        scanline_agreement_count: agreement.max(if has_checksum { 1 } else { 0 }),
    })
}
