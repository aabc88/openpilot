use super::*;
use crate::{
    onroad::hud::style::{self, Anchor, Text},
    paint::color,
};
use num_traits::ToPrimitive;
use openpilot_ui_framework::{
    draw::Draw,
    geometry::{Point, Rect},
    text::Font,
    text_layout::float,
    Error,
};
use std::f64::consts::{PI, TAU};

const BLACK: u32 = color(0, 0, 0, 255);
const WHITE: u32 = color(255, 255, 255, 255);
const SHADOW_BAND_COLOR: u32 = color(120, 80, 50, 45);
const HIGHLIGHT_COLOR: u32 = color(255, 255, 255, 235);
const HIGHLIGHT_SMALL_COLOR: u32 = color(255, 255, 255, 130);
const WHEEL_FLASH_COLOR: u32 = color(110, 230, 170, 255);
const LANE_LINE_COLOR: u32 = color(255, 255, 255, 90);
const CHEVRON_RGB: (u8, u8, u8) = (255, 165, 0);
const SPEED_LINE_COLOR: u32 = color(255, 150, 60, 180);
const HUD_GREEN: u32 = color(0x16, 0x7F, 0x40, 255);
const HUD_TEXT: u32 = color(255, 255, 255, 230);
const HUD_DIM: u32 = color(255, 255, 255, 160);
const HUD_BAR_DIM: u32 = color(255, 255, 255, 60);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct EyePalette {
    pub center: [u8; 4],
    pub edge: [u8; 4],
    pub glow: [u8; 4],
}

impl EyePalette {
    const fn new(center: [u8; 4], edge: [u8; 4], glow: [u8; 4]) -> Self {
        Self { center, edge, glow }
    }

    pub const fn center_color(self) -> u32 {
        color(
            self.center[0],
            self.center[1],
            self.center[2],
            self.center[3],
        )
    }

    pub const fn edge_color(self) -> u32 {
        color(self.edge[0], self.edge[1], self.edge[2], self.edge[3])
    }

    pub const fn glow_color(self) -> u32 {
        color(self.glow[0], self.glow[1], self.glow[2], self.glow[3])
    }

    pub const fn mid_color(self) -> u32 {
        const fn avg(a: u8, b: u8) -> u8 {
            (a & b) + ((a ^ b) >> 1)
        }
        color(
            avg(self.center[0], self.edge[0]),
            avg(self.center[1], self.edge[1]),
            avg(self.center[2], self.edge[2]),
            255,
        )
    }
}

pub const fn eye_palette(state: FaceState) -> EyePalette {
    match state {
        FaceState::Idle => EyePalette::new(
            [255, 248, 235, 255],
            [255, 200, 150, 255],
            [255, 170, 80, 36],
        ),
        FaceState::Engaged | FaceState::Departing | FaceState::DmClear => EyePalette::new(
            [220, 255, 240, 255],
            [110, 230, 170, 255],
            [80, 220, 150, 36],
        ),
        FaceState::Disengaged => EyePalette::new(
            [235, 235, 235, 255],
            [165, 165, 165, 255],
            [140, 140, 140, 36],
        ),
        FaceState::BlinkerLeft
        | FaceState::BlinkerRight
        | FaceState::LaneChangeLeft
        | FaceState::LaneChangeRight
        | FaceState::Hazard => EyePalette::new(
            [255, 245, 220, 255],
            [255, 180, 60, 255],
            [255, 160, 40, 36],
        ),
        FaceState::Hello => EyePalette::new(
            [255, 250, 220, 255],
            [255, 210, 100, 255],
            [255, 190, 60, 36],
        ),
        FaceState::HardBrake => EyePalette::new(
            [255, 255, 255, 255],
            [255, 230, 230, 255],
            [255, 120, 120, 40],
        ),
        FaceState::DmAlert => EyePalette::new(
            [255, 220, 220, 255],
            [255, 100, 100, 255],
            [255, 60, 60, 40],
        ),
        FaceState::Clamp => EyePalette::new(
            [220, 250, 255, 255],
            [80, 210, 235, 255],
            [60, 200, 230, 36],
        ),
        FaceState::Waiting | FaceState::Reverse => EyePalette::new(
            [255, 248, 220, 255],
            [245, 200, 80, 255],
            [240, 190, 60, 36],
        ),
        FaceState::HardAccel => EyePalette::new(
            [255, 240, 210, 255],
            [255, 150, 60, 255],
            [255, 140, 40, 36],
        ),
        FaceState::LeadClose => EyePalette::new(
            [255, 220, 200, 255],
            [255, 110, 70, 255],
            [255, 80, 50, 40],
        ),
        FaceState::TrafficJam => EyePalette::new(
            [210, 220, 235, 255],
            [140, 160, 190, 255],
            [120, 140, 170, 30],
        ),
        FaceState::Parked => EyePalette::new(
            [235, 225, 255, 255],
            [180, 160, 230, 255],
            [160, 140, 220, 30],
        ),
        FaceState::BlindSpot => EyePalette::new(
            [255, 230, 200, 255],
            [255, 120, 50, 255],
            [255, 100, 30, 40],
        ),
        FaceState::LeadDeparted => EyePalette::new(
            [220, 255, 230, 255],
            [100, 220, 130, 255],
            [80, 200, 110, 36],
        ),
        FaceState::CutIn => EyePalette::new(
            [255, 230, 230, 255],
            [255, 90, 90, 255],
            [255, 60, 60, 40],
        ),
        FaceState::GasOverride => EyePalette::new(
            [255, 245, 220, 255],
            [255, 170, 70, 255],
            [255, 150, 50, 36],
        ),
        FaceState::SharpCurve => EyePalette::new(
            [220, 245, 255, 255],
            [80, 180, 255, 255],
            [60, 160, 255, 36],
        ),
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EyeTransform {
    pub scale_x: f64,
    pub scale_y: f64,
    pub off_x: f64,
    pub off_y: f64,
    pub gaze_x: f64,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EyeGeometry {
    pub eye_w: f64,
    pub eye_h: f64,
    pub half_span: f64,
    pub scale_x: f64,
    pub scale_y: f64,
    pub off_x: f64,
    pub off_y: f64,
    pub gaze_x: f64,
}

pub fn compute_scales(rect_height: f64) -> (f64, f64, f64) {
    let scale = (rect_height / REFERENCE_HEIGHT).clamp(SCALE_MIN, SCALE_MAX);
    let hud_scale = scale.max(HUD_SCALE_MIN);
    let motion_scale = scale.max(MOTION_SCALE_MIN);
    (scale, hud_scale, motion_scale)
}

pub fn lean_offset(lat_accel: f64, scale: f64) -> f64 {
    if !lat_accel.is_finite() {
        return 0.0;
    }
    let max_px = LEAN_MAX_PX * scale;
    (-lat_accel * LEAN_PER_LAT_ACCEL * scale).clamp(-max_px, max_px)
}

pub fn eye_transform(
    state: FaceState,
    sig: Signals,
    now: f64,
    eye_w: f64,
    eye_h: f64,
    scale: f64,
) -> EyeTransform {
    let (scale_x, scale_y, off_x, off_y, gaze_x) = match state {
        FaceState::Engaged => {
            if sig.standstill || sig.v_ego < 0.1 {
                (1.0, 0.55, 0.0, -eye_h * 0.04, 0.0)
            } else {
                (1.0, 0.72, 0.0, -eye_h * 0.04, 0.0)
            }
        }
        FaceState::Disengaged => (1.0, 0.60, 0.0, eye_h * 0.03, 0.0),
        FaceState::BlinkerLeft => (1.0, 1.0, 0.0, 0.0, -eye_w * 0.35),
        FaceState::BlinkerRight => (1.0, 1.0, 0.0, 0.0, eye_w * 0.35),
        FaceState::LaneChangeLeft => (1.0, 1.0, -20.0 * scale, 0.0, -eye_w * 0.4),
        FaceState::LaneChangeRight => (1.0, 1.0, 20.0 * scale, 0.0, eye_w * 0.4),
        FaceState::Departing => (
            1.05,
            1.05,
            0.0,
            -30.0 * scale * (TAU * now / 0.8).sin().abs(),
            0.0,
        ),
        FaceState::Hello => (
            1.08,
            1.08,
            0.0,
            -25.0 * scale * (TAU * now / 0.7).sin().abs(),
            0.0,
        ),
        FaceState::HardBrake => (
            1.35,
            1.35,
            10.0 * scale * (TAU * now * 13.0).sin(),
            7.0 * scale * (TAU * now * 17.0 + 1.0).sin(),
            0.0,
        ),
        FaceState::DmAlert => (1.2, 1.2, 0.0, 0.0, 25.0 * scale * (TAU * now / 0.7).sin()),
        FaceState::DmClear => (1.0, 0.70, 0.0, -eye_h * 0.03, 0.0),
        FaceState::Clamp => {
            let nudge = 18.0 * scale * (TAU * now / 0.9).sin();
            (1.0, 1.0, nudge, 0.0, nudge * 0.5)
        }
        FaceState::Waiting => {
            let breathe = 1.0 + 0.02 * (TAU * now / 2.0).sin();
            (breathe, 0.55 * breathe, 0.0, 0.0, 0.0)
        }
        FaceState::Reverse => (1.0, 0.85, 0.0, eye_h * 0.08, 0.0),
        FaceState::HardAccel => (1.25, 0.85, 0.0, eye_h * 0.03, 0.0),
        FaceState::LeadClose => (
            1.1,
            0.45,
            6.0 * scale * (TAU * now * 15.0).sin(),
            4.0 * scale * (TAU * now * 19.0 + 1.0).sin(),
            0.0,
        ),
        FaceState::TrafficJam => (1.0, 0.40, 0.0, eye_h * 0.05, 0.0),
        FaceState::Parked => (
            1.0,
            0.10,
            0.0,
            6.0 * scale * (TAU * now / 3.0).sin(),
            0.0,
        ),
        FaceState::BlindSpot => (
            1.1,
            0.50,
            5.0 * scale * (TAU * now * 15.0).sin(),
            3.0 * scale * (TAU * now * 19.0 + 1.0).sin(),
            f64::from(sig.blind_spot_dir) * eye_w * 0.45,
        ),
        FaceState::LeadDeparted => (1.05, 1.05, 0.0, -eye_h * 0.05, 0.0),
        FaceState::CutIn => (
            1.30,
            1.30,
            8.0 * scale * (TAU * now * 14.0).sin(),
            6.0 * scale * (TAU * now * 18.0 + 1.0).sin(),
            0.0,
        ),
        FaceState::GasOverride => (1.0, 0.90, 0.0, eye_h * 0.06, 0.0),
        FaceState::SharpCurve => (1.15, 0.90, 0.0, 0.0, 0.0),
        FaceState::Hazard | FaceState::Idle => (1.0, 1.0, 0.0, 0.0, 0.0),
    };
    EyeTransform {
        scale_x,
        scale_y,
        off_x,
        off_y,
        gaze_x,
    }
}

pub fn eye_geometry(
    rect: Rect,
    state: FaceState,
    sig: Signals,
    now: f64,
    scale: f64,
) -> EyeGeometry {
    let eye_h = f64::from(rect.height) * 0.34;
    let eye_w = eye_h * 0.8;
    let gap = eye_w;
    let half_span = eye_w / 2.0 + gap / 2.0;

    let mut tr = eye_transform(state, sig, now, eye_w, eye_h, scale);

    let alert_or_closed = matches!(
        state,
        FaceState::HardBrake
            | FaceState::DmAlert
            | FaceState::LeadClose
            | FaceState::CutIn
            | FaceState::BlindSpot
            | FaceState::Parked
    );
    if !alert_or_closed {
        let breathe = 1.0 + 0.03 * (TAU * now / BREATHE_PERIOD_SEC).sin();
        tr.scale_x *= breathe;
        tr.scale_y *= breathe;
        if matches!(state, FaceState::Idle | FaceState::Engaged) {
            tr.gaze_x += 10.0 * scale * (TAU * now / 7.0).sin();
        }
        let period = if state == FaceState::TrafficJam {
            TRAFFIC_JAM_BLINK_PERIOD
        } else {
            BLINK_PERIOD_SEC
        };
        let t = now.rem_euclid(period);
        if t > period - BLINK_DURATION_SEC {
            let p = (t - (period - BLINK_DURATION_SEC)) / BLINK_DURATION_SEC;
            tr.scale_y *= 1.0 - 0.96 * (PI * p).sin();
        }
    }

    EyeGeometry {
        eye_w,
        eye_h,
        half_span,
        scale_x: tr.scale_x,
        scale_y: tr.scale_y,
        off_x: tr.off_x,
        off_y: tr.off_y,
        gaze_x: tr.gaze_x,
    }
}

fn point(x: f64, y: f64) -> Point {
    Point {
        x: float(x),
        y: float(y),
    }
}

fn trunc_point(x: f64, y: f64) -> Point {
    Point {
        x: float(x.trunc()),
        y: float(y.trunc()),
    }
}

fn rect_f64(x: f64, y: f64, width: f64, height: f64) -> Rect {
    Rect {
        x: float(x),
        y: float(y),
        width: float(width),
        height: float(height),
    }
}

fn alpha_u8(value: f64) -> u8 {
    value.clamp(0.0, 255.0).trunc().to_u8().unwrap_or(0)
}

fn draw_text_ui_style(
    draw: &mut dyn Draw,
    value: &str,
    x: f64,
    y: f64,
    size: f64,
    tint: u32,
) -> Result<(), Error> {
    style::text(
        draw,
        Text {
            value,
            position: [x, y],
            size,
            font: Font::Display,
            color: tint,
            anchor: Anchor::CenterBottom,
            border: 3.0,
            shadow: 8.0,
            y_offset: 6.0,
        },
    )
}

fn draw_eyes(
    draw: &mut dyn Draw,
    rect: Rect,
    state: FaceState,
    sig: Signals,
    now: f64,
    lean_x: f64,
    scale: f64,
) -> Result<(), Error> {
    let cx = f64::from(rect.x) + f64::from(rect.width) / 2.0 + lean_x;
    let cy = f64::from(rect.y) + f64::from(rect.height) / 2.0;

    let geo = eye_geometry(rect, state, sig, now, scale);
    let palette = eye_palette(state);
    let center_color = palette.center_color();
    let mid_color = palette.mid_color();
    let edge_color = palette.edge_color();
    let glow_color = palette.glow_color();

    let w = geo.eye_w * geo.scale_x;
    let h = (geo.eye_h * geo.scale_y).max(4.0 * scale);
    let base_y = cy - h / 2.0 + geo.off_y;

    for sign in [-1.0_f64, 1.0] {
        let ex = cx + sign * geo.half_span - w / 2.0 + geo.off_x + geo.gaze_x;
        let glow = rect_f64(ex - w * 0.12, base_y - h * 0.08, w * 1.24, h * 1.16);
        draw.rounded_segments(glow, 0.6, 16, glow_color, false)?;

        draw.rounded_segments(rect_f64(ex, base_y, w, h), 0.55, 16, edge_color, false)?;
        let (mid_w, mid_h) = (w * 0.82, h * 0.82);
        draw.rounded_segments(
            rect_f64(
                ex + (w - mid_w) / 2.0,
                base_y + (h - mid_h) / 2.0,
                mid_w,
                mid_h,
            ),
            0.55,
            16,
            mid_color,
            false,
        )?;
        let (in_w, in_h) = (w * 0.64, h * 0.64);
        draw.rounded_segments(
            rect_f64(
                ex + (w - in_w) / 2.0,
                base_y + (h - in_h) / 2.0,
                in_w,
                in_h,
            ),
            0.55,
            16,
            center_color,
            false,
        )?;

        if h < 20.0 * scale {
            continue;
        }

        let (band_w, band_h) = (w * 0.9, h * 0.28);
        draw.rounded_segments(
            rect_f64(ex + (w - band_w) / 2.0, base_y + h * 0.03, band_w, band_h),
            0.5,
            12,
            SHADOW_BAND_COLOR,
            false,
        )?;
        draw.circle(
            trunc_point(ex + w * 0.30, base_y + h * 0.28),
            float(w * 0.16),
            HIGHLIGHT_COLOR,
        )?;
        draw.circle(
            trunc_point(ex + w * 0.62, base_y + h * 0.48),
            float(w * 0.08),
            HIGHLIGHT_SMALL_COLOR,
        )?;
    }
    Ok(())
}

fn draw_wheel(draw: &mut dyn Draw, cx: f64, cy: f64, radius: f64, tint: u32) -> Result<(), Error> {
    draw.circle(trunc_point(cx, cy), float(radius), tint)?;
    draw.circle(trunc_point(cx, cy), float(radius * 0.80), BLACK)?;
    for angle_deg in [90.0_f64, 210.0, 330.0] {
        let a = angle_deg.to_radians();
        draw.line(
            point(cx, cy),
            point(cx + radius * 0.88 * a.cos(), cy + radius * 0.88 * a.sin()),
            float(radius * 0.14),
            tint,
        )?;
    }
    draw.circle(trunc_point(cx, cy), float(radius * 0.18), tint)?;
    Ok(())
}

fn draw_sparkle(
    draw: &mut dyn Draw,
    cx: f64,
    cy: f64,
    size: f64,
    tint: u32,
) -> Result<(), Error> {
    let w = size * 0.22;
    let vertical = [
        point(cx, cy - size),
        point(cx - w, cy),
        point(cx + w, cy),
        point(cx, cy + size),
    ];
    let horizontal = [
        point(cx - size * 0.7, cy),
        point(cx, cy + w),
        point(cx, cy - w),
        point(cx + size * 0.7, cy),
    ];
    draw.triangle_strip(&vertical, tint)?;
    draw.triangle_strip(&horizontal, tint)?;
    draw.circle(trunc_point(cx, cy), float((w * 0.8).max(1.0)), tint)?;
    Ok(())
}

fn draw_wheel_flash(
    draw: &mut dyn Draw,
    rect: Rect,
    now: f64,
    lean_x: f64,
    scale: f64,
) -> Result<(), Error> {
    let cx = f64::from(rect.x) + f64::from(rect.width) / 2.0 + lean_x;
    let cy = f64::from(rect.y) + f64::from(rect.height) / 2.0;
    let eye_h = f64::from(rect.height) * 0.34;
    let eye_w = eye_h * 0.8;
    let half_span = eye_w;
    draw_wheel(draw, cx, cy, eye_h * 0.7, WHEEL_FLASH_COLOR)?;

    let anchors = [
        (-half_span - eye_w * 0.7, -eye_h * 0.7),
        (half_span + eye_w * 0.7, -eye_h * 0.6),
        (0.0, -eye_h * 0.9),
    ];
    for (i, &(dx, dy)) in anchors.iter().enumerate() {
        let index = i.to_f64().unwrap_or(0.0);
        let tw = 0.5 + 0.5 * (TAU * now * 3.0 + index * 2.1).sin();
        draw_sparkle(
            draw,
            cx + dx,
            cy + dy,
            (8.0 + 6.0 * tw) * scale,
            color(255, 255, 255, alpha_u8(200.0 * tw)),
        )?;
    }
    Ok(())
}

fn draw_speed_lines(
    draw: &mut dyn Draw,
    rect: Rect,
    lean_x: f64,
    scale: f64,
) -> Result<(), Error> {
    let cx = f64::from(rect.x) + f64::from(rect.width) / 2.0 + lean_x;
    let cy = f64::from(rect.y) + f64::from(rect.height) / 2.0;
    let eye_h = f64::from(rect.height) * 0.34;
    let eye_w = eye_h * 0.8;
    let half_span = eye_w;
    let line_len = eye_w * 0.55;
    let thickness = float(6.0 * scale);
    for sign in [-1.0_f64, 1.0] {
        let eye_outer = cx + sign * (half_span + eye_w * 0.5);
        let x_inner = eye_outer + sign * eye_w * 0.25;
        let x_outer = x_inner + sign * line_len;
        for dy in [-eye_h * 0.15, eye_h * 0.15] {
            draw.line(
                point(x_inner, cy + dy),
                point(x_outer, cy + dy),
                thickness,
                SPEED_LINE_COLOR,
            )?;
        }
    }
    Ok(())
}

fn draw_sparkles(
    draw: &mut dyn Draw,
    rect: Rect,
    state: FaceState,
    now: f64,
    lean_x: f64,
    scale: f64,
) -> Result<(), Error> {
    if matches!(
        state,
        FaceState::HardBrake
            | FaceState::DmAlert
            | FaceState::HardAccel
            | FaceState::LeadClose
            | FaceState::TrafficJam
            | FaceState::Parked
            | FaceState::CutIn
            | FaceState::BlindSpot
            | FaceState::Hazard
    ) {
        return Ok(());
    }
    let cx = f64::from(rect.x) + f64::from(rect.width) / 2.0 + lean_x;
    let cy = f64::from(rect.y) + f64::from(rect.height) / 2.0;
    let eye_h = f64::from(rect.height) * 0.34;
    let eye_w = eye_h * 0.8;
    let half_span = eye_w;
    let anchors = [
        (cx - half_span - eye_w * 0.55, cy - eye_h * 0.75),
        (cx + half_span + eye_w * 0.55, cy - eye_h * 0.65),
        (cx, cy - eye_h * 0.95),
    ];
    let count = SPARKLE_COUNT.to_f64().unwrap_or(3.0);
    for (i, &(ax, ay)) in anchors.iter().enumerate() {
        let index = i.to_f64().unwrap_or(0.0);
        let phase = (now / SPARKLE_PERIOD_SEC + index / count).rem_euclid(1.0);
        let tw = (PI * phase).sin();
        if tw <= 0.05 {
            continue;
        }
        let size = (6.0 + 8.0 * tw) * scale;
        draw_sparkle(draw, ax, ay, size, color(255, 255, 255, alpha_u8(220.0 * tw)))?;
    }
    Ok(())
}

fn draw_chevron(
    draw: &mut dyn Draw,
    rect: Rect,
    direction: i8,
    now: f64,
    lean_x: f64,
    scale: f64,
) -> Result<(), Error> {
    let rx = f64::from(rect.x);
    let rw = f64::from(rect.width);
    let rh = f64::from(rect.height);
    let cx = rx + rw / 2.0 + lean_x;
    let cy = f64::from(rect.y) + rh / 2.0;
    let eye_h = rh * 0.34;
    let eye_w = eye_h * 0.8;
    let half_span = eye_w;
    let size = eye_h * 0.35;
    let dir = f64::from(direction);
    let start_x = cx + dir * (half_span + eye_w * 1.2);
    let margin = 24.0 * scale + size * 0.5;
    let end_x = if direction < 0 {
        rx + margin
    } else {
        rx + rw - margin
    };
    let thickness = float(10.0 * scale);
    let p = now.rem_euclid(CHEVRON_SWEEP_SEC) / CHEVRON_SWEEP_SEC;
    let count = CHEVRON_COUNT.to_f64().unwrap_or(3.0);
    for i in 0..CHEVRON_COUNT {
        let index = i.to_f64().unwrap_or(0.0);
        let pp = (p + index / count).rem_euclid(1.0);
        let fade = (pp / CHEVRON_FADE).min((1.0 - pp) / CHEVRON_FADE).min(1.0);
        let alpha = alpha_u8(255.0 * fade);
        if alpha == 0 {
            continue;
        }
        let base_x = start_x + (end_x - start_x) * pp;
        let tip_x = base_x + dir * size * 0.5;
        let tint = color(CHEVRON_RGB.0, CHEVRON_RGB.1, CHEVRON_RGB.2, alpha);
        draw.line(
            point(base_x, cy - size / 2.0),
            point(tip_x, cy),
            thickness,
            tint,
        )?;
        draw.line(
            point(tip_x, cy),
            point(base_x, cy + size / 2.0),
            thickness,
            tint,
        )?;
    }
    Ok(())
}

fn draw_lane_lines(
    draw: &mut dyn Draw,
    rect: Rect,
    lean_x: f64,
    scale: f64,
    flow: f64,
) -> Result<(), Error> {
    let rx = f64::from(rect.x);
    let ry = f64::from(rect.y);
    let rw = f64::from(rect.width);
    let rh = f64::from(rect.height);
    let cx = rx + rw / 2.0 + lean_x;
    let top_y = ry + rh * 0.15;
    let bottom_y = ry + rh * 0.95;
    let top_off = rw * 0.28;
    let bottom_off = rw * 0.45;
    let thickness = float(6.0 * scale);
    let segments = 8_u32;
    let seg_f = f64::from(segments);
    for sign in [-1.0_f64, 1.0] {
        for i in 0..segments {
            let p0 = (f64::from(i) / seg_f + flow / seg_f).rem_euclid(1.0);
            let p1 = p0 + 0.5 / seg_f;
            if p1 > 1.0 {
                continue;
            }
            let x0 = cx + sign * (top_off + (bottom_off - top_off) * p0);
            let x1 = cx + sign * (top_off + (bottom_off - top_off) * p1);
            let y0 = top_y + (bottom_y - top_y) * p0;
            let y1 = top_y + (bottom_y - top_y) * p1;
            draw.line(point(x0, y0), point(x1, y1), thickness, LANE_LINE_COLOR)?;
        }
    }
    Ok(())
}

fn draw_hud(
    draw: &mut dyn Draw,
    rect: Rect,
    sig: Signals,
    is_metric: bool,
    gap_level: i32,
    scale: f64,
) -> Result<(), Error> {
    let rx = f64::from(rect.x);
    let ry = f64::from(rect.y);
    let rw = f64::from(rect.width);
    let rh = f64::from(rect.height);
    let hud_y = ry + rh * 0.88;
    let cx = rx + rw / 2.0;

    let wheel_x = rx + rw * 0.15;
    let wheel_y = ry + rh * 0.82;
    draw_wheel(draw, wheel_x, wheel_y, 70.0 * scale, HUD_GREEN)?;

    let (speed_conv, speed_unit) = if is_metric {
        (MS_TO_KPH, "km/h")
    } else {
        (MS_TO_MPH, "mph")
    };
    let cur = (sig.v_ego_display * speed_conv).max(0.0);
    let cur_text = cur.round_ties_even().to_i64().unwrap_or(0).to_string();
    draw_text_ui_style(
        draw,
        &cur_text,
        cx - 60.0 * scale,
        hud_y + 10.0 * scale,
        90.0 * scale,
        HUD_TEXT,
    )?;
    draw_text_ui_style(
        draw,
        speed_unit,
        cx - 60.0 * scale,
        hud_y + 40.0 * scale,
        30.0 * scale,
        HUD_DIM,
    )?;

    if sig.v_cruise_kph > 0.0 {
        let target = if is_metric {
            sig.v_cruise_kph
        } else {
            sig.v_cruise_kph * KPH_TO_MPH
        };
        let target_text = target.round_ties_even().to_i64().unwrap_or(0).to_string();
        draw_text_ui_style(
            draw,
            "SET",
            cx + 130.0 * scale,
            hud_y - 45.0 * scale,
            28.0 * scale,
            HUD_DIM,
        )?;
        draw_text_ui_style(
            draw,
            &target_text,
            cx + 130.0 * scale,
            hud_y + 10.0 * scale,
            55.0 * scale,
            HUD_TEXT,
        )?;
    }

    let bar_x = rx + rw * 0.84;
    let (bar_w, bar_h, bar_gap) = (26.0 * scale, 48.0 * scale, 8.0 * scale);
    for i in 0..4_i32 {
        let x = bar_x + f64::from(i) * (bar_w + bar_gap);
        let tint = if i < gap_level {
            HUD_GREEN
        } else {
            HUD_BAR_DIM
        };
        draw.rounded_segments(
            rect_f64(x, hud_y - bar_h / 2.0, bar_w, bar_h),
            0.3,
            8,
            tint,
            false,
        )?;
    }
    Ok(())
}

pub(super) fn render(
    engine: &mut Engine,
    draw: &mut dyn Draw,
    rect: Rect,
    now: f64,
    started: bool,
    is_metric: bool,
    snap: RobotFaceParams,
) -> Result<(), Error> {
    let state = engine.face_state;
    let sig = engine.sig;
    let (_scale, hud_scale, motion_scale) = compute_scales(f64::from(rect.height));

    draw.rounded(rect, 0.0, BLACK)?;

    let lean_x = lean_offset(sig.lat_accel, motion_scale);

    engine.advance_lane_flow(now);
    if state == FaceState::Engaged {
        draw_lane_lines(draw, rect, lean_x, motion_scale, engine.lane_flow)?;
    }

    if state == FaceState::Engaged && now - engine.engage_time < ENGAGE_FLASH_SEC {
        draw_wheel_flash(draw, rect, now, lean_x, motion_scale)?;
    } else {
        draw_eyes(draw, rect, state, sig, now, lean_x, motion_scale)?;
    }

    if state == FaceState::HardAccel {
        draw_speed_lines(draw, rect, lean_x, motion_scale)?;
    }

    draw_sparkles(draw, rect, state, now, lean_x, motion_scale)?;

    match state {
        FaceState::BlinkerLeft => draw_chevron(draw, rect, -1, now, lean_x, motion_scale)?,
        FaceState::BlinkerRight => draw_chevron(draw, rect, 1, now, lean_x, motion_scale)?,
        FaceState::Hazard => {
            draw_chevron(draw, rect, -1, now, lean_x, motion_scale)?;
            draw_chevron(
                draw,
                rect,
                1,
                now + CHEVRON_SWEEP_SEC / 2.0,
                lean_x,
                motion_scale,
            )?;
        }
        _ => {}
    }

    if state == FaceState::Engaged {
        draw_hud(draw, rect, sig, is_metric, engine.gap_level, hud_scale)?;
    }

    if started && sig.lat_accel.abs() >= LAT_ACCEL_SHOW_MIN {
        let label = format!("횡가속도 {:.1} m/s²", sig.lat_accel.abs());
        draw_text_ui_style(
            draw,
            &label,
            f64::from(rect.x) + f64::from(rect.width) / 2.0,
            f64::from(rect.y) + f64::from(rect.height) * 0.18,
            48.0 * hud_scale,
            HUD_DIM,
        )?;
    }

    if snap.test != 0 {
        let mut label = format!("표정 테스트: {}", state.name());
        if !snap.enabled {
            if let Some(since) = engine.test_since {
                let remaining = (TEST_PREVIEW_SEC - (now - since))
                    .ceil()
                    .max(0.0)
                    .to_i64()
                    .unwrap_or(0);
                label.push_str(&format!(" ({remaining}초 후 자동 복귀)"));
            }
        }
        draw_text_ui_style(
            draw,
            &label,
            f64::from(rect.x) + f64::from(rect.width) / 2.0,
            f64::from(rect.y) + f64::from(rect.height) * 0.08,
            40.0 * hud_scale,
            WHITE,
        )?;
    }

    Ok(())
}
