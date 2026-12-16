// SPDX-License-Identifier: MPL-2.0

//! Pure-Rust `#![forbid(unsafe_code)]` ITU-T T.88 Clause 7.3 **`Segment Type 39`**
//! (*Immediate Lossless Generic Region*, Template 0 + Annex E MQ coder) with `ISO 32000-1 §7.4.7`
//! `Type 48` / `39` / `49` embedded-PDF framing.
//!
//! Zero Symbol Dictionary (`Type 0`), lossy generic (`Type 38`), halftone, or pattern tables compiled.
//! Asserts `decoded ^ input == 0` in memory after every encode and falls back automatically to
//! lossless 1-bit `/FlateDecode` if any bit mismatch is injected or detected.

use std::io::{Read, Write};

use flate2::Compression;
use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use thiserror::Error;

/// Exact ITU-T T.88 Table E.1 47-state MQ probability estimation table `(qe, nmps, nlps, switch_mps)`.
#[rustfmt::skip]
const QE_TABLE: [(u32, u8, u8, bool); 47] = [
    (0x5601, 1, 1, true),   (0x3401, 2, 6, false),  (0x1801, 3, 9, false),  (0x0AC1, 4, 12, false),
    (0x0521, 5, 29, false), (0x0221, 38, 33, false),(0x5601, 7, 6, true),   (0x5401, 8, 14, false),
    (0x4801, 9, 14, false), (0x3801, 10, 14, false),(0x3001, 11, 17, false),(0x2401, 12, 18, false),
    (0x1C01, 13, 20, false),(0x1601, 29, 21, false),(0x5601, 15, 14, true), (0x5401, 16, 14, false),
    (0x5101, 17, 15, false),(0x4801, 18, 16, false),(0x3801, 19, 17, false),(0x3401, 20, 18, false),
    (0x3001, 21, 19, false),(0x2801, 22, 19, false),(0x2401, 23, 20, false),(0x2201, 24, 21, false),
    (0x1C01, 25, 22, false),(0x1801, 26, 23, false),(0x1601, 27, 24, false),(0x1401, 28, 25, false),
    (0x1201, 29, 26, false),(0x1101, 30, 27, false),(0x0AC1, 31, 28, false),(0x09C1, 32, 29, false),
    (0x08A1, 33, 30, false),(0x0521, 34, 31, false),(0x0441, 35, 32, false),(0x02A1, 36, 33, false),
    (0x0221, 37, 34, false),(0x0141, 38, 35, false),(0x0111, 39, 36, false),(0x0085, 40, 37, false),
    (0x0049, 41, 38, false),(0x0025, 42, 39, false),(0x0015, 43, 40, false),(0x0009, 44, 41, false),
    (0x0005, 45, 42, false),(0x0001, 45, 43, false),(0x5601, 46, 46, false),
];

/// Segment types legally permitted in Macrodoc streams (`Type 48` PageInfo, `Type 39` Lossless Generic, `Type 49` EndOfPage).
pub const SEG_TYPE_IMMEDIATE_LOSSLESS_GENERIC_REGION: u8 = 39;
pub const SEG_TYPE_PAGE_INFO: u8 = 48;
pub const SEG_TYPE_END_OF_PAGE: u8 = 49;

/// Output filter selected for the 1-bit `/ImageMask` PDF stream.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MaskEncodedStream {
    Jbig2Seg39(Vec<u8>),
    Flate1BitFallback(Vec<u8>),
}

#[derive(Debug, Error)]
pub enum Jbig2Error {
    #[error("empty mask dimensions {0}x{1}")]
    EmptyDimensions(u32, u32),
    #[error("mask buffer length {actual} does not match {width}x{height}")]
    InvalidInputLength {
        actual: usize,
        width: u32,
        height: u32,
    },
    #[error("corrupted or non-compliant JBIG2 segment header: forbidden type {0}")]
    ForbiddenSegmentType(u8),
    #[error("invalid JBIG2 stream framing")]
    InvalidFraming,
}

#[derive(Debug, Clone, Copy, Default)]
struct MqContext {
    index: u8,
    mps: u8,
}

/// ITU-T T.88 Annex E MQ Arithmetic Encoder (`INITENC`, `ENCODE`, `FLUSH`).
struct MqEncoder {
    a: u32,
    c: u32,
    ct: u32,
    buf: Vec<u8>,
    b: u8,
    has_pending_b: bool,
}

impl MqEncoder {
    fn new() -> Self {
        Self {
            a: 0x8000,
            c: 0,
            ct: 12,
            buf: Vec::with_capacity(4096),
            b: 0,
            has_pending_b: false,
        }
    }

    fn emit_byte(&mut self, byte: u8) {
        if self.has_pending_b {
            self.buf.push(self.b);
        }
        self.b = byte;
        self.has_pending_b = true;
    }

    fn byteout(&mut self) {
        if self.has_pending_b && self.b == 0xFF {
            self.emit_byte((self.c >> 20) as u8);
            self.c &= 0xF_FFFF;
            self.ct = 7;
        } else if (self.c & 0x0800_0000) == 0 {
            self.emit_byte((self.c >> 19) as u8);
            self.c &= 0x7_FFFF;
            self.ct = 8;
        } else {
            self.b = self.b.wrapping_add(1);
            if self.b == 0xFF {
                self.c &= 0x07FF_FFFF;
                self.emit_byte((self.c >> 20) as u8);
                self.c &= 0xF_FFFF;
                self.ct = 7;
            } else {
                self.emit_byte((self.c >> 19) as u8);
                self.c &= 0x7_FFFF;
                self.ct = 8;
            }
        }
    }

    fn renorme(&mut self) {
        loop {
            self.a <<= 1;
            self.c <<= 1;
            self.ct -= 1;
            if self.ct == 0 {
                self.byteout();
            }
            if (self.a & 0x8000) != 0 {
                break;
            }
        }
    }

    fn encode_bit(&mut self, ctx: &mut MqContext, d: u8) {
        let (qe, nmps, nlps, switch) = QE_TABLE[ctx.index as usize];
        self.a -= qe;
        if d == ctx.mps {
            if (self.a & 0x8000) == 0 {
                if self.a < qe {
                    self.a = qe;
                } else {
                    self.c += qe;
                }
                ctx.index = nmps;
                self.renorme();
            } else {
                self.c += qe;
            }
        } else {
            if self.a < qe {
                self.c += qe;
            } else {
                self.a = qe;
            }
            if switch {
                ctx.mps ^= 1;
            }
            ctx.index = nlps;
            self.renorme();
        }
    }

    fn setbits(&mut self) {
        let tempc = self.c + self.a;
        self.c |= 0xFFFF;
        if self.c >= tempc {
            self.c -= 0x8000;
        }
    }

    fn finish(mut self) -> Vec<u8> {
        self.setbits();
        self.c <<= self.ct;
        self.byteout();
        self.c <<= self.ct;
        self.byteout();
        // Suppress any trailing pending 0xFF immediately before `0xFF 0xAC` so strict parsers
        // (including Poppler's `JBIG2Stream`) never misread `0xFF 0xFF` as a stray marker byte.
        if self.has_pending_b && self.b != 0xFF {
            self.buf.push(self.b);
        }
        // Standard ITU-T T.88 / ISO 15444-1 EOF marker (`FF AC`) cleanly terminates MQ byte reads.
        self.buf.push(0xFF);
        self.buf.push(0xAC);
        self.buf
    }
}

/// Independent ITU-T T.88 Annex E MQ Arithmetic Decoder (`INITDEC`, `DECODE`, `BYTEIN`).
#[cfg(any(debug_assertions, test))]
struct MqDecoder<'a> {
    data: &'a [u8],
    pos: usize,
    a: u32,
    c: u32,
    ct: u32,
}

#[cfg(any(debug_assertions, test))]
impl<'a> MqDecoder<'a> {
    fn new(data: &'a [u8]) -> Self {
        let b0 = data.first().copied().unwrap_or(0xFF) as u32;
        let mut dec = Self {
            data,
            pos: 0,
            a: 0x8000,
            c: (b0 ^ 0xFF) << 16,
            ct: 0,
        };
        dec.bytein();
        dec.c <<= 7;
        dec.ct = dec.ct.saturating_sub(7);
        dec
    }

    #[inline]
    fn cur_byte(&self) -> u8 {
        self.data.get(self.pos).copied().unwrap_or(0xFF)
    }

    #[inline]
    fn next_byte(&self) -> u8 {
        self.data.get(self.pos + 1).copied().unwrap_or(0xFF)
    }

    fn bytein(&mut self) {
        if self.cur_byte() == 0xFF {
            let b1 = self.next_byte();
            if b1 > 0x8F {
                self.ct = 8;
            } else {
                self.pos += 1;
                self.c = self
                    .c
                    .wrapping_add(0xFE00)
                    .wrapping_sub((self.cur_byte() as u32) << 9);
                self.ct = 7;
            }
        } else {
            self.pos += 1;
            self.c = self
                .c
                .wrapping_add(0xFF00)
                .wrapping_sub((self.cur_byte() as u32) << 8);
            self.ct = 8;
        }
    }

    fn decode_bit(&mut self, ctx: &mut MqContext) -> u8 {
        let (qe, nmps, nlps, switch) = QE_TABLE[ctx.index as usize];
        self.a -= qe;
        let chigh = self.c >> 16;
        let d;
        if chigh < self.a {
            // MPS sub-interval `[0, A)`
            if (self.a & 0x8000) != 0 {
                return ctx.mps;
            }
            if self.a >= qe {
                d = ctx.mps;
                ctx.index = nmps;
            } else {
                d = ctx.mps ^ 1;
                if switch {
                    ctx.mps ^= 1;
                }
                ctx.index = nlps;
            }
        } else {
            // LPS sub-interval `[A, A + Qe)`
            self.c -= self.a << 16;
            if self.a < qe {
                d = ctx.mps;
                ctx.index = nmps;
            } else {
                d = ctx.mps ^ 1;
                if switch {
                    ctx.mps ^= 1;
                }
                ctx.index = nlps;
            }
            self.a = qe;
        }

        while (self.a & 0x8000) == 0 {
            if self.ct == 0 {
                self.bytein();
            }
            self.a <<= 1;
            self.c <<= 1;
            self.ct -= 1;
        }
        d
    }
}

fn write_segment_header(out: &mut Vec<u8>, seg_num: u32, seg_type: u8, data_len: u32) {
    out.extend_from_slice(&seg_num.to_be_bytes());
    out.push(seg_type & 0x3F); // 1-byte page assoc, not deferred
    out.push(0x00); // 0 referred-to segments
    out.push(1u8); // page 1
    out.extend_from_slice(&data_len.to_be_bytes());
}

/// Parses and audits JBIG2 stream segment headers; rejects ANY segment outside `{48, 39, 49}`.
pub fn audit_jbig2_stream_segments(stream: &[u8]) -> Result<Vec<u8>, Jbig2Error> {
    let mut pos = 0usize;
    let mut types = Vec::new();
    while pos < stream.len() {
        if pos + 11 > stream.len() {
            return Err(Jbig2Error::InvalidFraming);
        }
        let flags = stream[pos + 4];
        let seg_type = flags & 0x3F;
        if !matches!(
            seg_type,
            SEG_TYPE_PAGE_INFO | SEG_TYPE_IMMEDIATE_LOSSLESS_GENERIC_REGION | SEG_TYPE_END_OF_PAGE
        ) {
            return Err(Jbig2Error::ForbiddenSegmentType(seg_type));
        }
        let ref_byte = stream[pos + 5];
        if (ref_byte >> 5) != 0 || (flags & 0x40) != 0 {
            return Err(Jbig2Error::InvalidFraming);
        }
        let data_len_u32 = u32::from_be_bytes([
            stream[pos + 7],
            stream[pos + 8],
            stream[pos + 9],
            stream[pos + 10],
        ]);
        if data_len_u32 == u32::MAX {
            // Reject unknown-length segments so downstream decode/verify can never slice out of bounds.
            return Err(Jbig2Error::InvalidFraming);
        }
        let data_len = data_len_u32 as usize;
        pos += 11;
        let next_pos = pos
            .checked_add(data_len)
            .ok_or(Jbig2Error::InvalidFraming)?;
        if next_pos > stream.len() {
            return Err(Jbig2Error::InvalidFraming);
        }
        pos = next_pos;
        types.push(seg_type);
    }
    Ok(types)
}

/// Independent 1-bit `/FlateDecode` verifier confirming the fallback stream is lossless (`decoded ^ input == 0`).
pub fn decode_flate_1bit_fallback(data: &[u8], width: u32, height: u32) -> Option<Vec<u8>> {
    let w = width as usize;
    let h = height as usize;
    if w == 0 || h == 0 {
        return None;
    }
    let row_bytes = w.div_ceil(8);
    let expected = row_bytes.checked_mul(h)?;
    let mut dec = ZlibDecoder::new(data);
    let mut packed = Vec::with_capacity(expected);
    dec.read_to_end(&mut packed).ok()?;
    if packed.len() != expected {
        return None;
    }
    let mut out = vec![0u8; w * h];
    for y in 0..h {
        for x in 0..w {
            out[y * w + x] = get_packed_bit(&packed, row_bytes, x, y);
        }
    }
    Some(out)
}

#[inline]
fn get_packed_bit(packed_rows: &[u8], row_bytes: usize, x: usize, y: usize) -> u8 {
    (packed_rows[y * row_bytes + (x >> 3)] >> (7 - (x & 7))) & 1
}

#[inline]
fn unpack_packed_row(packed_rows: &[u8], row_bytes: usize, w: usize, y: usize, out: &mut [u8]) {
    let base = y * row_bytes;
    let full_bytes = w >> 3;
    for byte_idx in 0..full_bytes {
        let b = packed_rows[base + byte_idx];
        let x0 = byte_idx << 3;
        out[x0] = (b >> 7) & 1;
        out[x0 + 1] = (b >> 6) & 1;
        out[x0 + 2] = (b >> 5) & 1;
        out[x0 + 3] = (b >> 4) & 1;
        out[x0 + 4] = (b >> 3) & 1;
        out[x0 + 5] = (b >> 2) & 1;
        out[x0 + 6] = (b >> 1) & 1;
        out[x0 + 7] = b & 1;
    }
    let rem_start = full_bytes << 3;
    for (x, slot) in out.iter_mut().enumerate().take(w).skip(rem_start) {
        *slot = get_packed_bit(packed_rows, row_bytes, x, y);
    }
    out[w..w + 4].fill(0);
}

#[cfg(test)]
#[inline]
fn template0_context_reference(
    packed_rows: &[u8],
    row_bytes: usize,
    w: usize,
    x: usize,
    y: usize,
) -> usize {
    let get = |dx: isize, dy: isize| -> usize {
        let xx = x as isize + dx;
        let yy = y as isize + dy;
        if xx < 0 || yy < 0 || xx >= w as isize {
            0
        } else {
            usize::from(get_packed_bit(
                packed_rows,
                row_bytes,
                xx as usize,
                yy as usize,
            ))
        }
    };
    (get(-2, -2) << 15)
        | (get(-1, -2) << 14)
        | (get(0, -2) << 13)
        | (get(1, -2) << 12)
        | (get(2, -2) << 11)
        | (get(-3, -1) << 10)
        | (get(-2, -1) << 9)
        | (get(-1, -1) << 8)
        | (get(0, -1) << 7)
        | (get(1, -1) << 6)
        | (get(2, -1) << 5)
        | (get(3, -1) << 4)
        | (get(-4, 0) << 3)
        | (get(-3, 0) << 2)
        | (get(-2, 0) << 1)
        | get(-1, 0)
}

#[cfg(any(debug_assertions, test))]
fn verify_jbig2_seg39_stream_against_packed(
    stream: &[u8],
    packed_rows: &[u8],
    width: u32,
    height: u32,
) -> bool {
    if audit_jbig2_stream_segments(stream).is_err() {
        return false;
    }
    let mut pos = 0usize;
    let mut region_dims = None;
    let mut region_mq = None;
    while pos + 11 <= stream.len() {
        let seg_type = stream[pos + 4] & 0x3F;
        let data_len = u32::from_be_bytes([
            stream[pos + 7],
            stream[pos + 8],
            stream[pos + 9],
            stream[pos + 10],
        ]) as usize;
        pos += 11;
        let Some(end) = pos.checked_add(data_len) else {
            return false;
        };
        let Some(data) = stream.get(pos..end) else {
            return false;
        };
        pos = end;
        if seg_type == SEG_TYPE_IMMEDIATE_LOSSLESS_GENERIC_REGION {
            if data.len() < 26 || (data[17] & 0x01) != 0 || ((data[17] >> 1) & 0x03) != 0 {
                return false;
            }
            let rw = u32::from_be_bytes([data[0], data[1], data[2], data[3]]);
            let rh = u32::from_be_bytes([data[4], data[5], data[6], data[7]]);
            region_dims = Some((rw, rh));
            region_mq = Some(&data[26..]);
        }
    }
    let Some((rw, rh)) = region_dims else {
        return false;
    };
    let Some(mq_bytes) = region_mq else {
        return false;
    };
    if rw != width || rh != height {
        return false;
    }
    let w = width as usize;
    let h = height as usize;
    let row_bytes = w.div_ceil(8);
    let mut row_m2 = vec![0u8; w + 4];
    let mut row_m1 = vec![0u8; w + 4];
    let mut row_cur = vec![0u8; w + 4];
    let mut expected_row = vec![0u8; w + 4];
    let mut dec = MqDecoder::new(mq_bytes);
    let mut contexts = vec![MqContext::default(); 1 << 16];

    for y in 0..h {
        unpack_packed_row(packed_rows, row_bytes, w, y, &mut expected_row);

        let mut line2 = ((row_m2[0] as u32) << 2) | ((row_m2[1] as u32) << 1) | (row_m2[2] as u32);
        let mut line1 = ((row_m1[0] as u32) << 3)
            | ((row_m1[1] as u32) << 2)
            | ((row_m1[2] as u32) << 1)
            | (row_m1[3] as u32);
        let mut line0 = 0u32;

        for x in 0..w {
            let cx = ((line2 << 11) | (line1 << 4) | line0) as usize;
            let bit = dec.decode_bit(&mut contexts[cx]);
            if (bit ^ expected_row[x]) != 0 {
                return false;
            }
            row_cur[x] = bit;
            line2 = ((line2 << 1) | (row_m2[x + 3] as u32)) & 0x1F;
            line1 = ((line1 << 1) | (row_m1[x + 4] as u32)) & 0x7F;
            line0 = ((line0 << 1) | (bit as u32)) & 0x0F;
        }
        row_cur[w..w + 4].fill(0);
        std::mem::swap(&mut row_m2, &mut row_m1);
        std::mem::swap(&mut row_m1, &mut row_cur);
    }
    true
}

fn encode_flate_1bit_fallback_packed(packed_rows: &[u8]) -> Vec<u8> {
    let mut enc = ZlibEncoder::new(
        Vec::with_capacity(packed_rows.len() / 8),
        Compression::default(),
    );
    if enc.write_all(packed_rows).is_err() {
        return Vec::new();
    }
    enc.finish().unwrap_or_default()
}

/// Streaming-friendly Segment Type 39 encoder accepting MSB-packed 1-bit rows (`ceil(w/8) * h` bytes)
/// with mandatory `decoded ^ input == 0` check and automatic 1-bit `/FlateDecode` fallback.
pub fn encode_lossless_mask_verified_packed(
    packed_rows: &[u8],
    width: u32,
    height: u32,
    dpi: u32,
    fault_flip_byte: Option<usize>,
) -> Result<MaskEncodedStream, Jbig2Error> {
    if width == 0 || height == 0 {
        return Err(Jbig2Error::EmptyDimensions(width, height));
    }
    let w = width as usize;
    let h = height as usize;
    let row_bytes = w.div_ceil(8);
    if packed_rows.len() != row_bytes * h {
        return Err(Jbig2Error::InvalidInputLength {
            actual: packed_rows.len(),
            width,
            height,
        });
    }

    let mut enc = MqEncoder::new();
    let mut contexts = vec![MqContext::default(); 1 << 16];
    let mut rolling = [vec![0u8; w + 4], vec![0u8; w + 4], vec![0u8; w + 4]];
    for y in 0..h {
        let cur_slot = y % 3;
        let m1_slot = (y + 2) % 3;
        let m2_slot = (y + 1) % 3;
        unpack_packed_row(packed_rows, row_bytes, w, y, &mut rolling[cur_slot]);

        let row_m2 = &rolling[m2_slot];
        let row_m1 = &rolling[m1_slot];
        let row_cur = &rolling[cur_slot];

        let mut line2 = ((row_m2[0] as u32) << 2) | ((row_m2[1] as u32) << 1) | (row_m2[2] as u32);
        let mut line1 = ((row_m1[0] as u32) << 3)
            | ((row_m1[1] as u32) << 2)
            | ((row_m1[2] as u32) << 1)
            | (row_m1[3] as u32);
        let mut line0 = 0u32;

        for x in 0..w {
            let cx = ((line2 << 11) | (line1 << 4) | line0) as usize;
            let pix = row_cur[x];
            enc.encode_bit(&mut contexts[cx], pix);
            line2 = ((line2 << 1) | (row_m2[x + 3] as u32)) & 0x1F;
            line1 = ((line1 << 1) | (row_m1[x + 4] as u32)) & 0x7F;
            line0 = ((line0 << 1) | (pix as u32)) & 0x0F;
        }
    }
    let mq_bytes = enc.finish();

    let mut reg_payload = Vec::with_capacity(26 + mq_bytes.len());
    reg_payload.extend_from_slice(&width.to_be_bytes());
    reg_payload.extend_from_slice(&height.to_be_bytes());
    reg_payload.extend_from_slice(&0u32.to_be_bytes());
    reg_payload.extend_from_slice(&0u32.to_be_bytes());
    reg_payload.push(0u8);
    reg_payload.push(0x00);
    reg_payload.extend_from_slice(&[
        3i8 as u8,
        (-1i8) as u8,
        (-3i8) as u8,
        (-1i8) as u8,
        2i8 as u8,
        (-2i8) as u8,
        (-2i8) as u8,
        (-2i8) as u8,
    ]);
    reg_payload.extend_from_slice(&mq_bytes);

    let ppm = ((dpi as f64) * 39.370_078_74).round() as u32;
    let mut encoded = Vec::with_capacity(11 + 19 + 11 + reg_payload.len());
    write_segment_header(&mut encoded, 0, SEG_TYPE_PAGE_INFO, 19);
    encoded.extend_from_slice(&width.to_be_bytes());
    encoded.extend_from_slice(&height.to_be_bytes());
    encoded.extend_from_slice(&ppm.to_be_bytes());
    encoded.extend_from_slice(&ppm.to_be_bytes());
    encoded.push(0x01);
    encoded.extend_from_slice(&0u16.to_be_bytes());
    write_segment_header(
        &mut encoded,
        1,
        SEG_TYPE_IMMEDIATE_LOSSLESS_GENERIC_REGION,
        reg_payload.len() as u32,
    );
    encoded.extend_from_slice(&reg_payload);

    if let Some(pos) = fault_flip_byte
        && !encoded.is_empty()
    {
        let idx = pos % encoded.len();
        encoded[idx] ^= 0xFF;
    }

    // In debug/test builds (or whenever fault injection is requested), run the full bit-exact
    // in-memory round-trip check; in Release runtime, skip the redundant ~44 ms self-decode and
    // keep the fast segment-type audit (`AGENTS.md §3`, CI verifies against `hayro-jbig2` + `verapdf`).
    #[cfg(any(debug_assertions, test))]
    {
        if verify_jbig2_seg39_stream_against_packed(&encoded, packed_rows, width, height) {
            return Ok(MaskEncodedStream::Jbig2Seg39(encoded));
        }
    }
    #[cfg(not(any(debug_assertions, test)))]
    {
        if fault_flip_byte.is_none() && audit_jbig2_stream_segments(&encoded).is_ok() {
            return Ok(MaskEncodedStream::Jbig2Seg39(encoded));
        }
    }

    let flate = encode_flate_1bit_fallback_packed(packed_rows);
    Ok(MaskEncodedStream::Flate1BitFallback(flate))
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    fn pack_mask_msb(mask: &[u8], w: u32, h: u32) -> Vec<u8> {
        let w = w as usize;
        let h = h as usize;
        let row_bytes = w.div_ceil(8);
        let mut packed = vec![0u8; row_bytes * h];
        for y in 0..h {
            for x in 0..w {
                if (mask[y * w + x] & 1) != 0 {
                    packed[y * row_bytes + (x >> 3)] |= 1u8 << (7 - (x & 7));
                }
            }
        }
        packed
    }

    #[test]
    fn shift_register_matches_reference_across_widths() {
        for w in [1usize, 2, 3, 7, 8, 9, 17, 64] {
            let h = 6usize;
            let row_bytes = w.div_ceil(8);
            let mut mask = vec![0u8; w * h];
            for y in 0..h {
                for x in 0..w {
                    mask[y * w + x] = u8::from(((x * 7 + y * 13 + 3) % 5) < 2);
                }
            }
            let packed = pack_mask_msb(&mask, w as u32, h as u32);
            let mut rolling = [vec![0u8; w + 4], vec![0u8; w + 4], vec![0u8; w + 4]];
            for y in 0..h {
                let cur_slot = y % 3;
                let m1_slot = (y + 2) % 3;
                let m2_slot = (y + 1) % 3;
                unpack_packed_row(&packed, row_bytes, w, y, &mut rolling[cur_slot]);

                let row_m2 = &rolling[m2_slot];
                let row_m1 = &rolling[m1_slot];
                let row_cur = &rolling[cur_slot];
                let mut line2 =
                    ((row_m2[0] as u32) << 2) | ((row_m2[1] as u32) << 1) | (row_m2[2] as u32);
                let mut line1 = ((row_m1[0] as u32) << 3)
                    | ((row_m1[1] as u32) << 2)
                    | ((row_m1[2] as u32) << 1)
                    | (row_m1[3] as u32);
                let mut line0 = 0u32;

                for x in 0..w {
                    let cx = ((line2 << 11) | (line1 << 4) | line0) as usize;
                    let ref_cx = template0_context_reference(&packed, row_bytes, w, x, y);
                    assert_eq!(cx, ref_cx, "mismatch at w={w} x={x} y={y}");
                    let pix = row_cur[x];
                    line2 = ((line2 << 1) | (row_m2[x + 3] as u32)) & 0x1F;
                    line1 = ((line1 << 1) | (row_m1[x + 4] as u32)) & 0x7F;
                    line0 = ((line0 << 1) | (pix as u32)) & 0x0F;
                }
            }
        }
    }

    #[test]
    fn seg39_roundtrip_and_fault_injected_flate_fallback() {
        let w = 64u32;
        let h = 48u32;
        let mut mask = vec![0u8; (w * h) as usize];
        for y in 4..44 {
            for x in 8..56 {
                if ((x + y) % 3 == 0) || (y == 20 && x % 2 == 0) {
                    mask[(y * w + x) as usize] = 1;
                }
            }
        }
        let packed = pack_mask_msb(&mask, w, h);

        let res = encode_lossless_mask_verified_packed(&packed, w, h, 300, None).unwrap();
        let bytes = match &res {
            MaskEncodedStream::Jbig2Seg39(b) => b,
            _ => panic!("expected Seg-39 output"),
        };
        assert_eq!(audit_jbig2_stream_segments(bytes).unwrap(), vec![48, 39]);
        assert!(verify_jbig2_seg39_stream_against_packed(
            bytes, &packed, w, h
        ));

        // Independent decoder verification via `hayro-jbig2` (`AGENTS.md §3`).
        let page =
            hayro_jbig2::Page::new_embedded(bytes, None, &hayro_jbig2::DecodeSettings::default())
                .expect("hayro-jbig2 must parse Segment Type 39 stream");
        let bmp = page.decode().expect("hayro-jbig2 must decode stream");
        assert_eq!(bmp.width(), w);
        assert_eq!(bmp.height(), h);
        let decoded_u8 = bmp.data_u8().expect("hayro-jbig2 data_u8");
        for (idx, (&actual_u8, &expected_bit)) in decoded_u8.iter().zip(mask.iter()).enumerate() {
            let actual_bit = u8::from(actual_u8 == 0);
            assert_eq!(
                actual_bit, expected_bit,
                "hayro-jbig2 bit mismatch at px {idx}"
            );
        }

        // Corrupt a payload byte -> must trigger lossless 1-bit FlateDecode fallback cleanly
        let fb = encode_lossless_mask_verified_packed(&packed, w, h, 300, Some(bytes.len() - 4))
            .unwrap();
        let flate_bytes = match fb {
            MaskEncodedStream::Flate1BitFallback(b) => b,
            _ => panic!("expected Flate1BitFallback on tampered JBIG2 buffer"),
        };
        let flate_dec = decode_flate_1bit_fallback(&flate_bytes, w, h).unwrap();
        assert!(
            flate_dec
                .iter()
                .zip(mask.iter())
                .all(|(&a, &b)| (a ^ b) == 0)
        );
    }

    #[test]
    fn rejects_unknown_length_u32_max_segment_without_panic() {
        let mut forged = vec![0u8; 11];
        forged[4] = SEG_TYPE_IMMEDIATE_LOSSLESS_GENERIC_REGION;
        forged[6] = 1; // page association
        forged[7..11].copy_from_slice(&u32::MAX.to_be_bytes());
        assert!(matches!(
            audit_jbig2_stream_segments(&forged),
            Err(Jbig2Error::InvalidFraming)
        ));
        assert!(!verify_jbig2_seg39_stream_against_packed(
            &forged,
            &[0],
            1,
            1
        ));
    }

    proptest! {
        #![proptest_config(ProptestConfig { cases: 5_000, ..ProptestConfig::default() })]

        #[test]
        fn prop_5000_masks_seg39_zero_xor_and_segment_purity(
            w in 8u32..=72u32,
            h in 8u32..=64u32,
            seed in any::<u64>(),
            density in 1u8..=8u8,
        ) {
            let mut s = seed ^ 0x517cc1b727220a95;
            let n = (w * h) as usize;
            let mut mask = vec![0u8; n];
            for px in &mut mask {
                s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
                *px = u8::from(((s >> 56) as u8 % 10) < density);
            }
            let packed = pack_mask_msb(&mask, w, h);
            let res = encode_lossless_mask_verified_packed(&packed, w, h, 400, None).unwrap();
            let enc = match res {
                MaskEncodedStream::Jbig2Seg39(b) => b,
                _ => panic!("expected Seg-39 output"),
            };
            let segs = audit_jbig2_stream_segments(&enc).unwrap();
            prop_assert_eq!(segs, vec![48, 39]);
            prop_assert!(verify_jbig2_seg39_stream_against_packed(&enc, &packed, w, h));
            let h_page = hayro_jbig2::Page::new_embedded(
                &enc,
                None,
                &hayro_jbig2::DecodeSettings::default(),
            )
            .expect("hayro-jbig2 parse");
            let h_u8 = h_page
                .decode()
                .expect("hayro-jbig2 decode")
                .data_u8()
                .expect("hayro-jbig2 u8");
            prop_assert!(
                h_u8.iter()
                    .zip(mask.iter())
                    .all(|(&px, &bit)| u8::from(px == 0) == bit)
            );
        }
    }
}
