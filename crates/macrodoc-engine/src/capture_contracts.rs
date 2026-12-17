// SPDX-License-Identifier: MPL-2.0

//! Single-owner capture contracts: display/sensor orientation transforms, sensor-aware FOV policy,
//! and the deterministic auto-shutter state machine.

/// Minimum short-edge pixel dimension for applying the `1.5x` center ROI crop (`48-50 MP` sensors).
/// Below this threshold (e.g., `12 MP` sensors), full-frame (`1.0x`) is kept so zero pixels are wasted.
pub const HIGH_RES_SHORT_EDGE_MIN_PX: u32 = 4000;

/// Clockwise rotation (in degrees) required to turn raw sensor buffers into display-upright orientation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[repr(u32)]
pub enum RotationDeg {
    #[default]
    Deg0 = 0,
    Deg90 = 90,
    Deg180 = 180,
    Deg270 = 270,
}

impl RotationDeg {
    /// Validates an FFI/JNI integer rotation angle; rejects anything outside `{0, 90, 180, 270}`.
    pub fn try_from_u32(raw: u32) -> Option<Self> {
        match raw {
            0 => Some(Self::Deg0),
            90 => Some(Self::Deg90),
            180 => Some(Self::Deg180),
            270 => Some(Self::Deg270),
            _ => None,
        }
    }

    pub fn as_u32(self) -> u32 {
        self as u32
    }
}

/// Returns whether a sensor's maximum still dimensions warrant the `1.5x` center ROI crop.
pub fn fov_uses_15x_roi(max_still_w: u32, max_still_h: u32) -> bool {
    max_still_w.min(max_still_h) >= HIGH_RES_SHORT_EDGE_MIN_PX
}

/// Single-owner preview/still FOV scale constant exported to both native shells.
pub fn recommended_roi_scale(max_still_w: u32, max_still_h: u32) -> f32 {
    if fov_uses_15x_roi(max_still_w, max_still_h) {
        1.5
    } else {
        1.0
    }
}

/// Computes an even-aligned (NV12 4:2:0-safe) center ROI `(x, y, w, h)` for a sensor frame.
pub fn resolve_center_roi(width: u32, height: u32, use_15x: bool) -> (u32, u32, u32, u32) {
    if !use_15x || width < 6 || height < 6 {
        return (0, 0, width, height);
    }
    let crop_w = ((width * 2) / 3) & !1;
    let crop_h = ((height * 2) / 3) & !1;
    let crop_x = ((width - crop_w) / 2) & !1;
    let crop_y = ((height - crop_h) / 2) & !1;
    (crop_x, crop_y, crop_w.max(2), crop_h.max(2))
}

/// Maps normalized display-upright `[u, v] in [0, 1]^2` into raw sensor-ROI `[u, v] in [0, 1]^2`.
#[inline]
pub fn display_uv_to_sensor_uv(uv: [f32; 2], rot: RotationDeg) -> [f32; 2] {
    let [u, v] = [uv[0].clamp(0.0, 1.0), uv[1].clamp(0.0, 1.0)];
    match rot {
        RotationDeg::Deg0 => [u, v],
        RotationDeg::Deg90 => [v, 1.0 - u],
        RotationDeg::Deg180 => [1.0 - u, 1.0 - v],
        RotationDeg::Deg270 => [1.0 - v, u],
    }
}

/// Maps normalized raw sensor-ROI `[u, v] in [0, 1]^2` into display-upright `[u, v] in [0, 1]^2`.
#[inline]
pub fn sensor_uv_to_display_uv(uv: [f32; 2], rot: RotationDeg) -> [f32; 2] {
    let [u, v] = [uv[0].clamp(0.0, 1.0), uv[1].clamp(0.0, 1.0)];
    match rot {
        RotationDeg::Deg0 => [u, v],
        RotationDeg::Deg90 => [1.0 - v, u],
        RotationDeg::Deg180 => [1.0 - u, 1.0 - v],
        RotationDeg::Deg270 => [v, 1.0 - u],
    }
}

/// Maps a display-upright quad `[TL, TR, BL, BR]` into raw sensor-ROI normalized UVs.
pub fn display_quad_to_sensor_uv(
    quad_display_uv: [[f32; 2]; 4],
    rot: RotationDeg,
) -> [[f32; 2]; 4] {
    [
        display_uv_to_sensor_uv(quad_display_uv[0], rot),
        display_uv_to_sensor_uv(quad_display_uv[1], rot),
        display_uv_to_sensor_uv(quad_display_uv[2], rot),
        display_uv_to_sensor_uv(quad_display_uv[3], rot),
    ]
}

/// Maps a quad detected in the raw sensor image into display-upright normalized UVs.
///
/// Both quads are `[TL, TR, BL, BR]` as seen in their own image, so the corners change places:
/// the top-left corner of a sensor image that needs a `90` degree turn is the top-right corner on
/// the display.
pub fn sensor_quad_to_display_uv(quad_sensor_uv: [[f32; 2]; 4], rot: RotationDeg) -> [[f32; 2]; 4] {
    let [tl, tr, bl, br] = quad_sensor_uv;
    let display_order = match rot {
        RotationDeg::Deg0 => [tl, tr, bl, br],
        RotationDeg::Deg90 => [bl, tl, br, tr],
        RotationDeg::Deg180 => [br, bl, tr, tl],
        RotationDeg::Deg270 => [tr, br, tl, bl],
    };
    display_order.map(|corner| sensor_uv_to_display_uv(corner, rot))
}

/// Returns the sensor-ROI normalized quad `[TL, TR, BL, BR]` covering the full upright frame.
pub fn upright_full_frame_quad_sensor_uv(rot: RotationDeg) -> [[f32; 2]; 4] {
    display_quad_to_sensor_uv([[0.0, 0.0], [1.0, 0.0], [0.0, 1.0], [1.0, 1.0]], rot)
}

/// Maps a display-upright quad `[TL, TR, BL, BR]` into sensor pixel coordinates `(sx, sy)`.
pub fn display_quad_to_sensor_px(
    quad_display_uv: [[f32; 2]; 4],
    sensor_w: u32,
    sensor_h: u32,
    rot: RotationDeg,
) -> [[f32; 2]; 4] {
    let sx_max = sensor_w.saturating_sub(1).max(1) as f32;
    let sy_max = sensor_h.saturating_sub(1).max(1) as f32;
    let sensor_uv = display_quad_to_sensor_uv(quad_display_uv, rot);
    [
        [sensor_uv[0][0] * sx_max, sensor_uv[0][1] * sy_max],
        [sensor_uv[1][0] * sx_max, sensor_uv[1][1] * sy_max],
        [sensor_uv[2][0] * sx_max, sensor_uv[2][1] * sy_max],
        [sensor_uv[3][0] * sx_max, sensor_uv[3][1] * sy_max],
    ]
}

/// Returns `(display_w, display_h)` after rotating a `(sensor_w, sensor_h)` image clockwise by `rot`.
pub fn display_dims_for_sensor(sensor_w: u32, sensor_h: u32, rot: RotationDeg) -> (u32, u32) {
    match rot {
        RotationDeg::Deg0 | RotationDeg::Deg180 => (sensor_w, sensor_h),
        RotationDeg::Deg90 | RotationDeg::Deg270 => (sensor_h, sensor_w),
    }
}

/// Rotates an RGB8 image clockwise by `rot` into display-upright RGBA8 for the 4-corner crop editor.
pub fn rotate_rgb8_to_display_rgba8(
    rgb: &[u8],
    w: u32,
    h: u32,
    rot: RotationDeg,
) -> (Vec<u8>, u32, u32) {
    let wu = w as usize;
    let hu = h as usize;
    if wu == 0 || hu == 0 || rgb.len() < wu * hu * 3 {
        return (Vec::new(), 0, 0);
    }
    let (out_w, out_h) = display_dims_for_sensor(w, h, rot);
    let ow = out_w as usize;
    let oh = out_h as usize;
    let mut out = vec![255u8; ow * oh * 4];
    for dy in 0..oh {
        for dx in 0..ow {
            let (sx, sy) = match rot {
                RotationDeg::Deg0 => (dx, dy),
                RotationDeg::Deg90 => (dy, hu - 1 - dx),
                RotationDeg::Deg180 => (wu - 1 - dx, hu - 1 - dy),
                RotationDeg::Deg270 => (wu - 1 - dy, dx),
            };
            let s_off = (sy * wu + sx) * 3;
            let d_off = (dy * ow + dx) * 4;
            out[d_off] = rgb[s_off];
            out[d_off + 1] = rgb[s_off + 1];
            out[d_off + 2] = rgb[s_off + 2];
            out[d_off + 3] = 255;
        }
    }
    (out, out_w, out_h)
}

/// Computes normalized polygon area of `[TL, TR, BL, BR]` in `[0, 1]^2` (positive for CW display quad).
pub fn quad_area_norm(quad: [[f32; 2]; 4]) -> f32 {
    let [tl, tr, bl, br] = quad;
    let a1 = (tr[0] - tl[0]) * (br[1] - tl[1]) - (tr[1] - tl[1]) * (br[0] - tl[0]);
    let a2 = (br[0] - tl[0]) * (bl[1] - tl[1]) - (br[1] - tl[1]) * (bl[0] - tl[0]);
    0.5 * (a1 + a2).abs()
}

/// Validates that a display quad `[TL, TR, BL, BR]` has finite coordinates inside `[-0.1, 1.1]`,
/// is strictly convex with positive orientation, and has area `>= min_area`.
///
/// A concave quad passes through the horizon line of its homography, which folds the page.
pub fn is_valid_display_quad(quad: [[f32; 2]; 4], min_area: f32) -> bool {
    if !quad.iter().all(|p| {
        p[0].is_finite()
            && p[1].is_finite()
            && (-0.1..=1.1).contains(&p[0])
            && (-0.1..=1.1).contains(&p[1])
    }) {
        return false;
    }
    let [tl, tr, bl, br] = quad;
    let turn = |a: [f32; 2], b: [f32; 2], c: [f32; 2]| {
        (b[0] - a[0]) * (c[1] - a[1]) - (b[1] - a[1]) * (c[0] - a[0])
    };
    let corners = [
        turn(tl, tr, br),
        turn(tr, br, bl),
        turn(br, bl, tl),
        turn(bl, tl, tr),
    ];
    corners.iter().all(|&t| t > 1e-4) && quad_area_norm(quad) >= min_area
}

/// Viewfinder guidance emitted by [`AutoShutterMachine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u32)]
pub enum ShutterGuidance {
    Ready = 0,
    AlignDocument = 1,
    MoveCloser = 2,
    Focusing = 3,
    HoldSteady = 4,
    GlareDetected = 5,
    CapturedMoveNext = 6,
}

/// Single IMU angular-rate sample (`||omega_xy||` in rad/s, stamped in IMU clock nanoseconds).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImuRateSample {
    pub timestamp_ns: u64,
    pub omega_xy: f32,
}

/// Per-frame viewfinder inputs for [`AutoShutterMachine::evaluate`].
#[derive(Debug, Clone, Copy)]
pub struct AutoShutterFrameInput<'a> {
    pub frame_ts_ns: u64,
    pub quad_display_uv: Option<[[f32; 2]; 4]>,
    pub doc_confidence: f32,
    pub glare_clipped_ratio: f32,
    pub af_settled: bool,
    /// Whether the shell captures on `fire` now (auto-shutter is on and no capture is in flight).
    pub capture_ready: bool,
    pub imu_seq: u64,
    pub imu_samples: &'a [ImuRateSample],
}

/// Deterministic decision emitted per analyzed viewfinder frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AutoShutterDecision {
    pub guidance: ShutterGuidance,
    pub auto_shutter_green: bool,
    pub dwell_progress: f32,
    /// One-shot trigger edge; disarms immediately at emission so shells cannot double-fire.
    pub fire: bool,
    pub rms_omega_rad_s: f32,
}

/// Single-owner auto-shutter state machine.
///
/// Replaces duplicated Swift/Kotlin dwell timers, unfiltered 2-sample gyro derivatives,
/// undocumented `22 deg` gravity caps, and late post-ingest re-arm latches.
#[derive(Debug, Clone)]
pub struct AutoShutterMachine {
    armed: bool,
    dwell_start_ns: Option<u64>,
    grace_misses: u8,
    rearm_moved_frames: u8,
    prev_quad_uv: Option<[[f32; 2]; 4]>,
    last_seen_imu_seq: u64,
    last_imu_change_frame_ts_ns: Option<u64>,
}

impl Default for AutoShutterMachine {
    fn default() -> Self {
        Self::new()
    }
}

impl AutoShutterMachine {
    pub const IMU_WINDOW_NS: u64 = 120_000_000;
    pub const IMU_STALE_NS: u64 = 500_000_000;
    pub const MAX_RMS_OMEGA_RAD_S: f32 = 0.12;
    pub const MIN_DOC_CONFIDENCE: f32 = 0.50;
    pub const MIN_QUAD_AREA_FRAC: f32 = 0.08;
    pub const MAX_CORNER_DELTA_NORM: f32 = 0.015;
    pub const MAX_GLARE_CLIPPED_RATIO: f32 = 0.10;
    pub const DWELL_DURATION_NS: u64 = 350_000_000;
    pub const REARM_CORNER_DELTA_NORM: f32 = 0.04;
    pub const REARM_OMEGA_RAD_S: f32 = 0.25;

    pub fn new() -> Self {
        Self {
            armed: true,
            dwell_start_ns: None,
            grace_misses: 0,
            rearm_moved_frames: 0,
            prev_quad_uv: None,
            last_seen_imu_seq: 0,
            last_imu_change_frame_ts_ns: None,
        }
    }

    /// Re-arms auto-shutter cleanly (e.g., on batch clear or overlay resume).
    pub fn rearm(&mut self) {
        self.armed = true;
        self.dwell_start_ns = None;
        self.grace_misses = 0;
        self.rearm_moved_frames = 0;
        self.prev_quad_uv = None;
    }

    /// Disarms immediately (e.g., when a manual shutter tap fires).
    pub fn disarm(&mut self) {
        self.armed = false;
        self.dwell_start_ns = None;
        self.grace_misses = 0;
        self.rearm_moved_frames = 0;
    }

    pub fn is_armed(&self) -> bool {
        self.armed
    }

    fn compute_rms_omega(&mut self, input: &AutoShutterFrameInput<'_>) -> (f32, bool) {
        if input.imu_samples.is_empty() || input.imu_seq == 0 {
            return (f32::INFINITY, true);
        }
        if input.imu_seq != self.last_seen_imu_seq {
            self.last_seen_imu_seq = input.imu_seq;
            self.last_imu_change_frame_ts_ns = Some(input.frame_ts_ns);
        } else if let Some(last_ts) = self.last_imu_change_frame_ts_ns
            && input.frame_ts_ns.saturating_sub(last_ts) > Self::IMU_STALE_NS
        {
            return (f32::INFINITY, true);
        }

        let latest_ts = input
            .imu_samples
            .iter()
            .map(|s| s.timestamp_ns)
            .max()
            .unwrap_or(0);
        let window_start = latest_ts.saturating_sub(Self::IMU_WINDOW_NS);
        let mut sum_sq = 0.0f64;
        let mut count = 0usize;
        for sample in input.imu_samples {
            if sample.timestamp_ns >= window_start && sample.omega_xy.is_finite() {
                let w = sample.omega_xy as f64;
                sum_sq += w * w;
                count += 1;
            }
        }
        if count == 0 {
            return (f32::INFINITY, true);
        }
        ((sum_sq / count as f64).sqrt() as f32, false)
    }

    fn check_rearm(
        &mut self,
        quad_present: bool,
        max_corner_delta: f32,
        rms_omega: f32,
        imu_stale: bool,
    ) -> bool {
        let scene_changed = !quad_present
            || max_corner_delta > Self::REARM_CORNER_DELTA_NORM
            || (!imu_stale && rms_omega > Self::REARM_OMEGA_RAD_S);
        if scene_changed {
            self.rearm_moved_frames = self.rearm_moved_frames.saturating_add(1);
            if self.rearm_moved_frames >= 2 {
                self.armed = true;
                self.rearm_moved_frames = 0;
            }
        } else {
            self.rearm_moved_frames = 0;
        }
        self.armed
    }

    fn decision(
        guidance: ShutterGuidance,
        auto_shutter_green: bool,
        dwell_progress: f32,
        fire: bool,
        rms_omega: f32,
    ) -> AutoShutterDecision {
        AutoShutterDecision {
            guidance,
            auto_shutter_green,
            dwell_progress,
            fire,
            rms_omega_rad_s: if rms_omega.is_finite() {
                rms_omega
            } else {
                0.0
            },
        }
    }

    pub fn evaluate(&mut self, input: &AutoShutterFrameInput<'_>) -> AutoShutterDecision {
        let (rms_omega, imu_stale) = self.compute_rms_omega(input);

        let max_corner_delta = match (input.quad_display_uv, self.prev_quad_uv) {
            (Some(cur), Some(prev)) => (0..4)
                .map(|i| (cur[i][0] - prev[i][0]).hypot(cur[i][1] - prev[i][1]))
                .fold(0.0f32, f32::max),
            _ => 0.0,
        };
        self.prev_quad_uv = input.quad_display_uv;

        if !self.armed
            && !self.check_rearm(
                input.quad_display_uv.is_some(),
                max_corner_delta,
                rms_omega,
                imu_stale,
            )
        {
            return Self::decision(
                ShutterGuidance::CapturedMoveNext,
                false,
                0.0,
                false,
                rms_omega,
            );
        }

        let Some(quad) = input.quad_display_uv else {
            self.dwell_start_ns = None;
            self.grace_misses = 0;
            return Self::decision(ShutterGuidance::AlignDocument, false, 0.0, false, rms_omega);
        };

        let area = quad_area_norm(quad);
        let blocking_guidance = if input.doc_confidence < Self::MIN_DOC_CONFIDENCE
            || !is_valid_display_quad(quad, 0.01)
        {
            Some(ShutterGuidance::AlignDocument)
        } else if area < Self::MIN_QUAD_AREA_FRAC {
            Some(ShutterGuidance::MoveCloser)
        } else if !input.af_settled {
            Some(ShutterGuidance::Focusing)
        } else if input.glare_clipped_ratio > Self::MAX_GLARE_CLIPPED_RATIO {
            Some(ShutterGuidance::GlareDetected)
        } else if imu_stale
            || rms_omega > Self::MAX_RMS_OMEGA_RAD_S
            || max_corner_delta > Self::MAX_CORNER_DELTA_NORM
        {
            Some(ShutterGuidance::HoldSteady)
        } else {
            None
        };

        if let Some(guidance) = blocking_guidance {
            // Allow 1 transient grace frame during an active dwell (e.g., single noisy frame),
            // except when document alignment, glare, or stale IMU explicitly failed.
            let allow_grace = !imu_stale
                && matches!(
                    guidance,
                    ShutterGuidance::HoldSteady | ShutterGuidance::Focusing
                );
            if allow_grace
                && let Some(start) = self.dwell_start_ns
                && self.grace_misses == 0
            {
                self.grace_misses = 1;
                let elapsed = input.frame_ts_ns.saturating_sub(start);
                let progress = (elapsed as f32 / Self::DWELL_DURATION_NS as f32).clamp(0.0, 0.99);
                return Self::decision(guidance, true, progress, false, rms_omega);
            }
            self.dwell_start_ns = None;
            self.grace_misses = 0;
            return Self::decision(guidance, false, 0.0, false, rms_omega);
        }

        self.grace_misses = 0;
        let start = *self.dwell_start_ns.get_or_insert(input.frame_ts_ns);
        let elapsed = input.frame_ts_ns.saturating_sub(start);
        let progress = (elapsed as f32 / Self::DWELL_DURATION_NS as f32).clamp(0.0, 1.0);
        if elapsed >= Self::DWELL_DURATION_NS && input.capture_ready {
            self.armed = false;
            self.dwell_start_ns = None;
            self.rearm_moved_frames = 0;
            return Self::decision(ShutterGuidance::Ready, true, 1.0, true, rms_omega);
        }

        Self::decision(ShutterGuidance::Ready, true, progress, false, rms_omega)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn steady_quad() -> [[f32; 2]; 4] {
        [[0.20, 0.12], [0.80, 0.12], [0.18, 0.88], [0.82, 0.88]]
    }

    fn imu_burst(end_ns: u64, omega: f32) -> Vec<ImuRateSample> {
        (0..24)
            .map(|i| ImuRateSample {
                timestamp_ns: end_ns.saturating_sub((23 - i) * 5_000_000),
                omega_xy: omega,
            })
            .collect()
    }

    #[test]
    fn orientation_round_trips_preserve_positive_winding_at_all_four_angles() {
        let q = steady_quad();
        for rot in [
            RotationDeg::Deg0,
            RotationDeg::Deg90,
            RotationDeg::Deg180,
            RotationDeg::Deg270,
        ] {
            let s = display_quad_to_sensor_uv(q, rot);
            for i in 0..4 {
                let back = sensor_uv_to_display_uv(s[i], rot);
                assert!((back[0] - q[i][0]).abs() < 1e-6);
                assert!((back[1] - q[i][1]).abs() < 1e-6);
            }
            let [tl, tr, bl, br] = s;
            let o1 = (tr[0] - tl[0]) * (br[1] - tl[1]) - (tr[1] - tl[1]) * (br[0] - tl[0]);
            let o2 = (br[0] - tl[0]) * (bl[1] - tl[1]) - (br[1] - tl[1]) * (bl[0] - tl[0]);
            assert!(
                o1 > 0.0 && o2 > 0.0,
                "rot {rot:?} flipped winding: {o1}, {o2}"
            );
        }
    }

    #[test]
    fn detected_sensor_quad_becomes_upright_display_corners_at_all_four_angles() {
        // Corners as a detector labels them in the unrotated sensor image.
        let sensor = [[0.10, 0.20], [0.80, 0.25], [0.15, 0.90], [0.85, 0.95]];
        for rot in [
            RotationDeg::Deg0,
            RotationDeg::Deg90,
            RotationDeg::Deg180,
            RotationDeg::Deg270,
        ] {
            let [tl, tr, bl, br] = sensor_quad_to_display_uv(sensor, rot);
            assert!(tl[0] < tr[0] && bl[0] < br[0], "rot {rot:?} swaps sides");
            assert!(tl[1] < bl[1] && tr[1] < br[1], "rot {rot:?} swaps top");
        }
    }

    #[test]
    fn concave_quad_is_rejected_on_both_diagonals() {
        assert!(is_valid_display_quad(steady_quad(), 0.01));
        let dented_tl = [[0.60, 0.60], [0.90, 0.10], [0.10, 0.90], [0.95, 0.95]];
        let dented_tr = [[0.10, 0.10], [0.40, 0.60], [0.05, 0.95], [0.90, 0.90]];
        assert!(!is_valid_display_quad(dented_tl, 0.01));
        assert!(!is_valid_display_quad(dented_tr, 0.01));
    }

    #[test]
    fn sensor_aware_fov_policy_matches_48mp_vs_12mp() {
        assert!(fov_uses_15x_roi(8064, 6048));
        assert_eq!(recommended_roi_scale(8064, 6048), 1.5);
        assert_eq!(
            resolve_center_roi(8064, 6048, true),
            (1344, 1008, 5376, 4032)
        );

        assert!(!fov_uses_15x_roi(4032, 3024));
        assert_eq!(recommended_roi_scale(4032, 3024), 1.0);
        assert_eq!(resolve_center_roi(4032, 3024, false), (0, 0, 4032, 3024));
    }

    #[test]
    fn auto_shutter_survives_hand_tremor_and_single_frame_blip_and_disarms_at_emit() {
        let mut sm = AutoShutterMachine::new();
        let q = steady_quad();
        let mut fired_count = 0;

        for step in 0..12u64 {
            let ts = 1_000_000_000 + step * 50_000_000;
            // Natural handheld tremor (0.07 rad/s), plus a 1-frame spike at step 3 (0.20 rad/s)
            let omega = if step == 3 { 0.20 } else { 0.07 };
            let samples = imu_burst(ts, omega);
            let dec = sm.evaluate(&AutoShutterFrameInput {
                frame_ts_ns: ts,
                quad_display_uv: Some(q),
                doc_confidence: 0.96,
                glare_clipped_ratio: 0.01,
                af_settled: true,
                capture_ready: true,
                imu_seq: step + 1,
                imu_samples: &samples,
            });
            if dec.fire {
                fired_count += 1;
                assert!(!sm.is_armed(), "must disarm immediately upon emitting fire");
            }
        }
        // Single dwell fire across 600ms despite 1-frame spike; zero double-fire while still!
        assert_eq!(fired_count, 1);
    }

    #[test]
    fn auto_shutter_waits_armed_until_the_shell_can_capture() {
        let mut sm = AutoShutterMachine::new();
        let mut evaluate = |step: u64, capture_ready: bool| {
            let ts = 1_000_000_000 + step * 50_000_000;
            let samples = imu_burst(ts, 0.02);
            sm.evaluate(&AutoShutterFrameInput {
                frame_ts_ns: ts,
                quad_display_uv: Some(steady_quad()),
                doc_confidence: 0.96,
                glare_clipped_ratio: 0.01,
                af_settled: true,
                capture_ready,
                imu_seq: step + 1,
                imu_samples: &samples,
            })
        };
        for step in 0..12 {
            let dec = evaluate(step, false);
            assert!(!dec.fire);
            assert_eq!(dec.guidance, ShutterGuidance::Ready);
        }
        assert!(evaluate(12, true).fire);
        assert_eq!(
            evaluate(13, true).guidance,
            ShutterGuidance::CapturedMoveNext
        );
    }

    #[test]
    fn auto_shutter_rejects_empty_and_stale_imu() {
        let mut sm = AutoShutterMachine::new();
        let q = steady_quad();
        let dec_empty = sm.evaluate(&AutoShutterFrameInput {
            frame_ts_ns: 1_000_000_000,
            quad_display_uv: Some(q),
            doc_confidence: 0.99,
            glare_clipped_ratio: 0.0,
            af_settled: true,
            capture_ready: true,
            imu_seq: 0,
            imu_samples: &[],
        });
        assert!(!dec_empty.auto_shutter_green);
        assert_eq!(dec_empty.guidance, ShutterGuidance::HoldSteady);

        let frozen = imu_burst(1_000_000_000, 0.01);
        let _ = sm.evaluate(&AutoShutterFrameInput {
            frame_ts_ns: 1_000_000_000,
            quad_display_uv: Some(q),
            doc_confidence: 0.99,
            glare_clipped_ratio: 0.0,
            af_settled: true,
            capture_ready: true,
            imu_seq: 5,
            imu_samples: &frozen,
        });
        let dec_stale = sm.evaluate(&AutoShutterFrameInput {
            frame_ts_ns: 1_700_000_000, // +700ms with identical imu_seq=5
            quad_display_uv: Some(q),
            doc_confidence: 0.99,
            glare_clipped_ratio: 0.0,
            af_settled: true,
            capture_ready: true,
            imu_seq: 5,
            imu_samples: &frozen,
        });
        assert!(!dec_stale.auto_shutter_green);
        assert_eq!(dec_stale.guidance, ShutterGuidance::HoldSteady);
    }

    #[test]
    fn auto_shutter_gates_autofocus_and_glare() {
        let mut sm = AutoShutterMachine::new();
        let q = steady_quad();
        let samples = imu_burst(1_000_000_000, 0.02);

        let dec_af = sm.evaluate(&AutoShutterFrameInput {
            frame_ts_ns: 1_000_000_000,
            quad_display_uv: Some(q),
            doc_confidence: 0.98,
            glare_clipped_ratio: 0.0,
            af_settled: false,
            capture_ready: true,
            imu_seq: 1,
            imu_samples: &samples,
        });
        assert_eq!(dec_af.guidance, ShutterGuidance::Focusing);
        assert!(!dec_af.auto_shutter_green);

        let dec_glare = sm.evaluate(&AutoShutterFrameInput {
            frame_ts_ns: 1_050_000_000,
            quad_display_uv: Some(q),
            doc_confidence: 0.98,
            glare_clipped_ratio: 0.18,
            af_settled: true,
            capture_ready: true,
            imu_seq: 2,
            imu_samples: &samples,
        });
        assert_eq!(dec_glare.guidance, ShutterGuidance::GlareDetected);
        assert!(!dec_glare.auto_shutter_green);
    }
}
