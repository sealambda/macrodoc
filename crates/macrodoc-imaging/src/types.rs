// SPDX-License-Identifier: MPL-2.0

//! Zero-I/O shared domain value types, validated identifiers, exact integer
//! currency arithmetic, path sanitization, and geometric contracts for Macrodoc.

use std::fmt;
use std::str::FromStr;

use bytemuck::{Pod, Zeroable};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use ulid::Ulid;
use unicode_normalization::UnicodeNormalization;

/// Exact 400 DPI US Letter pixel dimensions (`3400 x 4400`), 20 output tiles (`4 x 5`).
pub const TILE_VALID_PX: u32 = 1024;
pub const TILE_HALO_PX: u32 = 32;
pub const TILE_SLOT_PX: u32 = TILE_VALID_PX + 2 * TILE_HALO_PX; // 1088
pub const MAX_ACTIVE_TILE_SLOTS: usize = 4;

/// Errors returned by domain validation and geometry contracts.
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum DomainError {
    #[error("invalid SHA-256 hex digest: {0}")]
    InvalidSha256Hex(String),
    #[error("invalid ULID: {0}")]
    InvalidUlid(String),
    #[error("currency code must be 3 uppercase ASCII letters")]
    InvalidCurrencyCode,
    #[error("currency mismatch between {0} and {1}")]
    CurrencyMismatch(String, String),
    #[error("decimal scale mismatch ({0} vs {1})")]
    ScaleMismatch(u8, u8),
    #[error("minor-unit int64 arithmetic overflow")]
    MoneyOverflow,
    #[error("invalid git relative path: {0}")]
    InvalidGitRelPath(#[from] PathSanitizeError),
    #[error("invalid displacement grid dimensions: {0}x{1}")]
    InvalidGridDimensions(u32, u32),
}

/// Errors returned by [`sanitize_git_relpath`].
#[derive(Debug, Error, Clone, PartialEq, Eq)]
pub enum PathSanitizeError {
    #[error("path is empty")]
    Empty,
    #[error("absolute path or leading/trailing slash is forbidden")]
    LeadingOrTrailingSlash,
    #[error("control, NUL, backslash, or bidi override character (U+{0:04X}) is forbidden")]
    ForbiddenCodepoint(u32),
    #[error("empty path segment")]
    EmptySegment,
    #[error("traversal or reserved directory segment '{0}' is forbidden")]
    ReservedOrTraversalSegment(String),
    #[error("Windows reserved device name stem '{0}' is forbidden")]
    WindowsReservedStem(String),
}

/// 32-byte lowercase SHA-256 content-addressed digest (`checksum`).
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct Sha256Digest(pub [u8; 32]);

impl Sha256Digest {
    /// Parses a 64-character lowercase hexadecimal digest string.
    pub fn from_hex(s: &str) -> Result<Self, DomainError> {
        if s.len() != 64 || !s.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f')) {
            return Err(DomainError::InvalidSha256Hex(s.to_owned()));
        }
        let mut out = [0u8; 32];
        for (i, chunk) in s.as_bytes().as_chunks::<2>().0.iter().enumerate() {
            let (Some(hi), Some(lo)) = (hex_nibble(chunk[0]), hex_nibble(chunk[1])) else {
                return Err(DomainError::InvalidSha256Hex(s.to_owned()));
            };
            out[i] = (hi << 4) | lo;
        }
        Ok(Self(out))
    }

    /// Formats as a 64-character lowercase hex string.
    pub fn to_hex(&self) -> String {
        const HEX: &[u8; 16] = b"0123456789abcdef";
        let mut s = String::with_capacity(64);
        for &b in &self.0 {
            s.push(HEX[(b >> 4) as usize] as char);
            s.push(HEX[(b & 0x0f) as usize] as char);
        }
        s
    }

    /// First 8 hex characters used in deterministic filenames (`YYYY-MM-DD_<slug>_<sha256_8>.pdf`).
    pub fn short_prefix_8(&self) -> String {
        self.to_hex()[..8].to_owned()
    }

    /// Constant-time digest comparison avoiding short-circuit timing side channels.
    pub fn ct_eq(&self, other: &Self) -> bool {
        let mut diff = 0u8;
        for (a, b) in self.0.iter().zip(other.0.iter()) {
            diff |= a ^ b;
        }
        diff == 0
    }
}

impl fmt::Debug for Sha256Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "Sha256({})", self.to_hex())
    }
}

impl fmt::Display for Sha256Digest {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.to_hex())
    }
}

fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        _ => None,
    }
}

/// Validated 26-character ULID identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize)]
pub struct DocUlid(Ulid);

impl DocUlid {
    /// Generates a new ULID from current system time and OS RNG.
    pub fn new() -> Self {
        Self(Ulid::generate())
    }

    /// Parses canonical 26-character Crockford Base32 ULID text.
    pub fn parse(s: &str) -> Result<Self, DomainError> {
        let parsed =
            Ulid::from_string(s).map_err(|err| DomainError::InvalidUlid(format!("{s}: {err}")))?;
        Ok(Self(parsed))
    }

    /// Returns the underlying ULID.
    pub fn into_inner(self) -> Ulid {
        self.0
    }
}

impl Default for DocUlid {
    fn default() -> Self {
        Self::new()
    }
}

impl fmt::Display for DocUlid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.0)
    }
}

impl FromStr for DocUlid {
    type Err = DomainError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        Self::parse(s)
    }
}

/// Exact integer minor-unit currency value (e.g., `$14.50` -> `1450`, scale `2`, `USD`).
/// Floating-point money representation is forbidden across all crates.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MinorUnitMoney {
    pub amount_minor_units: i64,
    pub decimal_scale: u8,
    pub currency_code: [u8; 3],
}

impl MinorUnitMoney {
    /// Constructs a validated `MinorUnitMoney` without coercion (`O->0` or `S->5` forbidden).
    pub fn new(
        amount_minor_units: i64,
        decimal_scale: u8,
        currency_code: [u8; 3],
    ) -> Result<Self, DomainError> {
        if !currency_code.iter().all(|b| b.is_ascii_uppercase()) {
            return Err(DomainError::InvalidCurrencyCode);
        }
        Ok(Self {
            amount_minor_units,
            decimal_scale,
            currency_code,
        })
    }

    /// Checked addition ensuring matching ISO-4217 currency and scale without overflow.
    pub fn checked_add(self, rhs: Self) -> Result<Self, DomainError> {
        self.assert_compatible(rhs)?;
        let amount = self
            .amount_minor_units
            .checked_add(rhs.amount_minor_units)
            .ok_or(DomainError::MoneyOverflow)?;
        Ok(Self {
            amount_minor_units: amount,
            ..self
        })
    }

    /// Checked subtraction ensuring matching ISO-4217 currency and scale without overflow.
    pub fn checked_sub(self, rhs: Self) -> Result<Self, DomainError> {
        self.assert_compatible(rhs)?;
        let amount = self
            .amount_minor_units
            .checked_sub(rhs.amount_minor_units)
            .ok_or(DomainError::MoneyOverflow)?;
        Ok(Self {
            amount_minor_units: amount,
            ..self
        })
    }

    /// Verifies `|self - expected| <= max_rounding_delta_minor` using saturating abs diff.
    pub fn matches_within_tolerance(
        self,
        expected: Self,
        max_rounding_delta_minor: u64,
    ) -> Result<bool, DomainError> {
        self.assert_compatible(expected)?;
        Ok(self
            .amount_minor_units
            .abs_diff(expected.amount_minor_units)
            <= max_rounding_delta_minor)
    }

    /// Returns ASCII currency code string.
    pub fn currency_str(&self) -> &str {
        std::str::from_utf8(&self.currency_code).unwrap_or("???")
    }

    fn assert_compatible(self, other: Self) -> Result<(), DomainError> {
        if self.currency_code != other.currency_code {
            return Err(DomainError::CurrencyMismatch(
                self.currency_str().to_owned(),
                other.currency_str().to_owned(),
            ));
        }
        if self.decimal_scale != other.decimal_scale {
            return Err(DomainError::ScaleMismatch(
                self.decimal_scale,
                other.decimal_scale,
            ));
        }
        Ok(())
    }
}

/// Validates and NFC-normalizes a Git tree-relative POSIX path.
///
/// Rejects empty paths, leading/trailing slashes, backslashes, NUL/control characters,
/// bidirectional override/isolate codepoints (`U+202A..=U+202E`, `U+2066..=U+2069`, plus `U+200E`/`U+200F`),
/// `.git`/`.`/`..` segments, and Windows reserved device stems (`CON`, `PRN`, `AUX`, `NUL`, `COM1..9`, `LPT1..9`).
pub fn sanitize_git_relpath(raw: &str) -> Result<String, PathSanitizeError> {
    if raw.is_empty() {
        return Err(PathSanitizeError::Empty);
    }
    let normalized: String = raw.nfc().collect();
    if normalized.starts_with('/') || normalized.ends_with('/') {
        return Err(PathSanitizeError::LeadingOrTrailingSlash);
    }

    for ch in normalized.chars() {
        let cp = ch as u32;
        if cp <= 0x1F
            || cp == 0x7F
            || ch == '\\'
            || matches!(cp, 0x200E..=0x200F | 0x202A..=0x202E | 0x2066..=0x2069)
        {
            return Err(PathSanitizeError::ForbiddenCodepoint(cp));
        }
    }

    for seg in normalized.split('/') {
        if seg.is_empty() {
            return Err(PathSanitizeError::EmptySegment);
        }
        if seg == "."
            || seg == ".."
            || seg.eq_ignore_ascii_case(".git")
            || seg.eq_ignore_ascii_case(".DS_Store")
        {
            return Err(PathSanitizeError::ReservedOrTraversalSegment(
                seg.to_owned(),
            ));
        }
        let stem = seg.split('.').next().unwrap_or(seg);
        if seg.ends_with(' ') || seg.ends_with('.') || stem.ends_with(' ') {
            return Err(PathSanitizeError::ReservedOrTraversalSegment(
                seg.to_owned(),
            ));
        }
        if is_windows_reserved_stem(stem) {
            return Err(PathSanitizeError::WindowsReservedStem(stem.to_owned()));
        }
    }

    Ok(normalized)
}

fn is_windows_reserved_stem(stem: &str) -> bool {
    let upper = stem.to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "CON"
            | "PRN"
            | "AUX"
            | "NUL"
            | "COM1"
            | "COM2"
            | "COM3"
            | "COM4"
            | "COM5"
            | "COM6"
            | "COM7"
            | "COM8"
            | "COM9"
            | "LPT1"
            | "LPT2"
            | "LPT3"
            | "LPT4"
            | "LPT5"
            | "LPT6"
            | "LPT7"
            | "LPT8"
            | "LPT9"
    )
}

/// Epistemic extraction tier shared across `macrodoc-ml`, `macrodoc-vault`, and `macrodoc-engine`.
///
/// Archival PDF attachments (`macrodoc.json`) and external accounting sync targets emit ONLY
/// [`ExtractionStatus::Verified`] values; [`ExtractionStatus::CandidatePrefill`] stays strictly
/// inside local SQLCipher for in-app human review.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
pub enum ExtractionStatus {
    Verified,
    CandidatePrefill,
    NeedsReview,
}

impl ExtractionStatus {
    /// Canonical uppercase SQL / JSON wire representation.
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Verified => "VERIFIED",
            Self::CandidatePrefill => "CANDIDATE_PREFILL",
            Self::NeedsReview => "NEEDS_REVIEW",
        }
    }

    /// Parses canonical database status text back into [`ExtractionStatus`].
    pub fn from_db_str(raw: &str) -> Option<Self> {
        match raw {
            "VERIFIED" => Some(Self::Verified),
            "CANDIDATE_PREFILL" => Some(Self::CandidatePrefill),
            "NEEDS_REVIEW" => Some(Self::NeedsReview),
            _ => None,
        }
    }
}

/// Output archiving profile (`ProfileA` archival MRC vs. `ProfileB` forensic continuous-tone).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u32)]
pub enum CaptureProfile {
    /// Default 3-layer MRC (`PDF/A-3u`, Seg-39 lossless JBIG2 + clean BG/FG).
    ProfileAMrc = 0,
    /// Forensic continuous-tone `4:4:4` Q=90 JPEG, auto finger-fill disabled.
    ProfileBForensic = 1,
}

/// Sensor / ISP input pixel format crossing the C-ABI zero-copy boundary (single-pose NV12).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u32)]
pub enum PixelFormat {
    Nv12FullRange = 1,
}

/// Rectified output-document-space tile rectangle (`1024x1024` valid inside `1088x1088` halo slot).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Pod, Zeroable)]
#[repr(C)]
pub struct TileRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub halo_px: u32,
}

/// Document-oriented dense backward displacement grid (`384x512` or `512x384`) + `R8Uint` crease mask.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BackwardDisplacementGrid {
    pub width: u32,
    pub height: u32,
    pub output_doc_width: u32,
    pub output_doc_height: u32,
    /// Camera pixel coordinates `(x, y)` per grid sample (`width * height * 2`).
    pub coords_xy: Vec<f32>,
    /// Bit 0 set on $C^0$ crease discontinuity cells (`width * height`) where bilinear lookup snaps instead of blending.
    pub crease_mask: Vec<u8>,
    pub min_det_j: f32,
}

impl BackwardDisplacementGrid {
    /// Creates an affine/identity test grid scaled to `output_doc_width x output_doc_height`.
    pub fn identity(grid_w: u32, grid_h: u32, doc_w: u32, doc_h: u32) -> Result<Self, DomainError> {
        if grid_w < 2 || grid_h < 2 || doc_w < 2 || doc_h < 2 {
            return Err(DomainError::InvalidGridDimensions(grid_w, grid_h));
        }
        let n = (grid_w as usize) * (grid_h as usize);
        let mut coords_xy = Vec::with_capacity(n * 2);
        for row in 0..grid_h {
            let v = (row as f32) / ((grid_h - 1) as f32);
            let y = v * ((doc_h - 1) as f32);
            for col in 0..grid_w {
                let u = (col as f32) / ((grid_w - 1) as f32);
                let x = u * ((doc_w - 1) as f32);
                coords_xy.push(x);
                coords_xy.push(y);
            }
        }
        Ok(Self {
            width: grid_w,
            height: grid_h,
            output_doc_width: doc_w,
            output_doc_height: doc_h,
            coords_xy,
            crease_mask: vec![0u8; n],
            min_det_j: 1.0,
        })
    }
}

/// Coarse `512x384` `RGB16F` morphological illumination envelope (`1,179,648 B = 1.125 MiB` when full 512x384).
#[derive(Debug, Clone, PartialEq)]
pub struct IlluminationGrid {
    pub width: u32,
    pub height: u32,
    /// Interleaved RGB linear floats (`width * height * 3`), floored at `>= 0.04` during division.
    pub rgb_linear: Vec<f32>,
}

/// Photometric and MRC enhancement parameters for `process_document_tile`.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct EnhancementParams {
    pub profile: CaptureProfile,
    pub white_balance_rgb: [f32; 3],
    pub thermal_gamma: f32,
    pub allow_mono_short_circuit: bool,
    pub dpi: u32,
}

impl Default for EnhancementParams {
    fn default() -> Self {
        Self {
            profile: CaptureProfile::ProfileAMrc,
            white_balance_rgb: [1.0, 1.0, 1.0],
            thermal_gamma: 1.0,
            allow_mono_short_circuit: true,
            dpi: 400,
        }
    }
}

/// Per-tile photometric and MRC telemetry emitted after processing.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TileQualityStats {
    pub achromatic_fraction: f32,
    pub max_bg_residual: f32,
    pub colored_text_present: bool,
    pub glare_occluded_pixels: u32,
    pub finger_moat_violation: bool,
}

/// Real-time 60fps viewfinder telemetry returned by GPU/CPU HUD pass.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct HudFrameMetrics {
    pub doc_confidence: f32,
    pub focus_mtf_center: f32,
    pub focus_mtf_corner_ratio: f32,
    pub glare_clipped_ratio: f32,
    pub shadow_range_ratio: f32,
    pub post_ois_omega_rad_s: f32,
    pub angular_accel_rad_s2: f32,
    pub tilt_deg: f32,
    pub auto_shutter_green: bool,
    pub two_page_book_detected: bool,
    pub thumb_touches_ink_moat: bool,
    pub margin_thumb_warning: bool,
}

impl Default for HudFrameMetrics {
    fn default() -> Self {
        Self {
            doc_confidence: 0.0,
            focus_mtf_center: 0.0,
            focus_mtf_corner_ratio: 0.0,
            glare_clipped_ratio: 0.0,
            shadow_range_ratio: 0.0,
            post_ois_omega_rad_s: 0.0,
            angular_accel_rad_s2: 0.0,
            tilt_deg: 0.0,
            auto_shutter_green: false,
            two_page_book_detected: false,
            thumb_touches_ink_moat: false,
            margin_thumb_warning: false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use proptest::prelude::*;

    #[test]
    fn sha256_roundtrip_and_ct_eq() {
        let bytes = [0xABu8; 32];
        let digest = Sha256Digest(bytes);
        let hex = digest.to_hex();
        assert_eq!(hex.len(), 64);
        assert_eq!(digest.short_prefix_8(), "abababab");
        let parsed = Sha256Digest::from_hex(&hex).unwrap();
        assert!(digest.ct_eq(&parsed));

        let mut other = bytes;
        other[31] ^= 0x01;
        assert!(!digest.ct_eq(&Sha256Digest(other)));

        assert!(Sha256Digest::from_hex(&hex.to_ascii_uppercase()).is_err());
        assert!(Sha256Digest::from_hex("abcd").is_err());
    }

    #[test]
    fn ulid_parse_and_roundtrip() {
        let u = DocUlid::new();
        let s = u.to_string();
        assert_eq!(s.len(), 26);
        assert_eq!(DocUlid::parse(&s).unwrap(), u);
        assert!(DocUlid::parse("invalid-ulid").is_err());
    }

    #[test]
    fn minor_unit_money_exact_math_and_overflow_checks() {
        let subtotal = MinorUnitMoney::new(130_045, 2, *b"USD").unwrap();
        let tax = MinorUnitMoney::new(13_005, 2, *b"USD").unwrap();
        let total = subtotal.checked_add(tax).unwrap();
        assert_eq!(total.amount_minor_units, 143_050);
        assert!(
            total
                .matches_within_tolerance(MinorUnitMoney::new(143_050, 2, *b"USD").unwrap(), 0)
                .unwrap()
        );

        let max_money = MinorUnitMoney::new(i64::MAX, 2, *b"USD").unwrap();
        let one = MinorUnitMoney::new(1, 2, *b"USD").unwrap();
        assert_eq!(max_money.checked_add(one), Err(DomainError::MoneyOverflow));

        let min_money = MinorUnitMoney::new(i64::MIN, 2, *b"USD").unwrap();
        assert_eq!(min_money.checked_sub(one), Err(DomainError::MoneyOverflow));

        let eur = MinorUnitMoney::new(100, 2, *b"EUR").unwrap();
        assert!(matches!(
            subtotal.checked_add(eur),
            Err(DomainError::CurrencyMismatch(_, _))
        ));
    }

    #[test]
    fn sanitize_git_relpath_blocks_traversal_bidi_and_windows_stems() {
        assert_eq!(
            sanitize_git_relpath("inbox/2026/12/2026-12-11_invoice_a1b2c3d4.pdf").unwrap(),
            "inbox/2026/12/2026-12-11_invoice_a1b2c3d4.pdf"
        );
        // NFD e + combining acute -> NFC e_acute
        let nfd = "inbox/2026/cafe\u{0301}.pdf";
        assert_eq!(
            sanitize_git_relpath(nfd).unwrap(),
            "inbox/2026/caf\u{00E9}.pdf"
        );

        for bad in [
            "",
            "/etc/passwd",
            "inbox/2026/",
            "inbox/../secrets",
            "inbox/./file.pdf",
            ".git/config",
            "inbox/.GIT/hooks",
            "inbox/CON.pdf",
            "inbox/prn",
            "inbox/NUL.txt",
            "inbox/com1.pdf",
            "inbox/LPT9.md",
            "inbox/bad\\path.pdf",
            "inbox/bad\0.pdf",
            "inbox/rlo\u{202E}fdp.exe",
            "inbox/lri\u{2066}doc.pdf",
            "inbox/trailspace .pdf",
        ] {
            assert!(
                sanitize_git_relpath(bad).is_err(),
                "expected error for {bad:?}"
            );
        }
    }

    proptest! {
        #[test]
        fn prop_bidi_codepoints_always_rejected(cp in prop_oneof![0x202Au32..=0x202Eu32, 0x2066u32..=0x2069u32]) {
            let ch = char::from_u32(cp).unwrap();
            let path = format!("inbox/2026/file{ch}name.pdf");
            prop_assert!(sanitize_git_relpath(&path).is_err());
        }

        #[test]
        fn prop_money_overflow_never_wraps(a in any::<i64>(), b in any::<i64>()) {
            let ma = MinorUnitMoney::new(a, 2, *b"USD").unwrap();
            let mb = MinorUnitMoney::new(b, 2, *b"USD").unwrap();
            match a.checked_add(b) {
                Some(sum) => prop_assert_eq!(ma.checked_add(mb).unwrap().amount_minor_units, sum),
                None => prop_assert_eq!(ma.checked_add(mb), Err(DomainError::MoneyOverflow)),
            }
        }
    }
}
